#!/usr/bin/env python3
"""一致性门禁：ROLE_CONFIGS 岗位表 ↔ ~/.nini/agent/models.json 声明。

`crates/nini-core/src/agent_roles.rs` 的 ROLE_CONFIGS 是岗位→模型匹配的单一真源；
每个岗位的 provider+model 必须在 `~/.nini/agent/models.json` 中有声明——
岗位指向一个从未声明的 provider/model，运行时会直接以 "unknown provider" 死亡。

本检查是「改表忘改声明」的硬支点：改 ROLE_CONFIGS 而不同步 models.json，门禁红。
models.json 不存在（CI / 新用户环境）时跳过并警告，退出 0——该检查只约束
存在用户配置的环境。

退出码：0 = 通过（或 models.json 缺失而跳过）；1 = 有岗位的 provider+model 无声明。
"""
import json
import re
import sys
from pathlib import Path

ROLES_FILE = Path(__file__).resolve().parent.parent / "crates/nini-core/src/agent_roles.rs"
MODELS_JSON = Path.home() / ".nini/agent/models.json"


def parse_constants(text):
    """提取 `pub const NAME: &str = "VALUE";`，用于解析表内常量引用。"""
    out = {}
    for m in re.finditer(r'pub const\s+([A-Z0-9_]+)\s*:\s*&str\s*=\s*"([^"]*)"\s*;', text):
        out[m.group(1)] = m.group(2)
    return out


def parse_role_configs(text):
    """从 `pub static ROLE_CONFIGS` 到结束 `];` 的区间提取每岗的 provider+model。

    稳健解析，不依赖脆弱的全文件正则：先定位表的起止边界，再按
    `RoleConfig { ... }` 块切分，逐块取 role/provider/model 字段
    （字段名按行首锚定，避开 vision_provider/vision_model），常量引用经
    const 表解析为实际值。
    """
    start = text.index("pub static ROLE_CONFIGS")
    end = text.index("];", start)
    table = text[start:end]
    consts = parse_constants(text)
    roles = []
    for block in re.findall(r"RoleConfig\s*\{(.*?)\n\s*\}", table, re.S):
        m_role = re.search(r"(?m)^\s*role:\s*RoleKind::(\w+)", block)
        m_provider = re.search(r"(?m)^\s*provider:\s*([A-Z0-9_]+)", block)
        m_model = re.search(r"(?m)^\s*model:\s*([A-Z0-9_]+)", block)
        if not (m_role and m_provider and m_model):
            continue
        provider = consts.get(m_provider.group(1), m_provider.group(1))
        model = consts.get(m_model.group(1), m_model.group(1))
        roles.append((m_role.group(1), provider, model))
    return roles


def main():
    text = ROLES_FILE.read_text(encoding="utf-8")
    roles = parse_role_configs(text)
    if not roles:
        print("✗ 无法解析 ROLE_CONFIGS：未提取到任何岗位", file=sys.stderr)
        return 1

    if not MODELS_JSON.exists():
        print(f"– 岗位配置一致性（跳过：{MODELS_JSON} 不存在，只约束存在用户配置的环境）")
        return 0

    data = json.loads(MODELS_JSON.read_text(encoding="utf-8"))
    # 逐 provider 逐模型收集声明的 (provider, model) 对
    declared = set()
    for provider, body in data.get("providers", {}).items():
        for model_entry in body.get("models", []):
            declared.add((provider, model_entry.get("id", "")))

    missing = []
    for role, provider, model in roles:
        if (provider, model) in declared:
            print(f"✓ {role}: {provider}/{model}")
        else:
            print(f"✗ {role}: provider={provider} model={model} —— 在 {MODELS_JSON} 中无声明")
            missing.append(role)

    if missing:
        print(
            f"\n岗位配置一致性未通过：{len(missing)} 个岗位的 provider+model 无声明：{', '.join(missing)}",
            file=sys.stderr,
        )
        return 1
    print(f"\n岗位配置一致性通过：{len(roles)} 个岗位的 provider+model 均在 {MODELS_JSON} 中有声明")
    return 0


if __name__ == "__main__":
    sys.exit(main())
