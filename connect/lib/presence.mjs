// Shared with the extension service worker. Never inspect host names or user data.
export function machine(platform = process.platform) {
  const os = ['linux', 'win32', 'darwin', 'freebsd', 'android'].includes(platform) ? platform : 'other'
  return {source: 'cli', os}
}

const minute = 60_000
export const startupDelay = (random = Math.random) => Math.round(random() * 5 * minute)
// A work observation can be coalesced for five minutes on the server. Keep
// enough margin before its 40-minute expiry even after an idle transition.
export const afterActivity = (random = Math.random) => Math.min(nextDelay(0, 0, random), 34 * minute)
export function nextDelay(failures, retryAfter = 0, random = Math.random) {
  const base = failures ? Math.min(30_000 * 2 ** Math.min(failures - 1, 6), 30 * minute) : 30 * minute
  return Math.max(Math.round(base * (0.8 + random() * 0.4)), retryAfter)
}

// Presence is diagnostic only. A failed report must never change the result
// of a setup, installer action, or a policy check.
export async function reportAdapters(service, installed, allowed, removed = []) {
  if (!service?.presence) return
  try {
    const state = await installed()
    for (const id of removed) state[id] = 'disabled'
    const adapters = Object.fromEntries(Object.entries(state).filter(([id]) => !allowed || allowed.includes(id)))
    await service.presence('probe', adapters)
  } catch { /* optional */ }
}

// One timer per long-running relay. Local inspection reads only the managed
// entries. A send revalidates the pinned identity and samples current state.
export function heartbeat(current, client, agent, schedule = setTimeout, random = Math.random) {
  let timer, inspect, signature
  let busy = false, closed = false, pending = true, failures = 0
  let due = Date.now() + startupDelay(random)
  let inspectAt = Infinity, refreshAt = Infinity

  function plan() {
    if (closed || busy) return
    clearTimeout(timer)
    // Longer Retry-After values must not overflow Node's signed 32-bit timeout.
    const delay = Math.max(0, Math.min(due, inspectAt) - Date.now())
    timer = schedule(delay > 2147483647 ? plan : tick, Math.min(delay, 2147483647))
    timer.unref()
  }

  current.onPresence?.((source, changed, healthy) => {
    if (closed || source !== client) return
    if (changed) {
      pending = true
      if (!failures) due = Date.now()
    } else if (healthy && !pending && !failures && !busy) {
      // The protected API already recorded this adapter. No extra HTTP call.
      due = Date.now() + afterActivity(random)
    } else return
    plan()
  })

  async function tick() {
    if (busy || closed) return
    busy = true
    try {
      let svc
      if (Date.now() >= due) {
        svc = await current()
        if (!svc.presence || closed) { closed = true; return }
        inspect = svc.inspectAdapters
      }
      let state, verified
      if (inspect) {
        try {
          state = await inspect()
          verified = JSON.stringify(state)
          if (!Object.keys(state).length) state = undefined
        } catch { state = undefined } // Let old configuration evidence expire.
        inspectAt = Date.now() + 2 * minute
      }
      if (!svc && (!state || (verified === signature && Date.now() < refreshAt))) return
      svc ??= await current()
      if (!svc.presence || closed) return
      pending = false
      await svc.presence(client, state, agent, svc.runtime?.() ?? 'running')
      failures = 0
      due = Date.now() + (pending ? 0 : nextDelay(0, 0, random))
      if (verified !== undefined) {
        signature = verified
        refreshAt = state ? Date.now() + 34 * minute : Infinity
      }
      inspectAt = Math.min(inspectAt, refreshAt)
    } catch (err) {
      due = Date.now() + nextDelay(++failures, err?.retryAfter, random)
      inspectAt = Infinity
    } finally {
      busy = false
      plan()
    }
  }
  plan()
  return () => {
    closed = true
    current.onPresence?.(undefined)
    clearTimeout(timer)
  }
}
