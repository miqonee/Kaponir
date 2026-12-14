// Personal Zed configuration only. Keep comments and unrelated values byte-for-byte.
// Read capabilities passively, never launch an agent or search relative PATH entries.
import { homedir } from 'node:os'
import { delimiter, dirname, isAbsolute, join, resolve } from 'node:path'
import { access, realpath, stat } from 'node:fs/promises'
import { constants } from 'node:fs'
import { check, Closed, isObject } from './core.mjs'
import { cli, exists } from './files.mjs'

export async function runnable(path, discovering = false) {
  if (!path || !isAbsolute(path) || /[\r\n]/u.test(path)) return false
  try {
    const target = await realpath(path)
    if (discovering && dirname(target) === process.cwd()) return false
    const file = await stat(target)
    if (!file.isFile()) return false
    if (process.getuid) {
      const trusted = st => [0, process.getuid()].includes(st.uid) && !(st.mode & 0o002)
      if (!trusted(file) || !trusted(await stat(dirname(path))) || !trusted(await stat(dirname(target)))) return false
    }
    await access(path, constants.X_OK)
    return true
  } catch { return false }
}

export async function executable(name) {
  for (const bin of (process.env.PATH || '').split(delimiter)) {
    if (!isAbsolute(bin) || resolve(bin) === process.cwd()) continue
    const path = join(bin, name + (process.platform === 'win32' ? '.exe' : ''))
    if (await runnable(path, true)) return path
  }
}

export async function editorEntry(id) {
  const win = process.platform === 'win32'
  const parent = win ? process.env.APPDATA : process.env.XDG_CONFIG_HOME || join(homedir(), '.config')
  if (!parent || !isAbsolute(parent)) return { reason: 'editor_unavailable' }
  const dir = join(parent, win ? 'Zed' : 'zed')
  const folder = await exists(dir)
  if (folder && !folder.isDirectory()) return { reason: 'editor_config' }
  const path = join(dir, 'settings.json')
  if (!await exists(path) && !await executable('zed') && !await executable('zed-editor')) return { reason: 'editor_unavailable' }
  const program = await executable(id === 'codex' ? 'codex-acp' : 'agy')
  if (!program) return { reason: 'adapter_unavailable' }
  const key = 'Kaponir · ' + id
  const entry = { type: 'custom', command: process.execPath, args: [cli, 'acp', id, '--program', program] }
  return { item: { kind: 'zed', key, path, entry } }
}

// Blank comments and trailing commas outside quoted strings without moving offsets.
// JSON.parse validates the result. Only ever splice members in the two relevant objects.
const literal = /"(?:[^"\\\r\n]|\\.)*"|\/\/[^\r\n]*|\/\*[\s\S]*?\*\//gu
function parse(text) {
  check(text.length <= 2 * 1024 * 1024, 'invalid_client_config')
  const clean = text.replace(literal, s => s[0] === '/' ? ' '.repeat(s.length) : s)
    .replace(/"(?:[^"\\\r\n]|\\.)*"|,(?=\s*[}\]])/gu, s => s === ',' ? ' ' : s)
  let doc
  try { doc = JSON.parse(clean) } catch { throw new Closed('invalid_client_config') }
  check(isObject(doc), 'invalid_client_config')
  return { doc, clean }
}

function member(clean, start, key) {
  const tokens = /"(?:[^"\\]|\\.)*"|[{}[\],:]/gu
  tokens.lastIndex = start + 1
  let depth = 0, match, found
  while ((match = tokens.exec(clean))) {
    const c = match[0]
    if (!depth && (c === ',' || c === '}') && found && !found.end) {
      found.end = match.index
      found.comma = c === ','
    }
    if (!depth && c === '}') return found
    if (c === '{' || c === '[') depth++
    else if (c === '}' || c === ']') depth--
    else if (!depth && c[0] === '"' && JSON.parse(c) === key) {
      const rest = /^\s*:\s*/u.exec(clean.slice(tokens.lastIndex))
      if (!rest) continue
      check(!found, 'invalid_client_config')
      found = { start: match.index, value: tokens.lastIndex + rest[0].length }
    }
  }
  throw new Closed('invalid_client_config')
}

export function mergeEditor(text, item, add) {
  const source = text ?? '{}\n'
  const { doc, clean } = parse(source)
  const at = clean.indexOf('{')
  const servers = member(clean, at, 'agent_servers')
  check(!servers || isObject(doc.agent_servers), 'invalid_client_config')
  const current = servers && member(clean, servers.value, item.key)
  if (add) {
    check(!current, 'foreign_configuration')
    const field = JSON.stringify(item.key) + ': ' + JSON.stringify(item.entry)
    const offset = (servers?.value ?? at) + 1
    const value = servers ? field : '"agent_servers": {' + field + '}'
    const comma = Object.keys(servers ? doc.agent_servers : doc).length ? ',' : ''
    item.created = !servers
    return source.slice(0, offset) + value + comma + source.slice(offset)
  }
  check(current && JSON.stringify(doc.agent_servers[item.key]) === JSON.stringify(item.entry), 'modified_installation')
  // A manually edited file may contain comments at either end or a trailing comma.
  // Never rewrite such a value if ownership of its boundary is ambiguous.
  const remove = item.created && Object.keys(doc.agent_servers).length === 1 ? servers : current
  let from = remove.start
  let to = clean.lastIndexOf('}', remove.end - 1) + 1
  check(to > remove.value, 'modified_installation')
  if (remove.comma) {
    check(!source.slice(to, remove.end).trim(), 'modified_installation')
    to = remove.end + 1
  } else {
    const prev = clean.slice(0, from).trimEnd()
    if (prev.endsWith(',')) from = prev.length - 1
    else if (source.slice(to, remove.end).trimStart().startsWith(',')) to = source.indexOf(',', to) + 1
  }
  check(![...source.slice(from, to).matchAll(literal)].some(m => m[0].startsWith('/')), 'modified_installation')
  const out = source.slice(0, from) + source.slice(to)
  parse(out)
  return out
}
