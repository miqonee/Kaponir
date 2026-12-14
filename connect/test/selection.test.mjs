import assert from 'node:assert/strict'
import test from 'node:test'
import { execFile, spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { once } from 'node:events'
import { promisify } from 'node:util'
import { chmod, mkdir, readFile, stat, symlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { cli } from '../lib/files.mjs'
import { probeClients, sidecar } from '../lib/core.mjs'
import { apply } from '../lib/install.mjs'
import { mergeEditor } from '../lib/editor.mjs'
import { directory, EMAIL, KEY, maskReply, mock, PASS } from './fixtures.mjs'

async function host(t) {
  const home = await directory(t)
  const { server } = await mock(t)
  const bin = join(home, 'bin')
  const zed = join(home, '.config/zed/settings.json')
  await mkdir(bin)
  const env = {
    ...process.env, HOME: home, USERPROFILE: home, PATH: bin,
    KAPONIR_CONNECT_HOME: join(home, 'connect'), KAPONIR_CONNECT_KEY: KEY,
    CODEX_HOME: join(home, '.codex'), XDG_CONFIG_HOME: join(home, '.config'),
    COPILOT_HOME: join(home, '.copilot'), CLAUDE_CONFIG_DIR: join(home, '.claude'),
    DSH_HOME: join(home, '.dsh'), APPDATA: join(home, '.config')
  }
  const invoke = async (...args) => (await promisify(execFile)(process.execPath, [cli, ...args], { env })).stdout
  const run = async (...args) => JSON.parse(await invoke(...args))
  await invoke('setup', '--server', server, '--env', '--yes')
  const install = (...ids) => run('install', ...ids, '--yes')
  return { home, bin, env, zed, install, run }
}

test('No supported editor gives a guarded terminal, all other clients choose their own routes', async t => {
  const { run, home } = await host(t)
  const expected = { claude: 'native', copilot: 'native', codex: 'guard', antigravity: 'guard',
    opencode: 'provider', dsh: 'provider', firefox: 'browser', chromium: 'browser' }
  const plan = await run('install', ...Object.keys(expected), '--dry-run')
  assert.deepEqual(Object.fromEntries(plan.choices.map(c => [c.id, c.mode])), expected)
  assert.equal(plan.choices.find(c => c.id === 'codex').reason, 'editor_unavailable')
  assert.ok(!JSON.stringify(plan).includes(KEY))
  await assert.rejects(stat(join(home, 'connect/installations.json')), {code:'ENOENT'})
})

test('JSONC edits preserve comments, trailing commas, nested settings and existing tools', () => {
  const entry = { key: 'Kaponir · codex', entry: { command: 'node', args: ['acp', 'codex'] } }
  for (const before of ['{}', '{ // root\n"editor": {"agent_servers":{}}, "url":"https://a/b",}',
    '{"agent_servers": { /* other */ "custom": {"args":["{ //", "/* */", ",}"]},}, "name":"ok"}']) {
    const after = mergeEditor(before, entry, true)
    assert.equal(mergeEditor(after, entry, false), before)
    assert.throws(() => mergeEditor(after, entry, true), {code:'foreign_configuration'})
    assert.throws(() => mergeEditor(after.replace('"node"', '"other"'), entry, false), {code:'modified_installation'})
  }
  for (const bad of ['{"agent_servers": {}, "agent_servers": {}}', '[]', '{"agent_servers":null}', '{']) {
    assert.throws(() => mergeEditor(bad, entry, true), {code:'invalid_client_config'})
  }
})

test('Setup checks device rules, including the agent on a named editor route', async () => {
  const rules = ['codex', 'acp']
  const request = async (_, data) => maskReply(data)
  assert.equal(await probeClients(request, false), undefined)
  await assert.rejects(probeClients(request, true), {code:'device_policy'})
  assert.deepEqual(await probeClients(async (_,data) => ({...maskReply(data),connect_clients:rules}), true), rules)
  let body
  await sidecar({ server:'https://example.org', key:'kc.example', client:'acp', agent:'codex',
    fetcher: async (_,opts) => { body = JSON.parse(opts.body); return Response.json({}) }
  })('anonymize', { connect_agent:'antigravity' })
  assert.equal(body.connect_agent, 'codex')
  assert.equal(body.connect_client, 'acp')
})

const unix = { skip: process.platform === 'win32', timeout: 15000 }
test('Editor install is reversible and respects team restrictions and other profiles', unix, async t => {
  const { home, bin, env, zed, run, install } = await host(t)
  await mkdir(join(home, '.config/zed'), { recursive: true })
  const source = '{ // private\n "agent_servers": {"other":{"args":[]},}, "theme":"other",\n}\n'
  await writeFile(zed, source)
  assert.equal((await run('install', 'codex', '--dry-run')).choices[0].reason, 'adapter_unavailable')
  for (const path of ['codex-acp', 'agy']) await writeFile(join(bin,path), '#!/bin/sh\nexit 1\n', {mode:0o700})
  const old = process.env
  try {
    process.env = env
    const policy = { allowed:['codex'], dryRun:true }
    const plan = await apply('install',['all'],policy)
    assert.equal(plan.choices.find(c => c.id === 'codex').reason, 'editor_policy')
    assert.equal(plan.choices.find(c => c.id === 'antigravity').mode, 'denied')
    assert.ok(!plan.files.includes(zed))
    await assert.rejects(apply('install',['antigravity'],policy), {code:'device_policy'})
  } finally { process.env = old }
  const planned = await run('install','all','--dry-run')
  assert.equal(planned.choices.filter(c => c.mode === 'editor').length, 2)
  assert.equal(await readFile(zed,'utf8'), source)
  const result = await install('antigravity','codex')
  assert.ok(result.choices.every(c => c.mode === 'editor'))
  assert.match(await readFile(zed,'utf8'), /Kaponir · codex/)
  assert.deepEqual((await run('update','--yes')).files, [])
  assert.ok((await run('status')).choices.every(c => c.mode === 'editor'))
  await chmod(join(bin, 'codex-acp'), 0o600)
  assert.equal((await run('check')).choices.find(c => c.id === 'codex').reason, 'adapter_unavailable')
  await chmod(join(bin, 'codex-acp'), 0o700)
  await run('remove','codex','--yes')
  const existing = await readFile(zed,'utf8')
  assert.ok(existing.includes('Kaponir · antigravity') && !existing.includes('Kaponir · codex'))
  await writeFile(zed,existing.replace('"custom"', '"edited"'))
  await assert.rejects(run('remove','all','--yes'), /modified_installation/)
  await writeFile(zed,existing)
  await run('remove','all','--yes')
  assert.equal(await readFile(zed,'utf8'), source)
})

test('A linked editor config or occupied name never overwrites existing settings', unix, async t => {
  const { home, bin, zed, install } = await host(t)
  await mkdir(join(home, '.config/zed'), { recursive: true })
  await writeFile(join(bin,'codex-acp'), '#!/bin/sh\nexit 1\n', {mode:0o700})
  await writeFile(join(home,'outside'), '{}')
  await symlink(join(home,'outside'),zed)
  const result = await install('codex')
  assert.equal(result.choices[0].reason, 'editor_config')
  assert.equal(await readFile(join(home,'outside'),'utf8'), '{}')
})

test('Launch from generated Zed settings reaches the agent only with masked text', unix, async t => {
  const { bin, env, zed, install, run } = await host(t)
  // Start the generated entry with a loopback mask fixture and a synthetic stdio agent.
  const adapter = '#!' + process.execPath + '\n' + [
    'const rl=require("node:readline").createInterface({input:process.stdin})',
    'if (process.env.KAPONIR_CONNECT_KEY) process.exit(2)',
    'rl.on("line",line=>{const {id,method,params}=JSON.parse(line);',
    'const result=method==="initialize"?{protocolVersion:1}:method==="session/new"?{sessionId:"test"}:{wire:params.prompt,argv:process.argv.slice(2)};',
    'console.log(JSON.stringify({jsonrpc:"2.0",id,result}))})'
  ].join('\n')
  for (const name of ['zed','codex-acp','agy']) await writeFile(join(bin,name),adapter,{mode:0o700})
  await install('codex','antigravity')
  const {agent_servers: config} = JSON.parse(await readFile(zed,'utf8'))
  for (const id of ['codex','antigravity']) {
    const event = id === 'codex' ? 'UserPromptSubmit' : 'PreInvocation'
    const hook = spawn(process.execPath, [cli, 'hook', id, event], {env})
    const done = once(hook, 'exit')
    hook.stdin.end(JSON.stringify({session_id:'test',prompt:EMAIL,lastUserInput:EMAIL}))
    let message = ''
    for await (const chunk of hook.stdout) message += chunk
    assert.equal((await done)[0], 0)
    assert.ok(message.includes('Kaponir · ' + id) && !message.includes('ACP') && !message.includes(EMAIL))
    const {command,args} = config['Kaponir · ' + id]
    const p = spawn(command,args,{env,stdio:['pipe','pipe','pipe']})
    t.after(() => { if(p.exitCode === null) p.kill() })
    const responses = createInterface({input:p.stdout})[Symbol.asyncIterator]()
    async function call(id,method,params) {
      p.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params}) + '\n')
      const answer = JSON.parse((await responses.next()).value)
      assert.equal(answer.id,id)
      assert.ok(answer.result, JSON.stringify(answer.error))
      return answer.result
    }
    await call(1,'initialize',{protocolVersion:1})
    await call(2,'session/new',{cwd:bin,mcpServers:[]})
    const result = await call(3,'session/prompt',{sessionId:'test',prompt:[{type:'text',text:EMAIL+' '+PASS}]})
    assert.deepEqual(result.argv,id === 'codex' ? [] : ['acp'])
    assert.deepEqual(result.wire,[{type:'text',text:'ANON_EMAIL_1 ANON_SECRET_1'}])
    const exit = once(p,'exit')
    p.stdin.end()
    assert.equal((await exit)[0],0)
  }
  await run('remove','all','--yes')
  await assert.rejects(stat(zed),{code:'ENOENT'})
})
