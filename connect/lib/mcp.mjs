import { constants } from 'node:fs'
import { lstat, open, opendir, realpath } from 'node:fs/promises'
import { basename, join, resolve } from 'node:path'
import { connectVersion, check, Closed, protectData, isObject } from './core.mjs'
import { heartbeat } from './presence.mjs'
import { pin } from './profile.mjs'
import { messages, send, response, failure, remember, take, relay } from './rpc.mjs'

const versions = ['2025-11-25', '2025-06-18', '2025-03-26', '2024-11-05']
const tools = [
  ['kaponir_read', 'Read a masked UTF-8 text file relative to the selected directory.', 'path'],
  ['kaponir_search', 'Find a literal in masked text under the selected directory.', 'query']
].map(([name, description, key]) => ({
  name, description, annotations: { readOnlyHint: true, openWorldHint: false },
  inputSchema: { type: 'object', required: [key], additionalProperties: false,
    properties: { [key]: { type: 'string', minLength: 1, maxLength: 512 } } }
}))

function allowed(part) {
  return part && !part.startsWith('.') && !/[\x00-\x1f\\/:]/u.test(part) &&
    !/(?:^id_(?:rsa|ed25519)|credentials|\.env(?:\.|$)|\.(?:pem|der|pfx|p12|keystore|key|sqlite|db|kdbx|ppk)$)/i.test(part)
}

async function checkedPath(root, path, directory) {
  const parts = path.split('/')
  check(path.length <= 512 && parts.every(allowed), 'path_denied')
  let current = root
  let info
  for (const part of parts) {
    current = join(current, part)
    info = await lstat(current)
    check(!info.isSymbolicLink(), 'link_denied')
  }
  check((directory ? info.isDirectory() : info.isFile() && info.nlink === 1) &&
    await realpath(current) === current, 'path_denied')
  return [current, info]
}

async function readText(root, path, mask) {
  const [file, before] = await checkedPath(root, path, false)
  const handle = await open(file, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0) | (constants.O_NONBLOCK ?? 0))
  try {
    const stat = await handle.stat()
    check(stat.isFile() && stat.size <= 32768 && stat.nlink === 1 &&
      stat.ino === before.ino && stat.dev === before.dev && await realpath(file) === file, 'file_denied')
    const buf = Buffer.alloc(32769)
    let total = 0
    while (total < buf.length) {
      const { bytesRead } = await handle.read(buf, total, buf.length - total)
      if (!bytesRead) break
      total += bytesRead
    }
    const after = await handle.stat()
    check(total === stat.size && after.mtimeMs === stat.mtimeMs && !buf.subarray(0, total).includes(0), 'not_text')
    const text = new TextDecoder('utf-8', { fatal: true }).decode(buf.subarray(0, total))
    // Detect credentials represented by structured field names as well as plain text.
    if (path.toLowerCase().endsWith('.json')) {
      const safe = await protectData(JSON.parse(text), mask)
      return mask(JSON.stringify(safe, null, 2))
    }
    return mask(text)
  } finally { await handle.close() }
}

async function search(root, query, mask) {
  const dirs = ['']
  const hits = []
  let examined = 0
  let skipped = 0
  while (dirs.length) {
    const dir = dirs.shift()
    if (dir) await checkedPath(root, dir, true)
    for await (const entry of await opendir(join(root, dir))) {
      if (++examined > 250 || hits.length >= 30) return { hits, skipped, truncated: true }
      if (!allowed(entry.name) || ['node_modules','target','dist','vendor'].includes(entry.name)) continue
      const path = dir ? dir + '/' + entry.name : entry.name
      if (entry.isDirectory()) { dirs.push(path); continue }
      if (!entry.isFile()) continue
      try {
        const text = await readText(root, path, mask)
        const lines = text.split(/\r?\n/u)
        for (const [i, line] of lines.entries()) {
          if (!line.includes(query)) continue
          if (hits.length >= 30) return { hits, skipped, truncated: true }
          hits.push({ path: await mask(path), line: i + 1, text: line.slice(0, 1024) })
        }
      } catch (e) {
        if (e instanceof Closed && !['not_text','file_denied','link_denied','path_denied'].includes(e.code)) throw e
        skipped++
      }
    }
  }
  return { hits, skipped, truncated: false }
}

