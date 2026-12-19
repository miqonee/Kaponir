import { connectVersion, check, isObject, bytes } from './core.mjs'
import { basename, isAbsolute } from 'node:path'
import { heartbeat } from './presence.mjs'
import { connection, pin } from './profile.mjs'
import { sessionRegistry } from './sessions.mjs'
import { failure, response, relay, remember, take } from './rpc.mjs'

// Agent login and provider selection always stay with the original adapter.
const programs = new Map([
  ['claude', ['claude-agent-acp']],
  ['codex', ['codex-acp']],
  ['copilot', ['copilot', '--acp']],
  ['antigravity', ['agy', 'acp']],
  ['opencode', ['opencode', 'acp']],
  ['dsh', ['dsh', 'acp']]
])

export async function prompt(blocks, p, display) {
  check(Array.isArray(blocks) && blocks.length && blocks.length <= 64)
  const text = []
  // Flatten inline text. File URIs, annotations and references can cause a host
  // to reopen the original file later, even when resource.text was sanitized.
  for (const block of blocks) {
    if (block?.type === 'text') {
      check(typeof block.text === 'string')
      text.push(block.text)
    } else if (block?.type === 'resource') {
      const r = block.resource
      check(typeof r?.text === 'string' && !('blob' in r), 'unsupported_resource')
      text.push('\n\n' + r.text + '\n')
    } else throw new Closed('unsupported_content')
  }
  // Check as one field. An address or a password can straddle adjacent blocks.
  return [{ type: 'text', text: await p.mask(text.join(''), { display }) }]
}

// Inspect a complete line before restoring anything. A Markdown link, code
// fence or a longer token can arrive in a later chunk. Lines above the bound
// stream as masks. An interrupted fragment never qualifies for display.
export function viewer(p, active = async () => true) {
  let tail = ''
  let code = false
  let long = false
  return async (delta = '', end = false, interrupted = false) => {
    if (!p.receipts.size) return delta
    const lines = (tail + delta).split(/(?<=\n)/u)
    tail = ''
    const out = []
    for (let line of lines) {
      if (line.length > 16384) long = true
      if (!end && !long && !line.endsWith('\n')) {
        tail = line
        continue
      }
      const fence = (line.match(/```|~~~/gu) ?? []).length % 2
      if (!interrupted && !code && !fence && !long &&
          !/[`[\]<>/\\\u0000-\u0009\u000b-\u001f]|^\s*[$#>]|^ {4}/u.test(line) &&
          line.split(/[^a-zA-Z0-9_]/u).some(word => p.receipts.has(word))) {
        try {
          await active()
          line = await p.display(line)
        } catch { /* preserve masked text on revocation or loss of the link */ }
      }
      if (fence) code = !code
      if (line.endsWith('\n') || end) long = false
      out.push(line)
    }
    return out.join('')
  }
}

function fragment(sessionId, text) {
  return { jsonrpc: '2.0', method: 'session/update', params: {
    sessionId, update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text } }
  } }
}

