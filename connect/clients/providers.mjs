import { check, Closed, isObject, protectData } from '../lib/core.mjs'

// Match an explicitly configured model API base, including the optional pinned
// direct-provider prefix. A provider called "kaponir" alone is not evidence.
export function gatewayBase(server, value) {
  if (!value || typeof value !== 'string') return false
  try {
    const url = new URL(value)
    const base = new URL(server)
    const path = base.pathname.replace(/\/$/, '')
    return url.origin === base.origin && !url.username && !url.password && !url.hash && !url.search &&
      url.pathname.startsWith(path + '/') &&
      /^\/(?:p\/[A-Za-z0-9_-]+\/)?(?:v1\/?)?$/.test(url.pathname.slice(path.length))
  } catch { return false }
}

// Limit deduplication to one dispatch. Never cache a successful policy decision
// across edits, key revocation, reconfiguration or retries.
export function memoize(mask) {
  const cache = new Map()
  return value => {
    if (!cache.has(value)) cache.set(value, mask(value))
    return cache.get(value)
  }
}

async function argumentsText(text, mask) {
  if (!text) return text
  try {
    const value = JSON.parse(text)
    return JSON.stringify(await protectData(value, mask))
  } catch (err) {
    if (!(err instanceof SyntaxError)) throw err
    return mask(text)
  }
}

// Tool schemas often contain examples or defaults from a project. Check each
// declaration as a single bounded field. Only prose may be rewritten. A change
// to parameter names, defaults or identifiers could make the tool unsafe to call.
async function declaration(tool, mask) {
  check(isObject(tool) && tool.type !== 'mcp' && !('authorization' in tool || 'headers' in tool),
    'unsupported_tool')
  const original = JSON.stringify(tool)
  const safe = await mask(original)
  if (safe === original) return tool
  const result = JSON.parse(safe)
  function compatible(before, after, key, depth) {
    check(depth <= 32, 'structure_limit')
    if (before === after) return
    if (typeof before === 'string' && typeof after === 'string') {
      check(['description','title'].includes(key), 'sensitive_schema')
      return
    }
    check((Array.isArray(before) && Array.isArray(after) || isObject(before) && isObject(after)) &&
      Object.keys(before).length === Object.keys(after).length, 'sensitive_schema')
    for (const name of Object.keys(before)) {
      check(Object.hasOwn(after, name), 'sensitive_schema')
      compatible(before[name], after[name], name, depth + 1)
    }
  }
  compatible(tool, result, '', 0)
  return result
}

export async function verifySegments(parts, mask) {
  if (parts.length < 2) return
  const text = parts.join('')
  check(await mask(text) === text, 'split_field')
}

async function blocks(value, mask) {
  if (typeof value === 'string') return mask(value)
  check(Array.isArray(value), 'unsupported_content')
  // Merge adjacent text blocks only for checking split secrets. Fail instead
  // of changing the relationship between annotations, signatures and tool calls.
  const previous = []
  for (const item of value) {
    check(isObject(item) && !['image_url', 'inlineData', 'fileData', 'file_data', 'audio', 'source',
      'data', 'attachments', 'metadata'].some(k => k in item), 'unsupported_content')
    if (['text','input_text','output_text','reasoning','reasoning_text','thinking'].includes(item.type) ||
        (item.type === undefined && typeof item.text === 'string')) {
      const key = item.type === 'thinking' ? 'thinking' : 'text'
      check(!('content' in item || 'functionCall' in item || 'functionResponse' in item ||
        'input' in item || (key === 'thinking' ? 'text' : 'thinking') in item), 'ambiguous_input')
      const safe = await mask(item[key])
      if ((item.signature || item.thoughtSignature) && safe !== item[key]) throw new Closed('signed_content')
      if (safe) previous.push(safe)
      item[key] = safe
      continue
    }
    await verifySegments(previous, mask)
    previous.length = 0
    check(!('text' in item || 'thinking' in item) &&
      [item.type === 'tool_result', item.type === 'tool_use', !!item.functionResponse, !!item.functionCall].filter(Boolean).length === 1,
    'ambiguous_input')
    if (item.type === 'tool_result') item.content = await blocks(item.content, mask)
    else if (item.type === 'tool_use') item.input = await protectData(item.input, mask)
    else if (item.functionResponse) item.functionResponse.response = await protectData(item.functionResponse.response, mask)
    else if (item.functionCall) item.functionCall.args = await protectData(item.functionCall.args, mask)
    else throw new Closed('unsupported_content')
  }
  await verifySegments(previous, mask)
  return value
}

