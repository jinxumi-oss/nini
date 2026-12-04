#!/usr/bin/env bash
# dsv4pro 主力模型服务守护进程（无人值守）：服务退出即冷却重启，保证主力模型始终可用。
#
# 用法:
#   supervise_dsv4pro.sh [端口] [启动脚本] [冷却秒数]
# 默认端口 8126，默认启动脚本为本机 dsv4pro 的 start_dsv4pro.sh，默认冷却 3s。
#
# 脱离启动（无人值守，推荐用 Python 启动器保证脱离可靠）:
#   python3 scripts/local-models/launch_detached.py --supervisor
# 或（真实终端）:
#   setsid nohup bash scripts/local-models/supervise_dsv4pro.sh >/tmp/dsv4pro-sup.log 2>&1 </dev/null &
#
# 日志: 守护过程 /tmp/dsv4pro-supervisor.log，服务输出 /tmp/dsv4pro-server.log。
set -u

PORT="${1:-8126}"
START_SCRIPT="${2:-/home/jin/models/DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic/start_dsv4pro.sh}"
COOLDOWN="${3:-3}"

SUPLOG="${SUPLOG:-/tmp/dsv4pro-supervisor.log}"
SERVERLOG="${SERVERLOG:-/tmp/dsv4pro-server.log}"

if [[ ! -f "$START_SCRIPT" ]]; then
  echo "[ERROR] 启动脚本不存在: $START_SCRIPT" >&2
  exit 1
fi

restarts=0
echo "[$(date '+%Y-%m-%d %H:%M:%S')] supervisor started (port=$PORT, start=$START_SCRIPT)" >> "$SUPLOG"
while true; do
  echo "[$(date '+%Y-%m-%d %H:%M:%S')] starting llama-server (restart #${restarts})" >> "$SUPLOG"
  # start_dsv4pro.sh 末尾 exec，后台进程即 llama-server，wait 可正确接管其生命周期。
  bash "$START_SCRIPT" "$PORT" >> "$SERVERLOG" 2>&1 &
  server_pid=$!
  echo "[$(date '+%Y-%m-%d %H:%M:%S')] pid=${server_pid}" >> "$SUPLOG"
  wait "$server_pid"
  rc=$?
  echo "[$(date '+%Y-%m-%d %H:%M:%S')] llama-server exited rc=${rc}" >> "$SUPLOG"
  restarts=$((restarts + 1))
  echo "[$(date '+%Y-%m-%d %H:%M:%S')] cooldown ${COOLDOWN}s before restart" >> "$SUPLOG"
  sleep "$COOLDOWN"
done
