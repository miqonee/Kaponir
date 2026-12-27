import { homedir, endianness } from 'node:os'
import { join } from 'node:path'
import { unlink } from 'node:fs/promises'
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
import { check, digest, fault, probe } from './core.mjs'
import { connection, settings } from './profile.mjs'
import { atomic, cli, exists, home, json, privateDir, readOptional, readPrivate } from './files.mjs'
import { firefoxId, nativeName, sites } from '../browser/sites.mjs'

const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/
const windows = process.platform === 'win32'
const run = promisify(execFile)

export async function dispatch(data, connect = connection) {
  // Options can suggest an already registered host without accessing the keyring
  // or making a network request before the user has seen the destination.
  if (data?.action === 'describe') {
    const cfg = await settings()
    return { ok: true, profile: cfg.id, server: cfg.server }
  }
  const svc = await connect()
  const profile = svc.config.id
  if (data?.action === 'probe') {
    if (data.profile) check(data.profile === profile, 'profile_changed')
    await probe(svc.request, data.client && { client: data.client, sites: data.sites })
    return { ok: true, profile, server: svc.config.server, managed: !!svc.presence }
  }
  if (data?.action === 'presence') {
    check(data.profile === profile && data.server === svc.config.server, 'profile_changed')
    check(['chromium', 'firefox'].includes(data.client) &&
      ['running', 'disabled', 'error', 'unknown'].includes(data.state), 'invalid_input')
    if (!svc.presence) return { ok: true, managed: false }
    try {
      await svc.presence(data.client, undefined, undefined, data.state)
      return { ok: true, managed: true }
    } catch (err) {
      return { ok: false, error: 'gateway_error', retryAfter: err?.retryAfter }
    }
  }
  check(data?.profile === profile && uuid.test(data.session), 'profile_changed')
  const client = data.client || 'browser'
  if (client !== 'browser') check(['chromium', 'firefox'].includes(client) &&
    sites.some(s => s.id === data.site), 'invalid_site')
  const p = await svc.session(client, data.session, { persist: true, site: data.site })
  if (data.action === 'mask') {
    const text = await p.mask(data.text, { display: true })
    await p.save()
    return { ok: true, text, tokens: [...p.receipts.keys()] }
  }
  check(data.action === 'display', 'invalid_action')
  return { ok: true, text: await p.display(data.text, new Set(data.tokens)) }
}

// Native Messaging uses a four-byte native-endian length, not JSON lines.
// sendNativeMessage creates one process per request. Do not wait for EOF.
export async function stdio(input = process.stdin, output = process.stdout) {
  const le = endianness() === 'LE'
  let reply
  try {
    let size
    let pos = 0
    const buffer = Buffer.alloc(524288 + 4)
    for await (const chunk of input) {
      check(pos + chunk.length <= buffer.length, 'size_limit')
      chunk.copy(buffer, pos)
      pos += chunk.length
      if (pos >= 4 && size === undefined) {
        size = le ? buffer.readUInt32LE(0) : buffer.readUInt32BE(0)
        check(size > 0 && size <= buffer.length - 4, 'size_limit')
      }
      if (pos === size + 4) break
    }
    check(pos === size + 4, 'invalid_frame')
    reply = await dispatch(JSON.parse(new TextDecoder('utf8', { fatal: true }).decode(buffer.subarray(4, pos))))
  } catch (err) { reply = { ok: false, error: fault(err) } }
  const body = Buffer.from(JSON.stringify(reply))
  const head = Buffer.alloc(4)
  if (le) head.writeUInt32LE(body.length)
  else head.writeUInt32BE(body.length)
  output.write(Buffer.concat([head, body]))
}

