// Local, bounded diagnostic state. A past check never proves that a current
// client or a different provider has loaded a hook. Do not persist URLs or text.
import { join } from 'node:path'
import { atomic, home, json, readPrivate } from './files.mjs'
import { explainChoice } from './selection.mjs'

export const capabilities = {
  claude: 'rewrite_prompt_and_tool_result',
  codex: 'block_sensitive_prompt_and_replace_tool_result',
  copilot: 'rewrite_transformed_prompt_and_tool_result',
  antigravity: 'block_sensitive_prompt_and_replace_tool_result',
  opencode: 'check_external_calls',
  dsh: 'check_external_calls',
  acp: 'rewrite_text_prompts_and_inline_resources',
  mcp: 'mask_tool_results',
  browser: 'mask_native_text'
}

// One slot per mode avoids losing simultaneous gateway and auxiliary calls.
const modes = ['gateway', 'checked', 'blocked']
const file = (client, mode) => join(home(), 'activity', client + '-' + mode + '.json')
export async function observed(cfg, client, mode) {
  if (!cfg?.id || !Object.hasOwn(capabilities, client) || !modes.includes(mode)) return
  try {
    const last = { profile: cfg.id, mode, at: new Date().toISOString() }
    await atomic(file(client, mode), json(last))
  } catch { /* diagnostics must not change the protection decision */ }
}

export async function activity(cfg) {
  const output = {}
  if (!cfg) return output
  for (const client of Object.keys(capabilities)) {
    const seen = {}
    let latest
    for (const kind of modes) {
      try {
        const { profile, mode, at } = JSON.parse(await readPrivate(file(client, kind)))
        if (profile !== cfg.id || kind !== mode || new Date(at).toISOString() !== at) continue
        seen[mode] = at
        if (!latest || latest.at <= at) latest = { mode, at }
      } catch { /* No observation in this profile. */ }
    }
    if (latest) output[client] = { ...latest, seen }
  }
  return output
}

const installation = { configured: 'настроено', missing: 'нет файлов', modified: 'файлы изменены' }
const outcome = { gateway: 'через шлюз', checked: 'проверка текста', blocked: 'отказ' }
const routes = {
  gateway: 'Адрес соответствует шлюзу Kaponir.',
  partial: 'Внешний адрес. Проверьте, что клиент действительно вызывает обработчик.',
  unprotected: 'Для этого адреса защита не подтверждена.'
}

export function summary(status, command) {
  const version = status.version ? ' ' + status.version : ''
  const lines = ['Kaponir Connect' + version + (status.server ? '  ·  ' + status.server : '')]
  if (!status.server) lines.push('Укажите адрес сервера с помощью kpn setup.')
  if (status.probe === 'ok') lines.push('Проверка ключа и маскирования пройдена.')
  if (status.route) lines.push(routes[status.route])
  if (command === 'rules') {
    lines.push('Политику задаёт сервер. До 32 КиБ на текстовое поле.',
      'Необработанные спорные значения останавливают отправку. Пароли остаются скрытыми.')
  }
  const ids = new Set([...Object.keys(status.installations), ...Object.keys(status.lastActivity)])
  for (const client of ids) {
    const state = installation[status.installations[client]]
    lines.push('', client + (state ? '  ·  ' + state : ''))
    const choice = status.choices?.find(c => c.id === client)
    if (choice && status.installations[client] === 'configured') lines.push('  ' + explainChoice(choice))
    const recent = status.lastActivity[client]
    if (recent) {
      for (const [mode, at] of Object.entries(recent.seen)) {
        lines.push('  ' + outcome[mode] + '  ·  ' + new Date(at).toLocaleString('ru-RU'))
      }
    } else if (['chromium', 'firefox'].includes(client)) lines.push('  Проверьте подключение в настройках расширения.')
    else lines.push('  В этом профиле пока нет событий.')
  }
  const other = status.detected?.filter(name => !ids.has(name))
  if (other?.length) lines.push('', 'Также обнаружены ' + other.join(', ') + '.')
  if (ids.size) lines.push('', 'Указано время последнего события каждого типа. Проверьте доверие и отправьте тестовое сообщение в нужном клиенте.')
  if (status.server && !ids.size) lines.push('Для выбора интеграций выполните kpn install all --dry-run.')
  return lines.join('\n')
}
