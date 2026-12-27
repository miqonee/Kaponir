import { machine } from './presence.mjs'
import { join, isAbsolute } from 'node:path'
import { observed } from './activity.mjs'
import { execFile } from 'node:child_process'
import { unlink } from 'node:fs/promises'
import { atomic, exists, home, json, privateDir, readPrivate } from './files.mjs'
import { activate, check, Closed, digest, local, probeClients, protector, serverAddress, sidecar } from './core.mjs'

function system(bin, args, input = '') {
  return new Promise((resolve, reject) => {
    const p = execFile(bin, args, { timeout: 8000, windowsHide: true, maxBuffer: 16384 },
      (err, result) => err ? reject(new Closed('keyring_unavailable')) : resolve(result.trim()))
    p.stdin.on('error', () => {})
    p.stdin.end(input)
  })
}

// Only the account ID and the server appear in settings. Never pass a credential in argv.
async function keychain(id, key) {
  check(/^[\da-f-]{36}$/.test(id), 'invalid_profile')
  const action = key === undefined ? 'read' : key === null ? 'delete' : 'store'
  if (process.platform === 'win32') {
    const file = join(home(), id + '.dpapi')
    if (action === 'delete') return unlink(file)
    const cmd = 'Add-Type -AssemblyName System.Security; $data=[Console]::In.ReadToEnd(); ' +
      (action === 'store'
        ? '[Convert]::ToBase64String([Security.Cryptography.ProtectedData]::Protect([Text.Encoding]::UTF8.GetBytes($data),$null,"CurrentUser"))'
        : '[Text.Encoding]::UTF8.GetString([Security.Cryptography.ProtectedData]::Unprotect([Convert]::FromBase64String($data),$null,"CurrentUser"))')
    const result = await system(join(process.env.SystemRoot, 'System32/WindowsPowerShell/v1.0/powershell.exe'),
      ['-NoProfile', '-NonInteractive', '-Command', cmd], key ?? await readPrivate(file))
    check(result, 'keyring_unavailable')
    if (action === 'store') await atomic(file, result)
    else return result
  } else if (process.platform === 'darwin') {
    const service = 'Kaponir.Connect'
    if (action === 'store') {
      check(/^[\w.~+/=-]+$/.test(key), 'invalid_key')
      return system('/usr/bin/security', ['-i'], 'add-generic-password -U -s ' + service + ' -a ' + id + ' -w ' + key + '\n')
    }
    return system('/usr/bin/security', [action === 'delete' ? 'delete-generic-password' : 'find-generic-password',
      '-s', service, '-a', id, ...(action === 'read' ? ['-w'] : [])])
  } else {
    const args = { store: ['store', '--label=Kaponir Connect'], read: ['lookup'], delete: ['clear'] }
    return system('/usr/bin/secret-tool', [...args[action], 'application', 'kaponir-connect', 'profile', id], key ?? '')
  }
}

const path = () => join(home(), 'profile.json')
export async function settings() {
  check(await exists(path()), 'profile_required')
  const cfg = JSON.parse(await readPrivate(path()))
  check(cfg.version === 1 && cfg.server === serverAddress(cfg.server) &&
    /^[\da-f-]{36}$/.test(cfg.id) && ['keychain','environment','file'].includes(cfg.source), 'invalid_profile')
  return cfg
}

async function credential(cfg) {
  if (cfg.source === 'keychain') return keychain(cfg.id)
  if (cfg.source === 'file') {
    check(isAbsolute(cfg.keyFile), 'absolute_path_required')
    return (await readPrivate(cfg.keyFile)).trim()
  }
  return process.env.KAPONIR_CONNECT_KEY
}

export async function configure({ server, key, keyFile, client, display = false, required = true, onPolicy }) {
  const address = serverAddress(server)
  const cfg = { version: 1, id: crypto.randomUUID(), server: address,
    source: keyFile ? 'file' : key ? 'keychain' : 'environment', keyFile, display, required }
  const input = key ?? await credential(cfg)
  check(typeof input === 'string' && input.length > 0, 'key_required')
  check(!input.startsWith('ki.') || cfg.source === 'keychain', 'pairing_requires_keychain')
  const info = /^(?:ki|kc)\./.test(input) ? machine() : undefined
  const secret = await activate(address, input, fetch, { machine: info, client: client === 'all' ? undefined : client })
  const request = sidecar({ server: address, key: secret, machine: info })
  const allowed = await probeClients(request, secret.startsWith('kc.'))
  check(!client || client === 'all' || !allowed || allowed.includes(client), 'device_policy')
  onPolicy?.(allowed)
  await privateDir(home())
  const old = await exists(path()) && await settings()
  // Reconfiguring the same Enterprise enrollment must not invalidate native
  // messaging profiles. Never reuse a keychain slot for a different credential.
  const enrollment = /^kc\.[a-f0-9-]{36}\.([a-f0-9-]{36})\.[a-f0-9]{64}$/.exec(secret)?.[1]
  if (enrollment) cfg.registration = enrollment
  if (enrollment && old?.registration === enrollment && old.server === address &&
      old.source === cfg.source && old.keyFile === cfg.keyFile &&
      (cfg.source !== 'keychain' || await credential(old).catch(() => null) === secret)) {
    cfg.id = old.id
    await atomic(path(), json(cfg))
    return cfg
  }
  if (cfg.source === 'keychain') {
    await keychain(cfg.id, secret)
    check(await keychain(cfg.id) === secret, 'keyring_unavailable')
  }
  try { await atomic(path(), json(cfg)) } catch (error) {
    if (cfg.source === 'keychain') await keychain(cfg.id, null).catch(() => {})
    throw error
  }
  if (old?.source === 'keychain') await keychain(old.id, null)
  return cfg
}

