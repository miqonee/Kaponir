import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { activate, connectVersion, probe, sidecar } from '../lib/core.mjs'
import { maskReply } from './fixtures.mjs'

const server = 'https://gateway.example.org'
const ids = [crypto.randomUUID(), crypto.randomUUID()].join('.')
const code = 'ki.' + ids + '.' + 'a'.repeat(64)
const key = 'kc.' + ids + '.' + 'b'.repeat(64)

test('Pair using HTTPS, preserve org and device identity and keep the code out of the payload', async () => {
  const pkg = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'))
  assert.equal(connectVersion, pkg.version)
  const plugin = JSON.parse(await readFile(new URL('../clients/claude/plugin.json', import.meta.url), 'utf8'))
  assert.equal(plugin.version, connectVersion)
  assert.throws(() => sidecar({server, key: code}), {code: 'invalid_pairing'})
  assert.throws(() => sidecar({server: 'http://127.0.0.1', key}), {code: 'https_required'})
  const fetcher = async (url, opts) => {
    assert.equal(url, server + '/api/v1/connect/activate')
    assert.equal(opts.redirect, 'error')
    assert.equal(opts.credentials, 'omit')
    assert.equal(opts.cache, 'no-store')
    assert.equal(opts.headers.Authorization, 'Bearer ' + code)
    assert.deepEqual(JSON.parse(opts.body), {
      connect_version: connectVersion, connect_client: 'firefox', connect_sites: ['gemini']
    })
    return Response.json({ key })
  }
  assert.equal(await activate(server, code, fetcher, { client: 'firefox', sites: ['gemini'] }), key)
  assert.equal(await activate(server, 'legacy', fetcher), 'legacy')
  const invalid = { code: 'invalid_pairing' }
  await assert.rejects(activate('http://127.0.0.1', code, fetcher), invalid)
  await assert.rejects(activate(server, code, async () => Response.json({ key: key.replace(ids, ids.split('.').reverse().join('.')) })), invalid)
  await assert.rejects(activate(server, code, async () => Response.json({ code }, {status: 403})), {code: 'device_policy'})
  await assert.rejects(activate(server, code, async () => { throw new Error(code) }), err => !err.message.includes(code))
})

test('Device metadata comes from the adapter, legacy requests keep the old body', async () => {
  const data = { text: 'sample', commands: false, session: 'device-test' }
  for (const token of [key, 'legacy']) {
    const request = sidecar({ server, key: token, client: 'chromium', site: 'qwen', fetcher: async (url, opts) => {
      assert.equal(url, server + '/api/v1/anonymize')
      assert.equal(opts.headers.Authorization, 'Bearer ' + token)
      return Response.json(JSON.parse(opts.body))
    } })
    const result = await request('anonymize', token === key ? {...data, connect_client: 'claude'} : data)
    assert.deepEqual(result, token === key
      ? {...data, connect_version: connectVersion, connect_client: 'chromium', connect_site: 'qwen'} : data)
  }
})

test('Connection probe checks the selected client and all sites when policy is supplied', async () => {
  const request = async (_, data) => ({...maskReply(data), connect_clients: ['firefox'], connect_sites: ['qwen']})
  assert.equal(await probe(request, {client: 'firefox', sites: ['qwen']}), true)
  for (const [client, sites] of [['firefox', ['qwen','claude']], ['chromium', ['qwen']]]) {
    await assert.rejects(probe(request, {client, sites}), {code: 'device_policy'})
  }
})
