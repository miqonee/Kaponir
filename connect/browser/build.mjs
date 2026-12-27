import { readFile, mkdir, writeFile } from 'node:fs/promises'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { resolve, join, dirname } from 'node:path'
import { root, json } from '../lib/files.mjs'
import { check } from '../lib/core.mjs'
import { match, sites, firefoxId } from './sites.mjs'

const families = ['chromium', 'firefox']
const source = fileURLToPath(new URL('./', import.meta.url))

export async function build(family) {
  check(families.includes(family), 'unknown_browser')
  const firefox = family === 'firefox'
  const { version } = JSON.parse(await readFile(join(root, 'package.json'), 'utf8'))
  const icons = Object.fromEntries([16, 24, 32, 48, 128].map(size => [size, `icons/icon-${size}.png`]))
  const manifest = {
    manifest_version: 3, name: 'Kaponir Connect', version,
    description: 'Защищённый текстовый ввод и локальный просмотр ответов в чатах с ИИ.',
    icons,
    action: { default_title: 'Настроить Kaponir Connect', default_icon: icons },
    options_ui: { page: 'options.html', open_in_tab: true },
    permissions: ['storage', 'scripting', 'nativeMessaging', 'alarms'],
    optional_host_permissions: ['https://*/*', 'http://127.0.0.1/*', 'http://localhost/*', 'http://[::1]/*'],
    web_accessible_resources: [{ resources: ['frame.html'], matches: sites.map(s => match(s.origin)) }],
    content_security_policy: {
      extension_pages: "script-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'"
    },
    ...(firefox ? {
      browser_specific_settings: { gecko: {
        id: firefoxId, strict_min_version: '140.0',
        data_collection_permissions: { required: ['websiteContent', 'personalCommunications',
          'personallyIdentifyingInfo', 'authenticationInfo', 'browsingActivity'] }
      } },
      background: { scripts: ['background.mjs'], type: 'module' }
    } : {
      minimum_chrome_version: '120',
      storage: { managed_schema: 'managed.json' },
      background: { service_worker: 'background.mjs', type: 'module' }
    })
  }
  const files = new Map([['manifest.json', json(manifest)]])
  for (const name of ['background.mjs', 'frame.html', 'frame.mjs', 'frame.css', 'options.html',
    'options.mjs', 'options.css', 'sites.mjs', 'content.js', 'guard.css', 'managed.json']) {
    files.set(name, await readFile(join(source, name), 'utf8'))
  }
  for (const name of ['lib/core.mjs', 'lib/presence.mjs']) {
    files.set(name, await readFile(join(root, name), 'utf8'))
  }
  for (const name of Object.values(icons)) files.set(name, await readFile(join(source, name)))
  return files
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const dir = resolve(process.argv[2] || join(root, 'dist'))
  for (const family of families) {
    for (const [file, data] of await build(family)) {
      const output = join(dir, family, file)
      await mkdir(dirname(output), { recursive: true })
      await writeFile(output, data)
    }
    console.log(join(dir, family))
  }
}
