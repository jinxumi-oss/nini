#!/usr/bin/env bash
# 测试岗启动脚本：TestMaster-7B-GGUF（多语言单测生成，适配 RTX3070 8GB）
# 端口 8794，OpenAI 兼容
set -euo pipefail

MODEL="/home/jin/models/unit-test-model/unit-test-model-q4_k_m.gguf"
PORT="${1:-8794}"

if [[ ! -f "$MODEL" ]]; then
  echo "[ERROR] 模型文件不存在: $MODEL" >&2
  exit 1
fi

# 已占用则先释放
if ss -ltn 2>/dev/null | grep -q ":$PORT "; then
  echo "[WARN] 端口 $PORT 已占用，尝试释放"
  fuser -k "$PORT"/tcp 2>/dev/null || true
  sleep 2
fi

exec /home/jin/llama-cpp/build/bin/llama-server \
  -m "$MODEL" \
  -ngl 99 \
  -c 16384 \
  --cache-type-k q8_0 --cache-type-v q8_0 \
  --jinja \
  --host 127.0.0.1 --port "$PORT" --no-webui
