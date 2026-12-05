#!/usr/bin/env bash
# 编码岗启动脚本：Qwen3-Coder-30B-A3B-Instruct（coding 专项，MoE 128专家激活8，256K 原生上下文）
# 端口 8793，OpenAI 兼容
# 优化配置（2026-12-03 实测最优）：
#   --n-cpu-moe 35 ：CPU-MoE 配比，28.7 t/s（基线 43 为 24 t/s，过低会 OOM）
#   KV q4_0 量化   ：64K 上下文 KV 从 3.2G 降到 1.6G，腾显存保速度
#   -c 65536       ：本机 8G 显存上下文上限（128K 实测不可行）
# 用法: start_coder.sh [端口] [n-cpu-moe]
set -euo pipefail

MODEL="/home/jin/models/Qwen3-Coder-30B-A3B-Instruct/Qwen3-Coder-30B-A3B-Instruct-Q4_K_M.gguf"
PORT="${1:-8793}"
NCMOE="${2:-35}"   # 最优配比 35（实测：0-30 显存不足，43 速度降，35 最快 28.7 t/s）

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
  --cache-type-k q4_0 --cache-type-v q4_0 \
  --jinja \
  --host 127.0.0.1 --port "$PORT" --no-webui
