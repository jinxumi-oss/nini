#!/usr/bin/env bash
# 写代码岗启动脚本：Qwen3-Coder-30B-A3B-Instruct（coding 专项，MoE 3B 激活，256K 上下文）
# 端口 8793，OpenAI 兼容；8GB 显存用 --n-cpu-moe 让专家走内存
# 用法: start_coder.sh [端口] [n-cpu-moe]
set -euo pipefail

MODEL="/home/jin/models/qwen3-coder/Qwen3-Coder-30B-A3B-Instruct-Q4_K_M.gguf"
PORT="${1:-8793}"
NCMOE="${2:-43}"   # 前 43 层专家留内存，其余专家上 GPU

if [[ ! -f "$MODEL" ]]; then
  echo "[ERROR] 模型文件不存在: $MODEL（下载可能未完成）" >&2
  exit 1
fi

if ss -ltn 2>/dev/null | grep -q ":$PORT "; then
  echo "[WARN] 端口 $PORT 已占用，尝试释放"
  fuser -k "$PORT"/tcp 2>/dev/null || true
  sleep 2
fi

exec /home/jin/llama-cpp/build/bin/llama-server \
  -m "$MODEL" \
  --n-cpu-moe "$NCMOE" \
  -ngl 99 \
  -c 65536 \
  --cache-type-k q8_0 --cache-type-v q8_0 \
  --jinja \
  --host 127.0.0.1 --port "$PORT" --no-webui
