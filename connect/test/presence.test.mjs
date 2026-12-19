import test from 'node:test'
import assert from 'node:assert/strict'
import { setImmediate } from 'node:timers/promises'
import { machine, heartbeat, reportAdapters } from '../lib/presence.mjs'
import { sidecar, connectVersion } from '../lib/core.mjs'

test('Managed CLI reports short asset name and OS only', () => {
  assert.deepEqual(machine('OPS-03.office.example.org','win32'), {source:'cli',os:'win32',host:'OPS-03'})
  for (const label of ['localhost','10.2.3.4','bad/name','bad\nname','a'.repeat(64),'','::1']) {
    assert.deepEqual(machine(label,'custom-os'), {source:'cli',os:'other'})
  }
})

test('Inventory travels only on a managed connection and uses local metadata',async () => {
  const reports = []
  const machine = {source:'cli',os:'linux',host:'OPS-03'}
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

test('MCP and ACP presence stops on exit, has no overlapping ticks and tolerates failed probes',async () => {
  let tick,delay,release,count=0
  const svc={presence:async(client,adapters,agent)=>{
    assert.equal(client,'acp')
    assert.equal(agent,'codex')
    assert.equal(adapters,undefined)
    count++
    if(count===1) await new Promise(resolve=>{release=resolve})
    else throw new Error('offline')
  }}
  const stop=heartbeat(async()=>svc,'acp','codex',(f,ms)=>{
    tick=f;delay=ms;return setInterval(()=>{},360000)
  })
  await setImmediate()
  assert.equal(delay,120000)
  await tick()
  assert.equal(count,1)
  release()
  await setImmediate()
  await tick()
  assert.equal(count,2)
  stop()
  await tick()
  assert.equal(count,2)
})
