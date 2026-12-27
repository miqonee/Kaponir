import test from 'node:test'
import assert from 'node:assert/strict'
import { createHash, generateKeyPairSync, verify } from 'node:crypto'
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
import { join } from 'node:path'
import { access, readFile, writeFile, readdir, mkdir } from 'node:fs/promises'
import { directory, mock, KEY } from './fixtures.mjs'
import { root, cli } from '../lib/files.mjs'
import { connectVersion } from '../lib/core.mjs'
import { build } from '../browser/build.mjs'
import { location } from '../lib/native.mjs'
import { firefoxId, nativeName, siteFor, validPolicy } from '../browser/sites.mjs'

function environment(home) {
  return { ...process.env, HOME:home, USERPROFILE:home, KAPONIR_CONNECT_HOME:join(home,'connect'),
    KAPONIR_CONNECT_KEY:KEY, CODEX_HOME:join(home,'.codex'), DSH_HOME:join(home,'.dsh'),
    XDG_CONFIG_HOME:join(home,'.config') }
}
const run = async (env,...args) => (await promisify(execFile)(process.execPath,args,{ env })).stdout

test('Signed distribution verifies the complete archive, rejects tampering and installs in a private home', async t => {
  const home = await directory(t)
  const env = environment(home)
  const { server } = await mock(t)
  const { publicKey, privateKey } = generateKeyPairSync('ed25519')
  const key = join(home,'fixture.pem')
  await writeFile(key,privateKey.export({ type:'pkcs8',format:'pem' }),{mode:0o600})
  const build = JSON.parse(await run(env,join(root,'release/build.mjs'),key,join(home,'dist')))
  const data = await readFile(build.file,'utf8')
  assert.equal(createHash('sha256').update(data).digest('hex'),build.sha256)
  assert.ok(verify(null,Buffer.from(data),publicKey,await readFile(build.file+'.sig')))
  assert.ok(build.bytes < 1024 * 1024 && !data.includes('PRIVATE KEY') && !data.includes(KEY))
  const bad = join(home,'changed.mjs')
  await writeFile(bad,data.replace(/"data":"./,'"data":"!'))
  await assert.rejects(run(env,bad,'--help'), /installation failed/)
  await assert.rejects(access(env.KAPONIR_CONNECT_HOME))
  await run(env,build.file,'setup','--server',server,'--client','codex','--yes','--env')
  const launcher = join(env.KAPONIR_CONNECT_HOME,'kpn.mjs')
  const status = JSON.parse(await run(env,launcher,'status'))
  assert.equal(status.installations.codex,'configured')
  assert.equal((await run(env,launcher,'--version')).trim(),status.version)
  assert.equal((await run(env,build.file,'--version')).trim(),status.version)
  assert.equal(JSON.parse(await run(env,build.file,'update','--yes')).files.length,0)
  await run(env,launcher,'remove','codex','--yes')
  await assert.rejects(access(join(env.CODEX_HOME,'hooks.json')))
  const releases = join(env.KAPONIR_CONNECT_HOME,'releases')
  const [id] = await readdir(releases)
  await writeFile(join(releases,id,'lib/core.mjs'),'changed')
  await assert.rejects(run(env,build.file,'--help'),/installation failed/)
})

test('Browser manifests use exact frame matches, optional hosts and no persistent site credentials', async () => {
  assert.equal(JSON.parse(await readFile(join(root,'clients/claude/plugin.json'),'utf8')).version,connectVersion)
  for (const family of ['firefox','chromium']) {
    const files = await build(family)
    const manifest = JSON.parse(files.get('manifest.json'))
    assert.equal(manifest.manifest_version,3)
    assert.equal(manifest.version,connectVersion)
    assert.ok(manifest.permissions.includes('alarms'))
    assert.equal(manifest.host_permissions,undefined)
    assert.deepEqual(manifest.web_accessible_resources[0].resources,['frame.html'])
    for (const pattern of manifest.web_accessible_resources[0].matches) {
      assert.ok(siteFor(pattern))
    }
    if (family === 'firefox') {
      assert.equal(manifest.browser_specific_settings.gecko.id,firefoxId)
      assert.deepEqual(manifest.browser_specific_settings.gecko.data_collection_permissions.required,
        ['websiteContent','personalCommunications','personallyIdentifyingInfo','authenticationInfo','browsingActivity'])
      assert.ok(manifest.background.scripts)
    } else assert.equal(manifest.background.service_worker,'background.mjs')
    assert.equal(files.get('lib/core.mjs'),await readFile(join(root,'lib/core.mjs'),'utf8'))
    assert.doesNotMatch(files.get('content.js'),/postMessage|innerHTML|localStorage|sessionKey|deanonymize/)
    assert.doesNotMatch(files.get('frame.mjs'),/innerHTML|postMessage/)
  }
  assert.ok(!siteFor('https://claude.ai.example.org'))
  assert.ok(!siteFor('http://chatgpt.com'))
  assert.equal(siteFor('https://chat.qwen.ai/c/guest')?.id, 'qwen')
  assert.equal(siteFor('https://gemini.google.com/app/test')?.id, 'gemini')
  for (const url of ['https://qwen.ai', 'https://chat.qwen.ai.example.org', 'http://chat.qwen.ai',
    'https://accounts.google.com', 'https://gemini.google.com.example.org', 'http://gemini.google.com']) {
    assert.ok(!siteFor(url))
  }
  assert.ok(location('firefox','darwin','/test').path.includes('Mozilla'))
  assert.ok(location('chrome','win32','/test').registry.startsWith('HKCU\\Software\\Google\\Chrome\\'))
})

test('Browser registration restricts the calling identity and never overwrites a foreign manifest', {
  skip: process.platform === 'win32'
}, async t => {
  const home = await directory(t)
  const env = environment(home)
  const id = 'ab'.repeat(16)
  await assert.rejects(run(env,cli,'native-install','chrome','*','--yes'),/invalid_extension_id/)
  const result = JSON.parse(await run(env,cli,'native-install','chrome',id,'--yes'))
  const doc = JSON.parse(await readFile(result.path))
  assert.equal(doc.name,nativeName)
  assert.deepEqual(doc.allowed_origins,['chrome-extension://' + id + '/'])
  assert.equal(doc.path,result.script)
  await run(env,cli,'native-remove','chrome','--yes')
  await assert.rejects(access(result.path))
  await writeFile(result.path,'{}')
  await assert.rejects(run(env,cli,'native-install','chrome',id,'--yes'),/foreign_configuration/)
  assert.equal(await readFile(result.path,'utf8'),'{}')
})

test('CLI previews, configuration snippets and multiple dsh profiles work without exposing the key',async t => {
  const home = await directory(t)
  const env = environment(home)
  const exec = async (...args) => JSON.parse(await run(env,cli,...args))
  const plan = await exec('install','dsh','--profile','web,headless','--dry-run')
  assert.equal(plan.files.length,3)
  await assert.rejects(access(env.KAPONIR_CONNECT_HOME))
  for (const args of [['config','acp','claude'],['config','mcp','--root',home]]) {
    const config = JSON.stringify(await exec(...args))
    assert.ok(config.includes('kpn.mjs') && !config.includes(KEY))
  }
  const {server} = await mock(t)
  await exec('setup','--server',server,'--env','--yes')
  await mkdir(join(env.DSH_HOME,'profiles','web'),{recursive:true})
  await exec('install','dsh','--yes')
  await exec('install','dsh','--yes','--profile','headless')
  const patch = name => join(env.DSH_HOME,'profiles',name,'cordis.patch.yml')
  for (const name of ['web','headless']) {
    assert.equal((await readFile(patch(name),'utf8')).match(/id: kaponir-connect/g).length,1)
  }
  await assert.rejects(exec('install','dsh','--profile','../unexpected','--yes'))
  assert.deepEqual((await exec('repair','dsh','--yes')).files,[])
  await exec('remove','dsh','--yes')
  for (const name of ['web','headless']) await assert.rejects(access(patch(name)))
})

test('Enterprise browser restrictions require an explicit server, boolean and list when present', () => {
  for (const policy of [{}, { Sites: [] }, { Sites: ['qwen', 'gemini'] },
    { Sites: ['chatgpt','claude'], Server: 'https://example.org', NativeOnly: true }]) {
    assert.equal(validPolicy(policy), true)
  }
  for (const policy of [null, [], { Sites: 'chatgpt' }, { Sites: ['unknown'] }, { Server: '' }, { NativeOnly: 'false' }]) {
    assert.equal(validPolicy(policy), false)
  }
})

test('Browser and toolbar icons are packaged as binary PNGs in the declared sizes', async () => {
  for (const family of ['chromium', 'firefox']) {
    const files = await build(family)
    const { icons, action } = JSON.parse(files.get('manifest.json'))
    assert.deepEqual(Object.keys(icons), ['16', '24', '32', '48', '128'])
    assert.deepEqual(action.default_icon, icons)
    for (const [size, name] of Object.entries(icons)) {
      const data = files.get(name)
      assert.ok(Buffer.isBuffer(data))
      assert.equal(data.subarray(0, 8).toString('hex'), '89504e470d0a1a0a')
      assert.equal(data.toString('ascii', 12, 16), 'IHDR')
      assert.equal(data.readUInt32BE(16), Number(size))
      assert.equal(data.readUInt32BE(20), Number(size))
    }
  }
})

test('Browser packages differ only in the MV3 manifest', async () => {
  const chrome = await build('chromium')
  const firefox = await build('firefox')
  assert.deepEqual([...chrome.keys()], [...firefox.keys()])
  for (const [name, data] of chrome) {
    if (name !== 'manifest.json') assert.deepEqual(data, firefox.get(name))
  }
})
