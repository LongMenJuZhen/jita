'use strict';
// 容器内的 CDP 状态导出/导入工具（文档 03）。
// 这一层不要求 Rust：用容器里已有的 Node + 真实 Chromium CDP 协议。
//
//   node /harness/cdp-tool.js export --port 9222
//   node /harness/cdp-tool.js import --port 9222 --file /harness/browser-state.json
//   node /harness/cdp-tool.js screencast --port 9222 --file /harness/frame.png
//
// export 出来的登录状态包含 cookie、各 origin 的 localStorage 与 IndexedDB、
// 标签页 URL 列表，以及 screencast 可用性元数据；不复制 Chromium 用户目录
// （带锁的 SQLite/LevelDB 无法在运行中一致拷出）。
// IndexedDB 没有 CDP 导出 API，用页面内异步 JS 枚举并回写（awaitPromise）。

const fs = require('fs');
const crypto = require('crypto');

const [, , mode, ...rest] = process.argv;
const args = {};
for (let i = 0; i + 1 < rest.length; i += 2) {
  args[rest[i].replace(/^--/, '')] = rest[i + 1];
}
const port = Number(args.port || 9222);

async function get(path) {
  const res = await fetch(`http://127.0.0.1:${port}${path}`);
  if (!res.ok) throw new Error(`GET ${path} -> ${res.status}`);
  return res.json();
}

