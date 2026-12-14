const api = globalThis.browser?.runtime?.getBrowserInfo ? globalThis.browser : chrome
const slot = location.hash.slice(1)
const $ = id => document.getElementById(id)
const draft = $('draft')
const send = $('send')
const status = $('status')
let busy = false
let connected = false
let generation = 0
let prior = ''

function note(text, error = false) {
  status.textContent = text
  status.className = error ? 'error' : ''
}

async function call(action, data = {}) {
  const result = await api.runtime.sendMessage({ slot, action, ...data })
  if (!result?.ok) throw new Error(result?.error)
  return result
}

function resize(visible = true) {
  const height = Math.ceil(document.body.getBoundingClientRect().height)
  if (prior === height + '-' + visible) return
  prior = height + '-' + visible
  call('size', { height, visible }).catch(() => {})
}

function update() {
  draft.style.height = 'auto'
  draft.style.height = Math.min(220, draft.scrollHeight + 2) + 'px'
  send.disabled = !connected || busy || !draft.value.trim()
}

async function deliver() {
  if (send.disabled || busy) return
  busy = true
  draft.readOnly = true
  update()
  note('Проверяем…')
  try {
    await call('mask', { text: draft.value })
    draft.value = ''
    note('Передано в чат')
  } catch (err) {
    const reasons = {
      setup_required: 'Введите ключ в настройках.',
      profile_changed: 'Профиль изменён. Обновите вкладку.',
      access_denied: 'Нет доступа. Проверьте ключ.',
      review_required: 'Требуется проверка в Kaponir.',
      disclosure_command: 'Команды раскрытия заблокированы.',
      invalid_text: 'Проверьте текст.',
      text_limit: 'Лимит сообщения 32 КиБ.',
      chat_changed: 'Чат изменился. Отправка остановлена.',
      send_blocked: 'Проверьте чат и уберите вложения.',
      qwen_age_required: 'Подтвердите возраст в Qwen и нажмите «Отправить» ещё раз.',
      send_unconfirmed: 'Отправка не подтверждена. Проверьте чат перед повтором.',
      unsupported_editor: 'Редактор изменился. Проверьте чат перед повтором.'
    }
    note(reasons[err.message] || 'Нет связи с Kaponir. Отправка остановлена.', true)
  } finally {
    busy = false
    draft.readOnly = false
    update()
    draft.focus()
  }
}

async function refresh() {
  const version = ++generation
  try {
    const result = await call('display')
    if (generation !== version) return
    $('text').textContent = result.changed ? result.text : ''
    $('text').hidden = !result.changed
    resize(result.changed)
  } catch {
    if (generation !== version) return
    $('text').textContent = ''
    resize(false)
  }
}

async function init() {
  const config = await call('open')
  if (config.kind === 'view') {
    api.runtime.onMessage.addListener((data, sender) => {
      if (sender.id === api.runtime.id && data.refresh && data.slot === slot) {
        prior = ''
        refresh()
      }
    })
    new ResizeObserver(() => resize(!$('text').hidden)).observe(document.body)
    return refresh()
  }
  $('compose').hidden = false
  $('options').onclick = () => call('options').catch(() => {})
  new ResizeObserver(() => resize()).observe(document.body)
  if (config.kind === 'warning') {
    draft.hidden = send.hidden = true
    return note(config.unavailable
      ? 'Защита приостановлена. Проверьте настройки и обновите вкладку.'
      : 'Редактор не распознан. Ввод заблокирован.', true)
  }
  $('options').title = 'Настройки · ' + config.server
  if (!config.connected) return note('Введите ключ в настройках Kaponir.', true)
  connected = true
  draft.disabled = false
  note('Только текст')
  draft.addEventListener('input', update)
  draft.addEventListener('keydown', event => {
    if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
      event.preventDefault()
      if (!event.repeat) deliver()
    }
  })
  const block = event => {
    event.preventDefault()
    note('Поддерживается только текст без файлов.', true)
  }
  document.addEventListener('drop', block)
  document.addEventListener('dragover', e => e.preventDefault())
  document.addEventListener('paste', e => {
    if (e.clipboardData.files.length || !e.clipboardData.types.includes('text/plain')) block(e)
  })
  send.addEventListener('click', deliver)
  update()
}

init().catch(() => {
  // Unbound frames never contain an input that accepts a draft.
  $('compose').hidden = false
  draft.hidden = send.hidden = true
  $('options').onclick = () => call('options').catch(() => {})
  note('Защита недоступна. Проверьте подключение и обновите вкладку.', true)
})
