import { activate, check, Closed, digest, fault, probe, protector, serverAddress, sidecar } from './lib/core.mjs'
import { afterActivity, nextDelay, startupDelay } from './lib/presence.mjs'
import { match, nativeName, sites, siteFor, validPolicy } from './sites.mjs'

const api = globalThis.browser?.runtime?.getBrowserInfo ? globalThis.browser : chrome
const client = api.runtime.getURL('').startsWith('moz-extension:') ? 'firefox' : 'chromium'
const local = api.storage.local
const memory = api.storage.session
const plugin = 'kaponir-connect'
const options = api.runtime.getURL('options.html')

// Direct WebExtensions cannot read the workstation name. Do not infer it.
async function browserInfo(key) {
  if (!key?.startsWith('ki.') && !key?.startsWith('kc.')) return
  let platform
  try { platform = (await api.runtime.getPlatformInfo()).os } catch { /* optional */ }
  const os = ({mac:'darwin',win:'win32',linux:'linux',android:'android',cros:'chromeos'})[platform] || 'other'
  return {source:client, os}
}
const frame = api.runtime.getURL('frame.html')
const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/
const top = (tab, data) => api.tabs.sendMessage(tab, { ...data, kpn: true }, { frameId: 0 })

async function policy() {
  // Firefox reports an error for a missing optional managed storage manifest.
  try {
    const data = await api.storage.managed.get(null)
    check(validPolicy(data), 'invalid_policy')
    if (data.Server) serverAddress(data.Server)
    return data
  } catch (err) {
    if (/not found|not managed|not set|no managed|manifest.*missing/i.test(err.message)) return {}
    throw new Closed('invalid_policy')
  }
}

async function validate(profile) {
  const rules = await policy()
  check(profile && uuid.test(profile.id) && typeof profile.native === 'boolean' &&
    profile.server === serverAddress(profile.server) &&
    Array.isArray(profile.sites) && profile.sites.length > 0 && profile.sites.every(id => sites.some(s => s.id === id)),
  'setup_required')
  check((!rules.Server || profile.server === serverAddress(rules.Server)) &&
    (!rules.NativeOnly || profile.native) &&
    (!rules.Sites || profile.sites.every(id => rules.Sites.includes(id))), 'managed_policy')
  return profile
}

async function current() {
  return validate((await local.get('profile')).profile)
}

const matches = profile => sites.filter(s => profile.sites.includes(s.id)).map(s => match(s.origin))
async function access(profile) {
  const origins = matches(profile)
  if (!profile.native) origins.push(match(profile.server))
  check(await api.permissions.contains({ origins }), 'permission_required')
}

async function native(data) {
  const result = await api.runtime.sendNativeMessage(nativeName, data).catch(() => {
    throw new Closed('native_unavailable')
  })
  if (!result?.ok) {
    const error = new Closed(result?.error || 'native_unavailable')
    if (Number.isSafeInteger(result?.retryAfter)) error.retryAfter = result.retryAfter
    throw error
  }
  return result
}

async function inject(profile) {
  const existing = await api.scripting.getRegisteredContentScripts({ ids: [plugin] })
  if (!profile) {
    if (existing.length) await api.scripting.unregisterContentScripts({ ids: [plugin] })
    return
  }
  const params = { id: plugin, matches: matches(profile), js: ['content.js'], css: ['guard.css'],
    runAt: 'document_start', allFrames: false, persistAcrossSessions: true }
  if (existing.length) await api.scripting.updateContentScripts([params])
  else await api.scripting.registerContentScripts([params])
}

// An unpacked reload or an update can drop the dynamic script registration
// while retaining the profile. Only restore a guard for previously granted
// origins. Never request access, recover a session key or switch transports.
async function restoreGuard() {
  const { profile } = await local.get('profile')
  if (!profile) return
  await access(await validate(profile))
  const [guard] = await api.scripting.getRegisteredContentScripts({ ids: [plugin] })
  if (!guard) await inject(profile)
}

// One-shot alarms survive suspension. No timer, network retry queue or
// persistent device key. A native host uses the existing workstation profile.
const alarmName = 'connect-presence'
let sending, changedDuringSend = false

async function schedulePresence(profile, delay, failures = 0, state) {
  if (!api.alarms || profile.managed === false) return
  if ((await local.get('profile')).profile?.id !== profile.id) return
  const when = Date.now() + delay
  await memory.set({ presenceBackoff: { id: profile.id, failures, state, retryAt: failures ? when : 0 } })
  await api.alarms.create(alarmName, { when })
}

