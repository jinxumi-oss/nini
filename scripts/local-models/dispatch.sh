#!/usr/bin/env bash
# nini 本地模型团队调度脚本
# 岗位→模型匹配的唯一真源：crates/nini-core/src/agent_roles.rs 的 ROLE_CONFIGS。
# 本脚本是运维调度脚本，非匹配标准；岗位模型变更时先改表，再调整此处调度。
# 用法: dispatch.sh <岗位> [参数...]
#   岗位: main(主力/理解计划审查调研) | coder(写代码) | test(测试) | network(网络/执行) | stop <岗位> | status
# 设计: 主力常驻 8792；专项按需拉起、用完释放（8GB 显存无法全开，错峰调度）
set -euo pipefail

BASE="/home/jin/nini/scripts/local-models"
MAIN_PORT=8792
CODER_PORT=8793
TEST_PORT=8794
NET_PORT=8790   # 复用既有 Qwen3VL

start_bg() {  # 后台拉起，日志落盘
  local name="$1" script="$2" port="$3" log="$4"
  if ss -ltn 2>/dev/null | grep -q ":$port "; then
    echo "[$name] 已在端口 $port 运行"
    return 0
  fi
  echo "[$name] 启动中（端口 $port）..."
  nohup bash "$script" "$port" > "$log" 2>&1 &
  echo "[$name] PID=$!，日志: $log"
}

stop_port() {  # 释放端口对应进程
  local name="$1" port="$2"
  if ss -ltn 2>/dev/null | grep -q ":$port "; then
    fuser -k "$port"/tcp 2>/dev/null || true
    sleep 2
    echo "[$name] 已停止（端口 $port 释放）"
  else
    echo "[$name] 未在运行"
  fi
}

case "${1:-status}" in
  main)
    if ss -ltn 2>/dev/null | grep -q ":$MAIN_PORT "; then
      echo "[main] 主力 Inkling 运行中（8792）"
    else
      echo "[main] 未运行，请手动启动: 见计划 M1（--fit on -c 6144）"
    fi ;;
  coder)  start_bg "coder(写代码)"  "$BASE/start_coder.sh"    "$CODER_PORT" "/home/jin/models/qwen3-coder/llama-server.log" ;;
  test)   start_bg "test(测试)"    "$BASE/start_testmaster.sh" "$TEST_PORT"  "/home/jin/models/testmaster/llama-server.log" ;;
  network)
    start_bg "network(网络/执行)" "$BASE/start_qwen3vl.sh" "$NET_PORT" "/home/jin/models/qwen3vl/llama-server.log" ;;
  stop)
    shift
    case "${1:-}" in
      main)  stop_port "main"   "$MAIN_PORT" ;;
      coder) stop_port "coder"  "$CODER_PORT" ;;
      test)  stop_port "test"   "$TEST_PORT" ;;
      network) stop_port "network" "$NET_PORT" ;;
      *) echo "用法: dispatch.sh stop <main|coder|test|network>" ;;
    esac ;;
  status)
    echo "=== 本地模型团队状态 ==="
    for spec in "main:$MAIN_PORT:主力Inkling" "coder:$CODER_PORT:写代码Qwen3-Coder" "test:$TEST_PORT:测试TestMaster" "network:$NET_PORT:网络Qwen3VL"; do
      p="${spec%%:*}"; rest="${spec#*:}"; port="${rest%%:*}"; name="${rest#*:}"
      if ss -ltn 2>/dev/null | grep -q ":$port "; then
        echo "  [运行] $name -> :$port"
      else
        echo "  [停止] $name -> :$port"
      fi
    done
    nvidia-smi --query-gpu=memory.used,memory.free --format=csv,noheader | sed 's/^/  显存: /' ;;
  *) echo "用法: $0 <main|coder|test|network|stop <岗位>|status>"; exit 1 ;;
esac
