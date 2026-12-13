import { mkdtemp, rm } from 'node:fs/promises'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { once } from 'node:events'
import { createServer } from 'node:http'
import { protector } from '../lib/core.mjs'

export const EMAIL = 'ira@example.org'
export const PASS = 'Synthetic-Private-42!'
export const KEY = 'synthetic-fixture-only-' + crypto.randomUUID()
export const SESSION = 'synthetic-session'
export const contact = 'ANON_EMAIL_1'

export function maskReply({ text, session }) {
  const replacements = []
  const safe = text.replace(/[\w.+-]+@example\.org|Synthetic-Private-42!/g, (original, offset) => {
    const start = Buffer.byteLength(text.slice(0, offset))
    const secret = original === PASS
    const token = secret ? 'ANON_SECRET_1' : contact
    replacements.push({ original, token, start, end: start + Buffer.byteLength(original),
      kind: secret ? 'SECRET' : 'EMAIL', protected: secret })
    return token
  })
  return { text: safe, session, replacements, uncertain: 0, literals: 0 }
}

export const fixture = async (operation, body) => operation === 'anonymize' ? maskReply(body) :
  { text: body.text === contact ? EMAIL : PASS, restored: 1, unknown: [], denied: [] }
export const protect = (session = SESSION, receipts) => protector(fixture, session, KEY, receipts)

export async function directory(t) {
  const dir = await mkdtemp(join(tmpdir(), 'kpn-test-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  return dir
}

export async function mock(t) {
  const calls = []
  const server = createServer(async (req, res) => {
    const data = []
    for await (const chunk of req) data.push(chunk)
    if (req.headers.authorization !== 'Bearer ' + KEY) {
      res.writeHead(401).end()
      return
    }
    const body = JSON.parse(Buffer.concat(data).toString())
    calls.push(body)
    const result = await fixture(req.url.split('/').pop(), body)
    res.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(result))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => { server.close(); server.closeAllConnections() })
  return { server: 'http://127.0.0.1:' + server.address().port, calls }
}
