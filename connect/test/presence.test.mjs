import test from 'node:test'
import assert from 'node:assert/strict'
import { setImmediate } from 'node:timers/promises'
import { machine, heartbeat, reportAdapters, nextDelay } from '../lib/presence.mjs'
import { sidecar, connectVersion } from '../lib/core.mjs'
import { configure, connection, forget, pin } from '../lib/profile.mjs'
import { directory, maskReply } from './fixtures.mjs'

test('The same enrollment keeps its local profile when adding adapters and sending reports', async t => {
  const oldHome = process.env.KAPONIR_CONNECT_HOME
  const oldKey = process.env.KAPONIR_CONNECT_KEY
  const oldFetch = globalThis.fetch
  t.after(() => {
    if (oldHome === undefined) delete process.env.KAPONIR_CONNECT_HOME
    else process.env.KAPONIR_CONNECT_HOME = oldHome
    if (oldKey === undefined) delete process.env.KAPONIR_CONNECT_KEY
    else process.env.KAPONIR_CONNECT_KEY = oldKey
    globalThis.fetch = oldFetch
  })
  const server = 'https://enterprise.example.org'
  const org = crypto.randomUUID()
  const registration = crypto.randomUUID()
  process.env.KAPONIR_CONNECT_HOME = await directory(t)
  process.env.KAPONIR_CONNECT_KEY = 'kc.' + org + '.' + registration + '.' + 'a'.repeat(64)
  const reports = []
  globalThis.fetch = async (url, opts) => {
    const data = JSON.parse(opts.body)
    if (url === server + '/api/v1/anonymize') {
      return Response.json({...maskReply(data), connect_clients:['codex','mcp']})
    }
    assert.equal(url,server+'/api/v1/connect/presence')
    reports.push(data)
    return Response.json({ok:true})
  }
  const first = await configure({server,client:'codex'})
  assert.equal(first.registration,registration)
  assert.equal((await configure({server,client:'mcp'})).id,first.id)
  for (let i=0; i<2; i++) {
    const service = await connection()
    assert.equal(service.config.id,first.id)
    await service.presence('mcp',undefined,undefined,'running')
  }
  assert.equal(reports.length,2)
  assert.ok(!JSON.stringify(reports).includes(first.id))
  await forget()
  process.env.KAPONIR_CONNECT_KEY = 'kc.' + org + '.' + crypto.randomUUID() + '.' + 'b'.repeat(64)
  const fresh = await configure({server})
  assert.notEqual(fresh.id,first.id)
  assert.notEqual(fresh.registration,registration)
})

test('CLI metadata is limited to OS family and source', () => {
  assert.deepEqual(machine('win32'), {source:'cli',os:'win32'})
  assert.deepEqual(machine('custom-os'), {source:'cli',os:'other'})
  assert.deepEqual(Object.keys(machine()).sort(), ['os','source'])
})

test('An unavailable MCP decision stays fail-closed and cannot be cleared by a heartbeat or successful mask', async t => {
  const previous = process.env.KAPONIR_CONNECT_HOME
  t.after(() => {
    if (previous === undefined) delete process.env.KAPONIR_CONNECT_HOME
    else process.env.KAPONIR_CONNECT_HOME = previous
  })
  process.env.KAPONIR_CONNECT_HOME = await directory(t)
  const { writeFile } = await import('node:fs/promises')
  const keyFile = process.env.KAPONIR_CONNECT_HOME + '/device'
  await writeFile(keyFile, 'kc.' + crypto.randomUUID() + '.' + crypto.randomUUID() + '.' + 'a'.repeat(64), {mode:0o600})
  const reports = []
  let offline = true, now = Date.now()
  t.mock.method(Date, 'now', () => now)
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    const data = JSON.parse(options.body)
    if (url.endsWith('/anonymize')) return Response.json({...maskReply(data), connect_clients:['mcp']})
    if (url.endsWith('/connect/mcp')) return offline ? new Response(null,{status:404}) : Response.json({decision:'deny'})
    reports.push(data)
    return Response.json({ok:true})
  })
  await configure({server:'https://enterprise.example.org', keyFile})
  const current = pin()
  const session = await (await current()).session('mcp', 'session')
  let tick, delay
  const stop = heartbeat(current, 'mcp', undefined, (f, ms) => {tick = f; delay = ms; return {unref(){}}}, () => .5)
  await assert.rejects(session.authorize('synthetic-server', {name:'synthetic-tool'}))
  assert.equal(delay, 0)
  await tick()
  await session.mask('test')
  now += 30 * 60_000
  await tick()
  now += 30 * 60_000
  await tick()
  offline = false
  assert.deepEqual(await session.authorize('synthetic-server', {name:'synthetic-tool'}), {decision:'deny'})
  assert.equal(delay, 0)
  await tick()
  stop()
  assert.deepEqual(reports.map(r => r.connect_runtime), ['error','error','unknown','running'])
  assert.ok(!JSON.stringify(reports).includes('synthetic-'))
})

