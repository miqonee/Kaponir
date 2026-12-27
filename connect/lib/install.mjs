// Never write a workspace config. A plan includes only user-selected clients and
// absolute user-level paths. Merge shared files and remember the exact contributions.
import { join, resolve } from 'node:path'
import { homedir } from 'node:os'
import { readFile, readdir, open, unlink } from 'node:fs/promises'
import { pathToFileURL } from 'node:url'
import { check, Closed, digest, isObject } from './core.mjs'
import { atomic, cli, exists, home, json, privateDir, readOptional, readPrivate, root } from './files.mjs'
import { editorEntry, executable, mergeEditor, runnable } from './editor.mjs'
import { defaultMode, selection } from './selection.mjs'

export const clients = ['claude', 'codex', 'copilot', 'antigravity', 'opencode', 'dsh', 'chromium', 'firefox']
const ledger = () => join(home(), 'installations.json')
const user = (...parts) => join(homedir(), ...parts)
const claude = () => process.env.CLAUDE_CONFIG_DIR || user('.claude')
const codex = () => process.env.CODEX_HOME || user('.codex')
const copilot = () => process.env.COPILOT_HOME || user('.copilot')
const opencode = () => join(process.env.XDG_CONFIG_HOME || user('.config'), 'opencode')
const dsh = () => process.env.DSH_HOME || user('.dsh')

export async function detect() {
  const dirs = { claude: claude(), codex: codex(), copilot: copilot(), antigravity: user('.gemini'),
    opencode: opencode(), dsh: dsh() }
  const ids = []
  for (const [client, dir] of Object.entries(dirs)) {
    const command = client === 'antigravity' ? 'agy' : client
    if (await exists(dir) || await executable(command) || (client === 'codex' && await executable('codex-acp'))) ids.push(client)
  }
  for (const [id, programs] of [['chromium', ['google-chrome', 'chromium', 'chrome', 'brave', 'msedge']], ['firefox', ['firefox', 'firefox-esr']]]) {
    if ((await Promise.all(programs.map(executable))).some(Boolean)) ids.push(id)
  }
  return ids
}

