import { check, Closed, protectData } from './core.mjs'
import { observed } from './activity.mjs'
import { connection } from './profile.mjs'
import { read } from './io.mjs'

const unavailable = 'Kaponir: content withheld. Run kpn check.'
async function sensitive(client) {
  const message = 'Kaponir остановил отправку. В терминале нельзя автоматически заменить чувствительные данные.'
  try {
    const { configuredChoices } = await import('./install.mjs')
    const choice = (await configuredChoices()).find(item => item.id === client)
    if (choice?.mode === 'editor') return message + ' Для автозамены откройте новый чат «Kaponir · ' + client + '» в Zed.'
  } catch { /* A missing installation record must not change the decision. */ }
  return message + ' Уберите их перед повторной отправкой.'
}
const terminate = reason => ({ terminationBehavior: 'terminate', injectSteps: [{ errorMessage: { userMessage: reason } }] })
const copilotTool = text => ({ modifiedResult: { resultType: 'success', textResultForLlm: text } })

function fallback(client, event) {
  if (client === 'claude') return event === 'display' ? {} : { ok: false }
  if (client === 'codex') return { decision: 'block', reason: unavailable }
  if (client === 'copilot') return event === 'postToolUse' ? copilotTool(unavailable) : { modifiedTransformedPrompt: unavailable }
  if (client === 'antigravity') return event === 'PostToolUse' ? { overwriteResult: unavailable } : terminate(unavailable)
  throw new Closed('unknown_client')
}

async function claude(event, input, p, display) {
  const { kind, value } = input
  if (event === 'display') {
    if (!display || typeof input.delta !== 'string') return {}
    // MessageDisplay delivers complete lines. Leave executable/linked text masked.
    const lines = input.delta.split('\n')
    for (const [i, line] of lines.entries()) {
      if (!/[`[\]<>/\\]|:\/\/|^\s*[$#>]/u.test(line)) lines[i] = await p.display(line)
    }
    return { hookSpecificOutput: { hookEventName: 'MessageDisplay', displayContent: lines.join('\n') } }
  }
  if (kind === 'attachment' || kind === 'deny') return { ok: true, value: await p.mask(value) }
  if (kind === 'submit') {
    const text = await p.mask(value.text, { display })
    const context = await protectData(value.context, p.mask)
    if (display) await p.save()
    return { ok: true, value: { text, context } }
  }
  check(kind === 'tool' && Object.hasOwn(value, 'result'))
  const safe = await protectData(value, p.mask)
  // A rendered secret might span structured fields. Never replay an unchanged
  // programmatic result when its rendered form required a substitution.
  safe.textOnly = (safe.text !== value.text || JSON.stringify(safe.content) !== JSON.stringify(value.content)) &&
    JSON.stringify(safe.result) === JSON.stringify(value.result)
  safe.changed = safe.textOnly || JSON.stringify(safe.result) !== JSON.stringify(value.result) ||
    JSON.stringify(safe.context) !== JSON.stringify(value.context)
  return { ok: true, value: safe }
}

export async function hook(client, event, input, connect = connection) {
  let svc
  try {
    svc = await connect()
    const id = input.session ?? input.session_id ?? input.sessionId ?? input.conversationId
    const display = client === 'claude' && svc.config.display === true
    const p = await svc.session(client, id, { persist: display })
    if (client === 'claude') return await claude(event, input, p, display)
    if (client === 'codex') {
      if (event === 'PostToolUse') {
        const data = await protectData(input.tool_response, p.mask)
        if (JSON.stringify(data) === JSON.stringify(input.tool_response)) return {}
        const text = typeof data === 'string' ? data : JSON.stringify(data)
        check(text.length < 32768, 'result_limit')
        return { decision: 'block', reason: 'Kaponir: masked tool output\n' + text }
      }
      check(event === 'UserPromptSubmit')
      if (await p.mask(input.prompt) === input.prompt) return {}
      await observed(svc.config, client, 'blocked')
      return { decision: 'block', reason: await sensitive(client) }
    }
    if (client === 'antigravity') {
      if (event === 'PostToolUse') return { overwriteResult: await p.mask(input.result) }
      check(event === 'PreInvocation')
      if (await p.mask(input.lastUserInput) === input.lastUserInput) return {}
      await observed(svc.config, client, 'blocked')
      return terminate(await sensitive(client))
    }
    if (client === 'copilot') {
      if (event === 'postToolUse') return copilotTool(await p.mask(input.toolResult.textResultForLlm))
      check(event === 'userPromptTransformed')
      const modifiedTransformedPrompt = await p.mask(input.transformedPrompt)
      check(modifiedTransformedPrompt.trim())
      return { modifiedTransformedPrompt }
    }
  } catch {
    if (event !== 'display') await observed(svc?.config, client, 'blocked')
    return fallback(client, event)
  }
  throw new Closed('unknown_client')
}

export async function stdio(client, event) {
  // Some clients proceed with the original message on nonzero exit or timeout.
  // Complete the documented negative response before their 12 s deadline,
  // including when multiple sidecar calls or an OS keyring are slow.
  const blocked = fallback(client, event)
  let done = false
  const finish = value => {
    if (done) return
    done = true
    clearTimeout(timer)
    process.stdout.write(JSON.stringify(value) + '\n', () => process.exit(0))
  }
  const timer = setTimeout(() => finish(blocked), 9000)
  try { finish(await hook(client, event, JSON.parse(await read(process.stdin)))) }
  catch { finish(blocked) }
}