class CDP {
  constructor(ws) {
    this.ws = ws;
    this.n = 0;
    this.waiting = new Map();
    this.eventWaiters = [];
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(ev.data);
      // CDP 事件（无 id）：Page.screencastFrame 等
      if (msg.method) {
        this.eventWaiters = this.eventWaiters.filter((w) => {
          if (w.method !== msg.method) return true;
          w.resolve(msg.params || {});
          return false;
        });
      }
      if (!msg.id || !this.waiting.has(msg.id)) return;
      const { resolve, reject } = this.waiting.get(msg.id);
      this.waiting.delete(msg.id);
      if (msg.error) reject(new Error(`${msg.error.message}: ${JSON.stringify(msg.error)}`));
      else resolve(msg.result || {});
    });
  }
  static async connect(url) {
    const ws = new WebSocket(url);
    await new Promise((ok, err) => {
      ws.addEventListener('open', ok, { once: true });
      ws.addEventListener('error', err, { once: true });
    });
    return new CDP(ws);
  }
  call(method, params = {}) {
    const id = ++this.n;
    return new Promise((resolve, reject) => {
      this.waiting.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  /// 等待一个 CDP 事件（用于 Page.startScreencast 的帧）
  once(method, timeoutMs) {
    return new Promise((resolve, reject) => {
      const waiter = { method, resolve: () => {} };
      const timer = setTimeout(() => {
        this.eventWaiters = this.eventWaiters.filter((w) => w !== waiter);
        reject(new Error(`等待 CDP 事件 ${method} 超时`));
      }, timeoutMs);
      waiter.resolve = (params) => {
        clearTimeout(timer);
        resolve(params);
      };
      this.eventWaiters.push(waiter);
    });
  }
  close() {
    try { this.ws.close(); } catch (_) { /* ignore */ }
  }
}

async function browserSession() {
  const v = await get('/json/version');
  return CDP.connect(v.webSocketDebuggerUrl);
}

function originOf(url) {
  try { return new URL(url).origin; } catch (_) { return null; }
}

// IndexedDB 异步枚举：databases() → 逐个打开 → getAllKeys/getAll → 按 origin 分组
const IDB_EXPORT_EXPR = `(async () => {
  const out = {};
  try {
    const dbs = await indexedDB.databases();
    for (const d of dbs) {
      if (!d.name) continue;
      const db = await new Promise((res, rej) => {
        const r = indexedDB.open(d.name, d.version || 1);
        r.onsuccess = () => res(r.result);
        r.onerror = () => rej(r.error);
        r.onupgradeneeded = () => res(null);
      });
      if (!db) continue;
      const stores = {};
      for (const name of Array.from(db.objectStoreNames)) {
        const tx = db.transaction(name, 'readonly');
        const store = tx.objectStore(name);
        const keys = await new Promise((res, rej) => {
          const q = store.getAllKeys(); q.onsuccess = () => res(q.result); q.onerror = () => rej(q.error);
        });
        const vals = await new Promise((res, rej) => {
          const q = store.getAll(); q.onsuccess = () => res(q.result); q.onerror = () => rej(q.error);
        });
        stores[name] = vals.map((v, i) => [keys[i], v]);
      }
      out[d.name] = { version: db.version, stores };
      db.close();
    }
  } catch (_) {}
  return JSON.stringify(out);
})()`;

function idbImportExpr(data) {
  return `(async () => {
    for (const [name, info] of Object.entries(${JSON.stringify(data)})) {
      const db = await new Promise((res, rej) => {
        const r = indexedDB.open(name, info.version || 1);
        r.onupgradeneeded = () => {
          const d = r.result;
          for (const s of Object.keys(info.stores || {})) {
            if (!d.objectStoreNames.contains(s)) d.createObjectStore(s);
          }
        };
        r.onsuccess = () => res(r.result);
        r.onerror = () => rej(r.error);
      });
      for (const [storeName, entries] of Object.entries(info.stores || {})) {
        const tx = db.transaction(storeName, 'readwrite');
        const store = tx.objectStore(storeName);
        store.clear();
        for (const [k, v] of entries) store.put(v, k);
        await new Promise((res) => { tx.oncomplete = res; });
      }
      db.close();
    }
    return 'ok';
  })()`;
}

/// 取一帧 screencast，返回稳定的元数据（不含帧字节，保证状态 hash 稳定）
async function screencastMeta(target) {
  if (!target) return { available: false };
  const page = await CDP.connect(target.webSocketDebuggerUrl);
  try {
    await page.call('Page.enable');
    const waiter = page.once('Page.screencastFrame', 4000);
    await page.call('Page.startScreencast', { format: 'png', everyNthFrame: 1 });
    const frame = await waiter;
    await page.call('Page.screencastFrameAck', { sessionId: frame.sessionId });
    await page.call('Page.stopScreencast');
    const meta = frame.metadata || {};
    return {
      available: true,
      width: meta.deviceWidth || 0,
      height: meta.deviceHeight || 0,
    };
  } catch (_) {
    return { available: false };
  } finally {
    page.close();
  }
}

/// M5 画面串流：把真实 PNG 帧写到文件，返回字节数与 sha256
async function screencast(file) {
  const pages = await get('/json/list');
  const target = pages.find((p) => p.type === 'page' && p.webSocketDebuggerUrl &&
    (p.url || '').startsWith('http'));
  if (!target) throw new Error('没有可用于 screencast 的页面');
  const page = await CDP.connect(target.webSocketDebuggerUrl);
  await page.call('Page.enable');
  const waiter = page.once('Page.screencastFrame', 5000);
  await page.call('Page.startScreencast', { format: 'png', everyNthFrame: 1 });
  const frame = await waiter;
  await page.call('Page.screencastFrameAck', { sessionId: frame.sessionId });
  await page.call('Page.stopScreencast');
  page.close();
  const bytes = Buffer.from(frame.data, 'base64');
  fs.writeFileSync(file, bytes);
  process.stdout.write(JSON.stringify({
    ok: true,
    bytes: bytes.length,
    sha256: crypto.createHash('sha256').update(bytes).digest('hex'),
    png: bytes.slice(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10])),
  }));
}

