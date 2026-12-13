import { homedir } from 'node:os'
import { dirname, join, isAbsolute, resolve } from 'node:path'
import { chmod, lstat, mkdir, open, readFile, rename, unlink } from 'node:fs/promises'
import { constants } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { check } from './core.mjs'

export const root = fileURLToPath(new URL('../', import.meta.url))
export const cli = join(root, 'bin', 'kpn.mjs')

export function home() {
  const dir = process.env.KAPONIR_CONNECT_HOME || join(homedir(), '.kaponir', 'connect')
  check(isAbsolute(dir), 'absolute_path_required')
  return resolve(dir)
}

export async function exists(path) {
  try { return await lstat(path) } catch (err) { if (err.code !== 'ENOENT') throw err }
}

export async function privateDir(dir) {
  await mkdir(dir, { recursive: true, mode: 0o700 })
  const st = await lstat(dir)
  check(st.isDirectory() && (!process.getuid ||
    (st.uid === process.getuid() && !(st.mode & 0o077))), 'private_directory_required')
}

export async function readOptional(path, fallback = undefined) {
  const st = await exists(path)
  if (!st) return fallback
  check(st.isFile() && st.nlink === 1 && st.size < 8 * 1024 * 1024, 'unsafe_file')
  return readFile(path, 'utf8')
}

export async function readPrivate(path) {
  const handle = await open(path, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0))
  try {
    const st = await handle.stat()
    check(st.isFile() && st.nlink === 1 && st.size <= 512 * 1024 &&
      (!process.getuid || (st.uid === process.getuid() && !(st.mode & 0o077))), 'private_file_required')
    return await handle.readFile('utf8')
  } finally { await handle.close() }
}

export async function atomic(path, content, mode = 0o600) {
  await mkdir(dirname(path), { recursive: true, mode: 0o700 })
  const tmp = path + '.' + crypto.randomUUID() + '.tmp'
  const handle = await open(tmp, 'wx', mode)
  try {
    try {
      await handle.writeFile(content)
      await handle.sync()
    } finally { await handle.close() }
    if (process.platform !== 'win32') await chmod(tmp, mode)
    await rename(tmp, path)
  } finally { await unlink(tmp).catch(() => {}) }
}

export const json = value => JSON.stringify(value, null, 2) + '\n'
