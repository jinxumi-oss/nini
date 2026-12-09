#!/usr/bin/env python3
"""
nini 云端岗位调用客户端（限流器封装）

实测约束（2026-11-27 核实）：
- spark-x2.6（讯飞）：并发上限恒定 20，~1s 滑动恢复；超限返回 HTTP400(code 10005)
- 429 = 限流（短退避 1~2s 重试）；400 = 真实超限（缩短输入/分块，不重试同请求）
- usage.input_tokens 不可靠，不以它判断上下文

用法（运维工具；岗位→模型匹配标准为 crates/nini-core/src/agent_roles.rs 的
ROLE_CONFIGS，见 docs/plans/role-config-alignment-decision.md；此处 --role 映射
为历史运维映射）：
  cloud_call.py --role plan --prompt "..."        # 计划侧（历史映射：spark-x2.6）
  cloud_call.py --role review --prompt "..."      # 计划审查（历史映射：deepseek-v4.1-flash）
  cloud_call.py --role plan --prompt "..." --max-tokens 2000
"""
import argparse, json, time, threading, urllib.request, urllib.error, sys

# 讯飞 spark-x2.6（anthropic-messages）
XF_KEY = "ak-f542dd4a5fb487aeae8657a3940d6a49"
XF_URL = "https://maas-api.cn-huabei-1.xf-yun.com/anthropic/v1/messages"
# sapis mimo-v2.6-flash（openai-completions）
SAPIS_KEY = "sk-sAdBNMI3YyXjzqpUksIdpoSEb3iAIRfHZc49GJQLkrOfVObb"
SAPIS_URL = "https://api.sapis.cn/v1/chat/completions"

# 计划审查模型：mimo-v2.6-flash 渠道已下线，改用 deepseek-v4.1-flash（实测质量优秀）
REVIEW_MODEL = "deepseek-v4.1-flash"

# 并发上限（实测：spark-x2.6 恒定 20）
CONCURRENCY_LIMIT = 20

# 令牌桶：并发控制
_sem = threading.Semaphore(CONCURRENCY_LIMIT)

def _post(url, headers, body, max_tokens, retries=3):
    """统一 POST，处理 429 短退避重试；400 直接抛出不重试"""
    for attempt in range(retries):
        with _sem:  # 并发限流
            data = json.dumps(body).encode()
            req = urllib.request.Request(url, data=data, headers=headers)
            try:
                r = urllib.request.urlopen(req, timeout=300)
                return json.loads(r.read())
            except urllib.error.HTTPError as e:
                code = e.code
                if code == 429 and attempt < retries - 1:
                    # 限流：短退避（实测 ~1s 恢复）
                    time.sleep(1.5)
                    continue
                if code == 400:
                    # 真实超限：不重试同请求
                    detail = e.read()[:200].decode("utf8", "ignore")
                    raise RuntimeError(f"HTTP400 超限/无效请求: {detail}")
                # 其他错误：退避重试
                time.sleep(2)
        time.sleep(0.3)
    raise RuntimeError("重试耗尽，仍被限流")

def call_spark(prompt, max_tokens=2000):
    """计划侧：spark-x2.6（anthropic-messages，推理型需充足 max_tokens）"""
    headers = {"Content-Type": "application/json", "x-api-key": XF_KEY,
               "anthropic-version": "2023-06-01"}
    body = {"model": "spark-x2.6", "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": prompt}]}
    d = _post(XF_URL, headers, body, max_tokens)
    txt = "".join(b.get("text", "") for b in d.get("content", []) if b.get("type") == "text")
    return txt

def call_review(prompt, max_tokens=16384):
    """计划审查：deepseek-v4.1-flash（openai-completions）
    注：原审查模型 mimo-v2.6-flash 渠道下线（get_channel_failed），经实测改用 deepseek。"""
    headers = {"Content-Type": "application/json", "Authorization": f"Bearer {SAPIS_KEY}"}
    body = {"model": REVIEW_MODEL, "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": prompt}]}
    d = _post(SAPIS_URL, headers, body, max_tokens)
    c = d["choices"][0]["message"]
    return c.get("content", "") or ""

def call_glm(prompt, max_tokens=16384):
    """计划审查备选：GLM-5.3"""
    headers = {"Content-Type": "application/json", "Authorization": f"Bearer {SAPIS_KEY}"}
    body = {"model": "GLM-5.3", "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": prompt}]}
    d = _post(SAPIS_URL, headers, body, max_tokens)
    c = d["choices"][0]["message"]
    return c.get("content", "") or ""

ROLES = {
    "plan": ("计划侧(spark-x2.6)", call_spark, 2000),
    "review": ("计划审查(deepseek-v4.1-flash)", call_review, 16384),
    "review-glm": ("计划审查备选(GLM-5.3)", call_glm, 16384),
}

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--role", required=True, choices=list(ROLES))
    ap.add_argument("--prompt", required=True)
    ap.add_argument("--max-tokens", type=int, default=None)
    a = ap.parse_args()

    name, fn, default_mt = ROLES[a.role]
    mt = a.max_tokens or default_mt
    print(f"[{name}] 调用中 (并发限流≤{CONCURRENCY_LIMIT}, max_tokens={mt})...")
    t0 = time.time()
    try:
        txt = fn(a.prompt, mt)
    except Exception as e:
        print(f"❌ 调用失败: {e}", file=sys.stderr)
        sys.exit(1)
    dt = time.time() - t0
    print(f"✅ 完成，耗时 {dt:.1f}s，输出 {len(txt)} 字\n")
    print(txt)

if __name__ == "__main__":
    main()
