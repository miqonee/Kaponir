import test from 'node:test'
import assert from 'node:assert/strict'
import { Readable } from 'node:stream'
import { link, symlink, writeFile, mkdir } from 'node:fs/promises'
import { join } from 'node:path'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { protect, directory, mock, EMAIL, PASS, contact, KEY } from './fixtures.mjs'
import { cli } from '../lib/files.mjs'
import { fileServer, gateway } from '../lib/mcp.mjs'
import { bridge, prompt, viewer } from '../lib/acp.mjs'
import { messages, response } from '../lib/rpc.mjs'

const rpc = (id, method, params = {}) => ({ jsonrpc: '2.0', id, method, params })
const init = rpc(1,'initialize',{ protocolVersion:'2025-11-25' })
const call = (name,args) => rpc(3,'tools/call',{ name, arguments: args })
const peers = () => {
  const incoming = [], outgoing = []
  return { incoming, outgoing, input: m => incoming.push(m), output: m => outgoing.push(m) }
}

test('MCP reads only allowed paths and returns masked search hits', async t => {
  const dir = await directory(t)
  const root = join(dir, 'work')
  await mkdir(root)
  await writeFile(join(root, 'a.txt'), 'Пример ' + EMAIL + '\npassword: ' + PASS)
  await writeFile(join(root, '.env'), EMAIL)
  await writeFile(join(root, 'large'), 'a'.repeat(32769))
  await writeFile(join(root, 'binary'), Buffer.of(0,255))
  await writeFile(join(dir,'outside'), EMAIL)
  await symlink(join(dir,'outside'), join(root,'soft'))
  await link(join(dir,'outside'), join(root,'hard'))
  const handle = await fileServer(root,protect())
  assert.equal((await handle(init)).result.protocolVersion,'2025-11-25')
  assert.equal((await handle(rpc(2,'tools/list'))).result.tools.length,2)
  const read = async path => (await handle(call('kaponir_read',{ path }))).result
  assert.equal((await read('a.txt')).content[0].text,'Пример ANON_EMAIL_1\npassword: ANON_SECRET_1')
  for (const path of ['.env','soft','hard','large','binary','../outside','/etc/hosts','a.txt\\..\\outside']) {
    const result = await read(path)
    assert.equal(result.isError,true)
    assert.ok(!JSON.stringify(result).includes(EMAIL))
  }
  const out = await handle(call('kaponir_search',{ query: 'Пример' }))
  assert.deepEqual(JSON.parse(out.result.content[0].text).hits,[{ path:'a.txt',line:1,text:'Пример ' + contact }])
  const raw = await handle(call('kaponir_search',{ query: EMAIL }))
  assert.deepEqual(JSON.parse(raw.result.content[0].text).hits,[])
})

test('MCP gateway covers text, structured content, nested resources, errors and server requests', async () => {
  const handler = gateway(protect())
  const io = peers()
  const transaction = async result => {
    await handler.client(call('read',{}),io)
    await handler.server(response(3,result),io)
    return io.outgoing.at(-1)
  }
  const data = {
    content: [{ type:'text', text: EMAIL }, { type:'resource',resource:{ uri:'test://one',text:EMAIL } }],
    structuredContent: { password:PASS, rows:[{ value: EMAIL }] }, _meta:{ raw:EMAIL }
  }
  const filtered = await transaction(data)
  assert.ok(!JSON.stringify(filtered).includes(EMAIL))
  assert.ok(!JSON.stringify(filtered).includes(PASS))
  assert.equal(filtered.result.structuredContent.rows[0].value,contact)
  assert.equal(filtered.result.content[1].resource.text,contact)
  assert.equal(filtered.result._meta,undefined)
  const split = ['ira', '@example', '.org'].map(text => ({ type:'text', text }))
  assert.ok((await transaction({ content:split })).error)
  assert.ok((await transaction({ content:[{ type:'image',data:'abc' }] })).error)
  assert.ok((await transaction({ content:[{ type:'resource',resource:{ uri:EMAIL,text:'ok' } }] })).error)
  await handler.client(rpc(6,'resources/read'),io)
  await handler.server({ id:6,error:{ message:EMAIL, data:PASS } },io)
  assert.ok(!JSON.stringify(io.outgoing.at(-1)).includes(EMAIL))
  await handler.server(rpc(7,'sampling/createMessage'),io)
  assert.equal(io.incoming.at(-1).error.code,-32601)
  await assert.rejects(handler.server(response(8,{}),io), /unexpected_response/)
})

