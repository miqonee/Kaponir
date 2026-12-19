import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { protect, directory, EMAIL, contact } from './fixtures.mjs'
import { fileServer, gateway } from '../lib/mcp.mjs'
import { sidecar, connectVersion } from '../lib/core.mjs'
import { response } from '../lib/rpc.mjs'

const id = '45b1f0f2-90c9-4c4b-af68-fc04bd92a362'
const attempt = { jsonrpc:'2.0', id:4, method:'tools/call',
  params:{ name:'merge', arguments:{ branch:'main', mr:42 } } }
function trace() {
  const calls = [], replies = []
  return {calls, replies, input: async m => calls.push(m), output: async m => replies.push(m)}
}

test('MCP preflight blocks before dispatch, never retries or echoes rejected arguments', async () => {
  for (const value of [null, {}, {decision:'deny'}, {decision:'allow'}, {decision:'allow',revision:-1},
      {decision:'ask',id}, {decision:'ask',id:EMAIL}, new Error(EMAIL)]) {
    const io = trace()
    const relay = gateway({...protect(), authorize: async (server,params) => {
      assert.equal(server,'git')
      assert.deepEqual(params,attempt.params)
      if (value instanceof Error) throw value
      return value
    }},'git')
    await relay.client(attempt,io)
    assert.equal(io.calls.length,0)
    assert.equal(io.replies.length,1)
    assert.equal(io.replies[0].error.code,value?.id===id ? -32003 : -32002)
    assert.ok(!JSON.stringify(io.replies).includes(EMAIL))
    assert.ok(!JSON.stringify(io.replies).includes('main'))
  }
})

test('A new exact attempt after confirmation still filters the result', async () => {
  let checks = 0
  const io=trace()
  const relay=gateway({...protect(), authorize:async () =>
    ++checks===1 ? {decision:'ask',id} : {decision:'allow',revision:3}},'git')
  await relay.client(attempt,io)
  assert.equal(io.calls.length,0)
  await relay.client(attempt,io)
  assert.deepEqual(io.calls,[attempt])
  assert.equal(checks,2)
  await relay.client(attempt,io)
  assert.equal(checks,2)
  assert.equal(io.calls.length,1)
  await relay.server(response(4,{content:[{type:'text',text:EMAIL}]}),io)
  assert.equal(io.replies.at(-1).result.content[0].text,contact)
})

test('Read-only tools check the device policy before file access',async t=>{
  const root=join(await directory(t),'work')
  await mkdir(root)
  await writeFile(join(root,'x.txt'),EMAIL)
  let maskCount=0
  const handle=await fileServer(root,{mask:()=>{maskCount++},authorize:async server=>{
    assert.equal(server,'local-files')
    return {decision:'ask',id}
  }})
  await handle({...attempt,method:'initialize',params:{protocolVersion:'2025-11-25'}})
  const result=await handle({...attempt,params:{name:'kaponir_read',arguments:{path:'x.txt'}}})
  assert.equal(result.error.code,-32003)
  assert.equal(maskCount,0)
})

test('MCP preflight transport requires enrolled device, HTTPS and MCP binding',async()=>{
  const server='https://gateway.example.org'
  const payload={server:'git',params:attempt.params,session:'connect-test'}
  let n=0
  const fetcher=async (url,opts)=>{
    n++
    assert.equal(url,server+'/api/v1/connect/mcp')
    assert.equal(opts.redirect,'error')
    assert.deepEqual(JSON.parse(opts.body),{...payload,connect_client:'mcp',connect_version:connectVersion})
    return new Response(JSON.stringify({decision:'deny'}),{headers:{'Content-Type':'application/json'}})
  }
  for (const [key,client] of [['kc.synthetic','acp'],['kp.synthetic','mcp']]) {
    await assert.rejects(sidecar({server,key,client,fetcher})('connect/mcp',payload))
  }
  const request=sidecar({server,key:'kc.synthetic',client:'mcp',fetcher})
  assert.equal((await request('connect/mcp',payload)).decision,'deny')
  assert.equal(n,1)
})