export function location(browser, platform = process.platform, user = homedir()) {
  const choices = {
    chrome: ['google-chrome', 'Google/Chrome', 'Google\\Chrome'],
    chromium: ['chromium', 'Chromium', 'Chromium'],
    edge: ['microsoft-edge', 'Microsoft Edge', 'Microsoft\\Edge'],
    brave: ['BraveSoftware/Brave-Browser', 'BraveSoftware/Brave-Browser', 'BraveSoftware\\Brave-Browser'],
    firefox: ['.mozilla', 'Mozilla', 'Mozilla']
  }
  check(Object.hasOwn(choices, browser), 'unknown_browser')
  const [linux, apple, microsoft] = choices[browser]
  if (platform === 'win32') return {
    registry: 'HKCU\\Software\\' + microsoft + '\\NativeMessagingHosts\\' + nativeName,
    path: join(home(), 'native', browser, nativeName + '.json')
  }
  const folder = platform === 'darwin' ? join(user, 'Library/Application Support', apple) :
    browser === 'firefox' ? join(user, linux) : join(process.env.XDG_CONFIG_HOME || join(user, '.config'), linux)
  return { path: join(folder, browser === 'firefox' ? 'native-messaging-hosts' : 'NativeMessagingHosts', nativeName + '.json') }
}

function launcher() {
  check(!/[\r\n]/.test(cli + process.execPath), 'unsafe_path')
  if (windows) {
    check(!/["%!]/.test(cli + process.execPath), 'unsafe_path')
    return '@echo off\r\n"' + process.execPath + '" "' + cli + '" native\r\n'
  }
  const quote = s => "'" + s.replaceAll("'", "'\\''") + "'"
  return '#!/bin/sh\nexec ' + quote(process.execPath) + ' ' + quote(cli) + ' native\n'
}

export async function register(action, [browser, supplied], opts) {
  const target = location(browser)
  const install = action === 'native-install'
  const firefox = browser === 'firefox'
  const id = supplied || (firefox ? firefoxId : '')
  if (install) check(firefox ? id === firefoxId : /^[a-p]{32}$/.test(id), 'invalid_extension_id')
  const dir = join(home(), 'native', browser)
  const script = join(dir, windows ? 'kpn-browser.cmd' : 'kpn-browser')
  const ledger = join(dir, 'installed.json')
  const previous = await exists(ledger) && JSON.parse(await readPrivate(ledger))
  const existing = await readOptional(target.path)
  const oldScript = await readOptional(script)
  if (previous) {
    check(previous.path === target.path && (existing === undefined || await digest(existing) === previous.manifest) &&
      (oldScript === undefined || await digest(oldScript) === previous.script), 'modified_installation')
  } else check(install && existing === undefined && oldScript === undefined, 'foreign_configuration')
  const reg = windows && join(process.env.SystemRoot, 'System32/reg.exe')
  if (windows) {
    const stored = await run(reg, ['query', target.registry, '/ve']).then(r => r.stdout.trim()).catch(() => '')
    check(!stored || previous && stored.endsWith(target.path), 'foreign_configuration')
  }
  const result = { action, ...target, script, extension: install ? id : previous.id }
  if (opts.dryRun || !(opts.yes || await opts.confirm(result))) {
    console.log(json({ ...result, applied: false }))
    return
  }
  if (install) {
    const manifest = json({ name: nativeName, description: 'Kaponir Connect', path: script, type: 'stdio',
      ...(firefox ? { allowed_extensions: [id] } : { allowed_origins: ['chrome-extension://' + id + '/'] }) })
    const content = launcher()
    await privateDir(dir)
    await atomic(script, content, 0o700)
    await atomic(target.path, manifest)
    await atomic(ledger, json({ path: target.path, id, script: await digest(content), manifest: await digest(manifest) }))
    if (windows) await run(reg, ['add', target.registry, '/ve', '/t', 'REG_SZ', '/d', target.path, '/f'])
  } else {
    if (windows) await run(reg, ['delete', target.registry, '/ve', '/f'])
    if (existing !== undefined) await unlink(target.path)
    if (oldScript !== undefined) await unlink(script)
    await unlink(ledger)
  }
  console.log(json({ ...result, applied: true }))
}
