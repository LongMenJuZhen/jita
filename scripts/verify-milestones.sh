#!/usr/bin/env bash
# docs/07 各里程碑验收门槛 → 可自动运行的测试命令。
#
#   ./scripts/verify-milestones.sh list     列出门槛与命令
#   ./scripts/verify-milestones.sh m3      只跑 M3 门槛
#   ./scripts/verify-milestones.sh all     依次跑全部门槛
#
# 门槛按测试函数名前缀分组（m0_ / m1_ / …，文档 11 阶段 6）：
# `cargo test --workspace <前缀>` 过滤，不再硬编码测试文件名，
# 测试挪动位置不需要改这里。需要 root / user+net namespace 的测试
# 在无权限时会打印 skip 原因（而不是悄悄通过）。
# `cargo test --workspace` 是全量并集。
set -euo pipefail
cd "$(dirname "$0")/.."

declare -A GATE=(
  # M0 含两个真实模型（Ollama qwen3.5:0.8b）门槛：并发会抢同一个本地模型，
  # 小模型偶发不产生 tool_call → 偶发 FAILED。串行消除该 flaky（验收证据可靠）。
  [M0]="cargo test --workspace m0_ -- --nocapture --test-threads=1"
  [M1]="cargo test --workspace m1_ -- --nocapture"
  [M2]="cargo test --workspace m2_ -- --nocapture"
  [M3]="cargo test --workspace m3_ -- --nocapture"
  [M4]="cargo test --workspace m4_ -- --nocapture"
  [M5]="cargo test --workspace m5_ -- --nocapture"
)

declare -A DESC=(
  [M0]="随机 kill -9 100 次不重复执行/不丢已提交记录；本地小模型(Ollama qwen3.5)跑通一个简单任务；凭据配置闭环（UI 保存 → 无环境变量真实调用）"
  [M1]="随机 kill 100 次会话/工作区/浏览器登录状态一致；不配置 Cloudflare + 断网（netns）仍可用（内置本地仲裁、epoch）"
  [M2]="热备在每个 seq 上与 driver 逐字节一致、断线重连追平、iroh QUIC 传输；端侧模型回归测试（MVP 后能力）"
  [M3]="断网 30 秒内 pc 接管、epoch+1、最多重做一次、旧 epoch 批次拒收、外部副作用不重复；两个真实 jita 节点经 iroh 接力（kill -9 后续跑、旧 driver 回来先追平再接手）"
  [M4]="未批准节点拿不到密钥、吊销后旧 DEK 失效、env.toml/digest/只读根/真实包安装"
  [M5]="原生 iced 窗口渲染（含「凭据」配置页）、客户端 iroh 直连指令去重、jita daemon 直连验收"
)

ORDER=(M0 M1 M2 M3 M4 M5)

if [[ "${1:-list}" == "list" ]]; then
  for g in "${ORDER[@]}"; do
    printf '%-3s %s\n     %s\n' "$g" "${DESC[$g]}" "${GATE[$g]}"
  done
  exit 0
fi

run_gate() {
  local g="$1"
  echo "===== $g: ${DESC[$g]} ====="
  echo "+ ${GATE[$g]}"
  bash -c "${GATE[$g]}"
}

if [[ "${1:-}" == "all" ]]; then
  for g in "${ORDER[@]}"; do run_gate "$g"; done
else
  g="${1:-}"
  g="${g^^}"   # m3 / M3 都接受
  if [[ -z "${GATE[$g]:-}" ]]; then
    echo "未知门槛: $g (可选 ${ORDER[*]} / all / list)" >&2
    exit 2
  fi
  run_gate "$g"
fi
