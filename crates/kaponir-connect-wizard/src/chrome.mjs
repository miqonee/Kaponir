// Both editions serve this module with their own UI. The only input package is
// the same-origin, release-pinned Chromium ZIP. No handles leave the browser.
const MiB = 1024 * 1024;
const bundle = [
  'background.mjs', 'content.js', 'frame.css', 'frame.html', 'frame.mjs', 'guard.css',
  'icons/icon-128.png', 'icons/icon-16.png', 'icons/icon-24.png', 'icons/icon-32.png',
  'icons/icon-48.png', 'lib/core.mjs', 'lib/presence.mjs', 'managed.json',
  'manifest.json', 'options.css', 'options.html', 'options.mjs', 'sites.mjs',
];

function check(condition) {
  if (!condition) throw new Error('invalid_package');
}

async function bounded(stream, limit) {
  const chunks = [];
  let size = 0;
  const reader = stream.getReader();
  try {
    for (;;) {
      const {value, done} = await reader.read();
      if (done) break;
      size += value.length;
      check(size <= limit);
      chunks.push(value);
    }
  } finally {
    await reader.cancel().catch(() => {});
  }
  const bytes = new Uint8Array(size);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.length;
  }
  return bytes;
}

// Read only the deterministic format produced by connect/release/package.py.
// Verify SHA-256 before decoding anything. Paths always come from bundle,
// never from the archive. A new layout needs review or a manual download.
async function release({url, sha256, version}, signal) {
  check(/^\d{1,5}\.\d{1,5}\.\d{1,5}$/.test(version) && /^[a-f0-9]{64}$/.test(sha256));
  const res = await fetch(url, {
    mode: 'same-origin', credentials: 'same-origin', cache: 'no-store', redirect: 'error',
    referrerPolicy: 'no-referrer', signal: AbortSignal.any([signal, AbortSignal.timeout(30000)]),
  });
  check(res.ok && res.headers.get('content-type')?.split(';')[0] === 'application/zip');
  const bytes = await bounded(res.body, 4 * MiB);
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
  check(Array.from(digest, b => b.toString(16).padStart(2, '0')).join('') === sha256);

  const data = new DataView(bytes.buffer);
  const u16 = at => data.getUint16(at, true);
  const u32 = at => data.getUint32(at, true);
  const text = new TextDecoder('utf-8', {fatal: true});
  const end = bytes.length - 22;
  check(u32(end) === 0x06054b50 && u16(end + 10) === bundle.length);
  const index = u32(end + 16);
  const files = new Map();
  let at = 0, total = 0;
  for (const name of bundle) {
    check(u32(at) === 0x04034b50 && u16(at + 6) === 0 && u16(at + 8) === 8);
    const length = u32(at + 18), size = u32(at + 22);
    total += size;
    check(size > 0 && size <= 2 * MiB && total <= 8 * MiB);
    check(u16(at + 26) === name.length && u16(at + 28) === 0);
    at += 30;
    check(text.decode(bytes.subarray(at, at + name.length)) === name);
    at += name.length;
    check(at + length <= index);
    const compressed = new Blob([bytes.subarray(at, at + length)]);
    const file = await bounded(compressed.stream().pipeThrough(new DecompressionStream('deflate-raw')), size);
    check(file.length === size);
    files.set(name, file);
    at += length;
  }
  check(at === index && index + u32(end + 12) === end);
  const manifest = JSON.parse(text.decode(files.get('manifest.json')));
  check(manifest.name === 'Kaponir Connect' && manifest.version === version &&
    manifest.manifest_version === 3 && manifest.background?.service_worker === 'background.mjs');
  return files;
}

async function absent(parent, name, kind) {
  try {
    await parent[kind](name);
    return false;
  } catch (error) {
    if (error.name === 'NotFoundError') return true;
    throw error;
  }
}

async function matches(handle, bytes) {
  const file = await handle.getFile();
  if (file.size !== bytes.length) return false;
  const actual = new Uint8Array(await file.arrayBuffer());
  return actual.every((value, i) => value === bytes[i]);
}

// A previously prepared folder is read-only. Reuse it only on an exact
// match, including the absence of extra files. Never clean up user files.
async function sameFolder(dir, files, prefix = '') {
  let count = 0;
  for await (const [name, handle] of dir.entries()) {
    const path = prefix + name;
    if (handle.kind === 'directory' && (path === 'icons' || path === 'lib')) {
      if (!await sameFolder(handle, files, path + '/')) return false;
    } else if (handle.kind !== 'file' || !files.has(path) || !await matches(handle, files.get(path))) {
      return false;
    }
    count++;
  }
  return count === new Set(bundle.filter(p => p.startsWith(prefix)).map(p => p.slice(prefix.length).split('/')[0])).size;
}

