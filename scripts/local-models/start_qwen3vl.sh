#!/usr/bin/env bash
# 网络/执行岗启动脚本：Qwen3VL-4B-Instruct（多模态，快执行/网络抓取任务）
# 端口 8790，OpenAI 兼容，OpenAI 格式端点 /v1
set -euo pipefail

MODEL="/home/jin/models/Qwen3VL-4B-Instruct-Q4_K_M.gguf"
MMPROJ="/home/jin/models/mmproj-Qwen3VL-4B-Instruct-F16.gguf"
PORT="${1:-8790}"

if [[ ! -f "$MODEL" ]]; then
  echo "[ERROR] 模型不存在: $MODEL" >&2
  exit 1
fi

if ss -ltn 2>/dev/null | grep -q ":$PORT "; then
  echo "[WARN] 端口 $PORT 已占用，尝试释放"
  fuser -k "$PORT"/tcp 2>/dev/null || true
  sleep 2
fi

exec /home/jin/llama-cpp/build/bin/llama-server \
  -m "$MODEL" \
  --mmproj "$MMPROJ" \
  -ngl 99 \
  -c 21248 \
  --cache-type-k q8_0 --cache-type-v q8_0 \
  --jinja \
  --host 127.0.0.1 --port "$PORT" --no-webui
