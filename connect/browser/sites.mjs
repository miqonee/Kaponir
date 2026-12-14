export const sites = [
  { id: 'chatgpt', name: 'ChatGPT', origin: 'https://chatgpt.com' },
  { id: 'claude', name: 'Claude', origin: 'https://claude.ai' },
  { id: 'deepseek', name: 'DeepSeek', origin: 'https://chat.deepseek.com' },
  { id: 'qwen', name: 'Qwen', origin: 'https://chat.qwen.ai' },
  { id: 'gemini', name: 'Gemini', origin: 'https://gemini.google.com' }
]
export const firefoxId = 'connect@kaponir.community'
export const nativeName = 'org.kaponir.connect'
export const siteFor = url => {
  try { return sites.find(s => s.origin === new URL(url).origin) } catch { return undefined }
}

export function match(url) {
  const parsed = new URL(url)
  return parsed.protocol + '//' + parsed.hostname + '/*'
}

// Managed settings are optional, but a malformed restriction must not turn
// into an unrestricted connection (for example, a substring match on Sites).
export function validPolicy(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false
  return (!Object.hasOwn(value, 'Server') || typeof value.Server === 'string' && value.Server.length > 0) &&
    (!Object.hasOwn(value, 'NativeOnly') || typeof value.NativeOnly === 'boolean') &&
    (!Object.hasOwn(value, 'Sites') || Array.isArray(value.Sites) &&
      value.Sites.every(id => sites.some(site => site.id === id)))
}