export async function forget() {
  const cfg = await settings()
  if (cfg.source === 'keychain') await keychain(cfg.id, null)
  await unlink(path())
}

export async function installPolicy(cfg) {
  const key = await credential(cfg)
  check(typeof key === 'string' && key.length > 0, 'key_required')
  if (key?.startsWith('kc.')) return probeClients(sidecar({ server: cfg.server, key, machine: machine() }), true)
}

export function description(cfg) {
  return { server: cfg.server, source: cfg.source, display: cfg.display === true,
    location: local(new URL(cfg.server).hostname) ? 'loopback' : 'remote' }
}

export async function connection(failures, notify) {
  const config = await settings()
  const key = await credential(config)
  const info = key?.startsWith('kc.') ? machine() : undefined
  const request = sidecar({ server: config.server, key, machine: info })
  const binding = await digest(JSON.stringify([key, config.server, config.id]))
  // A relay keeps only the time of an unresolved technical failure for each
  // check. A working transport for presence says nothing about those checks.
  function runtime() {
    if (!failures?.size) return 'running'
    return Math.max(...failures.values()) >= Date.now() - 40 * 60_000 ? 'error' : 'unknown'
  }
  function result(client, kind, ok) {
    if (!info || !failures) return
    const before = runtime()
    if (ok) failures.delete(kind)
    else failures.set(kind, Date.now())
    const after = runtime()
    try { notify?.(client, before !== after, ok && after === 'running') } catch { /* diagnostic only */ }
  }
  return {
    config, request, identity: binding, device: key.startsWith('kc.'),
    runtime,
    inspectAdapters: info ? async () => (await import('./install.mjs')).installed() : undefined,
    presence: info ? (client, adapters, agent, runtime) =>
      sidecar({ server: config.server, key, client, agent, machine: info })
        ('connect/presence', {session: 'connect-presence', connect_adapters: adapters, connect_runtime: runtime}) : undefined,
    async session(client, id, { persist = false, site, agent } = {}) {
      check(typeof id === 'string' && id.length > 0 && id.length <= 2048, 'session_required')
      const name = await digest(JSON.stringify(site || agent ? [binding, client, id, site || agent] : [binding, client, id]))
      const file = join(home(), 'receipts', name + '.json')
      const receipts = new Map()
      async function merge() {
        const st = await exists(file)
        if (!st || st.mtimeMs < Date.now() - 86400000) return
        for (const [token, hash] of JSON.parse(await readPrivate(file))) {
          if (!receipts.has(token) && receipts.size < 1024) receipts.set(token, hash)
        }
      }
      if (persist) await merge()
      const transport = sidecar({ server: config.server, key, client, site, agent, machine: info })
      const p = protector(transport, 'connect-' + name, binding, receipts)
      let reported
      return {
        ...p,
        // The device check is mandatory even when the current policy might be off.
        authorize: client === 'mcp' && key.startsWith('kc.')
          ? async (server, params) => {
              try {
                const reply = await transport('connect/mcp', { server, params, session: 'connect-' + name })
                result(client, 'policy', ['allow', 'ask', 'deny'].includes(reply?.decision))
                return reply
              } catch (err) {
                result(client, 'policy', false)
                throw err
              }
            }
          : undefined,
        async mask(text, options) {
          try {
            const masked = await p.mask(text, options)
            if (text.trim()) result(client, 'mask', true)
            if (text.trim() && !reported) {
              reported = true
              await observed(config, client, 'checked')
            }
            return masked
          } catch (err) {
            if (['gateway_error', 'invalid_response', 'invalid_mask', 'access_denied', 'unavailable'].includes(err.code)) {
              result(client, 'mask', false)
            }
            await observed(config, client, 'blocked')
            throw err
          }
        },
        async save() {
          if (!persist || receipts.size === 0) return
          await merge()
          await atomic(file, JSON.stringify([...receipts]))
        }
      }
    }
  }
}

// A long-running relay may outlive an account, key file or OS-keyring change.
// Re-read credentials at operation boundaries and never migrate a session.
export function pin(connect) {
  const failures = new Map()
  let identity, listener
  const current = async () => {
    const svc = connect ? await connect() : await connection(failures, (...event) => listener?.(...event))
    const now = svc.identity ?? svc.config.id
    identity ??= now
    check(now === identity, 'profile_changed')
    return svc
  }
  current.onPresence = fn => { listener = fn }
  return current
}
