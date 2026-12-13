// Allow ACP history only for sessions that this profile created with this
// adapter. A file contains no model, arguments, path, session ID or messages.
// This cannot attest to changes made directly in the underlying client.
import { join } from 'node:path'
import { unlink } from 'node:fs/promises'
import { check, digest } from './core.mjs'
import { atomic, home, readPrivate } from './files.mjs'

export function sessionRegistry(program) {
  async function path(svc, id) {
    check(typeof id === 'string' && id.length > 0 && id.length <= 2048 && svc.identity, 'invalid_session')
    return join(home(), 'sessions', await digest(JSON.stringify([svc.identity, program, id])) + '.acp')
  }
  return {
    async add(svc, id) { await atomic(await path(svc, id), '1\n') },
    async has(svc, id) {
      try { return await readPrivate(await path(svc, id)) === '1\n' }
      catch { return false }
    },
    async remove(svc, id) {
      await unlink(await path(svc, id)).catch(err => { if (err.code !== 'ENOENT') throw err })
    }
  }
}
