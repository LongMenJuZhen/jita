#!/usr/bin/env bash
# docs/07 各里程碑验收门槛 → 可自动运行的测试命令。
#
#   ./scripts/verify-milestones.sh list     列出门槛与命令
#   ./scripts/verify-milestones.sh m3      只跑 M3 门槛
#   ./scripts/verify-milestones.sh all     依次跑全部门槛
#
# 每项都是真实跑测试，不是静态清单；`cargo test --workspace` 是并集。
# 新设计（PR #4）：MVP 只有 M0-M5 六步；统一模型服务/显存调度/按任务路由
# 属于「MVP 之后」，其已有代码的回归测试并入 M2，不再单列 M6 门槛。
# crates/core 与 crates/svc-session 分层后，框架核心的单元测试由 harness-core 跑。
set -euo pipefail
cd "$(dirname "$0")/.."

declare -A GATE=(
  [M0]="cargo test -p harnessd --test failover -- --nocapture ; cargo test -p harnessd --test gdk_failover -- --nocapture ; cargo test -p harnessd --test local_llm -- --nocapture ; cargo test -p harnessd --test provider_config -- --nocapture"
  [M1]="cargo test -p harnessd --test checkpoint -- --nocapture ; cargo test -p harnessd --test single_device -- --nocapture"
  [M2]="cargo test -p harness-core --lib replication -- --nocapture ; cargo test -p harness-core --lib iroh_repl -- --nocapture ; cargo test -p harness-core --lib local_models -- --nocapture ; cargo test -p harnessd --test local_models -- --nocapture"
  [M3]="cargo test -p harnessd --test handover -- --nocapture ; cargo test -p harnessd --test netns_failover -- --nocapture ; cargo test -p harnessd --test failover_drill -- --nocapture ; cargo test -p harnessd --test side_effect -- --nocapture"
  [M4]="cargo test -p harnessd --test m4_credentials -- --nocapture ; cargo test -p harnessd --test env -- --nocapture"
  [M5]="cargo test -p harness-client --test direct -- --nocapture ; cargo test -p harness-client --test window -- --nocapture ; cargo test -p harness-client --lib -- --nocapture"
)

declare -A DESC=(
  [M0]="随机 kill -9 100 次不重复执行/不丢已提交记录；本地小模型(Ollama qwen3.5)跑通一个简单任务；UI 凭据配置闭环"
  [M1]="随机 kill 100 次会话/工作区/浏览器登录状态一致；不配置 Cloudflare + 断网仍可用（内置本地仲裁、epoch）"
  [M2]="热备在每个 seq 上与 driver 逐字节一致、断线重连追平、iroh QUIC 传输；端侧模型回归测试（MVP 后能力）"
  [M3]="断网 30 秒内 pc 接管、epoch+1、最多重做一次、旧 epoch 批次拒收、外部副作用不重复"
  [M4]="未批准节点拿不到密钥、吊销后旧 DEK 失效、env.toml/digest/只读根/真实包安装"
  [M5]="原生 eframe/wgpu 窗口渲染（含「凭据」配置页）、客户端 iroh 直连指令去重、替补通知"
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
  IFS=';' read -ra cmds <<< "${GATE[$g]}"
  for c in "${cmds[@]}"; do
    c="$(echo "$c" | xargs)"
    echo "+ $c"
    bash -c "$c"
  done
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
