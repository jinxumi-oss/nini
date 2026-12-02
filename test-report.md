# Test Report
- 命令: `cd /home/jin/nini && cargo test -p nini-cli > /tmp/v-d6.log 2>&1; echo "EXIT=$?"` → 退出码 0
- 结果: PASS
- 失败用例: 无。`test result: ok. 11 passed; 0 failed`（主 lib 汇总行），此前失败的 5 处计数断言用例全部 ok：`app::trust_wiring_tests::the_run_tools_carry_a_before_hook ... ok`、`app::trust_wiring_tests::the_gate_follows_the_cli_filters ... ok`、`app::trust_wiring_tests::a_missing_agent_directory_still_yields_working_tools ... ok`、`app::print_mode_tool_tests::print_mode_honours_exclude_tools ... ok`、`app::print_mode_tool_tests::the_default_tool_config_excludes_nothing ... ok`
- 根因假设: 无（5 处 7→8 / 5→6 / 6→7 计数断言已同步为注册 web_fetch 后的真实值，与 changes.md D6 描述逐条吻合）

## 判定 2：nini-tools 测试
- 命令: `cd /home/jin/nini && cargo test -p nini-tools > /tmp/v-d2.log 2>&1; echo "EXIT=$?"` → 退出码 0
- 结果: PASS
- 失败用例: 无。`test result: ok. 106 passed; 0 failed`（lib 主行）+ 其余 binary 3/6/3/3/5 全 ok，合计 126 passed; 0 failed
- 根因假设: 无（本次改动仅 app.rs 断言，nini-tools 无二次回归）

## 判定 3：workspace check
- 命令: `cd /home/jin/nini && cargo check --workspace > /tmp/v-d1.log 2>&1; echo "EXIT=$?"` → 退出码 0
- 结果: PASS
- 失败用例: 无。`Finished dev profile`（仅既有 `nini-core` unused dependency `toml` warning，与本次改动无关）
- 根因假设: 无

## 判定 4：改动范围核查
- 命令: `cd /home/jin/nini && git status --porcelain && git diff --stat` → 退出码 0
- 结果: PASS
- `git diff --stat` 修改文件：changes.md(+40)、`crates/nini-cli/src/app.rs`(10: 5 处计数断言 +/-)、`crates/nini-cli/src/main.rs`(+69)、`crates/nini-cli/src/tool_registry.rs`(30)、`crates/nini-tools/src/lib.rs`(+2)
- 本任务（D6）实际改动：仅 `crates/nini-cli/src/app.rs`，`git diff` 确认 5 处为 `total==7→8`、`names.len()==5→6`、`count()==7→8`、`names.len()==6→7`、`count()==7→8`，纯计数同步，未改测试意图与被测逻辑
- 越界检查：`crates/nini-cli/src/main.rs`、`tool_registry.rs`、`nini-tools/src/lib.rs`、`docs/plans/` 下文件属其他会话（web_fetch 注册等）改动，本任务未触碰；未跟踪文件（acp.rs、moli_fetch.rs、facts.md、log*.txt 等）与本任务无关
- 结论: ✅ 无越界

## 未覆盖
- 未跑全量 `cargo test --workspace` 与 `bash scripts/gate.sh`：本次判定仅含任务指定的 4 条命令，按纪律不做无脑全量；workspace 编译与 nini-cli/nini-tools 两包测试已覆盖本任务改动的直接风险面
- 未做断言有效性反向破坏：任务为只读验证，禁改源码，按规则以现网实证代替（基线 101 红 → 修复后 0 绿，5 个用例即被测对象，证明断言真实生效）
