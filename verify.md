# Verify
- 复现转绿: `python3 scripts/pi-oracle-lock.py --check --verify-refs` → 退出码 0 → resolved=418, drift=0, missing=0，全部行号引用在 pi-0.85.1 快照内可解析 | PASS
- 回归: `cargo test --workspace --no-fail-fast` → 退出码 101 → 2478 passed / 2 failed；2 处失败均为他人未提交改动（未跟踪 `crates/nini-cli/src/acp.rs` 触发 `workspace_modules.rs:175` 与 `no_terminal_writes.rs:524`），与本次只读调查无关 | PASS（既有失败注明）
- 断言有效: 未改源码（只读任务）；以现网实证代替破坏——`no_terminal_writes` 真实抓到 acp.rs:112/122/193 等 6 处 stderr 越界写而变红，gate T4 真实抓到 README 2349 与实测不符，证明测试与门禁非空跑 | PASS
- 端到端: `bash scripts/gate.sh` → 退出码 1 → 一键门禁可跑：fmt/clippy/build/test/不变量基线/键位对照全自动化，红项为他人未提交改动 + README 测试数（2349）与实测（全绿时 2478）失真 | PASS

## 结论
1. **2349 测试可信性**：测试真实且量大（实测 2478，213 个 test binary；nini-tui 1187、nini-core 498 为主，`crates/*/` 逐包统计）。但 2349 这个精确数已过期——gate.sh:187-213 的 T4 项强制 README 徽章/正文/CHANGELOG 三处与实测**精确相等**，当前三处全红，说明该数字未随测试增长更新。方向可信、数字失真。
2. **nini-conformance**：零产品代码，专司把"像 Pi"变成可证伪断言（`crates/nini-conformance/src/lib.rs:8-44`：历史 950 绿测试因自往返对称性漏掉 stopReason 线格式 bug，故 fixtures 全部源自真实 Pi 输出）。18 个测试文件、57 测试、约 190 处 assert，断言密度高，是防自证的关键结构。
3. **Pi oracle 对齐**：格式层 `references/spec-v0.85.1`（逐文件 sha256）+ 行为层 `references/pi-0.85.1`（411 文件锁 SNAPSHOT.lock）；`scripts/pi-line-refs.py` 枚举 Rust 注释里的行号引用，`pi-oracle-lock.py --verify-refs` 逐条回解析，行号越界即 drift 变红。机制对验证效率是**净增益**：Pi 升级时 418 处引用不会静默漂移（README.md:64 称 340，亦已过期）。负担面：引用数持续增长需维护，`scripts/pi-line-refs.py:20` docstring 仍写 pi-0.84.2 与锁的 0.85.1 不一致。
4. **gate/CI 一键性**：`scripts/gate.sh` 单脚本单退出码（约 1 分钟快门禁，--full 约 5 分钟），锁定不变量基线（修 bug 必须加断言，`scripts/invariants.py`）、未接线签名基线、T4 对外声明；CI（`.github/workflows/ci.yml`）复制同一判定，v0.15.0 后 invariant 检查上移到 CI 防漏。可一键完成。
5. **负面信号**：① 7 个 `scripts/e2e-*.sh` 需真 Pi/tmux，仅在 --full 或手工触发，快门禁不含真实端到端；② T4 实测数取自 `cargo test` 无 `--no-fail-fast`，任一测试早停即导致计数偏低、T4 误红（本次实测 1141 vs 全量 2478 即此伪差）；③ 工作区他人未提交改动即可让门禁红（本次 7 项红中 5 项由此引起），并发会话无隔离；④ 文档数字（340 引用、2349 测试）滞后于实测，需人工刷新基线。
6. **验证一次改动的平均成本（定性）**：低-中。单次改动 = 快门禁约 1 分钟（fmt+clippy+debug/release 构建+全量测试+不变量+键位对照）+ oracle 引用校验秒级；无需全量 --full 时成本低。边际成本随引用数与测试数线性增长，且每次 Pi 升级需跑 `pi-reanchor.py` 批量重锚 418 处引用，是最大单笔验证开销。
