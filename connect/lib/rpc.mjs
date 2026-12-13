import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { check, Closed, isObject } from './core.mjs'

// MCP and ACP stdio both use one JSON-RPC message per UTF-8 line. Bound the
// frame before parsing it, even if a peer never terminates the line.
export async function * messages(stream, max = 2 * 1024 * 1024) {
  const utf8 = new TextDecoder('utf-8', { fatal: true })
  let pieces = []
  let size = 0
  for await (const chunk of stream) {
    let start = 0
    while (start < chunk.length) {
      const end = chunk.indexOf(10, start)
      const part = chunk.subarray(start, end < 0 ? chunk.length : end)
      size += part.length
      check(size <= max, 'frame_limit')
      pieces.push(part)
      if (end < 0) break
      const line = utf8.decode(Buffer.concat(pieces))
      pieces = []
      size = 0
      start = end + 1
      if (!line.trim()) continue
      let msg
      try { msg = JSON.parse(line) } catch { throw new Closed('invalid_json_rpc') }
      check(isObject(msg) && msg.jsonrpc === '2.0' &&
        (msg.id === undefined || Number.isSafeInteger(msg.id) || (typeof msg.id === 'string' && msg.id.length <= 512)) &&
        (typeof msg.method === 'string'
          ? !('error' in msg || 'result' in msg)
          : msg.id !== undefined && (('result' in msg) !== ('error' in msg))), 'invalid_json_rpc')
      yield msg
    }
  }
  check(size === 0, 'incomplete_frame')
}

export const response = (id, result) => ({ jsonrpc: '2.0', id, result })
export const failure = (id, code = -32001, message = 'Kaponir: content unavailable') =>
  ({ jsonrpc: '2.0', id, error: { code, message } })

export async function send(stream, msg) {
  if (!msg) return
  check(!stream.destroyed && stream.writable, 'closed_channel')
  if (!stream.write(JSON.stringify(msg) + '\n')) await once(stream, 'drain')
}

export function remember(map, id, value) {
  check(id !== undefined && !map.has(id) && map.size < 128, 'invalid_request_id')
  map.set(id, value)
}

export function take(map, id) {
  check(map.has(id), 'unexpected_response')
  const entry = map.get(id)
  map.delete(id)
  return entry
}

export async function relay(argv, adapter) {
  check(argv.length && argv[0], 'program_required')
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^KAPONIR_(?:CONNECT_KEY|API_TOKEN|VAULT_KEY|PROVIDER_SECRET)/i.test(key)))
  const child = spawn(argv[0], argv.slice(1), {
    shell: false, windowsHide: true, env, stdio: ['pipe', 'pipe', 'ignore']
  })
  const stop = () => {
    if (child.exitCode === null && !child.signalCode) child.kill()
  }
  const output = msg => send(process.stdout, msg)
  const input = msg => send(child.stdin, msg)
  const peers = { output, input }
  const exit = new Promise((resolve, reject) => {
    child.on('error', () => reject(new Closed('launch_failed')))
    child.stdin.on('error', () => reject(new Closed('closed_channel')))
    child.once('close', (code, signal) => {
      if (code === 0 || signal === 'SIGTERM') resolve()
      else reject(new Closed('program_failed'))
    })
  })
  const pump = async (stream, direction) => {
    for await (const msg of messages(stream)) {
      await adapter[direction](msg, peers)
    }
  }
  process.once('SIGINT', stop)
  process.once('SIGTERM', stop)
  let timer
  try {
    const fromClient = pump(process.stdin, 'client').then(() => {
      child.stdin.end()
      timer = setTimeout(stop, 12000)
      timer.unref()
    })
    const fromServer = pump(child.stdout, 'server')
    const finished = Promise.all([exit, fromServer])
    await Promise.race([fromClient, finished])
    await finished
  } finally {
    clearTimeout(timer)
    process.off('SIGINT', stop)
    process.off('SIGTERM', stop)
    process.stdin.destroy()
    stop()
    if (child.exitCode === null && !child.signalCode) {
      const force = setTimeout(() => child.kill('SIGKILL'), 1500)
      force.unref()
    }
  }
}