async function guardState(profile) {
  try {
    if (!await api.permissions.contains({ origins: matches(profile) })) return 'disabled'
    const [guard] = await api.scripting.getRegisteredContentScripts({ ids: [plugin] })
    return guard && guard.js?.includes('content.js') && guard.css?.includes('guard.css') &&
      guard.runAt === 'document_start' &&
      matches(profile).every(pattern => guard.matches.includes(pattern)) ? 'running' : 'disabled'
  } catch { return 'error' }
}

async function sendPresence(disconnect = false) {
  if (sending && !disconnect) return
  // An explicit disconnect must finish before the session key is erased.
  // Drop periodic ticks during a request. Never replay an old sample.
  while (sending) await sending.catch(() => {})
  sending = reportPresence(disconnect)
  try { await sending } finally {
    sending = undefined
    if (changedDuringSend && !disconnect) {
      changedDuringSend = false
      await startPresence(true)
    }
  }
}

async function reportPresence(disconnect) {
  const profile = await current()
  if (profile.managed === false) return
  const { presenceBackoff, presenceFault, sessionKey } = await memory.get(['presenceBackoff', 'presenceFault', 'sessionKey'])
  if (!profile.native && (sessionKey?.id !== profile.id || !sessionKey.key?.startsWith('kc.'))) return
  if (!disconnect && presenceBackoff?.id === profile.id && presenceBackoff.retryAt > Date.now()) {
    return api.alarms.create(alarmName, { when: presenceBackoff.retryAt })
  }
  let state = disconnect ? 'disabled' : await guardState(profile)
  if (state === 'running' && presenceFault?.id === profile.id) {
    state = Date.now() - presenceFault.at < 40 * 60_000 ? 'error' : 'unknown'
  }
  let failures = 0, retryAfter
  try {
    if (profile.native) {
      const result = await native({ action: 'presence', client, profile: profile.host, server: profile.server, state })
      if (!result.managed) return
    } else {
      if (!await api.permissions.contains({ origins: [match(profile.server)] })) return
      const transport = sidecar({ server: profile.server, key: sessionKey.key, client,
        machine: await browserInfo(sessionKey.key) })
      await transport('connect/presence', { session: 'connect-presence', connect_runtime: state })
    }
  } catch (error) {
    failures = 1 + (presenceBackoff?.id === profile.id ? presenceBackoff.failures : 0)
    retryAfter = error.retryAfter
  }
  if (!disconnect) await schedulePresence(profile, nextDelay(failures, retryAfter), failures, state)
}

async function startPresence(changed = false) {
  if (!api.alarms) return
  const { profile } = await local.get('profile')
  if (!profile || profile.managed === false) return
  if (sending) { changedDuringSend ||= changed; return }
  const { presenceBackoff } = await memory.get('presenceBackoff')
  if (presenceBackoff?.id === profile.id && presenceBackoff.retryAt > Date.now()) {
    return api.alarms.create(alarmName, { when: presenceBackoff.retryAt })
  }
  await schedulePresence(profile, changed ? 0 : startupDelay())
}

// A successful work request updates only this browser's observation in the
// gateway. Never postpone startup, a guard change, a fault or a server retry.
async function activity(profile, ok) {
  if (!api.alarms || profile.managed === false) return
  const { presenceBackoff: last, presenceFault } = await memory.get(['presenceBackoff', 'presenceFault'])
  if ((await local.get('profile')).profile?.id !== profile.id) return
  const failed = presenceFault?.id === profile.id
  if (!ok || failed) {
    await memory.set({ presenceFault: ok ? null : { id: profile.id, at: Date.now() } })
    if (ok || !failed || Date.now() - presenceFault.at >= 40 * 60_000) await startPresence(true)
    return
  }
  if (sending || last?.id !== profile.id || last.failures || last.state !== 'running') return
  const alarm = await api.alarms.get(alarmName)
  if (!alarm || alarm.scheduledTime - Date.now() < 24 * 60_000) {
    if (await guardState(profile) !== 'running') return startPresence(true)
    await schedulePresence(profile, afterActivity(), 0, 'running')
  }
}

api.alarms?.onAlarm.addListener(alarm => {
  if (alarm.name === alarmName) return sendPresence().catch(() => {})
})
for (const event of [api.permissions.onAdded, api.permissions.onRemoved]) {
  event?.addListener(() => startPresence(true).catch(() => {}))
}
api.storage.onChanged?.addListener((_, area) => {
  if (area === 'managed') return startPresence(true).catch(() => {})
})

