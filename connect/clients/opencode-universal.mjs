// The 1.x loader invokes .server and 2.x invokes .setup. Both versions look for
// user plugins in the same directory. Do not launch a client to guess its version.
import server from './opencode.mjs'
import current from './opencode2.mjs'
export default { ...current, server }
