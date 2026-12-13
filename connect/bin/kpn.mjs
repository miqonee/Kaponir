#!/usr/bin/env node
import pkg from '../package.json' with { type: 'json' }
import { parseArgs } from 'node:util'
import { createInterface } from 'node:readline/promises'
import { Writable } from 'node:stream'
import { resolve, join } from 'node:path'
import { check, Closed, fault, probe, route, serverAddress } from '../lib/core.mjs'
import { configure, connection, description, forget, settings } from '../lib/profile.mjs'
import { apply, clients, detect, installed } from '../lib/install.mjs'
import { activity, capabilities, summary } from '../lib/activity.mjs'
import { home, json, cli } from '../lib/files.mjs'

const help = `Kaponir Connect ${pkg.version}  |  Node.js 22.13+
  kpn setup --server URL [--client NAME] [--env | --key-file PATH] [--display]
  kpn status [--target URL] [--client NAME] [--json]
  kpn check | kpn rules | kpn forget
  kpn install|update|repair|remove NAME... [--dry-run | --yes] [--profile web,headless,acp]
  kpn config mcp --root DIRECTORY  Print a user-level MCP configuration
  kpn config acp NAME               Print a Zed-compatible ACP configuration
  kpn mask                         Read stdin, output only masked text
  kpn mcp --root DIRECTORY         Read and search text under a selected root
  kpn mcp -- PROGRAM [ARG...]       Filter an existing MCP stdio server
  kpn acp NAME | kpn acp -- PROGRAM [ARG...]
  kpn native-install BROWSER EXTENSION_ID [--yes]
  kpn native-remove BROWSER [--yes]

Clients: ${clients.join(', ')}, all
The default key store is the OS keyring. --env reads KAPONIR_CONNECT_KEY.
OpenCode and dsh need no plugin for requests already routed via Kaponir.
--display is opt-in. Use it only in a trusted text UI. Keep tokens in automation.
Inspect client trust prompts before enabling new hooks. See docs/CONNECT.md.`

async function prompt(label, secret = false) {
  check(process.stdin.isTTY && process.stderr.isTTY, 'terminal_required')
  process.stderr.write(label)
  const muted = new Writable({ write(chunk, encoding, done) { done() } })
  const rl = createInterface({ input: process.stdin, output: secret ? muted : process.stderr, terminal: true })
  const ctrl = new AbortController()
  rl.on('SIGINT', () => ctrl.abort())
  try { return (await rl.question('', { signal: ctrl.signal })).trim() } finally {
    rl.close()
    if (secret) process.stderr.write('\n')
  }
}
const confirm = async plan => {
  process.stderr.write(json(plan))
  return /^(?:yes|y|да|д)$/iu.test(await prompt('Применить изменения? [y/N] '))
}

