// DeepSeek Harness / Cordis. Respect the durable-message contract: sanitize
// before committing a step and gate immutable requests without mutating them.
import { check, protectData } from '../lib/core.mjs'
import { observed } from '../lib/activity.mjs'
import { settings, connection } from '../lib/profile.mjs'
import { gatewayBase, memoize, verifySegments } from './providers.mjs'

export const name = 'kaponir-connect'
export const inject = ['llm', 'agents', 'tools']

function endpoint(ctx, provider) {
  const info = ctx.llm.listConfigurableProviders().find(entry => entry.provider === provider)
  if (!info || !ctx.get('settings')) return
  const settings = ctx.get('settings').describe({ redactSecrets: true })
  let entry = settings.find(item => item.ns === info.settingsNs)?.value
  for (const key of info.settingsPath) entry = entry?.[key]
  return entry?.baseURL
}

async function checkBlocks(content, mask) {
  check(Array.isArray(content), 'invalid_content')
  const out = []
  const segments = []
  for (const block of content) {
    if (block.type === 'text' || block.type === 'reasoning') {
      const text = await mask(block.text)
      if (text) segments.push(text)
      out.push({ ...block, text })
      continue
    }
    await verifySegments(segments, mask)
    segments.length = 0
    if (block.type === 'tool-call') {
      const data = JSON.parse(block.arguments)
      check(JSON.stringify(data) === JSON.stringify(await protectData(data, mask)), 'unsafe_tool_call')
      out.push(block)
    } else if (block.type === 'tool-addition' || block.type === 'tool-removal') {
      check(await mask(block.toolName) === block.toolName)
      out.push(block)
    } else check(false, 'unsupported_content')
  }
  await verifySegments(segments, mask)
  return out
}

export function apply(ctx) {
  async function select(provider, sessionId) {
    const cfg = await settings()
    if (gatewayBase(cfg.server, endpoint(ctx, provider))) {
      await observed(cfg, 'dsh', 'gateway')
      return null
    }
    const p = await (await connection()).session('dsh', sessionId ?? crypto.randomUUID())
    return memoize(p.mask)
  }

  ctx.on('agent/pre-step', async ({ agent, modelSelection }, next) => {
    const decision = await next()
    if (decision.kind !== 'enter') return decision
    try {
      const mask = await select(modelSelection.provider, agent.session.id)
      if (!mask) return decision
      const messages = []
      for (const message of decision.messages) {
        messages.push({ ...message, content: await checkBlocks(message.content, mask) })
      }
      return { ...decision, messages }
    } catch { return { kind: 'reject' } }
  })

  ctx.on('tools/post-execute', async (exec, result, next) => {
    const decision = await next()
    if (decision.kind !== 'accept') return decision
    const blocked = { kind: 'block', feedback: [{ type: 'text', text: 'Kaponir: tool output withheld' }] }
    try {
      const mask = await select(exec.agent.model.current().provider, exec.agent.session.id)
      if (!mask) return decision
      const value = Object.hasOwn(decision, 'value') ? decision.value : result.value
      if (value !== undefined) {
        const safe = await protectData(value, mask)
        if (JSON.stringify(value) !== JSON.stringify(safe)) {
          // Returning content alone does not protect values passed to nested tools.
          if (decision.content) return blocked
          return { ...decision, value: safe }
        }
      }
      const content = await checkBlocks(decision.content ?? result.content, mask)
      if (Object.hasOwn(decision, 'value')) return decision
      return { ...decision, content }
    } catch { return blocked }
  })

  // Also runs for retries, titles and summaries. In particular, abort a switch
  // to an external provider if old unmasked history would leave the gateway.
  ctx.on('llm/stream', async function * (options, next) {
    const mask = await select(options.provider, options.sessionId)
    if (mask) {
      for (const msg of options.messages) {
        const safe = await checkBlocks(msg.content, mask)
        check(JSON.stringify(safe) === JSON.stringify(msg.content), 'unsafe_history. Start a new conversation or return to the Kaponir gateway.')
      }
      if (options.system) check(await mask(options.system) === options.system, 'unsafe_system')
    }
    yield * next()
  })
}
