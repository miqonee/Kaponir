// Kaponir Connect. Verify the whole download against the administrator's SHA-256
// before executing it. The gateway has verified its detached Ed25519 signature.
import { createHash, createPublicKey, verify } from 'node:crypto'
import { gunzipSync } from 'node:zlib'
import { join, dirname, isAbsolute } from 'node:path'
import { homedir } from 'node:os'
import { mkdir, readFile, writeFile, rename, lstat, mkdtemp, rm } from 'node:fs/promises'
import { spawnSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'

const release = /* RELEASE */ null

async function main() {
  const args = process.argv.slice(2)
  if (!['setup','install','update','status','remove','check','--help','--version'].includes(args[0])) {
    throw Error('Use setup --server https://... --client NAME or update')
  }
  const key = createPublicKey({ key: { kty: 'OKP', crv: 'Ed25519', x: release.pub }, format: 'jwk' })
  const bytes = Buffer.from(release.data, 'base64')
  if (!verify(null, bytes, key, Buffer.from(release.signature, 'base64'))) throw Error('Bad package signature')
  const id = createHash('sha256').update(bytes).digest('hex')
  const home = process.env.KAPONIR_CONNECT_HOME || join(homedir(), '.kaponir/connect')
  if (!isAbsolute(home) || /[\r\n]/u.test(home)) throw Error('Invalid directory')
  const parent = join(home, 'releases')
  const dir = join(parent, id)
  await mkdir(parent, { recursive: true, mode: 0o700 })
  for (const path of [home, parent]) {
    const st = await lstat(path)
    if (!st.isDirectory() || (process.getuid && (st.uid !== process.getuid() || (st.mode & 0o077)))) throw Error('Private directory required')
  }
  const files = JSON.parse(gunzipSync(bytes, { maxOutputLength: 16_777_216 }))
  const stage = await mkdtemp(join(parent, 'new-'))
  try {
    for (const [name, data] of Object.entries(files)) {
      if (!/^[a-zA-Z0-9_./-]+$/.test(name) || name.includes('..') || name.startsWith('/')) throw Error('Invalid file')
      await mkdir(dirname(join(stage, name)), { recursive: true, mode: 0o700 })
      await writeFile(join(stage, name), Buffer.from(data, 'base64'), { flag: 'wx', mode: name.startsWith('bin/') ? 0o700 : 0o600 })
    }
    try { await rename(stage, dir) } catch (e) {
      if (!['EEXIST','ENOTEMPTY','EPERM'].includes(e.code) || !(await lstat(dir)).isDirectory()) throw e
      for (const [name, data] of Object.entries(files)) {
        if ((await readFile(join(dir, name))).toString('base64') !== data) throw Error('Changed release')
      }
    }
  } finally {
    await rm(stage, { recursive: true, force: true })
  }
  const cli = join(dir, 'bin/kpn.mjs')
  const result = spawnSync(process.execPath, [cli, ...args], { stdio: 'inherit', windowsHide: true })
  if (result.status !== 0) {
    process.exitCode = result.status ?? 1
    return
  }
  if (['setup','install','update'].includes(args[0]) && !args.includes('--dry-run')) {
    const target = join(home, 'kpn.mjs')
    const temp = target + '.' + randomUUID()
    await writeFile(temp, '#!/usr/bin/env node\nimport "./releases/' + id + '/bin/kpn.mjs"\n', { mode: 0o700, flag: 'wx' })
    await rename(temp, target)
    console.error('Kaponir Connect: node "' + target + '" status')
  }
}
main().catch(() => { console.error('Kaponir Connect: installation failed. Verify the package and profile permissions.'); process.exitCode = 1 })
