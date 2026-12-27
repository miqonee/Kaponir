// This module also runs in the extension background. No Node globals or dependencies.
export class Closed extends Error {
  constructor(code) {
    super('Kaponir: ' + code)
    this.code = code
  }
}

export function check(condition, code = 'invalid_input') {
  if (!condition) throw new Closed(code)
}

export const fault = err => err instanceof Closed ? err.code : 'unavailable'
export const isObject = v => v !== null && typeof v === 'object' && !Array.isArray(v)
export const bytes = s => new TextEncoder().encode(s).byteLength
export const local = host => ['127.0.0.1', '[::1]', 'localhost'].includes(host)

// Exclude userinfo, query strings, arbitrary path resolution and cleartext off loopback.
export function serverAddress(value) {
  check(typeof value === 'string' && !/[\s\\?#@%]/u.test(value), 'invalid_server')
  let url
  try { url = new URL(value) } catch { throw new Closed('invalid_server') }
  check(!url.username && !url.password && (url.protocol === 'https:' ||
    (url.protocol === 'http:' && local(url.hostname))), 'https_required')
  check(/^https?:\/\/[^/]+(?:\/[a-zA-Z0-9_-]+)*\/?$/u.test(value), 'invalid_server')
  return url.origin + url.pathname.replace(/\/$/, '').replace(/\/(?:api\/)?v1$/, '')
}

// Only actual model endpoints at the pinned address qualify. Provider names are arbitrary.
export function isGateway(server, target) {
  if (!target) return false
  const base = new URL(serverAddress(server))
  let url
  try { url = new URL(target) } catch { return false }
  const path = base.pathname === '/' ? '' : base.pathname
  return url.origin === base.origin && !url.username && !url.password && !url.search &&
    !url.hash && url.pathname.startsWith(path + '/') &&
    /^\/(?:p\/[a-zA-Z0-9_-]+\/)?v1\/(?:messages(?:\/count_tokens)?|responses|chat\/completions)$/u
      .test(url.pathname.slice(path.length))
}

export function route({ server, target, installed = true, supported = true, required = false }) {
  if (isGateway(server, target)) return 'gateway'
  if (installed && supported) return 'plugin'
  if (required) throw new Closed('protection_required')
  return installed ? 'partial' : 'unprotected'
}

export async function digest(text) {
  const buffer = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text))
  return Array.from(new Uint8Array(buffer), b => b.toString(16).padStart(2, '0')).join('')
}

async function readJson(response) {
  check(response.ok, response.status === 401 || response.status === 403 ? 'access_denied' : 'gateway_error')
  check(response.headers.get('content-type')?.split(';')[0].trim() === 'application/json', 'invalid_response')
  const reader = response.body.getReader()
  const decoder = new TextDecoder('utf-8', { fatal: true })
  let size = 0
  let data = ''
  try {
    for (;;) {
      const chunk = await reader.read()
      if (chunk.done) break
      size += chunk.value.length
      check(size <= 4 * 1024 * 1024, 'response_limit')
      data += decoder.decode(chunk.value, { stream: true })
    }
    return JSON.parse(data + decoder.decode())
  } finally {
    await reader.cancel().catch(() => {})
  }
}

export const connectVersion = '0.5.0'

// Only the trusted setup UI may exchange a one-use code. Agent messages and
// restored text cannot select the server, operation or device credentials.
export async function activate(server, key, fetcher = fetch, { client, sites, machine } = {}) {
  if (!key?.startsWith('ki.')) return key
  const base = serverAddress(server)
  check(base.startsWith('https://') && /^ki\.[a-f0-9-]{36}\.[a-f0-9-]{36}\.[a-f0-9]{64}$/.test(key), 'invalid_pairing')
  try {
    const response = await fetcher(base + '/api/v1/connect/activate', {
      method: 'POST', redirect: 'error', cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer',
      signal: AbortSignal.timeout(8000), headers: { Authorization: 'Bearer ' + key, 'Content-Type': 'application/json' },
      body: JSON.stringify({ connect_version: connectVersion, connect_client: client, connect_sites: sites, connect_device: machine })
    })
    if (response.status === 403) throw new Closed('device_policy')
    const data = await readJson(response)
    check(typeof data?.key === 'string' && /^kc\.[a-f0-9-]{36}\.[a-f0-9-]{36}\.[a-f0-9]{64}$/.test(data.key) &&
      data.key.slice(2, -64) === key.slice(2, -64), 'invalid_pairing')
    return data.key
  } catch (err) { throw new Closed(fault(err) === 'device_policy' ? 'device_policy' : 'invalid_pairing') }
}

