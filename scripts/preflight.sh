#!/usr/bin/env bash
# preflight —— 无人值守任务启动前的岗位模型可用性预检（缺口4）。
# 检查所需端口，缺失时按 --auto-start 用现有脚本拉起，否则显式报告降级。
# 契约（见 docs/plans/unattended-gap-closure-plan.md U4）：
#   scripts/preflight.sh [--dry-run] [--auto-start] [--ports 8793]
#   （默认端口随岗位配置调整：本地岗位仅剩编码 30B 的 8793）
#   退出码：0=端口全在或 dry-run 通过；1=端口缺失且未 auto-start（降级报告）；2=auto-start 拉起失败。
set -uo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
LOCAL_MODELS="$REPO/scripts/local-models"

DRY_RUN=0
AUTO_START=0
# 默认端口随岗位配置调整（2026-12-06：scout/planner/verifier 转讯飞 spark-x2.6-4b 后，
# 本地岗位仅剩编码 30B 的 8793；8126 已无岗位使用）。
PORTS="8793"

while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) DRY_RUN=1 ;;
    --auto-start) AUTO_START=1 ;;
    --ports) PORTS="$2"; shift ;;
    -h|--help) sed -n '2,8p' "$0"; exit 0 ;;
    *) echo "preflight: 未知参数 $1" >&2; exit 2 ;;
  esac
  shift
done

port_up() { ss -ltn 2>/dev/null | grep -q ":$1 "; }

missing=()
for p in ${PORTS//,/ }; do
  port_up "$p" || missing+=("$p")
done

echo "[preflight] 检查端口: $PORTS"
if [ ${#missing[@]} -eq 0 ]; then
  echo "[preflight] 全部在线 ✅"
  exit 0
fi

echo "[preflight] 缺失端口: ${missing[*]}"
if [ "$DRY_RUN" -eq 1 ]; then
  if [ "$AUTO_START" -eq 1 ]; then
    for p in "${missing[@]}"; do
      case "$p" in
        8126) echo "[preflight][dry-run] 将拉起: supervise_dsv4pro.sh (端口 8126)" ;;
        8793) echo "[preflight][dry-run] 将拉起: dispatch.sh coder (端口 8793)" ;;
        *) echo "[preflight][dry-run] 将拉起: <端口 $p 无对应脚本，需人工确认>" ;;
      esac
    done
  else
    echo "[preflight][dry-run] 未指定 --auto-start，仅报告，不拉起"
  fi
  echo "[preflight][dry-run] 通过（未实际拉起）"
  exit 0
fi

if [ "$AUTO_START" -eq 0 ]; then
  echo "[preflight] 端口缺失且未 --auto-start：降级报告，需人工确认拉起" >&2
  exit 1
fi

fail=0
for p in "${missing[@]}"; do
  case "$p" in
    8126)
      echo "[preflight] 拉起主力 4B (8126): supervise_dsv4pro.sh"
      bash "$LOCAL_MODELS/supervise_dsv4pro.sh" 8126 || { echo "[preflight] 8126 拉起失败" >&2; fail=1; } ;;
    8793)
      echo "[preflight] 拉起编码 30B (8793): dispatch.sh coder"
      bash "$LOCAL_MODELS/dispatch.sh" coder || { echo "[preflight] 8793 拉起失败" >&2; fail=1; } ;;
    *)
      echo "[preflight] 端口 $p 无对应拉起脚本，跳过" >&2; fail=1 ;;
  esac
done

if [ "$fail" -eq 0 ]; then
  echo "[preflight] 拉起命令已执行，请复核端口状态"
  exit 0
fi
echo "[preflight] auto-start 存在失败项" >&2
exit 2
