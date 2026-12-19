// Only enrolled Enterprise devices report to their own gateway. No persistent
// daemon, account names, network addresses, user paths or hardware identifiers.
import { hostname } from 'node:os'

export function machine(name, platform = process.platform) {
  let host
  try {
    const value = (name ?? hostname()).split('.')[0]
    if (/^[a-zA-Z0-9_][a-zA-Z0-9_-]{0,62}$/.test(value) &&
        !/^(localhost|\d+)$/i.test(value)) host = value
  } catch { /* The enrollment label remains available. */ }
  const os = ['linux', 'win32', 'darwin', 'freebsd', 'android'].includes(platform) ? platform : 'other'
  return {source: 'cli', os, ...(host && {host})}
}

// Presence is diagnostic only. A failed report must never change the result
// of a setup, installer action, or a policy check.
export async function reportAdapters(service, installed) {
  if (!service?.presence) return
  try { await service.presence('probe', await installed()) } catch { /* optional */ }
}

export function heartbeat(current, client, agent, schedule = setInterval) {
  let busy = false
  let closed = false
  async function tick() {
    if (busy || closed) return
    busy = true
    try {
      const svc = await current()
      if (!closed && svc.presence) await svc.presence(client, undefined, agent)
    } catch { /* Existing per-operation checks continue to decide access. */ }
    finally { busy = false }
  }
  const timer = schedule(tick, 120000)
  timer.unref()
  void tick()
  return () => { closed = true; clearInterval(timer) }
}