test('ACP strips resource URIs, handles split prompt and response tokens, denies media', async () => {
  const p = protect()
  const pieces = [{ type:'text', text:'ira@' },{ type:'text', text:'example.org', _meta:{ original:EMAIL } },
    { type:'resource',resource:{ text:'password: ' + PASS, uri:'file:///secret' } }]
  const safe = await prompt(pieces,p,true)
  assert.equal(safe[0].text, contact + '\n\npassword: ANON_SECRET_1\n')
  assert.ok(!JSON.stringify(safe).includes('file:'))
  for (const type of ['resource_link','image','audio']) await assert.rejects(prompt([{ type }],p,false))
  const view = viewer(p)
  const out = []
  for (const chunk of ['Hello AN','ON_EMAIL','_1, ', 'ANON_SECRET_','1']) out.push(await view(chunk))
  out.push(await view('',true))
  assert.equal(out.join(''),'Hello ' + EMAIL + ', ANON_SECRET_1')
})

test('ACP isolates simultaneous sessions, replay, cancellation, media, agent FS requests and profile changes', async () => {
  let id = 'first'
  const io = peers()
  const rpcBridge = bridge(async () => ({ config:{ display:true,id },session:async (_,s) => protect(s) }))
  const ask = (id,sessionId, text) => rpcBridge.client(rpc(id,'session/prompt',{ sessionId,prompt:[{ type:'text', text }] }),io)
  const chunk = (sessionId,text) => rpcBridge.server(rpc(undefined,'session/update',{ sessionId,update:{
    sessionUpdate:'agent_message_chunk',content:{ type:'text',text } } }),io)
  for (const sid of ['A','B','C','new']) {
    await rpcBridge.client(rpc('open','session/new'),io)
    await rpcBridge.server(response('open',{sessionId:sid}),io)
  }
  await ask(1,'A',EMAIL)
  await ask(2,'B','No original')
  await chunk('A','ANON_EM')
  await chunk('B',contact)
  await chunk('A','AIL_1')
  await rpcBridge.server(response(2,{ stopReason:'end_turn' }),io)
  await rpcBridge.server(rpc('read','fs/read_text_file',{ sessionId:'A',path:'/file' }),io)
  await rpcBridge.client(response('read',{ content:EMAIL }),io)
  assert.equal(io.incoming.at(-1).result.content,contact)
  await rpcBridge.server(response(1,{ stopReason:'end_turn' }),io)
  const chunks = io.outgoing.filter(m => m.method === 'session/update')
  assert.deepEqual(chunks.map(m => [m.params.sessionId,m.params.update.content.text]),[['B',contact],['A',EMAIL]])
  await chunk('A',contact)
  assert.equal(io.outgoing.at(-1).params.update.content.text,contact)
  await ask(3,'C',EMAIL)
  await rpcBridge.client(rpc(undefined,'session/cancel',{ sessionId:'C' }),io)
  await chunk('C',contact)
  assert.equal(io.outgoing.at(-1).params.update.content.text,contact)
  id = 'changed'
  await ask(4,'new',EMAIL)
  assert.ok(io.outgoing.at(-1).error)
  assert.ok(!JSON.stringify(io.incoming).includes(EMAIL))
})

test('Bounded framing accepts split UTF-8, rejects a trailing frame, malformed input or duplicate shapes', async () => {
  const input = Buffer.from(JSON.stringify(rpc(1,'тест')) + '\n')
  const out = []
  for await (const m of messages(Readable.from([...input].map(v => Buffer.of(v))))) out.push(m)
  assert.equal(out[0].method,'тест')
  for (const data of ['.', '[]\n','{"jsonrpc":"2.0","id":1,"result":1,"error":2}\n','x'.repeat(70)]) {
    await assert.rejects(async () => {
      for await (const _ of messages(Readable.from([Buffer.from(data)]),64)) assert.fail('invalid frame accepted')
    })
  }
})