export function sidecar({ server, key, timeout = 8000, fetcher = fetch, client = 'probe', site, agent, machine }) {
  const base = serverAddress(server)
  check(typeof key === 'string' && key.length <= 4096 && /^[!-~]+$/.test(key), 'key_required')
  check(!key.startsWith('ki.'), 'invalid_pairing')
  check(!key.startsWith('kc.') || base.startsWith('https://'), 'https_required')
  return async function request(operation, payload) {
    check(['anonymize', 'deanonymize'].includes(operation) ||
      (operation === 'connect/mcp' && client === 'mcp' && key.startsWith('kc.')) ||
      (operation === 'connect/presence' && key.startsWith('kc.') && ['probe','mcp','acp','chromium','firefox'].includes(client)))
    const presence = operation === 'connect/presence'
    try {
      const response = await fetcher(base + '/api/v1/' + operation, {
        method: 'POST', redirect: 'error', cache: 'no-store', credentials: 'omit',
        referrerPolicy: 'no-referrer', signal: AbortSignal.timeout(presence ? 2500 : timeout),
        headers: { Authorization: 'Bearer ' + key, 'Content-Type': 'application/json' },
        body: JSON.stringify(key.startsWith('kc.') ? { ...payload, connect_version: connectVersion,
          connect_client: client, connect_site: site, connect_agent: agent, connect_device: machine } : payload)
      })
      if (presence && !response.ok) {
        const value = response.headers.get('retry-after')?.trim()
        const delay = /^\d+$/.test(value) ? Number(value) * 1000 : Date.parse(value) - Date.now()
        const error = new Closed('gateway_error')
        if (Number.isSafeInteger(delay) && delay > 0) error.retryAfter = delay
        await response.body?.cancel().catch(() => {})
        throw error
      }
      return await readJson(response)
    } catch (err) {
      if (presence && err instanceof Closed) throw err
      throw new Closed(fault(err))
    }
  }
}

const displayKinds = new Set(['EMAIL', 'PHONE', 'FNAME', 'LNAME', 'MNAME', 'PERSON', 'FIO'])
const tokenPattern = /^[A-Z][A-Z0-9_]{0,63}_[A-Z][A-Z0-9_]*_[a-zA-Z0-9]+$/
const secretField = /(?:password|passwd|passphrase|api[_-]?key|authorization|cookie|[_-]?secret|token|private[_-]?key|пароль)$/i

// Authorize only a verified, non-secret substitution from this conversation. No raw
// value is persisted. Bind the receipt to the session and key so an account switch,
// changed vault mapping or literal printed by the model cannot open another value.
export function protector(request, session, binding, receipts = new Map()) {
  check(typeof session === 'string' && session.length > 0 && session.length <= 256)
  check(typeof binding === 'string' && binding.length >= 16)
  const receipt = (token, original) => digest(JSON.stringify([binding, session, token, original]))

  async function mask(text, { display = false } = {}) {
    check(typeof text === 'string' && text.isWellFormed(), 'invalid_text')
    check(bytes(text) <= 32768, 'text_limit')
    if (!text.trim()) return text
    // Older Enterprise versions interpret a first-line disclosure command. Never let
    // data from files, tools, a replay or a pasted prompt issue such a command.
    check(!/^\s*(?:кпн|kpn)\s+(?:открой|раскрой|unmask)(?:\s|$)/iu.test(text), 'disclosure_command')
    const data = await request('anonymize', { text, session, commands: false })
    check(data?.session === session && typeof data.text === 'string' && data.text.isWellFormed() &&
      Array.isArray(data.replacements) && Number.isSafeInteger(data.uncertain) && data.uncertain >= 0, 'invalid_mask')
    // Community counts uncertain matches even when policy has masked them.
    // Enterprise review decisions, or any uncovered candidate, must still stop.
    check(Object.hasOwn(data, 'review_required')
      ? data.review_required === false && data.uncertain === 0
      : data.uncertain === 0 || data.uncertain === data.replacements.filter(r => r?.verdict === 'uncertain').length,
    'review_required')
    const pending = []
    const raw = new TextEncoder().encode(text)
    const utf8 = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true })
    let cursor = 0
    let expected = ''
    for (const r of data.replacements) {
      check(Number.isInteger(r?.start) && r.start >= cursor && Number.isInteger(r.end) &&
        r.end > r.start && r.end <= raw.length && typeof r.token === 'string' &&
        r.token.length > 0 && r.original !== r.token &&
        utf8.decode(raw.subarray(r.start, r.end)) === r.original, 'invalid_mask')
      expected += utf8.decode(raw.subarray(cursor, r.start)) + r.token
      cursor = r.end
      if (display && r.verdict !== 'uncertain' && displayKinds.has(r.kind) && r.protected !== true &&
          !text.includes(r.token) && r.token.length <= 128 && tokenPattern.test(r.token)) {
        pending.push([r.token, await receipt(r.token, r.original)])
      }
    }
    check(expected + utf8.decode(raw.subarray(cursor)) === data.text, 'invalid_mask')
    for (const [token, hash] of pending) {
      if (receipts.size < 1024 || receipts.has(token)) receipts.set(token, hash)
    }
    return data.text
  }

  async function displayValue(token) {
    const known = receipts.get(token)
    if (!known || !tokenPattern.test(token)) return token
    const data = await request('deanonymize', { text: token, session })
    if (data?.restored !== 1 || !Array.isArray(data.unknown) || data.unknown.length ||
        !Array.isArray(data.denied) || data.denied.length) return token
    const value = data.text
    if (typeof value !== 'string' || /[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/u.test(value) ||
        !value || value.length > 512 || await receipt(token, value) !== known) return token
    return value
  }

  // Plain text for a trusted view only. Never forward it to a model, tool, markdown
  // renderer with active links, file, tag, URL or a website's document.
  async function display(text, allowed = receipts) {
    check(typeof text === 'string' && bytes(text) <= 262144, 'text_limit')
    if (!receipts.size) return text
    const parts = text.split(/([A-Za-z0-9_]+)/u)
    const values = new Map()
    for (let i = 1; i < parts.length; i += 2) {
      const token = parts[i]
      if (!allowed.has(token) || !receipts.has(token)) continue
      if (!values.has(token)) {
        if (values.size === 64) continue
        values.set(token, await displayValue(token))
      }
      parts[i] = values.get(token)
    }
    return parts.join('')
  }

  return { mask, display, receipts }
}

