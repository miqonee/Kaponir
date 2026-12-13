import { observed } from '../lib/activity.mjs'
import { connection, settings } from '../lib/profile.mjs'
import { check, isGateway } from '../lib/core.mjs'
import { wire } from './providers.mjs'

export async function httpRequest(event, profile = settings, connect = connection) {
  const request = event.request
  // Put a safe response in place before any async transformation. Even a host
  // that handles a hook error must never receive the unmodified draft from us.
  event.response = new Response(JSON.stringify({ error: { message: 'Kaponir: request withheld' } }),
    { status: 403, headers: { 'content-type': 'application/json' } })
  try {
    const cfg = await profile()
    if (isGateway(cfg.server, request.url)) {
      await observed(cfg, 'opencode', 'gateway')
      delete event.response
      return 'gateway'
    }
    check(request.method === 'POST' && !request.headers.has('content-encoding'), 'unsupported_protocol')
    const p = await (await connect()).session('opencode', event.sessionID)
    const data = await wire(await request.clone().json(), p.mask)
    const headers = new Headers(request.headers)
    headers.delete('content-length')
    check(!headers.has('content-md5') && !headers.has('x-amz-content-sha256'), 'signed_request')
    event.request = new Request(request, { headers, body: JSON.stringify(data), redirect: 'error' })
    delete event.response
    return 'plugin'
  } catch { return 'blocked' }
}

export async function wsSend(event, connect = connection) {
  const frame = event.frame
  event.frame = '{}'
  const p = await (await connect()).session('opencode', event.sessionID)
  event.frame = JSON.stringify(await wire(JSON.parse(frame), p.mask))
}

// The SDK's Plugin.define is an identity function. A plain server plugin object
// lets a locally copied plugin load without installing a second SDK into a project.
export default {
  id: 'kaponir.connect',
  async setup(ctx) {
    await ctx.session.hook('http.request', async event => { await httpRequest(event) })
    await ctx.session.hook('experimental.ws.send', async event => { await wsSend(event) })
  }
}
