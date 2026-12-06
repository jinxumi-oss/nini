#!/usr/bin/env bash
# uap-trigger —— UAP 无人值守续跑触发器（缺口1）。
# 扫描 UAP 状态文件，对未完成 DoD 的任务触发 `nini workflow` 续跑；幂等回写。
# 契约（见 docs/plans/unattended-gap-closure-plan.md U3）：
#   scripts/uap-trigger.sh [--once] [--loop] [--interval 300] [--dry-run] [--mock] [--uap-dir ~/.pi/agent/data/uap]
#   退出码：0=扫描成功（dry-run 列出待续跑 / 非 dry-run 全部触发成功）；1=存在触发失败；2=扫描/解析/回写/二进制错误。
set -uo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
NINI_BIN="${NINI_BIN:-$REPO/target/debug/nini}"

MODE="once"
INTERVAL=300
DRY_RUN=0
MOCK=0
UAP_DIR="${UAP_DIR:-$HOME/.pi/agent/data/uap}"

while [ $# -gt 0 ]; do
  case "$1" in
    --once) MODE="once" ;;
    --loop) MODE="loop" ;;
    --interval) INTERVAL="$2"; shift ;;
    --dry-run) DRY_RUN=1 ;;
    --mock) MOCK=1 ;;
    --uap-dir) UAP_DIR="$2"; shift ;;
    -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
    *) echo "uap-trigger: 未知参数 $1" >&2; exit 2 ;;
  esac
  shift
done

# 二进制可用性预检（对齐仓库脚本惯例）
if [ ! -x "$NINI_BIN" ]; then
  echo "uap-trigger: 找不到 nini 二进制 $NINI_BIN（先 cargo build -p nini-cli，或设 NINI_BIN）" >&2
  exit 2
fi
if ! "$NINI_BIN" workflow --help >/dev/null 2>&1; then
  echo "uap-trigger: $NINI_BIN 无 workflow 子命令（需本次新构建）" >&2
  exit 2
fi

[ -d "$UAP_DIR" ] || { echo "uap-trigger: UAP 目录不存在 $UAP_DIR" >&2; exit 2; }

now_epoch() { date +%s; }

# 单次扫描：返回 0=有触发成功/无需动作，1=存在触发失败
scan_once() {
  local fail=0
  for f in "$UAP_DIR"/*.json; do
    [ -e "$f" ] || continue
    local base task_id
    base="$(basename "$f" .json)"; task_id="$base"

    # 用 python3 解析：返回待续跑的 DoD id 列表（逗号分隔）；空=已完成
    local pending
    pending="$(python3 - "$f" <<'PY'
import json,sys
try:
    d=json.load(open(sys.argv[1]))
except Exception:
    print("__PARSE_ERR__"); sys.exit(0)
todo=[x["id"] for x in d.get("DoD",[]) if x.get("状态")!="done"]
print(",".join(todo))
PY
)"
    if [ "$pending" = "__PARSE_ERR__" ]; then
      echo "uap-trigger: 解析失败 $f" >&2; fail=1; continue
    fi
    if [ -z "$pending" ]; then
      continue  # 全部完成，跳过
    fi

    # 幂等：间隔内已触发且无新增未完成 → 跳过
    local last
    last="$(python3 - "$f" <<'PY'
import json,sys
try: print(json.load(open(sys.argv[1])).get("last_triggered_at",""))
except Exception: print("")
PY
)"
    if [ -n "$last" ]; then
      local last_epoch cur_epoch
      last_epoch="$(date -d "$last" +%s 2>/dev/null || echo 0)"
      cur_epoch="$(now_epoch)"
      if [ "$last_epoch" -gt 0 ] && [ $((cur_epoch - last_epoch)) -lt "$INTERVAL" ]; then
        echo "[uap-trigger] 跳过 $task_id（$INTERVAL 秒内已触发，幂等）"
        continue
      fi
    fi

    local requirement
    requirement="$(python3 - "$f" <<'PY'
import json,sys
try: print(json.load(open(sys.argv[1])).get("原始需求",""))
except Exception: print("")
PY
)"
    if [ -z "$requirement" ]; then
      echo "uap-trigger: $task_id 无 原始需求 字段，跳过" >&2; continue
    fi

    local nini_args=("workflow" "$task_id" "--requirement" "$requirement")
    [ "$MOCK" -eq 1 ] && nini_args+=("--mock-roles")

    if [ "$DRY_RUN" -eq 1 ]; then
      echo "[uap-trigger][dry-run] 将触发: $task_id 待续跑 DoD=[$pending]"
      echo "[uap-trigger][dry-run]   cmd: $NINI_BIN ${nini_args[*]}"
      echo "[uap-trigger][dry-run]   将回写: 日志+last_triggered_at"
      continue
    fi

    echo "[uap-trigger] 触发续跑: $task_id 待续跑 DoD=[$pending]"
    if "$NINI_BIN" "${nini_args[@]}"; then
      # 触发成功 → 幂等回写（原子写 tmp→mv）
      python3 - "$f" "$task_id" "$pending" <<'PY'
import json,sys,os,datetime,tempfile
p,tid,dod=sys.argv[1],sys.argv[2],sys.argv[3]
d=json.load(open(p))
d.setdefault("日志",[]).append({
    "时间":datetime.datetime.now().isoformat(timespec="seconds"),
    "动作":"触发续跑","task_id":tid,"dod":dod})
d["last_triggered_at"]=datetime.datetime.now().isoformat(timespec="seconds")
tmp=p+".tmp"; json.dump(d,open(tmp,"w"),ensure_ascii=False,indent=2); os.replace(tmp,p)
PY
      if [ $? -ne 0 ]; then
        echo "uap-trigger: $task_id 回写失败" >&2; fail=1
      fi
    else
      echo "uap-trigger: $task_id 触发失败（nini 退出码非 0）" >&2; fail=1
    fi
  done
  return $fail
}

if [ "$MODE" = "loop" ]; then
  echo "[uap-trigger] 常驻模式，间隔 ${INTERVAL}s"
  while true; do
    scan_once || true
    sleep "$INTERVAL"
  done
fi

if scan_once; then
  echo "[uap-trigger] 扫描完成"
  exit 0
else
  echo "[uap-trigger] 扫描完成（存在触发失败）" >&2
  exit 1
fi
