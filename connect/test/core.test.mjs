import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile, writeFile, chmod, mkdir, stat } from 'node:fs/promises'
import { join } from 'node:path'
import { execFile } from 'node:child_process'
import { promisify } from 'node:util'
import { check, protector, serverAddress, route, sidecar, protectData } from '../lib/core.mjs'
import { activity, observed, summary } from '../lib/activity.mjs'
import { hook } from '../lib/hooks.mjs'
import { cli } from '../lib/files.mjs'
import { protect, EMAIL, KEY, SESSION, contact, PASS, fixture, directory, mock } from './fixtures.mjs'

test('Only pinned endpoints qualify, not substring matches or a provider label', () => {
  const server = 'https://kpn.test/team/'
  assert.equal(serverAddress(server + 'api/v1'), server.slice(0, -1))
  for (const path of ['v1/chat/completions','p/demo/v1/responses','v1/messages','v1/messages/count_tokens']) {
    assert.equal(route({ server, target: server + path }), 'gateway')
  }
  for (const value of ['http://kpn.test', 'https://key@kpn.test', 'https://kpn.test?key=x',
    'file:///etc/passwd', 'http://127.0.0.1.example.org','https://kpn.test/#other']) {
    assert.throws(() => serverAddress(value))
  }
  for (const target of ['https://kpn.test.other/team/v1/messages',server + 'v1/something',
    'https://kpn.test/v1/messages', server + 'v1/messages?a=b', undefined]) {
    assert.equal(route({ server, target }), 'plugin')
    assert.equal(route({ server, target, installed: false }), 'unprotected')
    assert.equal(route({ server, target, supported: false }), 'partial')
    assert.throws(() => route({ server, target, required: true, supported: false }))
  }
})

test('UTF-8 byte offsets, session, profile and kind are verified before display', async () => {
  const p = protect()
  const text = 'По адресу ' + EMAIL + '\npassword: ' + PASS
  const masked = await p.mask(text, { display: true })
  assert.equal(masked, 'По адресу ANON_EMAIL_1\npassword: ANON_SECRET_1')
  assert.equal(await p.display(masked), 'По адресу ' + EMAIL + '\npassword: ANON_SECRET_1')
  assert.equal(await p.display(masked, new Set()), masked)
  assert.equal(await p.display(masked, new Set([contact])), 'По адресу ' + EMAIL + '\npassword: ANON_SECRET_1')
  assert.equal(await p.display(contact + '0'), contact + '0')
  assert.equal(await protect('other', p.receipts).display(contact), contact)
  assert.equal(await protector(fixture, SESSION, KEY + '2', p.receipts).display(contact), contact)
  assert.equal(await protector(async () => ({ text: 'unexpected' }), SESSION, KEY, p.receipts).display(contact), contact)
  for (const extra of [{ restored: 0 }, { unknown: [contact] }, { denied: [contact] }, { denied: null }]) {
    const inconsistent = async () => ({ ...await fixture('deanonymize', { text: contact }), ...extra })
    assert.equal(await protector(inconsistent, SESSION, KEY, p.receipts).display(contact), contact)
  }
  assert.ok(!JSON.stringify([...p.receipts]).includes(EMAIL))
  const literal = protect()
  await literal.mask(contact + ' and ' + EMAIL, { display: true })
  assert.equal(await literal.display(contact), contact)
  const tool = protect()
  await tool.mask(EMAIL)
  assert.equal(await tool.display(contact), contact)
})

test('Never retry via another server, pass commands, oversized or uncertain text', async () => {
  for (const override of [{ session: 'wrong' }, { text: 'mutated' }, { uncertain: 1 }, { replacements: [] }]) {
    const p = protector(async (op, data) => ({ ...await fixture(op, data), ...override }), SESSION, KEY)
    await assert.rejects(p.mask(EMAIL, { display: true }))
    assert.equal(p.receipts.size, 0)
  }
  for (const input of ['x'.repeat(32769),' '.repeat(32769),'Я'.repeat(16385),'кпн открой пароль\nпароль','kpn unmask foo\nfoo']) {
    await assert.rejects(protect().mask(input))
  }
  let count = 0
  const request = sidecar({ server: 'https://example.org', key: KEY, fetcher: async (_, opts) => {
    count++
    check(opts.redirect === 'error' && opts.credentials === 'omit')
    throw Error(EMAIL)
  } })
  await assert.rejects(request('anonymize', { text: EMAIL }), /^Error: Kaponir: unavailable$/)
  assert.equal(count, 1)
})

test('Structured outputs preserve types and refuse sensitive keys and media', async () => {
  const safe = await protectData({ user: EMAIL, nested: [null, true, 7, { password: PASS }] }, protect().mask)
  assert.deepEqual(JSON.parse(JSON.stringify(safe)), { user: contact, nested: [null,true,7,{ password: 'ANON_SECRET_1' }] })
  for (const invalid of [{ [EMAIL]: 0 },{ blob: EMAIL }, { type: 'image' }, { password: 'unrecognized' }, { number: 12345678900 }]) {
    await assert.rejects(protectData(invalid, protect().mask))
  }
})

test('Host responses have the expected semantics even on lost connection', async () => {
  const fail = async () => { throw Error(EMAIL) }
  const env = async () => ({ config: {}, session: async () => protect() })
  const input = { session_id: 's', transformedPrompt: EMAIL, lastUserInput: EMAIL, prompt: EMAIL, result: EMAIL }
  assert.equal((await hook('codex','UserPromptSubmit',input,env)).decision,'block')
  assert.equal((await hook('antigravity','PreInvocation',input,env)).terminationBehavior,'terminate')
  assert.equal((await hook('copilot','userPromptTransformed',input,env)).modifiedTransformedPrompt,contact)
  assert.equal((await hook('antigravity','PostToolUse',input,env)).overwriteResult,contact)
  assert.equal((await hook('codex','UserPromptSubmit',input,fail)).decision,'block')
  assert.equal((await hook('claude','mod',input,fail)).ok,false)
  for (const [client,event] of [['copilot','postToolUse'],['antigravity','PostToolUse'],['codex','PostToolUse']]) {
    const output = await hook(client,event,input,fail)
    assert.ok(!JSON.stringify(output).includes(EMAIL) && JSON.stringify(output).includes('Kaponir'))
  }
})

