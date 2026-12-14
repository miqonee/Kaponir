// Isolated world, top frame only. Drafts and restored strings never pass here.
;(() => {
  if (globalThis.kaponirConnectActive || window !== window.top) return
  globalThis.kaponirConnectActive = true
  const api = globalThis.browser?.runtime?.getBrowserInfo ? globalThis.browser : chrome
  const guestInput = 'textarea#mobile-composer-prompt'
  const guestUser = 'ol > li[data-message-role="user"]'
  const adapters = {
    chatgpt: {
      requireEcho: true,
      input: '#prompt-textarea,textarea[data-testid="composer-text-input"],' + guestInput,
      send: 'button[data-testid="send-button"],button#composer-submit-button,form:has(' + guestInput + ') button[type="submit"]',
      user: '[data-message-author-role="user"],' + guestUser,
      messages: '[data-message-author-role="assistant"],[data-message-author-role="user"],ol > li[data-message-role="assistant"],' + guestUser
    },
    claude: {
      input: '[data-testid="chat-input"][contenteditable="true"],[data-testid="chat-input"] [contenteditable="true"],div.ProseMirror[contenteditable="true"]',
      send: 'button[data-testid="send-button"],button[aria-label="Send message"],button[aria-label="Отправить сообщение"]',
      user: '[data-testid="user-message"]',
      messages: '[data-testid="user-message"],[data-testid="assistant-message"],.font-claude-response'
    },
    deepseek: {
      input: 'textarea#chat-input,textarea[data-testid="chat-input"]',
      send: 'button[data-testid="send-button"],[role="button"][aria-label="Send"],[role="button"][aria-label="Отправить"],button[aria-label="Send"]',
      user: '[data-testid="user-message"]',
      messages: '[data-testid="user-message"],[data-testid="assistant-message"],.ds-markdown,.ds-message'
    },
    qwen: {
      requireEcho: true,
      container: '.message-input-container',
      input: '.message-input-container textarea.message-input-textarea',
      send: '.chat-prompt-send-button button.send-button',
      user: '.chat-user-message .user-message-content',
      messages: '.chat-user-message .user-message-content,.chat-response-message .phase-answer .qwen-markdown-paragraph'
    },
    gemini: {
      requireEcho: true,
      container: 'input-area-v2',
      input: 'input-area-v2 rich-textarea .ql-editor[contenteditable="true"]',
      send: '[data-test-id="send-button-container"] .send-button.submit button',
      user: 'user-query .query-text',
      messages: 'user-query .query-text,model-response message-content .markdown'
    }
  }
  const slots = new Map()
  const views = new Map()
  const tokens = new Set()
  const guarded = new Set()
  const blocked = new Set()
  const uuid = () => crypto.randomUUID()
  const address = () => location.pathname + location.search + location.hash
  const visible = el => !!el?.getClientRects().length && getComputedStyle(el).visibility !== 'hidden'
  const background = data => api.runtime.sendMessage(data)
  let profile, site, adapter, composer, warning, approved, promotion
  let scope = uuid()
  let route = address()
  let stopped = false
  let scheduled = false
  let sending = false

  function frame(kind, anchor) {
    const slot = uuid()
    const host = document.createElement('div')
    host.dataset.kaponirHost = kind
    if (kind === 'view') host.hidden = true
    const shadow = host.attachShadow({ mode: 'closed' })
    const box = document.createElement('iframe')
    box.title = kind === 'compose' ? 'Защищённое сообщение Kaponir' : 'Kaponir Connect'
    box.setAttribute('referrerpolicy', 'no-referrer')
    box.style.cssText = 'display:block;width:100%;border:0;height:' + (kind === 'view' ? 24 : 106) + 'px;color-scheme:light dark'
    box.src = api.runtime.getURL('frame.html') + '#' + slot
    shadow.append(box)
    const rec = { slot, kind, anchor, host, box, scope, last: anchor?.textContent }
    slots.set(slot, rec)
    if (anchor) {
      if (kind === 'compose') {
        anchor.setAttribute('data-kaponir-hidden', '')
        rec.inert = anchor.inert
        anchor.inert = true
      }
      anchor.after(host)
    } else document.body.append(host)
    return rec
  }

  function destroy(rec) {
    if (!rec) return
    clearTimeout(rec.pending)
    slots.delete(rec.slot)
    rec.host.remove()
    rec.anchor?.removeAttribute('data-kaponir-hidden')
    if (rec.kind === 'compose') rec.anchor.inert = rec.inert
    if (rec.kind === 'view') views.delete(rec.anchor)
  }

  function clear() {
    for (const rec of [...slots.values()]) destroy(rec)
    for (const node of guarded) node.removeAttribute('data-kaponir-guard')
    guarded.clear()
    tokens.clear()
    composer = warning = promotion = undefined
    background({ action: 'release', scope }).catch(() => {})
    scope = uuid()
  }

  const geminiHome = /^(\/(?:u\/\d+\/)?app)\/?(?:\?.*)?$/
  function newChat(value) {
    if (site === 'gemini') return geminiHome.test(value)
    if (site === 'qwen') return /^\/(?:c\/new-chat\/?)?(?:\?.*)?$/.test(value)
    return /^\/(?:new|a\/chat)?\/?(?:\?.*)?$/.test(value)
  }

  function thread(value) {
    if (site === 'gemini') {
      const base = route.match(geminiHome)?.[1]
      return base && value.startsWith(base + '/') && /^[A-Za-z0-9_-]+\/?$/.test(value.slice(base.length + 1))
    }
    if (site === 'qwen') return /^\/c\/[A-Za-z0-9_-]+\/?$/.test(value)
    return /^\/(?:c|chat|a\/chat\/s)\/[A-Za-z0-9_-]+\/?$/.test(value) ||
      (site === 'chatgpt' && /^\/uc\/[A-Za-z0-9_-]+\/?$/.test(value))
  }
  const normalize = text => text.trim().replace(/\s+/gu, ' ')

  function echoes(text) {
    const expected = normalize(text)
    return [...document.querySelectorAll(adapter.user)].slice(-36).filter(el => {
      const parts = el.matches(guestUser) || site === 'gemini' ? [...el.querySelectorAll('p')] : []
      const content = parts.length ? parts.map(p => p.textContent).join('\n') : el.innerText || el.textContent
      return normalize(content) === expected
    })
  }

  function hasEcho(submission) {
    return echoes(submission.text).some(el => !submission.previous.has(el))
  }

  function changeRoute() {
    const next = address()
    if (next !== route) {
      // A new conversation can acquire a permanent URL before its first user
      // bubble renders. Hide views until the masked echo confirms the handoff.
      if (promotion && newChat(route) && thread(next) && Date.now() - promotion.when < 10000) {
        promotion.waiting = true
        for (const rec of [...views.values()]) destroy(rec)
      } else clear()
      route = next
    }
    if (!promotion?.waiting) return
    // Qwen briefly visits /c/new-chat before assigning the conversation URL.
    if (!newChat(route) && hasEcho(promotion)) promotion = undefined
    else if (Date.now() - promotion.when >= 10000) clear()
  }

  const nativeEditors = 'textarea,[contenteditable="true" i],[contenteditable=""],[contenteditable="plaintext-only" i],' +
    '[role="textbox"],input[name="prompt"],input[aria-multiline="true"]'
  const formSelector = 'form,[data-testid="composer"],[data-testid="chat-input-container"]'
  const media = 'input[type="file"],[data-start-voice],button[data-testid="composer-speech-button"],' +
    '[data-mobile-composer-action-field] button[data-composer-action],button[aria-label="Start dictation"],' +
    'button[aria-label="Start voice mode"],button[aria-label="Add files and more"],' +
    '.message-input-container .omb__btn,.message-input-container .mode-select-open,' +
    'input-area-v2 .simplified-input-menu-container button,' +
    'input-area-v2 .gem-mic-button-wrapper button'
  const controlSelector = 'button,[role="button"],input[type="submit"],input[type="image"],' + media

  const chatEditor = el => el && !el.closest('[role="search"]') &&
    !el.matches('input[type="search"],input[type="password"],input[type="email"],input[type="tel"],' +
      'input[autocomplete="username"],input[autocomplete="one-time-code"]')

  function container(input) {
    if (input.matches(guestInput) && input.form) return input.form
    const area = adapter?.container && input.closest(adapter.container)
    if (area) return area
    const form = input.closest(formSelector)
    if (form) return form
    let parent = input.parentElement
    for (let i = 0; i < 6 && parent && parent !== document.body; i++, parent = parent.parentElement) {
      if (parent.querySelector(adapter?.send || controlSelector)) return parent
    }
    return input.parentElement
  }

  function controls(input) {
    const form = container(input)
    for (const node of guarded) {
      if (!form.contains(node)) {
        node.removeAttribute('data-kaponir-guard')
        guarded.delete(node)
      }
    }
    for (const node of form.querySelectorAll(adapter.send + ',' + media)) {
      if (!guarded.has(node) || !node.hasAttribute('data-kaponir-guard')) {
        node.setAttribute('data-kaponir-guard', '')
        guarded.add(node)
      }
    }
    return form
  }

  function guardedAction(target, control) {
    const form = control?.form || target.closest(formSelector)
    const managed = composer?.anchor.isConnected && container(composer.anchor).contains(target)
    if (managed) {
      return !control || control.matches(adapter.send + ',' + media + ',[type="submit"],button:not([type])')
    }
    if (form) return [...form.querySelectorAll(nativeEditors)].some(el => chatEditor(el) && visible(el))
    return [...blocked].some(el => el.isConnected && container(el).contains(target))
  }

  // Registered at document_start, including while bind is pending and after
  // disconnect. Never wait for a MutationObserver to recognize a new editor.
  function capture(event) {
    const target = event.target
    if (!(target instanceof Element)) return
    const editor = target.closest(nativeEditors)
    const control = target.closest(controlSelector)
    const submit = event.type === 'submit'
    const click = event.type === 'click'
    if (approved && (click && control === approved ||
        submit && target === approved.form && event.submitter === approved)) return
    if (!chatEditor(editor)) {
      if (click && !control) return
      if (!submit && !click && event.type !== 'drop' && event.type !== 'paste' &&
          !(event.type === 'keydown' && event.key === 'Enter')) return
      if (!guardedAction(target, control)) return
    }
    if (event.type === 'keydown' && ['Tab', 'Escape'].includes(event.key)) return
    event.preventDefault()
    event.stopImmediatePropagation()
    schedule()
  }
  for (const type of ['beforeinput','click','submit','drop','paste','keydown','keypress','compositionstart']) {
    window.addEventListener(type, capture, true)
  }

  const read = el => el instanceof HTMLTextAreaElement ? el.value :
    [...el.childNodes].map(n => n.textContent).join([...el.children].some(n => n.tagName === 'P') ? '\n' : '')
  function write(el, text) {
    if (el instanceof HTMLTextAreaElement) {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(el, text)
    } else {
      const blocks = text.split('\n').map(line => {
        const p = document.createElement('p')
        if (line) p.textContent = line
        else p.append(document.createElement('br'))
        return p
      })
      el.replaceChildren(...blocks)
    }
    el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: text, composed: true }))
  }

  function active(rec) {
    return (!stopped && route === address() || rec?.kind === 'warning') &&
      rec?.scope === scope && rec.host.isConnected &&
      (!rec.anchor || rec.anchor.isConnected) && (rec.kind !== 'compose' || composer === rec)
  }

  function candidate(el) {
    return (el instanceof HTMLTextAreaElement || el.isContentEditable) && !el.disabled && !el.readOnly && visible(el)
  }

  async function handoff(rec, button, text, maskedTokens) {
    const input = rec.anchor
    const submission = { text, previous: new WeakSet(echoes(text)), when: Date.now() }
    if (newChat(route)) promotion = submission
    approved = button
    try {
      button.click()
    } finally {
      approved = undefined
    }
    // A reset or a consent dialog is not proof that the site took the message.
    // Never fill or dismiss a site's age check, and never retry on its behalf.
    for (let attempt = 0; attempt < 100; attempt++) {
      changeRoute()
      if (stopped || rec.scope !== scope) return { ok: false, error: 'chat_changed' }
      if (site === 'qwen' && visible(document.querySelector('.age-confirmation-modal'))) {
        if (promotion === submission) promotion = undefined
        return { ok: false, error: 'qwen_age_required' }
      }
      const cleared = !adapter.requireEcho && input.isConnected && !read(input)
      if (!promotion?.waiting && (cleared || hasEcho(submission))) {
        for (const token of maskedTokens) tokens.add(token)
        schedule()
        return { ok: true }
      }
      await new Promise(resolve => setTimeout(resolve, 50))
    }
    // A URL change without an echo must stay quarantined until changeRoute
    // releases the old scope. Never expose earlier views in that conversation.
    if (promotion === submission && !submission.waiting) promotion = undefined
    return { ok: false, error: 'send_unconfirmed' }
  }

  async function deliver(rec, msg) {
    if (sending || promotion?.waiting || rec.kind !== 'compose' || scope !== msg.scope || !active(rec)) return { ok: false }
    const input = rec.anchor
    const text = msg.text.replace(/\r\n?/g, '\n')
    const attachments = () => [...container(input).querySelectorAll('input[type=file]')].some(el => el.files?.length) ||
      container(input).querySelector('[data-testid*="attachment-"],[data-testid="file-preview"],[data-testid="upload-preview"]')
    const changed = () => !active(rec) || !input.matches(adapter.input) ||
      [...document.querySelectorAll(adapter.input)].some(el => el !== input && candidate(el))
    if (changed()) return { ok: false, error: 'unsupported_editor' }
    if (attachments() || read(input).trim()) return { ok: false }
    sending = true
    let accepted = false
    try {
      write(input, text)
      for (let attempt = 0; attempt < 24; attempt++) {
        await new Promise(resolve => setTimeout(resolve, 50))
        if (changed() || read(input) !== text || attachments()) break
        const buttons = [...controls(input).querySelectorAll(adapter.send)]
          .filter(b => !b.disabled && b.getAttribute('aria-disabled') !== 'true' && b.getClientRects().length)
        if (buttons.length !== 1) continue
        const result = await handoff(rec, buttons[0], text, msg.tokens)
        accepted = result.ok
        return result
      }
      return { ok: false, error: 'unsupported_editor' }
    } finally {
      sending = false
      if (!accepted && active(rec) && read(input) === text) write(input, '')
    }
  }

  api.runtime.onMessage.addListener((msg, sender, respond) => {
    if (sender.id !== api.runtime.id || !msg.kpn) return
    const rec = slots.get(msg.slot)
    if (!active(rec) || rec.id !== undefined && rec.id !== msg.frame) {
      respond({ active: false })
      return
    }
    rec.id = msg.frame
    if (msg.ask === 'resolve') {
      const text = rec.kind === 'view' ? rec.anchor.textContent : undefined
      respond({ active: true, site, scope, profile, kind: rec.kind,
        text, tokens: text ? [...new Set(text.split(/[^a-zA-Z0-9_]+/).filter(t => tokens.has(t)))] : undefined })
    } else if (msg.ask === 'size') {
      rec.box.style.height = msg.height + 'px'
      if (rec.kind === 'view') {
        rec.host.hidden = !msg.visible
        rec.anchor.toggleAttribute('data-kaponir-hidden', msg.visible)
      }
      respond({})
    } else if (msg.ask === 'deliver') {
      deliver(rec, msg).then(respond, () => respond({ ok: false }))
      return true
    }
  })

  function refreshViews() {
    if (!tokens.size || promotion?.waiting) return
    const known = text => text.length <= 65536 && text.split(/[^a-zA-Z0-9_]+/).some(t => tokens.has(t))
    for (const [el, rec] of views) {
      if (!active(rec) || !el.closest(adapter.messages) || !known(el.textContent) ||
          el.querySelector('a,button,code,pre,input,svg,img,iframe,video')) {
        destroy(rec)
      } else if (el.textContent !== rec.last) {
        rec.last = el.textContent
        clearTimeout(rec.pending)
        rec.pending = setTimeout(() => {
          if (rec.id && active(rec)) background({ action: 'refresh', id: rec.id, slot: rec.slot }).catch(() => {})
        }, 110)
      }
    }
    for (const message of [...document.querySelectorAll(adapter.messages)].slice(-36)) {
      const paragraphs = message.querySelectorAll('p,[data-testid="message-text"]')
      for (const el of paragraphs.length ? paragraphs : [message]) {
        if (views.size >= 40 || views.has(el) || !visible(el) || !known(el.textContent) ||
            el.querySelector('a,button,code,pre,input,svg,img,iframe,video,[data-kaponir-host]')) continue
        views.set(el, frame('view', el))
      }
    }
  }

  // Editing the server-rendered DOM before hydration can replace the whole
  // composer and lose a draft. Qwen sizes its textarea after mounting React.
  // ChatGPT may initialize its guest home composer after window.load.
  function pendingGuest(el) {
    if (site === 'qwen') return !el.style.height
    if (site !== 'chatgpt' || !el.matches(guestInput)) return false
    return document.readyState !== 'complete' || (newChat(route) && el.hasAttribute('data-octane-input') &&
      document.documentElement.getAttribute('data-octane-home-behavior-ready') !== '1')
  }
  window.addEventListener('load', schedule, { once: true })
  let pendingWarning

  function guardUnknown() {
    const editors = new Set([...document.querySelectorAll(nativeEditors)].filter(el =>
      chatEditor(el) && visible(el) && !el.disabled && !el.readOnly &&
      el !== composer?.anchor && !el.contains(composer?.host ?? null)))
    for (const el of blocked) {
      if (!editors.has(el)) {
        el.inert = false
        blocked.delete(el)
      }
    }
    for (const el of editors) {
      if (!el.inert) {
        el.inert = true
        blocked.add(el)
      }
    }
    return editors.size > 0
  }

  function reconcile() {
    scheduled = false
    if (!adapter || !document.body || stopped) return
    changeRoute()
    if (composer && (!active(composer) || !composer.anchor.matches(adapter.input))) {
      destroy(composer)
      composer = undefined
    }
    if (!composer) {
      const editors = [...document.querySelectorAll(adapter.input)].filter(candidate)
      if (editors.some(pendingGuest)) {
        pendingWarning ??= setTimeout(() => {
          if (!composer && !warning && !stopped && editors.some(el => el.isConnected && pendingGuest(el))) {
            warning = frame('warning')
          }
        }, 10000)
        return
      }
      clearTimeout(pendingWarning)
      pendingWarning = undefined
      if (editors.length === 1 && !read(editors[0]).trim()) {
        destroy(warning)
        warning = undefined
        if (blocked.delete(editors[0])) editors[0].inert = false
        composer = frame('compose', editors[0])
      }
    }
    const unknown = guardUnknown()
    if (unknown && !composer && !warning) warning = frame('warning')
    if (!unknown && warning) {
      destroy(warning)
      warning = undefined
    }
    if (composer) controls(composer.anchor)
    refreshViews()
  }

  function schedule() {
    if (scheduled || stopped) return
    scheduled = true
    requestAnimationFrame(reconcile)
  }

  // Keep the native field guarded while a failed registration or a change
  // of policy is being resolved. Never silently switch a draft to a new server.
  function unavailable() {
    if (stopped) return
    stopped = true
    profile = undefined
    clear()
    const warn = () => {
      guardUnknown()
      if (document.body && !warning) warning = frame('warning')
    }
    if (document.body) warn()
    else document.addEventListener('DOMContentLoaded', warn, { once: true })
  }

  background({ action: 'bind' }).then(result => {
    if (!result?.ok || !Object.hasOwn(adapters, result.site)) return unavailable()
    site = result.site
    profile = result.id
    adapter = adapters[site]
    const observer = new MutationObserver(schedule)
    observer.observe(document, { childList: true, characterData: true, subtree: true,
      attributes: true, attributeFilter: ['id', 'data-testid', 'contenteditable', 'aria-label', 'role', 'disabled',
        'readonly', 'data-message-role', 'data-octane-home-behavior-ready', 'data-test-id'] })
    const timer = setInterval(() => {
      if (address() !== route || promotion?.waiting || pendingWarning && !warning) schedule()
    }, 300)
    window.addEventListener('popstate', schedule)
    api.storage.onChanged.addListener((changes, area) => {
      if (area !== 'managed' &&
          (area !== 'local' || !changes.profile || changes.profile.newValue?.id === profile)) return
      observer.disconnect()
      clearInterval(timer)
      unavailable()
    })
    schedule()
  }).catch(unavailable)
})()