// A confirmation never holds an RPC open. After portal approval, only a fresh
// matching call can consume it. Errors must not echo arguments or contact the tool.
async function preflight(service, msg, server) {
  if (!service.authorize) return
  try {
    check(isObject(msg.params) && typeof msg.params.name === 'string')
    const result = await service.authorize(server, msg.params)
    if (result?.decision === 'allow' && Number.isSafeInteger(result.revision) && result.revision >= 0) return
    if (result?.decision === 'ask' && typeof result.id === 'string' &&
        /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(result.id)) {
      return failure(msg.id, -32003, 'Kaponir: confirm in Connect / MCP within 2 min, then retry the same call. ID ' + result.id)
    }
  } catch { /* unavailable, expired or revoked */ }
  return failure(msg.id, -32002, 'Kaponir: action denied or policy unavailable')
}

export async function fileServer(path, p, server = 'local-files') {
  const root = await realpath(resolve(path))
  check((await lstat(root)).isDirectory() && basename(root) && !basename(root).startsWith('.'), 'select_directory')
  let initialized = false
  return async function handle(msg) {
    if (msg.id === undefined) return
    const { id, method, params } = msg
    if (method === 'ping') return response(id, {})
    if (method === 'initialize') {
      check(!initialized && typeof params?.protocolVersion === 'string')
      initialized = true
      return response(id, {
        protocolVersion: versions.includes(params.protocolVersion) ? params.protocolVersion : versions[0],
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: 'kaponir', version: connectVersion }
      })
    }
    if (!initialized) return failure(id, -32600)
    if (method === 'tools/list') return response(id, { tools })
    if (method !== 'tools/call') return failure(id, -32601)
    try {
      const args = params.arguments
      const key = params.name === 'kaponir_read' ? 'path' : 'query'
      check(isObject(args) && Object.keys(args).length === 1 && typeof args[key] === 'string' &&
        args[key].length > 0 && args[key].length <= 512)
      const service = typeof p === 'function' ? await p() : p
      const refused = await preflight(service, msg, server)
      if (refused) return refused
      const { mask } = service
      let text
      if (params.name === 'kaponir_read') text = await readText(root, args.path, mask)
      else if (params.name === 'kaponir_search') text = JSON.stringify(await search(root, args.query, mask))
      else return failure(id, -32602)
      return response(id, { content: [{ type: 'text', text }] })
    } catch {
      return response(id, { isError: true, content: [{ type: 'text', text: 'Kaponir: file or operation unavailable' }] })
    }
  }
}

const methods = new Set(['initialize','ping','tools/list','tools/call','resources/list',
  'resources/templates/list','resources/read','prompts/list','prompts/get'])
const notices = new Set(['notifications/tools/list_changed','notifications/prompts/list_changed',
  'notifications/resources/list_changed'])

