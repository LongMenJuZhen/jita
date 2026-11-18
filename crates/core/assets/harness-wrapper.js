'use strict';
// 容器内 git / gh 的薄包装（文档 02「怎么拦住外部操作」）。
//
// 镜像里把本脚本安装成 /harness/bin/git 与 /harness/bin/gh，并让 PATH 优先
// 指向 /harness/bin。遇到 push / 建 PR / 发评论 / 调用 API 这类外部子命令时，
// 先经 unix socket 问 harnessd 的 SideEffectGate：
//   begin（校验租约 + 写意图记录）→ 执行真实命令 → complete（写完成记录）
//
// 环境变量：
//   HARNESS_GATE_SOCK     unix socket 路径（/harness/gate.sock）
//   HARNESS_LEASE_EPOCH   当前 driver 的 epoch
//   HARNESS_WRAP_AS       git | gh（测试时覆盖 argv[1] 的 basename）
//   HARNESS_REAL_GIT / HARNESS_REAL_GH   真实二进制路径
// 内部子命令（git status / add / commit 等）直接透传，不进闸门。

const net = require('net');
const { spawnSync } = require('child_process');
const crypto = require('crypto');
const path = require('path');

const as = process.env.HARNESS_WRAP_AS || path.basename(process.argv[1] || 'git');
const args = process.argv.slice(2);
const sock = process.env.HARNESS_GATE_SOCK;
const epoch = Number(process.env.HARNESS_LEASE_EPOCH || '0');
const real =
  process.env['HARNESS_REAL_' + as.toUpperCase()] || '/usr/bin/' + as;

function isExternal(name, argv) {
  const [a, b] = argv;
  if (name === 'git') return a === 'push';
  if (name === 'gh') {
    return (
      (a === 'pr' && (b === 'create' || b === 'comment')) ||
      (a === 'issue' && b === 'comment') ||
      a === 'api'
    );
  }
  return false;
}

function idempotencyKey(name, argv) {
  if (name === 'git' && argv[0] === 'push') {
    // push 的幂等键 = HEAD commit + 目标 ref：远端查提交是否在分支上即可核对
    const head = spawnSync(real, ['rev-parse', 'HEAD'], { encoding: 'utf8' });
    const sha = (head.stdout || '').trim();
    return 'push:' + sha + ':' + argv.slice(1).join(' ');
  }
  // 评论/API 用隐藏幂等键：命令内容的哈希（文档 02「评论里带隐藏的幂等键」）
  return (
    name +
    ':' +
    crypto.createHash('sha256').update(argv.join('\0')).digest('hex').slice(0, 16)
  );
}

function request(payload) {
  return new Promise((resolve, reject) => {
    const stream = net.createConnection(sock);
    let buffer = '';
    let done = false;
    stream.on('connect', () => stream.write(JSON.stringify(payload) + '\n'));
    stream.on('data', (chunk) => {
      buffer += chunk.toString();
      if (!done && buffer.includes('\n')) {
        done = true;
        stream.end();
        try {
          resolve(JSON.parse(buffer.split('\n')[0]));
        } catch (e) {
          reject(e);
        }
      }
    });
    stream.on('error', reject);
  });
}

(async () => {
  if (!sock || !isExternal(as, args)) {
    // 内部操作：直接透传，不写意图/完成记录
    const r = spawnSync(real, args, { stdio: 'inherit' });
    process.exit(r.status === null ? 1 : r.status);
  }

  const key = idempotencyKey(as, args);
  const command = [as, ...args].join(' ');
  // push / 建 PR 可核对；发消息、第三方 API、浏览器点击不可核对
  const verifiable = as === 'git' || (args[0] === 'pr' && args[1] === 'create');
  const cls = verifiable ? 'external_verifiable' : 'external_unverifiable';

  let reply;
  try {
    reply = await request({
      op: 'begin',
      intent_key: key,
      command,
      class: cls,
      idempotency_key: key,
      lease_epoch: epoch,
    });
  } catch (e) {
    console.error('[harness] 无法连接 gate:', String(e));
    process.exit(1);
  }
  if (!reply.ok) {
    console.error('[harness] gate 拒绝:', reply.error);
    process.exit(1);
  }

  // 真实外部命令在这里执行（远端副作用发生）
  const result = spawnSync(real, args, { stdio: 'inherit' });
  if (result.status === 0) {
    try {
      await request({ op: 'complete', intent_key: key, result: { exit_code: 0 } });
    } catch (e) {
      console.error('[harness] 写完成记录失败:', String(e));
      process.exit(1);
    }
  }
  process.exit(result.status === null ? 1 : result.status);
})();