async function main(argv) {
  const [cmd, ...args] = argv
  if (['--version','-v','version'].includes(cmd)) return console.log(pkg.version)
  if (!cmd || ['--help','-h','help'].includes(cmd)) return console.log(help)
  if (cmd === 'hook') return (await import('../lib/hooks.mjs')).stdio(...args)
  if (cmd === 'native') return (await import('../lib/native.mjs')).stdio()
  if (cmd === 'config') {
    const [protocol, name, dir] = args
    const launch = (...rest) => ({ command: process.execPath, args: [cli, protocol, ...rest] })
    if (protocol === 'mcp' && name === '--root' && dir && args.length === 3) {
      return console.log(json({ mcpServers: { kaponir: launch('--root', resolve(dir)) } }))
    }
    check(protocol === 'acp' && args.length === 2 && clients.includes(name) &&
      !['chromium', 'firefox'].includes(name), 'select_agent')
    return console.log(json({ agent_servers: { ['Kaponir · ' + name]: launch(name) } }))
  }
  if (cmd === 'mcp' || cmd === 'acp') {
    const { run } = cmd === 'mcp' ? await import('../lib/mcp.mjs') : await import('../lib/acp.mjs')
    return run(args)
  }
  const { values, positionals } = parseArgs({ args, allowPositionals: true, options: {
    server: { type: 'string' }, env: { type: 'boolean' }, 'key-file': { type: 'string' },
    display: { type: 'boolean' }, client: { type: 'string' }, target: { type: 'string' },
    json: { type: 'boolean' }, 'dry-run': { type: 'boolean' }, yes: { type: 'boolean' }, profile: { type: 'string' }
  } })
  const report = status => {
    const info = { version: pkg.version, ...status }
    console.log(process.stdout.isTTY && !values.json ? summary(info, cmd) : json(info))
  }
  const opts = { confirm, yes: values.yes, dryRun: values['dry-run'], profile: values.profile }
  if (cmd === 'setup') {
    check(!opts.dryRun && !(values.env && values['key-file']) &&
      (!values.client || [...clients, 'all'].includes(values.client)), 'invalid_arguments')
    const server = serverAddress(values.server ?? await prompt('Адрес Kaponir: '))
    process.stderr.write('Kaponir Connect → ' + server + '\nСервис получает исходный текст для маскирования.\n')
    if (!values.yes && !await confirm({ server, display: !!values.display })) {
      process.exitCode = 2
      return
    }
    const key = values.env || values['key-file'] ? undefined : await prompt('API-ключ Kaponir (скрыт): ', true)
    check(key !== '', 'key_required')
    const cfg = await configure({ server, key, keyFile: values['key-file'] && resolve(values['key-file']), display: !!values.display })
    console.log(json({ ...description(cfg), probe: 'ok' }))
    if (values.client) await manage('install', [values.client], opts)
  } else if (cmd === 'status' || cmd === 'rules') {
    const cfg = await settings().catch(err => {
      if (fault(err) !== 'profile_required') throw err
    })
    const state = await installed()
    const out = { configured: !!cfg, ...(cfg && description(cfg)), detected: await detect(), installations: state,
      lastActivity: await activity(cfg), capabilities,
      policy: 'server', textBytes: 32768, uncertain: 'stop_unmasked', credentials: 'never_display' }
    if (values.target) {
      // A file on disk cannot establish that the host granted trust or loaded the plugin.
      out.route = cfg ? route({ server: cfg.server, target: values.target,
        installed: state[values.client] === 'configured', supported: false }) : 'unprotected'
    }
    report(out)
  } else if (cmd === 'check') {
    const { config, request } = await connection()
    await probe(request)
    report({ ...description(config), probe: 'ok', installations: await installed(), lastActivity: await activity(config) })
  } else if (cmd === 'forget') {
    if (opts.yes || await confirm({ forget: true })) await forget()
  } else if (cmd === 'mask') {
    const { session } = await connection()
    const p = await session('stdin', crypto.randomUUID())
    const { read } = await import('../lib/io.mjs')
    process.stdout.write(await p.mask(await read(process.stdin, 32768)))
  } else if (['install','update','repair','remove'].includes(cmd)) {
    await manage(cmd, positionals.length ? positionals : cmd === 'install' ? [] : ['all'], opts)
  } else if (['native-install','native-remove'].includes(cmd)) {
    const { register } = await import('../lib/native.mjs')
    await register(cmd, positionals, opts)
  } else throw new Closed('unknown_action')
}

async function manage(action, ids, opts) {
  const cfg = action !== 'remove' && await settings().catch(err => {
    if (opts.dryRun && fault(err) === 'profile_required') return {}
    throw err
  })
  const display = cfg?.display === true
  const result = await apply(action, ids, { ...opts, display })
  console.log(json(result))
  if (!result.applied) {
    if (!opts.dryRun) process.exitCode = 2
    return
  }
  if (action !== 'remove') {
    console.error('Перезапустите клиенты. Проверьте разрешения и доверие к обработчикам.')
    if (result.clients.includes('codex')) console.error('Codex: подтвердите доверие через /hooks. Чувствительный ввод блокируется. Для замены текста используйте kpn acp codex.')
    if (result.clients.some(c => c.startsWith('opencode') || c === 'dsh')) console.error('Для запросов через шлюз в этом клиенте плагин необязателен.')
    for (const name of result.clients.filter(c => ['chromium','firefox'].includes(c))) {
      console.error('Подключите расширение в браузере из ' + join(home(), 'browser', name))
    }
  }
}

main(process.argv.slice(2)).catch(err => {
  console.error('Kaponir Connect: ' + fault(err))
  process.exitCode = 1
})