function quote(arg) {
  check(!/[\r\n]/u.test(arg), 'unsafe_path')
  if (process.platform === 'win32') {
    check(!/["%!]/.test(arg), 'unsafe_path')
    return '"' + arg + '"'
  }
  return "'" + arg.replaceAll("'", "'\\''") + "'"
}

const hook = (client, event) => [process.execPath, cli, 'hook', client, event]
const command = (client, event) => hook(client, event).map(quote).join(' ')
const modulePath = name => pathToFileURL(join(root, 'clients', name)).href
const owned = (path, text, mode) => ({ path, text, mode, kind: 'owned' })

async function definitions(id, opts) {
  if (id === 'claude') {
    const dir = join(claude(), 'skills/kaponir')
    const source = await readFile(join(root, 'clients/claude/register.js'), 'utf8')
    const config = { modules: ['./register.js'] }
    if (opts.display) config.hooks = { MessageDisplay: [{ hooks: [{
      type: 'command', command: command(id, 'display'), timeout: 12
    }] }] }
    return [
      owned(join(dir, '.claude-plugin/plugin.json'), await readFile(join(root, 'clients/claude/plugin.json'), 'utf8')),
      owned(join(dir, 'hooks/hooks.json'), json(config)),
      owned(join(dir, 'hooks/register.js'), source.replace('/* KPN_COMMAND */ []', () => JSON.stringify(hook(id, 'mod'))))
    ]
  }
  if (id === 'codex') {
    const events = {}
    for (const event of ['UserPromptSubmit', 'PostToolUse']) {
      const spec = { type: 'command', command: command(id, event), timeout: 12, statusMessage: 'Kaponir' }
      events[event] = { hooks: [spec] }
    }
    return [{ kind: 'codex', path: join(codex(), 'hooks.json'), events }]
  }
  if (id === 'copilot') {
    const hooks = {}
    for (const event of ['userPromptTransformed', 'postToolUse']) {
      const [exec, ...args] = hook(id, event)
      hooks[event] = [{ type: 'command', exec, args, timeoutSec: 12 }]
    }
    return [owned(join(copilot(), 'hooks/kaponir.json'), json({ version: 1, hooks }))]
  }
  if (id === 'antigravity') {
    const item = event => ({ type: 'command', command: command(id, event), timeout: 12 })
    return [{ kind: 'antigravity', path: user('.gemini/config/hooks.json'),
      entry: { PreInvocation: [item('PreInvocation')], PostToolUse: [{ matcher: '.*', hooks: [item('PostToolUse')] }] } }]
  }
  if (id === 'opencode') {
    const module = modulePath('opencode-universal.mjs')
    return [owned(join(opencode(), 'plugins/kaponir.js'), 'export { default } from ' + JSON.stringify(module) + '\n')]
  }
  if (id === 'dsh') {
    return opts.profiles.map(profile => ({ kind: 'dsh', profile,
      path: join(dsh(), 'profiles', profile, 'cordis.patch.yml'), line: '- insert:\n    - id: kaponir-connect\n      name: ' +
      JSON.stringify(join(root, 'clients/dsh.mjs')) + '\n' }))
  }
  if (['chromium', 'firefox'].includes(id)) {
    const { build } = await import('../browser/build.mjs')
    const files = await build(id)
    return [...files].map(([name, text]) => owned(join(home(), 'browser', id, name), text))
  }
  throw new Closed('unknown_client')
}

const equal = (a, b) => JSON.stringify(a) === JSON.stringify(b)
function merge(text, entry, add) {
  if (entry.kind === 'zed') return mergeEditor(text, entry, add)
  if (entry.kind === 'dsh') {
    const empty = /^(\s*(?:#.*\n\s*)*)\[\]\s*$/u
    if (add) {
      check(!text?.includes('id: kaponir-connect'), 'foreign_configuration')
      const old = text || '[]\n'
      check(empty.test(old) || /^(?:\s*#[^\n]*\n)*\s*-\s/.test(old), 'unsupported_patch')
      entry.empty = empty.test(old)
      return (old.replace(empty, '$1').trimEnd() + '\n' + entry.line).trimStart()
    }
    check(text.includes(entry.line), 'modified_installation')
    const remaining = text.replace(entry.line, '')
    return remaining + (entry.empty && !/^[^\s#]/m.test(remaining) ? '[]\n' : '')
  }
  let doc
  try { doc = text === undefined ? {} : JSON.parse(text) } catch { throw new Closed('invalid_client_config') }
  check(isObject(doc), 'invalid_client_config')
  if (entry.kind === 'codex') {
    doc.hooks ??= {}
    check(isObject(doc.hooks), 'invalid_client_config')
    for (const [event, item] of Object.entries(entry.events)) {
      const list = doc.hooks[event] ??= []
      check(Array.isArray(list), 'invalid_client_config')
      const at = list.findIndex(v => equal(v, item))
      if (add) {
        check(at < 0, 'foreign_configuration')
        list.push(item)
      } else {
        check(at >= 0, 'modified_installation')
        list.splice(at, 1)
        if (!list.length) delete doc.hooks[event]
      }
    }
    if (!Object.keys(doc.hooks).length) delete doc.hooks
  } else {
    check(entry.kind === 'antigravity', 'unknown_client')
    if (add) {
      check(!Object.hasOwn(doc, 'kaponir'), 'foreign_configuration')
      doc.kaponir = entry.entry
    } else {
      check(equal(doc.kaponir, entry.entry), 'modified_installation')
      delete doc.kaponir
    }
  }
  return json(doc)
}

async function records() {
  if (!await exists(ledger())) return {}
  const records = JSON.parse(await readPrivate(ledger()))
  check(isObject(records) && Object.keys(records).every(id => clients.includes(id)), 'invalid_installation')
  return records
}

async function removeEntry(entry, actual) {
  if (actual === undefined) return
  if (entry.kind === 'owned') {
    check(await digest(actual) === entry.hash, 'modified_installation')
    return
  }
  const out = merge(actual, entry, false)
  if (entry.fresh && (out === '{}\n' || out.trim() === '[]')) return
  return out
}

export async function installed() {
  const result = {}
  for (const [id, entries] of Object.entries(await records())) {
    result[id] = 'configured'
    for (const entry of entries) {
      try {
        const actual = await readOptional(entry.path)
        if (actual === undefined) result[id] = 'missing'
        else await removeEntry(entry, actual)
      } catch (err) {
        result[id] = ['EACCES', 'EPERM', 'EIO'].includes(err?.code) ? 'error' : 'modified'
      }
    }
  }
  return result
}

export async function configuredChoices(allowed) {
  return Promise.all(Object.entries(await records()).map(async ([id, entries]) => {
    if (allowed && !allowed.includes(id)) return selection(id, 'denied')
    const editor = entries.find(e => e.kind === 'zed')
    if (editor && allowed && !allowed.includes('acp')) return selection(id, 'guard', 'editor_policy')
    if (editor && !await runnable(editor.entry.args.at(-1))) return selection(id, 'guard', 'adapter_unavailable')
    return selection(id, editor ? 'editor' : defaultMode(id))
  }))
}

async function dshProfiles(requested, previous, action) {
  const selected = new Set(previous?.map(item => item.profile) ?? [])
  if (action === 'install') {
    let profiles = requested?.split(',')
    if (!profiles) {
      const parent = join(dsh(), 'profiles')
      const entries = await exists(parent) ? await readdir(parent, { withFileTypes: true }) : []
      profiles = entries.filter(f => f.isDirectory() && /^[a-zA-Z0-9_-]+$/.test(f.name)).map(f => f.name).sort()
      if (!profiles.length) profiles = ['web']
    }
    for (const name of profiles) selected.add(name)
  }
  check(selected.size <= 32 && [...selected].every(name => /^[a-zA-Z0-9_-]{1,96}$/.test(name)), 'invalid_dsh_profile')
  for (const name of selected) {
    const entry = await exists(join(dsh(), 'profiles', name))
    check(!entry || entry.isDirectory(), 'invalid_dsh_profile')
  }
  return [...selected]
}

// Stage all changes in memory, including reversals, before creating any client file.
async function plan(action, selected, opts) {
  const db = await records()
  const found = selected.includes('all') ? Object.keys(db) : selected
  const requested = [...new Set(selected.includes('all') && action === 'install'
    ? [...found, ...await detect()] : found)]
  check(requested.length && requested.every(id => clients.includes(id)), 'select_client')
  const choices = []
  const ids = requested.filter(id => {
    if (action === 'remove' || !opts.allowed || opts.allowed.includes(id)) return true
    check(selected.includes('all'), 'device_policy')
    choices.push(selection(id, 'denied'))
    return false
  })
  check(ids.length, 'device_policy')
  const changes = new Map()
  async function file(path) {
    check(resolve(path) === path, 'absolute_path_required')
    if (!changes.has(path)) {
      const before = await readOptional(path)
      const mode = (await exists(path))?.mode & 0o777
      changes.set(path, { path, before, after: before, mode: mode || 0o600 })
    }
    return changes.get(path)
  }
  const existing = { ...db }
  for (const id of ids) {
    for (const entry of db[id] ?? []) {
      const change = await file(entry.path)
      change.after = await removeEntry(entry, change.after)
    }
    delete db[id]
  }
  for (const id of action === 'remove' ? [] : ids) {
    const previous = existing[id]
    if (action !== 'install') check(previous, 'not_installed')
    const options = id === 'dsh' ? { profiles: await dshProfiles(opts.profile, previous, action) } : opts
    const list = []
    for (const item of await definitions(id, options)) {
      const change = await file(item.path)
      if (item.kind === 'owned') {
        check(change.after === undefined, 'foreign_configuration')
        change.after = item.text
        list.push({ kind: item.kind, path: item.path, hash: await digest(item.text) })
      } else {
        item.fresh = change.after === undefined
        change.after = merge(change.after, item, true)
        list.push(item)
      }
    }
    let mode = defaultMode(id), reason
    if (mode === 'guard') {
      if (opts.allowed && !opts.allowed.includes('acp')) reason = 'editor_policy'
      else {
        try {
          const candidate = await editorEntry(id)
          reason = candidate.reason
          if (candidate.item) {
            const item = candidate.item
            const change = await file(item.path)
            const siblings = Object.values(db).flat().find(e => e.kind === 'zed' && e.path === item.path)
            item.fresh = siblings?.fresh ?? (change.after === undefined)
            change.after = mergeEditor(change.after, item, true)
            if (siblings) item.created = siblings.created
            list.push(item)
            mode = 'editor'
          }
        } catch (err) {
          // A foreign or unreadable editor file must never be overwritten.
          if (previous?.some(e => e.kind === 'zed')) throw err
          reason = 'editor_config'
        }
      }
    }
    choices.push(selection(id, mode, reason))
    db[id] = list
  }
  const state = await file(ledger())
  state.after = json(db)
  // An idempotent removal must not report a never-installed adapter as disabled.
  const affected = action === 'remove' ? ids.filter(id => Object.hasOwn(existing, id)) : ids
  return { ids: affected, choices, changes: [...changes.values()].filter(f => f.before !== f.after) }
}

async function writeFile(change, value) {
  if (value === undefined) await unlink(change.path)
  else await atomic(change.path, value, change.mode)
}

export async function apply(action, selected, opts = {}) {
  check(['install','remove','update','repair'].includes(action))
  if (opts.dryRun) {
    const { ids, changes, choices } = await plan(action, selected, opts)
    return { clients: ids, choices, files: changes.map(c => c.path), applied: false }
  }
  await privateDir(home())
  const lock = join(home(), 'install.lock')
  const guard = await open(lock, 'wx', 0o600).catch(() => { throw new Closed('installer_busy') })
  try {
    const { ids, changes, choices } = await plan(action, selected, opts)
    const result = { clients: ids, choices, files: changes.map(c => c.path), applied: false }
    if (!opts.yes && !await opts.confirm?.(result)) return result
    const written = []
    try {
      for (const change of changes) {
        check(await readOptional(change.path) === change.before, 'configuration_changed')
        await writeFile(change, change.after)
        written.push(change)
      }
      result.applied = true
      return result
    } catch (err) {
      for (const change of written.reverse()) {
        check(await readOptional(change.path) === change.after, 'rollback_conflict')
        await writeFile(change, change.before)
      }
      throw err
    }
  } finally {
    await guard.close()
    await unlink(lock)
  }
}
