import { serverAddress, check, Closed, fault } from './lib/core.mjs'
import { sites, match } from './sites.mjs'

const api = globalThis.browser?.runtime?.getBrowserInfo ? globalThis.browser : chrome
const $ = id => document.getElementById(id)
const form = $('setup')
const key = $('key')
let host
let saving = false
const browser = api.runtime.getURL('').startsWith('moz-extension:') ? 'firefox' : 'chrome'
const bind = ' native-install ' + browser + ' ' + api.runtime.id
$('command').textContent = 'kpn' + bind
$('standalone-command').textContent = 'node "$HOME/.kaponir/connect/kpn.mjs"' + bind
$('native-note').textContent = browser === 'firefox' ? 'Для Firefox используйте идентификатор подписанной сборки.' :
  'Для Chromium, Edge или Brave замените chrome на chromium, edge или brave соответственно.'

function error(err) {
  const messages = {
    invalid_pairing: 'Проверьте адрес сервера и версию расширения. Получите новый код в портале Connect.',
    device_policy: 'Проверьте разрешённые для команды браузеры, чаты и минимальную версию расширения в портале Connect.',
    invalid_server: 'Проверьте адрес сервера, включая протокол.',
    https_required: 'Для удалённого сервера требуется HTTPS.',
    access_denied: 'Сервер отклонил ключ. Проверьте права и срок действия.',
    permission_required: 'Для подключения разрешите доступ к выбранным адресам.',
    native_unavailable: 'Проверьте установку локального приложения и его привязку к браузеру.',
    profile_changed: 'Профиль приложения изменился. Обновите настройки и проверьте адрес.',
    managed_policy: 'Параметры не соответствуют настройкам организации.',
    invalid_policy: 'Не удалось прочитать настройки организации.',
    invalid_sites: 'Выберите хотя бы один сайт.',
    probe_failed: 'Проверочная строка вернулась без маскирования. Подключение остановлено.'
  }
  $('result').className = 'error'
  $('result').textContent = messages[fault(err)] || 'Не удалось проверить подключение. Проверьте доступ к Kaponir и настройки браузера. (' + fault(err) + ')'
}

async function request(data) {
  const result = await api.runtime.sendMessage(data)
  if (!result?.ok) throw new Closed(result?.error)
  return result
}

function destination() {
  const native = form.elements.mode.value === 'native'
  let address
  try {
    address = native ? host?.server : serverAddress($('server').value.trim())
  } catch { /* The form reports validation errors on submit. */ }
  $('destination').textContent = address
    ? (native ? 'Локальное приложение → ' : 'Напрямую → ') + address
    : native ? 'Привяжите приложение и обновите страницу, чтобы проверить адрес.' : 'Укажите адрес Kaponir выше.'
}

function choose() {
  destination()
  const native = form.elements.mode.value === 'native'
  $('binding').hidden = !!host
  $('stage').textContent = native ? 'Приложение → Kaponir' : 'Служба Kaponir'
  $('suggestion').textContent = native
    ? host ? 'Найден профиль. Исходный текст получит ' + host.server : 'Для подключения требуется приложение на компьютере.'
    : 'Введите адрес и код или ключ. Приложение на компьютере не требуется.'
  $('manual').hidden = native
  $('native').hidden = !native
  $('server').required = key.required = !native
  if (native) key.value = ''
  $('save').disabled = saving || (native && !host)
}

async function load() {
  const { policy, profile, connected, host: detectedHost } = await request({ action: 'settings' })
  host = detectedHost
  $('state').textContent = connected ? 'Настроено' : profile ? 'Подключите заново' : 'Нет подключения'
  $('state').className = connected ? 'online' : ''
  $('policy').hidden = !Object.keys(policy).length
  $('disconnect').hidden = !profile
  form.elements.mode.value = policy.NativeOnly || profile?.native || (!profile && host) ? 'native' : 'server'
  form.elements.mode[0].disabled = !!policy.NativeOnly
  $('server').value = policy.Server || profile?.server || ''
  $('server').readOnly = !!policy.Server
  $('sites').replaceChildren()
  for (const site of sites) {
    const check = document.createElement('input')
    const label = document.createElement('label')
    const host = document.createElement('small')
    check.type = 'checkbox'
    check.value = site.id
    check.disabled = policy.Sites && !policy.Sites.includes(site.id)
    check.checked = !check.disabled && !!profile?.sites.includes(site.id)
    host.textContent = new URL(site.origin).hostname
    label.append(check, site.name, host)
    $('sites').append(label)
  }
  choose()
}

function granted(profile) {
  if (!profile) return []
  const hosts = sites.filter(s => profile.sites.includes(s.id)).map(s => match(s.origin))
  if (!profile.native) hosts.push(match(profile.server))
  return hosts
}

async function revokeUnused(keep = []) {
  const origins = (await api.permissions.getAll()).origins.filter(o => !keep.includes(o))
  if (origins.length) await api.permissions.remove({ origins })
}

$('server').addEventListener('input', destination)
form.addEventListener('change', choose)
form.addEventListener('submit', async event => {
  event.preventDefault()
  if (saving) return
  saving = true
  $('save').disabled = true
  $('result').className = ''
  $('result').textContent = 'Проверяем маскирование на тестовом адресе…'
  try {
    const selected = [...$('sites').querySelectorAll('input:checked')].map(el => el.value)
    check(selected.length, 'invalid_sites')
    const native = form.elements.mode.value === 'native'
    check(!native || host, 'native_unavailable')
    const origins = sites.filter(s => selected.includes(s.id)).map(s => match(s.origin))
    const server = native ? undefined : serverAddress($('server').value.trim())
    if (!native) origins.push(match(server))
    check(await api.permissions.request({ origins }), 'permission_required')
    const { profile } = await request({ action: 'configure', native, sites: selected, server, expected: native ? host : undefined, key: key.value.trim() })
    key.value = ''
    await revokeUnused(origins)
    await load()
    check($('state').classList.contains('online'), 'permission_required')
    $('result').textContent = 'Проверка пройдена. Подключено к ' + profile.server + '. Обновите открытые вкладки чатов.'
  } catch (err) {
    key.value = ''
    // Release permissions for an unsuccessful pairing. A previous working
    // connection must keep its own grants if the new credential is rejected.
    try {
      const { profile } = await request({ action: 'settings' })
      await revokeUnused(granted(profile))
    } catch { /* Keep the original diagnostic if permissions changed concurrently. */ }
    error(err)
  } finally {
    saving = false
    choose()
  }
})

$('disconnect').onclick = async () => {
  try {
    await request({ action: 'disconnect' })
    await revokeUnused()
    key.value = ''
    $('result').className = ''
    $('result').textContent = 'Защита отключена. Обновите открытые вкладки.'
    await load()
  } catch (err) { error(err) }
}

api.storage.onChanged.addListener((_changes, area) => {
  if (area !== 'managed') return
  $('save').disabled = true
  key.value = ''
  load().then(() => {
    $('result').textContent = 'Правила организации изменились. Подключитесь заново.'
  }).catch(error)
})

$('save').disabled = true
load().then(() => { $('result').textContent = '' }).catch(error)
