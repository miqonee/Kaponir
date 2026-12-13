// Installed in the mod sandbox. Send data via stdin. Neither the prompt nor the
// API key belongs in an argument, a settings file, or a model-facing error.
const argv = /* KPN_COMMAND */ []
const unavailable = 'Kaponir: cannot verify this content. Check the connection with kpn check.'
const deny = { deny: unavailable }
const drop = { drop: unavailable }

async function protect($, kind, value) {
  const session = await $.session.id()
  const result = await $.process.run(argv, {
    stdin: JSON.stringify({ session, kind, value }), timeoutMs: 14000
  })
  if (result.exitCode !== 0 || result.isStdoutTruncated) throw new Error('Kaponir unavailable')
  const response = JSON.parse(result.stdout)
  if (response.ok !== true) throw new Error('Kaponir blocked the request')
  return response.value
}

export function register(on) {
  on('prompt.submit', async ($, e, next) => {
    if (e.attachments?.length) return { drop: 'Kaponir: send supported text without media.' }
    const safe = await protect($, 'submit', { text: e.text, context: e.context ?? [] })
    if (typeof safe.text !== 'string' || !Array.isArray(safe.context)) return drop
    return next({ ...e, text: safe.text, context: safe.context })
  }).catch(async () => drop)

  on('prompt.attachment', async ($, e, next) => {
    const { text } = await next(e)
    if (!text) return { text }
    return { text: await protect($, 'attachment', text) }
  }).catch(async () => ({ text: '[Kaponir: attachment withheld]' }))

  on('tool.call', async ($, e, next) => {
    const answer = await next(e)
    if (answer.deny) return { deny: await protect($, 'deny', answer.deny) }
    if (answer.isError || answer.content?.some(part => part.type !== 'text')) return deny
    // Returning the host's ref would replay unfiltered blocks even after a rewrite.
    const safe = await protect($, 'tool', {
      result: answer.result, context: answer.context ?? [], text: answer.text ?? '', content: answer.content ?? []
    })
    if (!safe.changed) return answer
    if (safe.textOnly) return { deny: 'Kaponir: protected tool output\n' + safe.text }
    return { result: safe.result, context: safe.context }
  }).catch(async () => deny)
}