// OpenCode 2 dispatches both primary and auxiliary calls here after model
// selection. Headers, credentials, endpoint and provider-specific IDs stay local.
export async function wire(body, protect) {
  const mask = memoize(protect)
  check(isObject(body), 'invalid_request')
  check(!body.prompt && !body.files && !body.audio, 'unsupported_content')
  if (body.type === 'response.create' && body.response) {
    check(Object.keys(body).every(k => ['type','response','event_id','generate'].includes(k)), 'ambiguous_input')
    await wire(body.response, mask)
    return body
  }
  check(['messages','input','contents'].filter(field => field in body).length === 1, 'ambiguous_input')
  const input = body.messages ?? body.input ?? body.contents
  check(typeof input === 'string' || Array.isArray(input), 'unsupported_protocol')
  if (typeof input === 'string') {
    check(body.input === input, 'unsupported_protocol')
    body.input = await mask(input)
  }
  else for (const message of input) {
    check(isObject(message), 'unsupported_content')
    check(!message.metadata && !message.audio && !message.attachments && !message.images &&
      !(message.content != null && message.parts) && !message.file_data && !message.image_url, 'unsupported_content')
    if (message.name) check(await mask(message.name) === message.name, 'sensitive_identifier')
    if (['function_call_output', 'function_call'].includes(message.type)) {
      const output = message.type === 'function_call_output'
      const field = output ? 'output' : 'arguments'
      check(field in message && Object.keys(message).every(k =>
        ['type','id','call_id','name','status','namespace',field].includes(k)), 'ambiguous_input')
      if (output) message.output = await blocks(message.output, mask)
      else message.arguments = await argumentsText(message.arguments, mask)
    } else if (message.type === 'reasoning') {
      check(!message.parts && !message.tool_calls && !message.text, 'ambiguous_input')
      if (message.content) message.content = await blocks(message.content, mask)
      if (message.summary) {
        const parts = []
        for (const part of message.summary) {
          check(isObject(part) && typeof part.text === 'string', 'unsupported_content')
          part.text = await mask(part.text)
          parts.push(part.text)
        }
        await verifySegments(parts, mask)
      }
    } else {
      check(!('output' in message || 'arguments' in message || 'text' in message || 'function_call' in message),
        'ambiguous_input')
      if (message.parts) message.parts = await blocks(message.parts, mask)
      else if (message.content != null) message.content = await blocks(message.content, mask)
      else check(Array.isArray(message.tool_calls), 'unsupported_content')
      if (message.tool_calls) {
        for (const tool of message.tool_calls) {
          check(tool.type === 'function', 'unsupported_content')
          tool.function.arguments = await argumentsText(tool.function.arguments, mask)
        }
      }
      for (const key of ['reasoning_content','reasoning','refusal']) {
        if (message[key]) message[key] = await mask(message[key])
      }
    }
  }
  if (body.metadata) body.metadata = await protectData(body.metadata, mask)
  if (body.user) body.user = await mask(body.user)
  if (body.system) body.system = await blocks(body.system, mask)
  if (body.instructions) body.instructions = await mask(body.instructions)
  if (body.systemInstruction) body.systemInstruction.parts = await blocks(body.systemInstruction.parts, mask)
  if (body.tools) {
    check(Array.isArray(body.tools) && body.tools.length <= 256, 'unsupported_tool')
    for (const [index, tool] of body.tools.entries()) body.tools[index] = await declaration(tool, mask)
  }
  if (body.response_format) body.response_format = await declaration(body.response_format, mask)
  if (body.text?.format) body.text.format = await declaration(body.text.format, mask)
  return body
}