// Wake the worker on browser startup even when the missing script cannot do so.
// Finish recovery before handling settings changes, including disconnect.
const recovery = restoreGuard().catch(() => {})
const resume = () => recovery.then(() => startPresence()).catch(() => {})
api.runtime.onStartup.addListener(resume)

async function configure(data) {
  const profile = { id: crypto.randomUUID(), native: data.native === true, sites: data.sites }
  if (profile.native) {
    check(data.expected, 'native_unavailable')
    profile.server = serverAddress(data.expected.server)
    await validate(profile)
    const info = await native({ action: 'probe', client, sites: profile.sites, profile: data.expected.profile })
    check(data.expected.profile === info.profile && data.expected.server === info.server, 'profile_changed')
    profile.server = info.server
    profile.host = info.profile
    profile.managed = info.managed
  } else profile.server = serverAddress(data.server)
  await validate(profile)
  await access(profile)
  const selected = { client, sites: profile.sites, machine: profile.native ? undefined : await browserInfo(data.key) }
  const key = !profile.native && await activate(profile.server, data.key, fetch, selected)
  if (!profile.native) await probe(sidecar({ server: profile.server, key, machine: selected.machine }), selected)
  await inject(profile)
  await memory.clear()
  if (!profile.native) await memory.set({ sessionKey: { id: profile.id, key } })
  if (!profile.native) profile.managed = key.startsWith('kc.')
  await local.set({ profile })
  await startPresence(true).catch(() => {})
  return { profile }
}

async function settings(data) {
  if (data.action === 'settings') {
    const { profile } = await local.get('profile')
    const { sessionKey } = await memory.get('sessionKey')
    const rules = await policy()
    let host
    try {
      const info = await native({ action: 'describe' })
      const server = serverAddress(info.server)
      if (uuid.test(info.profile) && (!rules.Server || server === serverAddress(rules.Server))) {
        host = { profile: info.profile, server }
      }
    } catch { /* Optional application not registered. Never switch an existing connection. */ }
    let connected = !!profile && (profile.native
      ? profile.host === host?.profile && profile.server === host?.server : profile.id === sessionKey?.id && !rules.NativeOnly)
    // A saved profile alone does not prove the chat guard is still registered.
    if (connected) {
      try {
        await access(await validate(profile))
        const [guard] = await api.scripting.getRegisteredContentScripts({ ids: [plugin] })
        connected = !!guard && matches(profile).every(pattern => guard.matches.includes(pattern))
      } catch { connected = false }
    }
    return { profile, policy: rules, connected, host }
  }
  if (data.action === 'configure') return configure(data)
  if (data.action === 'disconnect') {
    await sendPresence(true).catch(() => {})
    await api.alarms?.clear(alarmName).catch(() => {})
    await memory.clear()
    await local.remove('profile')
    await inject(null)
    return {}
  }
  throw new Closed('invalid_action')
}

// No original values go through the site's isolated content script, page DOM,
// web messages or page event handlers. Only the extension document gets display().
const receiptKey = (tab, scope) => 'receipts-' + tab + '-' + scope

async function transform(profile, tab, scope, action, text, tokens, site) {
  if (profile.native) return native({ action, session: scope, profile: profile.host, text, tokens, client, site })
  const { sessionKey } = await memory.get('sessionKey')
  check(sessionKey?.id === profile.id, 'setup_required')
  const binding = await digest(JSON.stringify([profile.id, profile.server, sessionKey.key]))
  const store = receiptKey(tab, scope)
  const receipts = new Map((await memory.get(store))[store] ?? [])
  const p = protector(sidecar({ server: profile.server, key: sessionKey.key, client, site, machine: await browserInfo(sessionKey.key) }),
    'browser-' + scope, binding, receipts)
  if (action === 'display') return { text: await p.display(text, new Set(tokens)) }
  const masked = await p.mask(text, { display: true })
  check((await current()).id === profile.id, 'profile_changed')
  await memory.set({ [store]: [...receipts] })
  return { text: masked, tokens: [...receipts.keys()] }
}

