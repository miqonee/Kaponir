import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { build } from '../browser/build.mjs'

for (const family of ['chromium', 'firefox']) {
  test(family + ' wakes via alarms, checks the guard and never renews a lost session', async t => {
    const dir = await mkdtemp(join(tmpdir(), 'presence-'))
    const old = globalThis.fetch
    t.after(async () => {
      delete globalThis.chrome
      delete globalThis.browser
      globalThis.fetch = old
      await rm(dir, {recursive:true,force:true})
    })
    for (const [name, body] of await build(family)) {
      const file = join(dir, name)
      await mkdir(dirname(file), {recursive:true})
      await writeFile(file, body)
    }
    const profile = {id:crypto.randomUUID(),server:'https://gateway.example.org',sites:['deepseek'],native:false}
    const memory = {sessionKey:{id:profile.id,key:'kc.test'}}
    const events = {}
    const listener = name => ({addListener:fn=>{events[name]=fn}})
    const calls = []
    let now = Date.now()
    t.mock.method(Date, 'now', () => now)
    let alarm, allowed = true, retry = false, release, hold = true
    const api = {
      runtime:{
        id:'extension', getURL:path=>(family === 'firefox' ? 'moz-extension:' : 'chrome-extension:')+'//extension/'+path,
        getBrowserInfo:()=>{}, getPlatformInfo:async()=>({os:'linux'}),
        onStartup:listener('start'),onInstalled:listener('installed'),onMessage:listener('message')
      },
      alarms:{onAlarm:listener('alarm'),get:async()=>alarm,create:async(name,info)=>{alarm={name,...info,scheduledTime:info.when}},
        clear:async()=>{alarm=undefined}},
      permissions:{contains:async({origins})=>allowed || origins[0].includes('gateway.'),onRemoved:listener('changed')},
      storage:{local:{get:async()=>({profile}),remove:async()=>{}}, managed:{get:async()=>({})},
        session:{get:async()=>({...memory}),set:async fields=>Object.assign(memory,fields),
          clear:async()=>{delete memory.sessionKey}}},
      action:{onClicked:listener('clicked')},tabs:{onRemoved:listener('removed')},
      scripting:{unregisterContentScripts:async()=>{},getRegisteredContentScripts:async()=>[{
        js:['content.js'],css:['guard.css'],runAt:'document_start',matches:['https://chat.deepseek.com/*']
      }]}
    }
    globalThis[family === 'firefox' ? 'browser' : 'chrome'] = api
    globalThis.fetch = async(url,opts)=>{
      calls.push([url,JSON.parse(opts.body)])
      if (hold) {
        hold = false
        await new Promise(resolve=>{release=resolve})
      }
      return retry ? new Response(null,{status:503,headers:{'Retry-After':'600'}}) : Response.json({ok:true})
    }
    await import(pathToFileURL(join(dir,'background.mjs')).href)
    await events.start()
    assert.equal(alarm.name,'connect-presence')
    assert.ok(alarm.when <= now+300000)
    const pending=events.alarm(alarm)
    await new Promise(resolve=>setImmediate(resolve))
    await events.alarm(alarm)
    release()
    await pending
    assert.equal(calls.length,1)
    assert.equal(calls[0][0],profile.server+'/api/v1/connect/presence')
    assert.equal(calls[0][1].connect_client,family)
    assert.equal(calls[0][1].connect_runtime,'running')
    assert.deepEqual(calls[0][1].connect_device,{source:family,os:'linux'})
    assert.ok(!JSON.stringify(calls).includes('deepseek'))
    assert.ok(alarm.when >= now+1440000 && alarm.when <= now+2160000)
    allowed=false
    retry=true
    await events.changed()
    assert.equal(alarm.when, now)
    await events.alarm(alarm)
    assert.equal(calls[1][1].connect_runtime,'disabled')
    assert.equal(alarm.when, now+600000)
    await events.changed()
    await events.installed({reason:'update'})
    await events.alarm(alarm)
    assert.equal(alarm.when, now+600000)
    assert.equal(calls.length,2)
    now = alarm.when
    delete memory.sessionKey
    await events.alarm(alarm)
    memory.sessionKey={id:profile.id,key:'legacy'}
    await events.alarm(alarm)
    assert.equal(calls.length,2)

    allowed = true
    retry = false
    hold = true
    memory.sessionKey={id:profile.id,key:'kc.test'}
    const running = events.alarm(alarm)
    await new Promise(resolve=>setImmediate(resolve))
    const disconnect = new Promise(resolve=>events.message({action:'disconnect'},
      {id:api.runtime.id,url:api.runtime.getURL('options.html')},resolve))
    await new Promise(resolve=>setImmediate(resolve))
    assert.equal(calls.length,3)
    assert.ok(memory.sessionKey)
    release()
    await running
    assert.deepEqual(await disconnect,{ok:true})
    assert.equal(calls.length,4)
    assert.equal(calls[3][1].connect_runtime,'disabled')
    assert.equal(memory.sessionKey,undefined)
    assert.equal(alarm,undefined)
  })
}
