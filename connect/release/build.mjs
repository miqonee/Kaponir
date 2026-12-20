// Build outside the source package. The private key is read once and never bundled.
import { createPrivateKey, createPublicKey, sign, createHash } from 'node:crypto'
import { readFile, readdir, writeFile, mkdir } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { gzipSync } from 'node:zlib'
import { root } from '../lib/files.mjs'
import { check } from '../lib/core.mjs'

const [keyPath, output] = process.argv.slice(2)
check(keyPath && output, 'usage_build_keyfile_directory')
const key = createPrivateKey(await readFile(keyPath))
check(key.asymmetricKeyType === 'ed25519', 'ed25519_required')
const pub = createPublicKey(key).export({ format: 'jwk' }).x

const files = {}
async function include(name) {
  const data = await readFile(join(root, name))
  check(!data.includes('PRIVATE KEY-----'), 'unexpected_key')
  files[name] = data.toString('base64')
}
for (const name of ['package.json','LICENSE','README.md']) await include(name)
for (const dir of ['bin','lib','clients','browser']) {
  const entries = await readdir(join(root, dir), { recursive: true, withFileTypes: true })
  const names = []
  for (const entry of entries) {
    if (entry.isDirectory()) continue
    const icon = entry.parentPath === join(root, 'browser/icons') && /^icon-(16|24|32|48|128)\.png$/.test(entry.name)
    check(entry.isFile() && (icon || /\.(m?js|html|css|json|svg|md)$/.test(entry.name)), 'unexpected_file')
    names.push(join(entry.parentPath, entry.name).slice(root.length).replaceAll('\\', '/'))
  }
  for (const name of names.sort()) await include(name)
}
const payload = gzipSync(JSON.stringify(files), { level: 9 })
const header = JSON.stringify({ pub, signature: sign(null, payload, key).toString('base64'), data: payload.toString('base64') })
const loader = await readFile(new URL('installer.mjs', import.meta.url), 'utf8')
const data = Buffer.from(loader.replace('/* RELEASE */ null', () => header))
check(data.includes(header) && data.length <= 4194304, 'bundle_size')
const file = resolve(output, 'kaponir-connect.mjs')
await mkdir(output, { recursive: true })
await writeFile(file, data)
await writeFile(file + '.sig', sign(null, data, key))
console.log(JSON.stringify({ file, publicKey: Buffer.from(pub, 'base64url').toString('hex'),
  sha256: createHash('sha256').update(data).digest('hex'), bytes: data.length }))
