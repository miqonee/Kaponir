// OpenCode 1.x. Its message-transform hook lacks the final request URL. A
// configured gateway is recognized only by a pinned, explicit baseURL. Recheck
// the whole conversation after a provider switch, including tool continuations.
import { observed } from '../lib/activity.mjs'
import { connection, settings } from '../lib/profile.mjs'
import { check, protectData } from '../lib/core.mjs'
import { gatewayBase, memoize, verifySegments } from './providers.mjs'

async function protectParts(parts, mask) {
  const text = []
  for (const part of parts) {
    if (part.type === 'text' || part.type === 'reasoning') {
      part.text = await mask(part.text)
      if (part.text) text.push(part.text)
      continue
    }
    await verifySegments(text, mask)
    text.length = 0
    if (part.type === 'file') throw new Error('Kaponir: send text without attachments')
    if (part.type === 'tool') {
      const state = part.state
      check(!state.attachments?.length, 'unsupported_content')
      if (state.input) state.input = await protectData(state.input, mask)
      for (const field of ['output','error','title']) {
        if (state[field]) state[field] = await mask(state[field])
      }
    }
    if (part.type === 'subtask') part.prompt = await mask(part.prompt)
  }
  await verifySegments(text, mask)
}

export default async function kaponir() {
  const configured = new Map()
  const sessions = new Map()
  const auxiliary = new Set()
  async function select(model, sessionID, shared = true) {
    const base = configured.get(model?.providerID)
    const cfg = base && await settings()
    // In 1.x the title generator may read the committed turn directly, without
    // the messages-transform hook. Protect shared history *before* that fork
    // if even one configured auxiliary model could use an external route.
    if (cfg && gatewayBase(cfg.server, base) &&
        (!shared || [...auxiliary].every(id => gatewayBase(cfg.server, configured.get(id))))) {
      await observed(cfg, 'opencode', 'gateway')
      return null
    }
    const p = await (await connection()).session('opencode', sessionID || crypto.randomUUID())
    return memoize(p.mask)
  }

  return {
    async config(config) {
      configured.clear()
      auxiliary.clear()
      const agents = [...Object.values(config.agent ?? {}), ...Object.values(config.mode ?? {})]
      for (const model of [config.small_model, ...agents.map(agent => agent?.model)]) {
        if (model == null) continue
        auxiliary.add(typeof model === 'string' && model.includes('/') ? model.split('/', 1)[0] : '')
      }
      for (const [id, provider] of Object.entries(config.provider || {})) {
        const url = provider.options?.baseURL
        if (typeof url === 'string' && !Object.values(provider.models ?? {}).some(model =>
          model.provider?.api || model.options?.baseURL)) configured.set(id, url)
      }
    },
    async 'chat.message'({ sessionID, model }, output) {
      const selected = model ?? output.message.model
      if (sessions.size >= 512) sessions.delete(sessions.keys().next().value)
      sessions.set(sessionID, selected)
      const mask = await select(selected, sessionID)
      if (!mask) return
      await protectParts(output.parts, mask)
      if (output.message.system) output.message.system = await mask(output.message.system)
    },
    async 'experimental.chat.messages.transform'(_, { messages }) {
      const user = messages.findLast(m => m.info.role === 'user')?.info
      const mask = await select(user?.model, user?.sessionID)
      if (!mask) return
      for (const msg of messages) await protectParts(msg.parts, mask)
    },
    async 'experimental.chat.system.transform'({ model, sessionID }, { system }) {
      const mask = await select(model, sessionID, false)
      if (!mask) return
      for (const [i, text] of system.entries()) system[i] = await mask(text)
    },
    async 'tool.execute.after'({ sessionID }, output) {
      const mask = await select(sessions.get(sessionID), sessionID)
      if (!mask) return
      check(!output.attachments?.length, 'unsupported_content')
      if (output.title) output.title = await mask(output.title)
      output.output = await mask(output.output)
    },
    async event({ event }) {
      if (event.type === 'session.deleted') sessions.delete(event.properties.info.id)
    }
  }
}
