// This is a plan, not an assertion about an active conversation. The gateway
// decision in OpenCode/dsh must still be made for each outgoing request.
const names = { claude: 'Claude Code', codex: 'Codex', antigravity: 'Antigravity',
  copilot: 'Copilot CLI', opencode: 'OpenCode', dsh: 'DeepSeek Harness',
  chromium: 'Chrome / Chromium', firefox: 'Firefox' }

export function selection(id, mode, reason) {
  const name = names[id]
  const routes = {
    editor: ['Автозамена в Zed', 'Zed → Kaponir → проверенный текст → ' + name,
      'В новом чате Zed выберите «Kaponir · ' + id + '». В обычном терминале чувствительный ввод остановится.'],
    guard: ['Защита с остановкой', name + ' → Kaponir → при замене отправка остановлена',
      'В терминале чувствительный запрос останавливается. Текст результатов инструментов маскируется.'],
    native: ['Автозамена в приложении', name + ' → Kaponir → проверенный текст → модель',
      'Вход в модель остаётся в приложении.'],
    provider: ['По адресу каждого запроса', name + ' → шлюз Kaponir → модель',
      'При прямом запросе к другому поставщику Connect проверяет текст перед отправкой.'],
    browser: ['Расширение браузера', 'Поле Kaponir → проверка → чат с масками',
      'Добавьте расширение в браузер и подтвердите доступ к выбранным сайтам.'],
    denied: ['Запрещено правилами команды', '', 'Настройки этого приложения не изменятся.']
  }
  const [title, flow, detail] = routes[mode]
  return { id, name, mode, title, flow, reason, detail }
}

export function defaultMode(id) {
  if (['codex', 'antigravity'].includes(id)) return 'guard'
  if (['opencode', 'dsh'].includes(id)) return 'provider'
  if (['chromium', 'firefox'].includes(id)) return 'browser'
  return 'native'
}

const reasons = {
  editor_unavailable: 'Не найден редактор Zed.',
  adapter_unavailable: 'Не найдена программа для запуска агента в Zed.',
  editor_config: 'Настройки Zed оставлены без изменений. Проверьте доступ и существующие подключения.',
  editor_policy: 'Команда не разрешила подключение через редактор.'
}
export function explainChoice(choice) {
  return [choice.name + ' · ' + choice.title, choice.flow, reasons[choice.reason], choice.detail]
    .filter(Boolean).join('\n  ')
}