async function save(parent, folder, files, signal, progress) {
  signal.throwIfAborted();
  if (parent.name === folder) return sameFolder(parent, files);
  const fresh = await absent(parent, folder, 'getDirectoryHandle');
  const dir = await parent.getDirectoryHandle(folder, {create: fresh});
  if (!fresh) return sameFolder(dir, files);
  for await (const _ of dir.keys()) return false;
  const dirs = new Map([['', dir]]);
  for (const sub of ['icons', 'lib']) dirs.set(sub, await dir.getDirectoryHandle(sub, {create: true}));

  let written = 0;
  async function write(path) {
    signal.throwIfAborted();
    const [leaf, sub = ''] = path.split('/').reverse();
    const target = dirs.get(sub);
    if (!await absent(target, leaf, 'getFileHandle')) return false;
    const file = await target.getFileHandle(leaf, {create: true});
    if ((await file.getFile()).size !== 0) return false;
    const writer = await file.createWritable({mode: 'exclusive'});
    try {
      await writer.write(files.get(path));
      signal.throwIfAborted();
      await writer.close();
    } catch (err) {
      await writer.abort().catch(() => {});
      throw err;
    }
    if (!await matches(file, files.get(path))) return false;
    progress(++written, bundle.length);
    return true;
  }

  // Chrome can spend several seconds checking each script on close. Bound
  // concurrency and wait for every pending write before releasing the lock.
  const paths = bundle.filter(p => p !== 'manifest.json');
  for (let i = 0; i < paths.length; i += 4) {
    const batch = await Promise.allSettled(paths.slice(i, i + 4).map(write));
    const failed = batch.find(result => result.status === 'rejected');
    if (failed) throw failed.reason;
    if (batch.some(result => !result.value)) return false;
  }
  // An incomplete preparation must not produce a loadable extension.
  return write('manifest.json');
}

// The host renders its own controls. Only start(), called by a user gesture,
// may open a picker. Neither a chat message nor following a link can write.
export function chromeSetup({locale, url, sha256, version}, update) {
  const t = (ru, en) => locale === 'ru' ? ru : en;
  const abort = new AbortController();
  const {signal} = abort;
  let busy = false, done = false;
  const show = (state, message) => {
    if (!signal.aborted) update({state, message, busy, done});
  };
  if (!window.isSecureContext || typeof window.showDirectoryPicker !== 'function' ||
      !window.DecompressionStream || !crypto.subtle || !navigator.locks) {
    show('unsupported', t('Откройте эту страницу в настольном Chrome по HTTPS или на localhost. Можно также скачать ZIP ниже.',
      'Open this page in desktop Chrome over HTTPS or on localhost. You can also download the ZIP below.'));
    return;
  }
  const folder = 'Kaponir-Connect-' + version;
  show('idle', t('Выберите, где хранить расширение. Connect проверит SHA-256 и создаст папку ' + folder + '.',
    'Choose where to keep the extension. Connect will verify SHA-256 and create the ' + folder + ' folder.'));
  return {
    close() { abort.abort(); },
    async start() {
      if (busy || done || signal.aborted) return;
      busy = true;
      show('picking', t('Выберите место для папки расширения.', 'Choose a location for the extension folder.'));
      let parent, files;
      try {
        parent = await window.showDirectoryPicker({id: 'kaponir-connect', mode: 'readwrite'});
        signal.throwIfAborted();
        show('checking', t('Скачиваем и проверяем пакет…', 'Downloading and verifying the package…'));
        files = await release({url, sha256, version}, signal);
        const progress = (n, count) => show('writing', t(
          'Chrome проверяет файлы. Готово ' + n + ' из ' + count + '. Оставьте вкладку открытой.',
          'Chrome is checking files. ' + n + ' of ' + count + ' ready. Keep this tab open.'));
        progress(0, bundle.length);
        done = await navigator.locks.request('kaponir-connect-chrome', {signal},
          () => save(parent, folder, files, signal, progress));
        busy = false;
        if (!done) {
          show('conflict', t('Файлы отличаются или папка неполная. Выберите другое место. Существующие файлы сохранены.',
            'The folder is incomplete or differs from this release. Choose another location. Existing files were kept.'));
        } else {
          show('ready', t('Папка ' + folder + ' готова. В chrome://extensions включите режим разработчика, нажмите «Загрузить распакованное расширение» и выберите эту папку.',
            'The ' + folder + ' folder is ready. In chrome://extensions enable Developer mode, click “Load unpacked” and select this folder.'));
        }
      } catch (err) {
        busy = false;
        if (!parent && err.name === 'AbortError') {
          show('cancelled', t('Выбор отменён. Файлы не изменились.', 'Cancelled. No files changed.'));
        } else if (parent && !files) {
          show('failed', t('Не удалось получить или проверить пакет. Файлы не записаны. Обновите страницу и проверьте доступ.',
            'Could not download or verify the package. No files written. Refresh the page and check access.'));
        } else {
          show('failed', t('Не удалось подготовить папку. Проверьте разрешение на запись или воспользуйтесь ZIP ниже.',
            'Could not prepare the folder. Check write permission or use the ZIP below.'));
        }
      }
    },
  };
}