async function handler(data, sender) {
  check(sender.id === api.runtime.id && typeof data?.action === 'string', 'access_denied')
  if (sender.url === options && !sender.frameId) {
    await recovery
    return settings(data)
  }
  const tab = sender.tab?.id
  check(Number.isInteger(tab) && tab >= 0, 'access_denied')
  if (sender.frameId === 0) {
    const site = siteFor(sender.url)
    check(site, 'access_denied')
    if (data.action === 'release' && uuid.test(data.scope)) {
      await memory.remove(receiptKey(tab, data.scope))
      return {}
    }
    const p = await current()
    check(p.sites.includes(site.id), 'site_disabled')
    if (data.action === 'bind') {
      await access(p)
      return { id: p.id, site: site.id }
    }
    if (data.action === 'refresh' && Number.isInteger(data.id) && data.id > 0) {
      await api.tabs.sendMessage(tab, { refresh: true, slot: data.slot }, { frameId: data.id })
      return {}
    }
    throw new Closed('invalid_action')
  }
  // External pages can embed a web-accessible frame. Only an instance in the
  // closed shadow root with a matching, live capability may request operations.
  check(sender.frameId > 0 && sender.url?.split('#')[0] === frame && uuid.test(data.slot), 'access_denied')
  const read = () => top(tab, { ask: 'resolve', slot: data.slot, frame: sender.frameId })
  const ctx = await read()
  check(uuid.test(ctx?.scope) && ctx.active, 'chat_changed')
  if (data.action === 'size') {
    check(Number.isFinite(data.height), 'invalid_size')
    return top(tab, { ask: 'size', slot: data.slot, height: Math.min(1800, Math.max(18, data.height)),
      visible: data.visible === true, frame: sender.frameId })
  }
  if (data.action === 'options') {
    await api.runtime.openOptionsPage()
    return {}
  }
  if (data.action === 'open' && ctx.kind === 'warning') {
    return { kind: 'warning', unavailable: !ctx.profile || !ctx.site }
  }
  const p = await current()
  check(ctx.profile === p.id && p.sites.includes(ctx.site), 'profile_changed')
  await access(p)
  if (data.action === 'open') {
    const connected = p.native || (await memory.get('sessionKey')).sessionKey?.id === p.id
    return { kind: ctx.kind, site: ctx.site, server: p.server, connected }
  }
  check(ctx.kind === 'compose' && data.action === 'mask' ||
    ctx.kind === 'view' && data.action === 'display', 'access_denied')
  let result
  try {
    result = await transform(p, tab, ctx.scope, data.action, ctx.kind === 'compose' ? data.text : ctx.text, ctx.tokens, ctx.site)
    if (data.action === 'mask' && data.text.trim()) activity(p, true).catch(() => {})
  } catch (err) {
    if (data.action === 'mask' && ['gateway_error', 'invalid_response', 'invalid_mask', 'access_denied',
      'native_unavailable', 'unavailable'].includes(err.code)) activity(p, false).catch(() => {})
    throw err
  }
  const active = await read()
  check(active?.active && active.scope === ctx.scope && active.profile === p.id &&
    active.text === ctx.text && (await current()).id === p.id, 'chat_changed')
  if (ctx.kind === 'view') return { text: result.text, changed: result.text !== ctx.text }
  check(typeof result.text === 'string' && result.text.trim(), 'invalid_mask')
  // Both backends can retain receipts for an earlier, unconfirmed draft.
  // Grant display only for replacements made in this handoff, never literals.
  const words = new Set(result.text.split(/[^a-zA-Z0-9_]+/))
  const tokens = result.tokens.filter(t => words.has(t) && !data.text.includes(t))
  const sent = await top(tab, { ask: 'deliver', slot: data.slot, frame: sender.frameId, scope: ctx.scope,
    text: result.text, tokens })
  check(sent?.ok, sent?.error || 'send_blocked')
  return {}
}

api.runtime.onMessage.addListener((data, sender, respond) => {
  handler(data, sender).then(value => respond({ ok: true, ...value }), err => respond({ ok: false, error: fault(err) }))
  return true
})
api.action.onClicked.addListener(() => api.runtime.openOptionsPage())
api.runtime.onInstalled.addListener(({ reason }) => {
  if (reason === 'install') api.runtime.openOptionsPage()
  else return recovery.then(() => startPresence(true)).catch(() => {})
})

api.tabs.onRemoved.addListener(tab => {
  memory.get(null).then(all => {
    const keys = Object.keys(all).filter(key => key.startsWith(receiptKey(tab, '')))
    if (keys.length) return memory.remove(keys)
  }).catch(() => {})
})
