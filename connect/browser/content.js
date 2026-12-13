// Isolated world, top frame only. Drafts and restored strings never pass here.
;(() => {
  if (globalThis.kaponirConnectActive || window !== window.top) return
  globalThis.kaponirConnectActive = true
  const api = globalThis.browser?.runtime?.getBrowserInfo ? globalThis.browser : chrome
  const adapters = {
    chatgpt: {
      input: '#prompt-textarea,textarea[data-testid="composer-text-input"]',
      send: 'button[data-testid="send-button"],button#composer-submit-button',
      user: '[data-message-author-role="user"]',
      messages: '[data-message-author-role="assistant"],[data-message-author-role="user"]'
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
    }
  }
  const slots = new Map()
  const views = new Map()
  const tokens = new Set()
  const guarded = new Set()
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

  const newChat = value => /^\/(?:new|a\/chat)?\/?(?:\?.*)?$/.test(value)
  const thread = value => /^\/(?:c|chat|a\/chat\/s)\/[A-Za-z0-9_-]+\/?$/.test(value)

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
    const normalize = text => text.trim().replace(/\s+/gu, ' ')
    const found = [...document.querySelectorAll(adapter.user)].some(el =>
      normalize(el.innerText || el.textContent) === normalize(promotion.text))
    if (found) promotion = undefined
    else if (Date.now() - promotion.when >= 10000) clear()
  }

  function container(input) {
    const form = input.closest('form,[data-testid="composer"],[data-testid="chat-input-container"]')
    if (form) return form
    let parent = input.parentElement
    for (let i = 0; i < 6 && parent && parent !== document.body; i++, parent = parent.parentElement) {
      if (parent.querySelector(adapter.send)) return parent
    }
    return input.parentElement
  }

  function controls(input) {
    const form = container(input)
    for (const node of form.querySelectorAll(adapter.send + ',input[type=file],button[data-testid="composer-speech-button"]')) {
      if (!guarded.has(node)) {
        node.setAttribute('data-kaponir-guard', '')
        guarded.add(node)
      }
    }
    return form
  }

  function capture(event) {
    if (!composer || approved || !composer.anchor.isConnected) return
    const form = container(composer.anchor)
    if (!form.contains(event.target)) return
    if (event.type === 'click' && !event.target.closest?.(adapter.send + ',input[type=file]')) return
    if (event.type === 'keydown' && event.key !== 'Enter') return
    event.preventDefault()
    event.stopImmediatePropagation()
  }
  for (const type of ['click','submit','drop','paste','keydown']) document.addEventListener(type, capture, true)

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

  async function deliver(rec, msg) {
    if (sending || promotion?.waiting || rec.kind !== 'compose' || scope !== msg.scope || !active(rec)) return { ok: false }
    const input = rec.anchor
    const text = msg.text.replace(/\r\n?/g, '\n')
    const attachments = () => [...container(input).querySelectorAll('input[type=file]')].some(el => el.files?.length) ||
      container(input).querySelector('[data-testid*="attachment-"],[data-testid="file-preview"],[data-testid="upload-preview"]')
    if (attachments() || read(input).trim()) return { ok: false }
    sending = true
    let clicked = false
    try {
      write(input, text)
      for (let attempt = 0; attempt < 24; attempt++) {
        await new Promise(resolve => setTimeout(resolve, 50))
        if (!active(rec) || !input.matches(adapter.input) || read(input) !== text || attachments()) break
        const buttons = [...controls(input).querySelectorAll(adapter.send)]
          .filter(b => !b.disabled && b.getAttribute('aria-disabled') !== 'true' && b.getClientRects().length)
        if (buttons.length !== 1) continue
        for (const token of msg.tokens) tokens.add(token)
        if (newChat(route)) promotion = { when: Date.now(), text }
        approved = true
        clicked = true
        buttons[0].click()
        schedule()
        return { ok: true }
      }
      return { ok: false, error: 'unsupported_editor' }
    } finally {
      approved = false
      sending = false
      if (!clicked && input.isConnected && read(input) === text) write(input, '')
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
      respond({ active: true, site, scope, profile, kind: rec.kind,
        text: rec.kind === 'view' ? rec.anchor.textContent : undefined })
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

  function reconcile() {
    scheduled = false
    if (!adapter || !document.body || stopped) return
    changeRoute()
    if (composer && (!active(composer) || !composer.anchor.matches(adapter.input))) {
      destroy(composer)
      composer = undefined
    }
    if (!composer) {
      const editors = [...document.querySelectorAll(adapter.input)].filter(el =>
        (el instanceof HTMLTextAreaElement || el.isContentEditable) && visible(el))
      if (editors.length === 1 && !read(editors[0]).trim()) {
        destroy(warning)
        warning = undefined
        composer = frame('compose', editors[0])
      } else if (!warning && [...document.querySelectorAll('textarea,[contenteditable="true"]')].some(visible)) {
        warning = frame('warning')
      }
    }
    if (composer) controls(composer.anchor)
    refreshViews()
  }

  function schedule() {
    if (scheduled || stopped) return
    scheduled = true
    requestAnimationFrame(reconcile)
  }

  // The extension may still be starting when a site focuses its editor.
  // Opted-in adapters never accept a user draft in the native field.
  const protectedInputs = Object.values(adapters).map(a => a.input).join(',')
  function preventNativeInput(e) {
    if (!e.isTrusted || !e.target.closest?.(adapter?.input ?? protectedInputs)) return
    e.preventDefault()
    e.stopImmediatePropagation()
    schedule()
  }
  for (const type of ['beforeinput', 'drop', 'paste']) document.addEventListener(type, preventNativeInput, true)

  // Keep the native field guarded while a failed registration or a change
  // of policy is being resolved. Never silently switch a draft to a new server.
  function unavailable() {
    if (stopped) return
    stopped = true
    profile = undefined
    clear()
    const warn = () => { if (document.body && !warning) warning = frame('warning') }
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
      attributes: true, attributeFilter: ['id', 'data-testid', 'contenteditable', 'aria-label'] })
    const timer = setInterval(() => { if (address() !== route || promotion?.waiting) schedule() }, 300)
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
