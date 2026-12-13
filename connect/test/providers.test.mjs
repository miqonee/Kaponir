import test from 'node:test'
import assert from 'node:assert/strict'
import { wire, gatewayBase } from '../clients/providers.mjs'
import { httpRequest, wsSend } from '../clients/opencode2.mjs'
import openCode from '../clients/opencode-universal.mjs'
import { protect, SESSION, EMAIL, PASS, contact } from './fixtures.mjs'

const server = 'https://gateway.example.org'
const profile = async () => ({ server })
const connect = async () => ({ session: async () => protect() })
const fail = async () => { throw Error('not available') }
const event = url => ({
  sessionID: SESSION,
  request: new Request(url, {
    method: 'POST', headers: { Authorization: 'Bearer provider', 'Content-Type': 'application/json' },
    body: JSON.stringify({ messages: [{ role: 'user', content: EMAIL }] })
  })
})

test('OpenCode loader supports both named APIs and selects each call by the exact route', async () => {
  assert.equal(typeof openCode.server, 'function')
  const hooks = new Map()
  await openCode.setup({ session: { hook: (name, fn) => hooks.set(name,fn) } })
  assert.equal(hooks.size, 2)
  for (const path of ['/v1','/p/office/v1/','']) assert.ok(gatewayBase(server, server + path))
  for (const url of [server + '.invalid/v1',server + '/v1/other',server + '/v1?out', 'https://user@gateway.example.org']) {
    assert.ok(!gatewayBase(server, url))
  }
  const first = event(server + '/p/private/v1/chat/completions')
  assert.equal(await httpRequest(first, profile, fail), 'gateway')
  const provider = event('https://provider.example.org/v1/responses')
  assert.equal(await httpRequest(provider, profile, connect), 'plugin')
  assert.equal(provider.request.headers.get('authorization'),'Bearer provider')
  assert.equal(provider.request.redirect,'error')
  assert.equal((await provider.request.json()).messages[0].content,contact)
  for (const [read, service] of [[fail, fail],[profile,fail]]) {
    const denied = event('https://provider.example.org/v1/responses')
    assert.equal(await httpRequest(denied, read, service), 'blocked')
    assert.equal(denied.response.status,403)
    assert.ok(!(await denied.response.text()).includes(EMAIL))
  }
})

test('System, history, function arguments, tool output, metadata and auxiliary prompts are protected', async () => {
  const message = { instructions: EMAIL, metadata: { source:EMAIL }, input:[
    { role:'user', content:[{ type:'input_text', text:EMAIL }] },
    { type:'function_call', arguments:JSON.stringify({password:PASS}) },
    { type:'function_call_output', output:EMAIL }
  ] }
  const p = protect()
  const envelope = { type:'response.create', response:message }
  const packet = { frame:JSON.stringify(envelope),sessionID:SESSION }
  await wsSend(packet,connect)
  assert.equal(JSON.parse(packet.frame).type, envelope.type)
  assert.ok(packet.frame.includes(contact) && !packet.frame.includes(EMAIL) && !packet.frame.includes(PASS))
  await assert.rejects(wsSend(packet,fail))
  assert.equal(packet.frame,'{}')
  const gemini = { contents: [{ parts: [{ text:EMAIL }, { functionResponse:{ response:{ text:EMAIL } } }] }],
    systemInstruction:{ parts:[{ text:EMAIL }] } }
  assert.ok(!JSON.stringify(await wire(gemini,p.mask)).includes(EMAIL))
  const claude = { system:EMAIL, messages: [{ role:'user',
    content:[{ type:'tool_result',content:EMAIL }, { type:'tool_use',input:{ token:PASS } }] }] }
  assert.ok(!JSON.stringify(await wire(claude,p.mask)).includes(EMAIL))
  for (const body of [
    { messages:[], input:EMAIL },{ messages:EMAIL },{ input:EMAIL, prompt:EMAIL },
    { messages:[{ content:[{ type:'image_url',image_url:{url:EMAIL} }] }] },
    { messages:[{ content:[{ type:'thinking',thinking:EMAIL,signature:'signed' }] }] },
    { messages:[{ content:['ira','@example','.org'].map(text=>({type:'text',text})) }] }
  ]) await assert.rejects(wire(body,p.mask))
})

test('Nested schema descriptions may be masked without silently changing a tool contract', async () => {
  const p = protect()
  const schema = { type: 'object', properties: { label: { type: 'string', description: EMAIL } } }
  const data = await wire({
    messages: [{ role: 'user', content: 'Help' }],
    tools: [{ type: 'function', function: { name: 'demo', description: EMAIL, parameters: schema } }],
    response_format: { type: 'json_schema', json_schema: { name: 'test', schema } },
    text: { format: { type: 'json_schema', name: 'out', schema } }
  }, p.mask)
  assert.ok(!JSON.stringify(data).includes(EMAIL))
  assert.equal(data.tools[0].function.parameters.properties.label.description, contact)
  assert.equal(data.tools[0].function.name, 'demo')
  assert.equal(data.text.format.schema.properties.label.type, 'string')
  for (const tool of [
    { type: 'function', name: EMAIL }, { type: 'function', parameters: { default: EMAIL } },
    { type: 'function', parameters: { properties: { [EMAIL]: { type: 'string' } } } },
    { type: 'mcp', authorization: 'never-forward' }
  ]) await assert.rejects(wire({ messages: [], tools: [tool] }, p.mask))
})

test('Reject mixed payloads and validate a complete run of text segments', async () => {
  const p = protect()
  for (const body of [
    { input: [{ type: 'function_call_output', output: 'ok', content: EMAIL }] },
    { input: [{ type: 'function_call', arguments: '{}', output: EMAIL }] },
    { type: 'response.create', instructions: EMAIL, response: { input: 'ok' } },
    { messages: [{ content: 'Help', text: EMAIL }] },
    { contents: [{ parts: [{ text: 'ok', inlineData: { data: EMAIL } }] }] },
    { contents: [{ parts: [{ text: 'ok', functionCall: { args: { text: EMAIL } } }] }] },
    { input: [{ type: 'reasoning', summary: [{ text: 'ira' }, { text: '@example.org' }] }] }
  ]) await assert.rejects(wire(body, p.mask))
  const reasoning = { input: [{ type: 'reasoning', content: [{ type: 'reasoning_text', text: EMAIL }] }] }
  assert.equal((await wire(reasoning, p.mask)).input[0].content[0].text, contact)
})
