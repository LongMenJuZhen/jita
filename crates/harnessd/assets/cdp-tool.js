'use strict';
// 容器内的 CDP 状态导出/导入工具（文档 03）。
// 这一层不要求 Rust：用容器里已有的 Node + 真实 Chromium CDP 协议。
//
//   node /harness/cdp-tool.js export --port 9222
//   node /harness/cdp-tool.js import --port 9222 --file /harness/browser-state.json
//
// 导出的是 cookie、各 origin 的 localStorage、标签页 URL 列表，
// 不复制 Chromium 用户目录（带锁的 SQLite/LevelDB 无法在运行中一致拷出）。

const fs = require('fs');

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
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(ev.data);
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
  close() {
    try { this.ws.close(); } catch (_) { /* ignore */ }
  }
}

async function browserSession() {
  const v = await get('/json/version');
  return CDP.connect(v.webSocketDebuggerUrl);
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
  for (const t of targets) {
    let origin;
    try { origin = new URL(t.url).origin; } catch (_) { continue; }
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
    page.close();
  }
  browser.close();
  // 规范排序，保证「内容没变 hash 就不变」（文档 03）
  const norm = {
    version: 1,
    cookies: cookies.slice().sort((a, b) =>
      JSON.stringify([a.name, a.domain, a.path]).localeCompare(
        JSON.stringify([b.name, b.domain, b.path]))),
    storage: Object.fromEntries(Object.entries(storage).sort(([a], [b]) => a.localeCompare(b))),
    tabs: tabs.slice().sort(),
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
  // 等新标签页加载，再按 origin 写回 localStorage
  await new Promise((r) => setTimeout(r, 400));
  const pages = await get('/json/list');
  for (const [origin, kv] of Object.entries(state.storage || {})) {
    const t = pages.find((p) => {
      try { return new URL(p.url).origin === origin; } catch (_) { return false; }
    });
    if (!t || !t.webSocketDebuggerUrl) continue;
    const page = await CDP.connect(t.webSocketDebuggerUrl);
    try {
      await page.call('Runtime.evaluate', {
        expression: `Object.entries(${JSON.stringify(kv)}).forEach(([k,v])=>localStorage.setItem(k,v))`,
      });
    } catch (_) { /* ignore */ }
    page.close();
  }
  browser.close();
  process.stdout.write(JSON.stringify({
    ok: true,
    cookies: (state.cookies || []).length,
    tabs: (state.tabs || []).length,
    storageOrigins: Object.keys(state.storage || {}).length,
  }));
}

(async () => {
  try {
    if (mode === 'export') await exportState();
    else if (mode === 'import') await importState(args.file);
    else throw new Error('usage: cdp-tool.js export|import --port N [--file F]');
  } catch (e) {
    console.error(String(e && e.stack ? e.stack : e));
    process.exit(1);
  }
})();