export function bridge(connect = connection, registry, agent) {
  const opened = new Set()
  const waiting = new Map()
  const requests = new Map()
  const sessions = new Map()
  const current = pin(connect)

  async function flush(id, output, interrupted = false) {
    const state = sessions.get(id)
    if (!state?.view) return
    const last = await state.view('', true, interrupted)
    if (last) await output(fragment(id, last))
  }

  return {
    async client(msg, { input, output }) {
      if (!msg.method) {
        const { method, sessionId } = take(requests, msg.id)
        if (method === 'fs/read_text_file') {
          try {
            check(!msg.error && typeof msg.result?.content === 'string')
            const p = await (await current()).session('acp', sessionId, { agent })
            return input(response(msg.id, { content: await p.mask(msg.result.content) }))
          } catch { return input(failure(msg.id)) }
        }
        return input(msg)
      }
      const { id, method, params } = msg
      const sessionId = params?.sessionId
      if (method === 'session/cancel') {
        const state = sessions.get(sessionId)
        if (state) state.view = null
        return input(msg)
      }
      try {
        if (method === 'session/prompt') {
          check(opened.has(sessionId), 'unknown_session')
          check(id !== undefined && !sessions.has(sessionId) && sessions.size < 32, 'session_busy')
          const svc = await current()
          const p = await svc.session('acp', sessionId, { agent })
          const display = svc.config.display === true
          const blocks = await prompt(params.prompt, p, display)
          msg.params = { sessionId, prompt: blocks }
          sessions.set(sessionId, { view: display ? viewer(p, current) : null })
        } else if (method === 'initialize') {
          check(params?.protocolVersion === 1, 'unsupported_acp')
          await current()
          // A terminal stream cannot safely release an arbitrary prefix. Do not
          // advertise the editor terminal or its write APIs in this adapter.
          const readTextFile = !!params.clientCapabilities?.fs?.readTextFile
          msg.params = {
            protocolVersion: 1,
            clientCapabilities: readTextFile ? { fs: { readTextFile: true, writeTextFile: false } } : {},
            clientInfo: { name: 'kaponir-connect', version: connectVersion }
          }
        } else {
          check(['authenticate','session/new','session/load','session/list','session/resume',
            'session/fork','session/close','session/set_mode','session/set_model','session/set_config_option',
            'session/stop','session/delete','session/logout','logout'].includes(method), 'unsupported_acp_method')
          if (method.startsWith('session/')) {
            const svc = await current()
            if (!['session/new','session/list'].includes(method)) {
              const known = opened.has(sessionId) || await registry?.has(svc, sessionId)
              check(known, 'unknown_session')
            }
          }
        }
      } catch {
        if (id !== undefined) await output(failure(id))
        return
      }
      if (id !== undefined) remember(waiting, id, { method, sessionId })
      return input(msg)
    },

    async server(msg, { output, input }) {
      if (!msg.method) {
        const { method, sessionId } = take(waiting, msg.id)
        if (msg.result && ['session/new', 'session/fork', 'session/load', 'session/resume'].includes(method)) {
          const sid = msg.result.sessionId ?? sessionId
          check(typeof sid === 'string' && sid.length > 0 && sid.length <= 2048 && opened.size < 512, 'session_limit')
          if (method === 'session/new' || method === 'session/fork') {
            await registry?.add(await current(), sid)
          } else check(sid === sessionId, 'session_changed')
          opened.add(sid)
        } else if (msg.result && method === 'session/list') {
          const svc = await current()
          const visible = []
          const items = msg.result.sessions
          check(Array.isArray(items) && items.length <= 1024)
          for (const item of items) {
            if (opened.has(item.sessionId) || await registry?.has(svc, item.sessionId)) visible.push(item)
          }
          msg.result.sessions = visible
        } else if (!msg.error && ['session/delete','session/close'].includes(method)) {
          opened.delete(sessionId)
          if (method === 'session/delete') await registry?.remove(await current(), sessionId)
        }
        if (method === 'session/prompt') {
          await flush(sessionId, output)
          sessions.delete(sessionId)
        }
        if (method === 'initialize' && msg.result) {
          const caps = msg.result.agentCapabilities ??= {}
          caps.promptCapabilities = { image: false, audio: false, embeddedContext: true }
        }
        return output(msg)
      }
      const { method, params, id } = msg
      const sessionId = params?.sessionId
      const state = sessions.get(sessionId)
      if (id !== undefined) {
        if (!['fs/read_text_file','session/request_permission'].includes(method)) return input(failure(id, -32601))
        if (method === 'fs/read_text_file' && (!state || params.line != null || params.limit != null)) {
          return input(failure(id))
        }
        remember(requests, id, { method, sessionId })
        return output(msg)
      }
      if (method !== 'session/update' || !state?.view) return output(msg)
      const u = params.update
      if (u?.sessionUpdate !== 'agent_message_chunk' || u.content?.type !== 'text') {
        // Metadata (usage, plan, mode) is not a text boundary. Some
        // adapters emit it between the last delta and the prompt result.
        if (['tool_call','tool_call_update','agent_thought_chunk','user_message_chunk','agent_message_chunk']
          .includes(u?.sessionUpdate)) await flush(sessionId, output, true)
        return output(msg)
      }
      check(isObject(u.content) && typeof u.content.text === 'string' && bytes(u.content.text) <= 262144)
      const delta = await state.view(u.content.text)
      if (delta) await output(fragment(sessionId, delta))
    }
  }
}

export async function run(args) {
  const agent = args[0] === '--' ? undefined : args[0]
  const cmd = !agent ? args.slice(1) : programs.get(agent)?.slice()
  check(cmd && cmd.length, 'select_agent')
  if (agent && args.length !== 1) {
    check(args.length === 3 && args[1] === '--program' && isAbsolute(args[2]) &&
      basename(args[2]) === cmd[0] + (process.platform === 'win32' ? '.exe' : ''), 'select_agent')
    cmd[0] = args[2]
  }
  const current = pin()
  const stop = heartbeat(current, 'acp', agent)
  try { await relay(cmd, bridge(current, sessionRegistry(cmd), agent)) }
  finally { stop() }
}
