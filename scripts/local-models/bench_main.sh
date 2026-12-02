#!/usr/bin/env bash
# 主力测速脚本：统一负载，输出 tok/s 与显存，保证可复现对比
# 用法: bench_main.sh [端口] [max_tokens]
set -euo pipefail
PORT="${1:-8792}"
MAXT="${2:-250}"
BASE="http://127.0.0.1:$PORT"

# 构造标准负载（固定中文技术问题）
python3 -c "
import json
p='请详细解释 Python 中生成器(generator)的工作原理，包括 yield 的作用、迭代过程、以及它与普通函数返回列表相比在内存和惰性求值上的优势。'
open('/tmp/bench_req.json','w').write(json.dumps({'model':'default','messages':[{'role':'user','content':p}],'max_tokens':$MAXT,'temperature':0.7}))
"

# 测 2 次取均值
run_once() {
  local start end tok ttps
  start=$(date +%s.%N)
  resp=$(curl -s --max-time 300 "$BASE/v1/chat/completions" -H "Content-Type: application/json" -d @/tmp/bench_req.json 2>/dev/null)
  end=$(date +%s.%N)
  tok=$(echo "$resp" | python3 -c "import sys,json; print(json.loads(sys.stdin.read())['usage']['completion_tokens'])" 2>/dev/null || echo "0")
  ttps=$(python3 -c "print(round($tok/($end-$start),2))")
  echo "$ttps"
}

T1=$(run_once); T2=$(run_once)
MEAN=$(python3 -c "print(round(($T1+$T2)/2,2))")
VRAM=$(nvidia-smi --query-gpu=memory.used --format=csv,noheader 2>/dev/null | tr -d ' ')
echo "=== 测速结果 ==="
echo "第1次: ${T1} tok/s | 第2次: ${T2} tok/s | **均值: ${MEAN} tok/s**"
echo "显存占用: ${VRAM} MiB"
