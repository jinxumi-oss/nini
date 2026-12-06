#!/usr/bin/env bash
# unattended-smoke —— 无人值守 4 缺口闭合的全链路冒烟（U5 / DoD D5）。
# 串联：构建 → 精确测试（断言 "1 passed"）→ D2 mock 流水线 → D3 触发 → D4 preflight。
# 契约（见 docs/plans/unattended-gap-closure-plan.md U5）：各步退出码记录在 stdout，任一关键步失败则汇总。
set -uo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO"
NINI_BIN="${NINI_BIN:-$REPO/target/debug/nini}"
PASS=0; FAIL=0

step() { # step <名称> <命令...>
  local name="$1"; shift
  echo "===== [smoke] $name ====="
  if "$@"; then
    echo "[smoke] $name ✅ (exit 0)"; PASS=$((PASS+1))
  else
    echo "[smoke] $name ❌ (exit $?)"; FAIL=$((FAIL+1))
  fi
}

# 精确测试断言：运行 --exact 用例并断言输出含 "1 passed"
exact_test() { # exact_test <crate> <完整测试名>
  local out
  out="$(cargo test -p "$1" -- --exact "$2" 2>&1)"
  echo "$out" | tail -5
  if echo "$out" | grep -q "1 passed"; then
    return 0
  fi
  echo "[smoke] 断言失败：未找到 '1 passed'（可能零命中/跳过假绿）" >&2
  return 1
}

step "构建 nini-cli" cargo build -p nini-cli

step "D1-a retry_succeeds_after_transient_error" exact_test nini-core workflow::tests::retry_layer::retry_succeeds_after_transient_error
step "D1-b no_retry_on_budget_or_abort"        exact_test nini-core workflow::tests::retry_layer::no_retry_on_budget_or_abort
step "D1-c plan_parse_failure_retries"         exact_test nini-core workflow::tests::retry_layer::plan_parse_failure_retries
step "D1-d worker_failure_stops_without_retry" exact_test nini-core workflow::tests::retry_layer::worker_failure_stops_without_retry
step "D1-e mock_roles_full_pipeline"           exact_test nini-cli  workflow_e2e::workflow_e2e::mock_roles_full_pipeline

step "D2 mock 全流水线" "$NINI_BIN" workflow demo-1 --requirement "创建 out.txt 写 DONE" --mock-roles --work-dir /tmp/nini-wf-smoke

# D3：fixture + 触发
mkdir -p /tmp/uap-smoke
cat > /tmp/uap-smoke/demo-task.json <<'JSON'
{"原始需求":"smoke 续跑","DoD":[{"id":"D1","判定":"x","状态":"todo"}],"日志":[]}
JSON
step "D3 uap-trigger dry-run" bash scripts/uap-trigger.sh --once --dry-run --uap-dir /tmp/uap-smoke
step "D3 uap-trigger --mock"   bash scripts/uap-trigger.sh --once --mock --uap-dir /tmp/uap-smoke

step "D4 preflight dry-run" bash scripts/preflight.sh --dry-run

echo
echo "===== [smoke] 汇总: 通过 $PASS / 失败 $FAIL ====="
[ "$FAIL" -eq 0 ] && exit 0 || exit 1
