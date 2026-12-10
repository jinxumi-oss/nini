#!/usr/bin/env bash
# Agent 质量 oracle：复跑 Phase 0 基线（fixture / 回放式 provider，无真实模型 API）。
#
# 用途：在 Phase 1/2（破坏性删减）前后同口径复测，证明 agent 质量没有回退。
#
# 退出码：
#   0  = 全部场景通过，四项指标达到基线（oracle 基线锁断言全绿）；
#   非 0 = 有场景失败或基线回退（测试本身会红）。
#
# 用法：bash scripts/agent-quality-oracle.sh
# 复测单个场景：cargo test -p nini-core --test agent_quality_oracle oracle_<场景名> -- --nocapture
set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"

if ! command -v cargo >/dev/null 2>&1; then
    printf 'cargo: command not found\n' >&2
    printf '先装 Rust 工具链（rustup）再跑本脚本。\n' >&2
    exit 2
fi

cargo test -p nini-core --test agent_quality_oracle -- --nocapture
status=$?

if [ $status -eq 0 ]; then
    printf '\noracle 基线复跑通过：四项指标（任务完成准确性 / 工具调用准确性 / 稳定性恢复率 / 交付率）均达基线。\n'
else
    printf '\noracle 基线复跑未通过：有场景失败或基线回退，见上面的输出。\n' >&2
fi
exit $status