export async function probe(request, selection) {
  const id = crypto.randomUUID()
  const p = protector(async (...args) => {
    const data = await request(...args)
    if (selection && (data?.connect_clients || data?.connect_sites)) {
      check(Array.isArray(data.connect_clients) && data.connect_clients.includes(selection.client) &&
        Array.isArray(data.connect_sites) && selection.sites.every(site => data.connect_sites.includes(site)), 'device_policy')
    }
    return data
  }, id, id)
  const email = 'kpn-test-' + id.slice(0, 8) + '@example.org'
  const masked = await p.mask(email)
  check(masked !== email && !masked.includes(email), 'probe_failed')
  return true
}

// Ask for capabilities only with the same synthetic message used by check.
// A device response missing policy must not be interpreted as unrestricted.
export async function probeClients(request, device) {
  let clients
  await probe(async (...args) => {
    const result = await request(...args)
    if (device || result?.connect_clients !== undefined) {
      check(Array.isArray(result?.connect_clients) && result.connect_clients.every(id => typeof id === 'string'), 'device_policy')
      clients = result.connect_clients
    }
    return result
  })
  return clients
}

// A data tree, not a protocol envelope. Check keys too. Refuse lossy schema changes,
// binary blocks, excessive work and uncheckable values instead of returning raw data.
export async function protectData(value, mask, { maxFields = 512, checkKeys = true } = {}) {
  let fields = 0
  const cache = new Map()
  function checked(text) {
    if (!cache.has(text)) cache.set(text, mask(text))
    return cache.get(text)
  }
  async function visit(node, key, depth) {
    check(depth <= 32 && ++fields <= maxFields, 'structure_limit')
    if (node === null || typeof node === 'boolean') return node
    if (secretField.test(key) && node !== '') {
      check(typeof node === 'string', 'protected_field')
      const out = await checked('password: ' + node)
      check(out.startsWith('password: ') && out.slice(10) !== node &&
        !out.slice(10).includes(node) && tokenPattern.test(out.slice(10)) && !/[\r\n]/.test(node), 'protected_field')
      return out.slice(10)
    }
    if (typeof node === 'number') {
      check(Number.isFinite(node) && Math.abs(node) < 1000000000, 'numeric_field')
      return node
    }
    if (typeof node === 'string') return checked(node)
    if (Array.isArray(node)) {
      const out = []
      for (const item of node) out.push(await visit(item, '', depth + 1))
      return out
    }
    check(isObject(node) && !('blob' in node) && !['image','audio','video','file'].includes(node.type), 'unsupported_content')
    const out = Object.create(null)
    for (const [name, item] of Object.entries(node)) {
      check(!['__proto__', 'prototype', 'constructor'].includes(name), 'unsafe_key')
      if (checkKeys && await checked(name) !== name) throw new Closed('sensitive_key')
      out[name] = await visit(item, name, depth + 1)
    }
    return out
  }
  return visit(value, '', 0)
}
