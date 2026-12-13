import { check } from './core.mjs'

export async function read(stream, limit = 1024 * 1024) {
  let size = 0
  const data = []
  for await (const chunk of stream) {
    size += chunk.length
    check(size <= limit, 'size_limit')
    data.push(chunk)
  }
  return new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(data))
}