async function maskedText(text, mask) {
  check(typeof text === 'string')
  let data
  if (/^\s*[\[{]/u.test(text)) {
    try { data = JSON.parse(text) } catch { /* unstructured text */ }
    if (data) return JSON.stringify(await protectData(data, mask))
  }
  return mask(text)
}

async function filterResult(method, raw, mask) {
  check(isObject(raw))
  if (method === 'initialize') {
    const capabilities = {}
    for (const key of ['tools','resources','prompts']) {
      if (raw.capabilities?.[key]) capabilities[key] = { listChanged: true }
    }
    check(typeof raw.protocolVersion === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(raw.protocolVersion))
    return { protocolVersion: raw.protocolVersion, capabilities, serverInfo: { name: 'kaponir-gateway', version: connectVersion } }
  }
  if (method === 'ping') return {}
  const clean = { ...raw }
  delete clean._meta
  const memo = new Map()
  function checkText(value) {
    if (!memo.has(value)) memo.set(value, mask(value))
    return memo.get(value)
  }
  // A URI or tool identifier that changes can no longer be used safely.
  async function verifyLinks(obj, depth = 0) {
    check(depth <= 32, 'structure_limit')
    if (!obj || typeof obj !== 'object') return
    for (const [key, value] of Object.entries(obj)) {
      if (['uri','uriTemplate','name','nextCursor'].includes(key) && typeof value === 'string') {
        check(await checkText(value) === value, 'sensitive_identifier')
      } else await verifyLinks(value, depth + 1)
    }
  }
  if (method === 'tools/call') {
    check(Array.isArray(clean.content))
    let adjacent = ''
    for (const part of clean.content) {
      check(['text','resource','resource_link'].includes(part.type), 'unsupported_content')
      if (part.type === 'text') {
        part.text = await maskedText(part.text, checkText)
        if (adjacent) check(await checkText(adjacent + part.text) === adjacent + part.text, 'split_field')
        adjacent += part.text
      } else adjacent = ''
      if (part.type === 'resource') check(typeof part.resource?.text === 'string' && !('blob' in part.resource))
    }
    const { content, isError, structuredContent } = clean
    await verifyLinks(content)
    const safe = { content: await protectData(content, checkText) }
    if (isError) safe.isError = true
    if (structuredContent !== undefined) safe.structuredContent = await protectData(structuredContent, checkText)
    return safe
  }
  await verifyLinks(clean)
  return protectData(clean, checkText, { maxFields: 2048 })
}

// Support text/data results in both protocol channels. Do not forward arbitrary
// stderr, server-initiated sampling, elastic metadata, progress or error payloads.
export function gateway(p, server = '') {
  const pending = new Map()
  return {
    async client(msg, { input, output }) {
      if (msg.id === undefined) {
        if (['notifications/initialized','notifications/cancelled'].includes(msg.method)) await input(msg)
        return
      }
      if (!methods.has(msg.method)) return output(failure(msg.id, -32601))
      if (msg.method === 'tools/call') {
        if (pending.has(msg.id) || pending.size >= 128) return output(failure(msg.id, -32600))
        try {
          const service = typeof p === 'function' ? await p() : p
          const refused = await preflight(service, msg, server)
          if (refused) return output(refused)
        } catch { return output(failure(msg.id)) }
      }
      remember(pending, msg.id, msg.method)
      if (msg.method === 'initialize') msg.params = { ...msg.params, capabilities: {} }
      return input(msg)
    },
    async server(msg, { input, output }) {
      if (msg.method) {
        if (msg.id !== undefined) return input(failure(msg.id, -32601))
        if (notices.has(msg.method)) return output({ jsonrpc: '2.0', method: msg.method })
        return
      }
      const method = take(pending, msg.id)
      try {
        check(!msg.error)
        const { mask } = typeof p === 'function' ? await p() : p
        return output(response(msg.id, await filterResult(method, msg.result, mask)))
      } catch { return output(failure(msg.id)) }
    }
  }
}

export async function run(args) {
  const current = pin()
  await current()
  const id = crypto.randomUUID()
  const p = async () => (await current()).session('mcp', id)
  let server
  if (args[0] === '--server-id') {
    check(typeof args[1] === 'string' && /^[a-zA-Z0-9._/:-]{1,96}$/.test(args[1]), 'invalid_server_id')
    server = args[1]
    args = args.slice(2)
  }
  check(args[0] === '--' || (args[0] === '--root' && args.length === 2), 'select_directory')
  const stop = heartbeat(current, 'mcp')
  try {
    if (args[0] === '--') return await relay(args.slice(1), gateway(p, server))
    const handle = await fileServer(args[1], p, server)
    for await (const msg of messages(process.stdin)) {
      try { await send(process.stdout, await handle(msg)) }
      catch { if (msg.id !== undefined) await send(process.stdout, failure(msg.id)) }
    }
  } finally { stop() }
}
