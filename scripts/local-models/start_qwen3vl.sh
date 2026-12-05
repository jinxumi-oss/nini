#!/usr/bin/env bash
# 视觉感知通道启动脚本：Qwen3VL-4B-Instruct（scout/verifier 岗位的视觉取证）
# 端口 8790，OpenAI 兼容，端点 /v1
# 优化配置（2026-12-03 实测扫描）：
#   GPU 部署（CPU 模式 23s/次 → GPU 2.7s/次，提速 8.5 倍）
#   --image-min-tokens 1024：512/1024/1536 事实命中率均 4/4，
#     1024 是速度与密集图像分辨率余量的最优平衡（2016 超上下文报错）
#   -c 2048：视觉调用 prompt 约 1.1K + 输出，2K 上下文足够
# 用法: start_qwen3vl.sh [端口]

MODEL="/home/jin/models/Qwen3VL-4B-Instruct/Qwen3VL-4B-Instruct-Q4_K_M.gguf"
MMPROJ="/home/jin/models/Qwen3VL-4B-Instruct/mmproj-Qwen3VL-4B-Instruct-F16.gguf"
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
  -c 2048 \
  --image-min-tokens 1024 \
  --cache-type-k q8_0 --cache-type-v q8_0 \
  --jinja \
  --host 127.0.0.1 --port "$PORT" --no-webui
