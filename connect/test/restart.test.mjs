import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { build } from '../browser/build.mjs'
import test from 'node:test'
import assert from 'node:assert/strict'

test('restore only a missing guard with current policy and previously granted origins', async t => {
  const dir = await mkdtemp(join(tmpdir(), 'connect-guard-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  for (const [file, data] of await build('chromium')) {
    await mkdir(dirname(join(dir, file)), { recursive: true })
    await writeFile(join(dir, file), data)
  }
  const worker = pathToFileURL(join(dir, 'background.mjs')).href
  const profile = { id: '6f942d99-a38b-42e6-8705-8dacc79ad152', server: 'https://proxy.example.org',
    native: false, sites: ['deepseek'] }
  const chat = 'https://chat.deepseek.com/*'
  const server = 'https://proxy.example.org/*'
  const none = { addListener() {} }
  t.after(() => { delete globalThis.chrome })
  for (const [name, stored, policy, granted, exists, expected] of [
    ['direct', profile, {}, [chat, server], false, true],
    ['native', { ...profile, native: true }, { NativeOnly: true }, [chat], false, true],
    ['revoked site', profile, {}, [server], false, false],
    ['revoked server', profile, {}, [chat], false, false],
    ['changed policy', profile, { Sites: ['qwen'] }, [chat, server], false, false],
    ['native required', profile, { NativeOnly: true }, [chat, server], false, false],
    ['already present', profile, {}, [chat, server], true, false],
    ['disconnected', undefined, {}, [chat, server], false, false]
  ]) {
    let startup
    const registrations = []
    const forbidden = []
    globalThis.chrome = {
      runtime: { getURL: v => 'chrome-extension://test/' + v,
        onStartup: { addListener(fn) { startup = fn } }, onInstalled: none, onMessage: none,
        sendNativeMessage: () => forbidden.push('native') },
      action: { onClicked: none }, tabs: { onRemoved: none },
      storage: { local: { get: async () => ({ profile: stored }) },
        managed: { get: async () => policy }, session: { get: () => forbidden.push('session') } },
      permissions: { contains: async ({origins}) => origins.every(v => granted.includes(v)),
        request: () => forbidden.push('new permission') },
      scripting: { getRegisteredContentScripts: async () => exists ? [{matches:[chat]}] : [],
        registerContentScripts: async docs => registrations.push(...docs) }
    }
    await import(worker + '?scenario=' + encodeURIComponent(name))
    await startup()
    assert.deepEqual(forbidden, [], name)
    assert.equal(registrations.length, Number(expected), name)
    if (expected) {
      assert.deepEqual(registrations[0].matches, [chat], name)
      assert.equal(registrations[0].runAt, 'document_start', name)
      assert.deepEqual(registrations[0].js, ['content.js'], name)
      assert.deepEqual(registrations[0].css, ['guard.css'], name)
    }
  }
})