test('Real stdio process delegates to an MCP peer without propagating API key or stderr', async t => {
  const dir = await directory(t)
  const { server } = await mock(t)
  const env = { ...process.env, HOME:dir,KAPONIR_CONNECT_HOME:join(dir,'profile'),KAPONIR_CONNECT_KEY:KEY }
  const run = async (args, lines = []) => {
    const child = spawn(process.execPath,[cli,...args],{ env })
    let out = '', err = ''
    child.stdout.on('data', b => { out += b })
    child.stderr.on('data', b => { err += b })
    child.stdin.end(lines.map(m => JSON.stringify(m) + '\n').join(''))
    assert.equal((await once(child,'close'))[0],0,err)
    return { out,err }
  }
  await run(['setup','--server',server,'--env','--yes'])
  const fixture = join(dir,'upstream.mjs')
  await writeFile(fixture, `
import {createInterface} from 'node:readline'
if (process.env.KAPONIR_CONNECT_KEY) process.exit(3)
for await (const line of createInterface({input:process.stdin})) {
  const {id}=JSON.parse(line)
  console.error("${EMAIL}")
  console.log(JSON.stringify({jsonrpc:"2.0",id,result:{content:[{type:"text",text:"${EMAIL}"}]}}))
}
`)
  const result = await run(['mcp','--',process.execPath,fixture],[call('read',{})])
  assert.equal(JSON.parse(result.out).result.content[0].text,contact)
  assert.equal(result.err,'')
})

test('ACP checks the whole output line, including delayed links, fences, metadata and revocation', async () => {
  const p = protect()
  await p.mask(EMAIL, { display:true })
  for (const line of ['[' + contact + '](https://example.org)', '`' + contact + '`',
    '    some ' + contact, contact + ' https://example.org', contact + '9']) {
    const view = viewer(p)
    let result = ''
    for (const ch of line) result += await view(ch)
    result += await view('',true)
    assert.equal(result,line)
  }
  const revoked = viewer(p, async () => { throw Error() })
  assert.equal(await revoked(contact,true), contact)
  const io = peers()
  const handler = bridge(async () => ({ config:{display:true,id:'one'}, session:async () => p }))
  await handler.client(rpc(1,'session/new'),io)
  await handler.server(response(1,{ sessionId:'s' }),io)
  await handler.client(rpc(2,'session/prompt',{sessionId:'s',prompt:[{type:'text',text:EMAIL}]}),io)
  for (const update of [{ sessionUpdate:'agent_message_chunk',content:{type:'text',text:contact} },
    {sessionUpdate:'usage_update',used:42}]) {
    await handler.server(rpc(undefined,'session/update',{sessionId:'s',update}),io)
  }
  await handler.server(response(2,{stopReason:'end_turn'}),io)
  assert.equal(io.outgoing.at(-2).params.update.content.text,EMAIL)
})

test('ACP refuses foreign history, load and prompt on unknown sessions and filters listing',async () => {
  const io = peers()
  const registry = { has:async (_,id) => id === 'ours' }
  const handler = bridge(async () => ({ config:{ id:'one' }, session:async () => protect() }),registry)
  await handler.client(rpc(1,'session/load',{sessionId:'foreign'}),io)
  await handler.client(rpc(2,'session/prompt',{sessionId:'ours',prompt:[{type:'text',text:EMAIL}]}),io)
  assert.equal(io.incoming.length,0)
  await handler.client(rpc(3,'session/list'),io)
  await handler.server(response(3,{sessions:[{sessionId:'ours'},{sessionId:'foreign',title:EMAIL}]}),io)
  assert.deepEqual(io.outgoing.at(-1).result.sessions,[{sessionId:'ours'}])
  await handler.client(rpc(4,'session/load',{sessionId:'ours'}),io)
  await handler.server(response(4,{}),io)
  await handler.client(rpc(5,'session/prompt',{sessionId:'ours',prompt:[{type:'text',text:EMAIL}]}),io)
  assert.equal(io.incoming.at(-1).params.prompt[0].text,contact)
})