test('Inventory travels only on a managed connection and uses local metadata',async () => {
  const reports = []
  const machine = {source:'cli',os:'linux'}
  const service = key => sidecar({server:'https://enterprise.example.org',key,machine,
    fetcher:async(url,opts)=>{reports.push([url,JSON.parse(opts.body)]);return Response.json({ok:true})}})
  await service('legacy')('anonymize',{text:'OK'})
  await assert.rejects(service('legacy')('connect/presence',{}))
  await service('kc.test')('connect/presence',{session:'connect-presence',connect_device:{host:'spoof'}})
  assert.deepEqual(reports[0][1],{text:'OK'})
  assert.deepEqual(reports[1],['https://enterprise.example.org/api/v1/connect/presence',
    {session:'connect-presence',connect_device:machine,connect_client:'probe',connect_version:connectVersion}])
  assert.equal(reports.length,2)
})

test('A managed installer reports verified states only and never fails the operation on a missing service', async () => {
  let count=0
  const loaded=()=>{count++;return {codex:'configured',claude:'modified'}}
  await reportAdapters({},loaded)
  assert.equal(count,0)
  let body
  await reportAdapters({presence:async(...v)=>{body=v;throw new Error('offline')}},loaded)
  assert.deepEqual(body,['probe',{codex:'configured',claude:'modified'}])
  assert.equal(count,1)
})

test('MCP and ACP use staggered non-overlapping one-shot timers and back off', async t => {
  let now = 0
  t.mock.method(Date, 'now', () => now)
  let tick,delay,release,count=0
  const calls=[]
  const svc={presence:async(...args)=>{
    calls.push(args)
    count++
    if(count===1) await new Promise(resolve=>{release=resolve})
    if(count===2 || count===3) throw new Error('offline')
    if(count===4) throw Object.assign(new Error('busy'),{retryAfter: 1200000})
  }}
  const stop=heartbeat(async()=>svc,'acp','codex',(f,ms)=>{
    tick=f;delay=ms;return {unref(){}}
  },()=>0.5)
  assert.equal(delay,150000)
  now += delay
  const active=tick()
  await setImmediate()
  await tick()
  assert.equal(count,1)
  assert.deepEqual(calls[0],['acp',undefined,'codex','running'])
  release()
  await active
  assert.equal(delay,1800000)
  for(const expected of [30000,60000,1200000,1800000]){
    now += delay
    await tick()
    assert.equal(delay,expected)
  }
  stop()
  await tick()
  assert.equal(count,5)
  assert.equal(nextDelay(0,0,()=>0),1440000)
  assert.equal(nextDelay(0,0,()=>1),2160000)
})

test('Only enrolled presence handles Retry-After and has a 2.5 second timeout', async () => {
  const after = new Date(Date.now()+900000).toUTCString()
  for (const value of ['900',after]) {
    const transport=sidecar({server:'https://proxy.example.org',key:'kc.test',client:'chromium',
      fetcher:async()=>new Response(null,{status:429,headers:{'retry-after':value}})})
    await assert.rejects(transport('connect/presence',{}),e=>e.retryAfter>890000)
    await assert.rejects(transport('anonymize',{}),e=>e.code==='gateway_error' && !e.retryAfter)
  }
  const delays=[]
  const original=AbortSignal.timeout
  try {
    AbortSignal.timeout=ms=>{delays.push(ms);return original(ms)}
    await sidecar({server:'https://proxy.example.org',key:'kc.test',client:'firefox',
      fetcher:async()=>Response.json({ok:true})})('connect/presence',{})
  } finally { AbortSignal.timeout=original }
  assert.deepEqual(delays,[2500])
})