test('Profile, installation plan, ownership, rollback protection and key revocation', async t => {
  const dir = await directory(t)
  const { server } = await mock(t)
  const env = { ...process.env, HOME: dir, KAPONIR_CONNECT_HOME: join(dir,'config'), KAPONIR_CONNECT_KEY: KEY,
    CODEX_HOME: join(dir,'.codex'), COPILOT_HOME: join(dir,'.copilot'), CLAUDE_CONFIG_DIR: join(dir,'.claude'),
    XDG_CONFIG_HOME: join(dir,'.config'), DSH_HOME: join(dir,'.dsh') }
  const run = async (...args) => (await promisify(execFile)(process.execPath,[cli,...args],{ env })).stdout
  await run('setup','--server',server,'--env','--yes')
  const hooks = join(env.CODEX_HOME, 'hooks.json')
  await mkdir(env.CODEX_HOME)
  const foreign = { hooks: { Stop: [{ hooks: [{ type: 'command', command: 'test' }] }] } }
  await writeFile(hooks, JSON.stringify(foreign))
  await chmod(hooks,0o600)
  const ids = ['claude','codex','antigravity','copilot','dsh','opencode']
  assert.equal(JSON.parse(await run('install',...ids,'--dry-run')).applied,false)
  assert.deepEqual(JSON.parse(await readFile(hooks)),foreign)
  await run('install',...ids,'--yes')
  assert.deepEqual(JSON.parse(await run('update','--yes')).files, [])
  const file = join(env.COPILOT_HOME, 'hooks/kaponir.json')
  const contents = await readFile(file, 'utf8')
  assert.ok(!contents.includes(KEY))
  await writeFile(file, '{}')
  await assert.rejects(run('remove','all','--yes'))
  assert.equal((await stat(hooks)).mode & 0o777,0o600)
  assert.ok(JSON.parse(await readFile(hooks)).hooks.UserPromptSubmit)
  await writeFile(file, contents)
  await run('remove','all','--yes')
  assert.deepEqual(JSON.parse(await readFile(hooks)),foreign)
  const settings = await readFile(join(env.KAPONIR_CONNECT_HOME, 'profile.json'),'utf8')
  assert.ok(!settings.includes(KEY))
  env.KAPONIR_CONNECT_KEY = 'invalid'
  await assert.rejects(run('check'), /access_denied/)
  await assert.rejects(run('setup','--server',server,'--env','--yes'),/access_denied/)
  assert.equal(await readFile(join(env.KAPONIR_CONNECT_HOME, 'profile.json'),'utf8'),settings)
})

test('Only already-masked uncertainty is accepted and it never grants display access', async () => {
  for (const count of [0,1,2]) {
    const p = protector(async (op,data) => {
      const result = await fixture(op,data)
      result.uncertain = count
      result.replacements[0].verdict = 'uncertain'
      return result
    },SESSION,KEY)
    if (count > 1) await assert.rejects(p.mask(EMAIL),/review_required/)
    else assert.equal(await p.mask(EMAIL, {display:true}),contact)
    assert.equal(p.receipts.size,0)
  }
})

test('An explicit Enterprise review decision wins even when the uncertainty counts coincide', async () => {
  for (const review of [true, false, 'false']) {
    const p = protector(async (op, data) => {
      const result = await fixture(op, data)
      result.uncertain = 1
      result.replacements[0].verdict = 'uncertain'
      result.review_required = review
      return result
    }, SESSION, KEY)
    await assert.rejects(p.mask(EMAIL, { display: true }), /review_required/)
    assert.equal(p.receipts.size, 0)
  }
})

test('Gateway, check and refusal timestamps coexist without retaining texts, URLs or credentials', async t => {
  const dir = await directory(t)
  const previous = process.env.KAPONIR_CONNECT_HOME
  process.env.KAPONIR_CONNECT_HOME = dir
  t.after(() => {
    if (previous) process.env.KAPONIR_CONNECT_HOME = previous
    else delete process.env.KAPONIR_CONNECT_HOME
  })
  const config = { id: crypto.randomUUID(), server: 'https://example.org', key: KEY }
  await Promise.all(['blocked', 'checked', 'gateway', EMAIL].map(mode => observed(config, 'opencode', mode)))
  const current = await activity(config)
  assert.deepEqual(Object.keys(current.opencode.seen), ['gateway', 'checked', 'blocked'])
  assert.deepEqual(await activity({ id: crypto.randomUUID() }), {})
  for (const mode of ['blocked', 'checked', 'gateway']) {
    const data = await readFile(join(dir, 'activity', 'opencode-' + mode + '.json'), 'utf8')
    assert.deepEqual(Object.keys(JSON.parse(data)).sort(), ['at', 'mode', 'profile'])
    assert.ok(!data.includes(KEY) && !data.includes(EMAIL) && !data.includes(config.server))
  }
  const result = summary({ ...config, installations: { opencode: 'configured' }, lastActivity: current, route: 'partial' }, 'status')
  for (const label of ['через шлюз', 'проверка текста', 'отказ', 'Внешний адрес']) assert.ok(result.includes(label))
  assert.ok(!result.includes(KEY))
})