async function exportState() {
  const browser = await browserSession();
  let cookies = [];
  try {
    cookies = (await browser.call('Storage.getCookies')).cookies || [];
  } catch (_) {
    cookies = (await browser.call('Network.getAllCookies')).cookies || [];
  }
  const pages = await get('/json/list');
  const targets = pages.filter((p) => p.type === 'page' && p.url && p.webSocketDebuggerUrl);
  const tabs = targets.map((t) => t.url);
  const storage = {};
  const indexeddb = {};
  for (const t of targets) {
    const origin = originOf(t.url);
    if (!origin || !t.url.startsWith('http')) continue;
    const page = await CDP.connect(t.webSocketDebuggerUrl);
    try {
      const r = await page.call('Runtime.evaluate', {
        expression:
          'JSON.stringify(Object.fromEntries(Object.keys(localStorage).map(k => [k, localStorage.getItem(k)])))',
        returnByValue: true,
      });
      const kv = JSON.parse((r.result && r.result.value) || '{}');
      if (Object.keys(kv).length) storage[origin] = kv;
    } catch (_) { /* 页面可能还没准备好 */ }
    try {
      const r = await page.call('Runtime.evaluate', {
        expression: IDB_EXPORT_EXPR,
        awaitPromise: true,
        returnByValue: true,
      });
      const dbs = JSON.parse((r.result && r.result.value) || '{}');
      if (Object.keys(dbs).length) indexeddb[origin] = dbs;
    } catch (_) { /* IndexedDB 不可用时跳过 */ }
    page.close();
  }
  const httpTarget = targets.find((t) => (t.url || '').startsWith('http'));
  const screencast = await screencastMeta(httpTarget);
  browser.close();

  // 规范排序，保证「内容没变 hash 就不变」（文档 03）
  const norm = {
    version: 1,
    cookies: cookies.slice().sort((a, b) =>
      JSON.stringify([a.name, a.domain, a.path]).localeCompare(
        JSON.stringify([b.name, b.domain, b.path]))),
    storage: Object.fromEntries(Object.entries(storage).sort(([a], [b]) => a.localeCompare(b))),
    indexeddb: Object.fromEntries(Object.entries(indexeddb).sort(([a], [b]) => a.localeCompare(b))),
    tabs: tabs.slice().sort(),
    screencast,
  };
  process.stdout.write(JSON.stringify(norm));
}

async function importState(file) {
  // `--file -` 从 stdin 读明文状态，避免解密后的凭据在磁盘上留副本。
  const raw = file === '-' ? fs.readFileSync(0, 'utf8') : fs.readFileSync(file, 'utf8');
  const state = JSON.parse(raw);
  const browser = await browserSession();
  if (state.cookies && state.cookies.length) {
    try {
      await browser.call('Storage.setCookies', { cookies: state.cookies });
    } catch (_) {
      for (const c of state.cookies) await browser.call('Network.setCookie', c);
    }
  }
  const existing = (await get('/json/list')).filter((p) => p.type === 'page').map((p) => p.url);
  for (const url of state.tabs || []) {
    if (!existing.includes(url)) await browser.call('Target.createTarget', { url });
  }
  // 等新标签页加载，再按 origin 写回 localStorage 与 IndexedDB
  await new Promise((r) => setTimeout(r, 500));
  const pages = await get('/json/list');
  for (const [origin, kv] of Object.entries(state.storage || {})) {
    const t = pages.find((p) => originOf(p.url) === origin);
    if (!t || !t.webSocketDebuggerUrl) continue;
    const page = await CDP.connect(t.webSocketDebuggerUrl);
    try {
      await page.call('Runtime.evaluate', {
        expression: `Object.entries(${JSON.stringify(kv)}).forEach(([k,v])=>localStorage.setItem(k,v))`,
      });
    } catch (_) { /* ignore */ }
    const dbs = (state.indexeddb || {})[origin];
    if (dbs && Object.keys(dbs).length) {
      try {
        await page.call('Runtime.evaluate', {
          expression: idbImportExpr(dbs),
          awaitPromise: true,
        });
      } catch (_) { /* ignore */ }
    }
    page.close();
  }
  browser.close();
  process.stdout.write(JSON.stringify({
    ok: true,
    cookies: (state.cookies || []).length,
    tabs: (state.tabs || []).length,
    storageOrigins: Object.keys(state.storage || {}).length,
    indexeddbOrigins: Object.keys(state.indexeddb || {}).length,
  }));
}

(async () => {
  try {
    if (mode === 'export') await exportState();
    else if (mode === 'import') await importState(args.file);
    else if (mode === 'screencast') await screencast(args.file);
    else throw new Error('usage: cdp-tool.js export|import|screencast --port N [--file F]');
  } catch (e) {
    console.error(String(e && e.stack ? e.stack : e));
    process.exit(1);
  }
})();