test('Native browser presence is bound to the exact host profile and cannot register a new key', async () => {
  const {dispatch}=await import('../lib/native.mjs')
  const config={id:crypto.randomUUID(),server:'https://enterprise.example.org'}
  const args={action:'presence',profile:config.id,server:config.server,client:'firefox',state:'disabled'}
  const calls=[]
  const service=async()=>({config,presence:async(...args)=>calls.push(args)})
  assert.deepEqual(await dispatch(args,async()=>({config})),{ok:true,managed:false})
  for (const bad of [{profile:'other'},{server:'https://other.example.org'},{client:'mcp'},{state:'private'}]) {
    await assert.rejects(dispatch({...args,...bad},service))
  }
  await dispatch(args,service)
  assert.deepEqual(calls,[['firefox',undefined,undefined,'disabled']])
})

test('Install reports only approved states including explicit removals',async()=>{
  const calls=[]
  await reportAdapters({presence:async(...args)=>calls.push(args)},async()=>({codex:'modified',dsh:'modified'}),
    ['codex','claude'],['claude'])
  assert.deepEqual(calls,[['probe',{codex:'modified',claude:'disabled'}]])
})

test('Removing an adapter outside the managed ledger cannot create an incident', async t => {
  const {apply} = await import('../lib/install.mjs')
  const original = process.env.KAPONIR_CONNECT_HOME
  t.after(() => {
    if (original === undefined) delete process.env.KAPONIR_CONNECT_HOME
    else process.env.KAPONIR_CONNECT_HOME = original
  })
  process.env.KAPONIR_CONNECT_HOME = await directory(t)
  const result = await apply('remove', ['claude'], {yes:true})
  assert.deepEqual(result.clients, [])
})

test('Relay combines verified inventory with runtime, checking local changes without idle HTTP', async t => {
  let tick, now = 0, inspections = 0, state = 'configured'
  const calls = []
  t.mock.method(Date,'now',()=>now)
  const service = {presence:async (...args)=>calls.push(args), inspectAdapters:async()=>{
    inspections++
    return {claude:state}
  }}
  const stop = heartbeat(async()=>service, 'acp', 'codex', fn=>{tick=fn;return {unref(){}}}, ()=>0)
  for (now of [0,120000,240000]) await tick()
  assert.equal(inspections,3)
  assert.deepEqual(calls,[['acp',{claude:'configured'},'codex','running']])
  now = 360000
  state = 'modified'
  await tick()
  assert.equal(calls.length,2)
  assert.deepEqual(calls[1], ['acp',{claude:'modified'},'codex','running'])
  now += 1440000
  await tick()
  assert.equal(calls.length,3)
  stop()
})

test('Real work replaces only its own idle signal and never postpones a change or Retry-After',async t=>{
  let now=0, tick, delay, notify, release, state='running'
  t.mock.method(Date,'now',()=>now)
  const calls = []
  const current = async()=>({runtime:()=>state, presence:async(...args)=>{
    calls.push(args)
    if (calls.length === 2) {
      await new Promise(resolve=>{release=resolve})
      throw Object.assign(new Error('busy'),{retryAfter:180000})
    }
  }})
  current.onPresence = fn=>{notify=fn}
  const stop = heartbeat(current,'mcp',undefined,(f,ms)=>{tick=f;delay=ms;return {unref(){}}},()=>.5)
  now += delay
  await tick()
  now += 1500000
  delay = null
  notify('acp',false,true)
  assert.equal(delay,null)
  notify('mcp',false,true)
  assert.equal(delay,1800000)
  assert.equal(calls.length,1)
  state = 'error'
  notify('mcp',true,false)
  notify('mcp',false,true)
  assert.equal(delay,0)
  const pending=tick()
  await setImmediate()
  state = 'running'
  notify('mcp',true,true)
  await tick()
  assert.equal(calls.length,2)
  release()
  await pending
  notify('mcp',true,true)
  assert.equal(delay,180000)
  now += delay
  await tick()
  stop()
  assert.equal(notify,undefined)
  assert.deepEqual(calls.map(args=>args[3]),['running','error','running'])
})
