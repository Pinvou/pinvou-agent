# Pinvou 对 CodeWhale 底座的 fork 维护策略

> 最后更新：2026-12-24。过渡窗口已关闭：父仓钉定的 2026-12 fork 携带 Bing 搜索硬化批（16 个带 DCO 签署提交，含复审两轮）已经 CodeWhale 侧公开 PR 合入 `pinvou3-clean`，父仓随批消费其后并入的公开提交（#126/#140/#188/#204、#209、2026-12-17 的 #211/#210/#212/#203 与 2026-12-24 的 #215/#216/#217/#219/#222/#220/#213/#214/#221/#227/#183/#231/#228/#208），gitlink 保持等于公开维护分支头 `feda321208` 的标准口径。
> 配套：`docs/fork-modifications.md`、`scripts/fork-guard.sh`、`docs/底座升级验收清单.md`
> English: [`docs/fork-policy.en.md`](fork-policy.en.md)

已集成的上游回移及历史溯源见[修改清单](fork-modifications.md#web-jsonpath-upstream-backport-integrated-historical-candidate-evidence-756)。公开维护头门禁及第 6 节的明确授权要求继续生效。

## 0. 当前维护基线与验证边界

- 当前 fork 携带头与父仓 gitlink：`feda3212085caa8282dcf12d7bc9b44ec85c0b31`（2026-12-24，公开维护头等式；消费公开提交 [#215](https://github.com/Pinvou/CodeWhale/pull/215) workflow 披露筛查脱敏覆盖赋值与 CJK 内嵌秘密（native-memory 数字串与 CJK 邻接筛查随同收紧）、[#216](https://github.com/Pinvou/CodeWhale/pull/216) shell 安全拒绝多连字符 npm 标志与斜杠来源操作数、[#217](https://github.com/Pinvou/CodeWhale/pull/217) hooks 从失败的 ToolError 读取工具退出码元数据、[#219](https://github.com/Pinvou/CodeWhale/pull/219) fleet 迁移缺失显式 deny 台账的旧版启动规格、[#222](https://github.com/Pinvou/CodeWhale/pull/222) schema 将 type 数组兄弟分支投影到可空 union 分支、[#220](https://github.com/Pinvou/CodeWhale/pull/220) 路由请求准入应用到 base client 与 /models 读取、[#213](https://github.com/Pinvou/CodeWhale/pull/213) 裸 Moonshot 官方主机纳入官方路由作用域、[#214](https://github.com/Pinvou/CodeWhale/pull/214) 强制 tool_choice 降级诊断中的 base_url 脱敏、[#221](https://github.com/Pinvou/CodeWhale/pull/221) 隐藏工具别名经门禁并路由到宿主可用性、[#227](https://github.com/Pinvou/CodeWhale/pull/227) malformed-arguments 哨兵载荷有界化（4 KiB）、[#183](https://github.com/Pinvou/CodeWhale/pull/183) DeepSeek strict 整形收敛到已文档化子集（请求级全有或全无生效）、[#231](https://github.com/Pinvou/CodeWhale/pull/231) 裸 MiniMax 官方主机纳入官方路由作用域、[#228](https://github.com/Pinvou/CodeWhale/pull/228) 搜索响应体设上限且重定向限同源、[#208](https://github.com/Pinvou/CodeWhale/pull/208) 工作区依赖刷新——advisory 下限、破坏性主版本（rmcp 3.13、rquickjs 0.15、jsonschema 0.61、vendored unicode-width 0.2.3）、TLS 提供方在全部 provider 安装点由 ring 切换到 aws-lc-rs、Cargo.lock 由 684 项收敛到 651 项（移除 36 个名字）、web 工具链刷新，并附带一个带签署 fixup 将 #220 的两处测试助手 provider 安装迁移到 aws_lc_rs）。本批依赖图变更经路径依赖的 CodeWhale crate 传导，父仓 `Cargo.lock` 随本批一并前移。此前 2026-12-17 口径（`a4ece58d9`，消费 #211/#210/#212/#203）见 `docs/fork-modifications.md` 的 2026-12-17 记录，更早的 2026-12-15 口径（`d9318226`，消费 #209）见 2026-12-15b 记录。
- 实测历史：上游 v0.9.12 `dcd4c200f` 之上 184 个提交，r1 `1fafee7e2` 之上 169 个；180 个带 DCO sign-off。未签名的提交为 [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) `f27672935`、[Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) `e9a7f48da1`、[Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157) `687358f7e`（CodeWhale 仓 squash 合入未携带签署；父仓侧跟进提交带签署），以及 2026-12-15 批次新增的 [Pinvou/CodeWhale#126](https://github.com/Pinvou/CodeWhale/pull/126) squash `302187fa46`——API squash 携带自定义正文时 GitHub 未追加签署 trailer，且 pinvou3-clean 的分支保护（4 必需检查 + 禁 force-push）使历史修补不可行；DCO 门仅作用于 pull_request 事件，公开门禁未受影响。Bing 通道的 16 个提交与 #140/#188/#204/#209/#211/#210/#212/#203/#215/#216/#217/#219/#222/#220/#213/#214/#221/#227/#183/#231/#228/#208 的 squash 全部带签署。保留已发布历史，不改写维护分支。
- 不可变 tag `pinvou-v0.9.12-r3` 仍在 `61cb769be5b33abc64f64da4272f5b39a8b6c1fd`；r1 仍在 `1fafee7e26b60a59457a43bce50c63aa2ad9dbaf`。公开门禁仍要求 gitlink 等于维护头并验证 r3 标签，未放宽任何条件。
- 实测 drift：718 files, +280218/-74524，净增 205694；`forkguard_*` 独立行为名（crates/tui 全量唯一 fn 名口径）460→468，guard 全 token 口径实测 471（登记下限仍为 64）；原生 Windows 证据仅适用于原记录的执行提交，不扩展为本次集成树已执行；当前父仓 CI 和最终集成树审核仍须独立确认。

- 升级前公开回退点是不可变 tag `pinvou-v0.9.5-r13`，head `f853f8f1566c57e6be40d5439a222a932aa79ef5`；同 SHA 的本地 branch `backup/pre-v0.9.12-sync` 只作便利引用。
- r1 已成为可消费的受保护基线；rN 收口时父仓 gitlink、维护分支和不可变 tag 指向同一 commit。
- 过渡期豁免（2026-09-11 起）：两次 rN 收口之间，父仓 gitlink 可沿 `pinvou3-clean` 领先不可变 tag 前进；期间 `scripts/verify-public-submodule.sh` 断言 gitlink 等于公开维护分支头、不可变 tag 仍钉在其收口 commit，rN 收口时在合并头切新不可变 tag 并恢复三方相等。
- 集成钉定窗豁免（2026-10-04 起）：父仓 PR 消费尚在评审的上游主题时，gitlink 可暂钉到重切集成头 `upstream/integration`（公开维护分支头 + 待上游合并的主题提交，见 `docs/fork-modifications.md` §0 集成钉定行）；窗口内 `verify-public-submodule.sh` 的「gitlink=维护分支头」断言按设计为红（`TRANSITION_BASELINE` 机制无法表达该态，故不走豁免开关而是登记为按设计红），重切时集成分支强推与 gitlink 改钉须同批落地，上游合并后按最终合并结果重切收口恢复。
- `.gitmodules` 不配置浮动 `branch`；发布后父仓 gitlink、维护分支和不可变标签必须指向同一 commit。
- 当前维护 4 个长期主题、3 个追加减量主题与 3 个已合入维护分支的主题：

  1. 宿主嵌入与路由边界
  2. 工具兼容与命令执行安全
  3. 嵌入上下文与技能来源
  4. 定时任务与运行生命周期
  5. 会话归档导出（T5，追加减量）
  6. 蜂群限流治理（T6，追加减量）
  7. 压缩检查点角色兼容（T7，已合入维护分支）
  8. roster 宿主 profiles 呈现（T8，追加减量）
  9. Custom wire 运行时路线（T9，已合入维护分支）
  10. Tachyon 思考强度方言（T10，已合入维护分支）

精确 commit、文件、理由和验证见 `docs/fork-modifications.md`。新增需求优先归入既有主题；只有形成新的稳定状态、验证和回退边界时才增加主题。

## 1. 核心原则

### 1.1 最小 fork

CodeWhale 提供 Engine、工具循环、Session、Skills、Commands、MCP、Hooks、Compaction、Fleet 和 Automation。扩展按以下顺序落位：

1. `pinvou3-app` bridge / `EngineConfig` / Tauri wrapper
2. bundle `instructions.md` / `SKILL.md`
3. MCP server / connector / plugin
4. 通用缺口提交上游
5. 只有必须进入底座生命周期、且不能由以上层完成的 Pinvou 语义才留 fork

Pinvou 的产品工具白名单、UI、工作区选择和业务策略留在 app；底座只提供通用配置入口和执行期硬约束。

### 1.2 规模软上限

- 总 drift 软上限：净增 1500 行（净增 = 新增 − 删除行数，与下方基线表述同口径）。
- 单文件 fork-distinct 改动软上限：200 行。
- 超过不是自动拒绝，但必须记录保留原因和减量顺序。
- 当前维护头及 drift 以 `docs/fork-modifications.md` 第 0 节为准（2026-11-10 那轮消费了已合入公开维护分支的 [Pinvou/CodeWhale#136](https://github.com/Pinvou/CodeWhale/pull/136)/[Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142)/[Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148)/[Pinvou/CodeWhale#150](https://github.com/Pinvou/CodeWhale/pull/150)/[Pinvou/CodeWhale#152](https://github.com/Pinvou/CodeWhale/pull/152)，未修改维护分支或固定标签）；当前轮次以第 0 节登记为准。历史 [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) 维护头 `f27672935` 相对上游 v0.9.12 为 `397 files, +53709/-21547`，净增 32162 行；其相对 `480bebf61` 的 `client.rs` +124/-5 保留同模型宿主 route limits 及两条结果式回归，归入既有 T1，不增加主题。
- v0.9.12 r1 相对上游为 `94 files, +5022/-944`，净增 4078 行；相对 v0.9.5 r13 的 `110 files, +10895/-1195` 已收敛。新增触达文件包含当前 Rust/rustdoc 发布 lint 的等价调整、评审要求的生命周期与评测结果式回归、API 搜索后备链可达性与错误提示修复、无调用上游比较 helper 的删除、精确登记官方 v0.9.12 与 Pinvou r1 模型可见工具契约的预算收口、有界的 macOS 冷启动构建超时和 overdue one-shot 投递，不增加 fork 行为主题。基线仍超总量与个别文件软上限，因为可靠 steer、受限轮最终分发、宿主 prompt/profile/Skills 所有权、Automation 生命周期和对应安全回归必须在 Engine/Task 原子边界内实现。减量顺序是：先上游化通用 steer 与逐轮安全，再上游化 Automation 生命周期，父仓迁移到窄 re-export API 后分批收窄 18 个 `pub mod` 兼容 facade，最后评估 prompt/profile/Skills ownership 是否能由稳定 host API 完全替代。

### 1.3 主题提交

- 一个主题只包含共享状态、验证和回退边界的改动。
- 小修 fixup/squash 回所属主题，不维护 catch-up 提交串。
- 每次升级从上游 release tag 直接阅读 4 个线性主题，不复用冲突批次作为长期历史。

## 2. 新 fork patch 决策

| 判断 | 处理 |
|---|---|
| app bridge / EngineConfig / instructions 能解决 | 放 app 或 bundle |
| 独立外部能力 | MCP server / connector / plugin |
| 所有 CodeWhale embedder 都受益 | 从最新 upstream main 提上游 PR |
| Pinvou 私有且必须在 Engine、SubAgent、Task 生命周期中原子完成 | 并入最接近的既有主题 |
| 与 4 个主题都不共享状态、验证或回退边界 | 评审后才新增主题 |

## 3. 同 PR 配套要求

新增或修改 fork-distinct 行为时，同一父仓 PR 必须包含：

1. `docs/fork-modifications.md` 对应主题更新。
2. `scripts/fork-guard.sh` 固定指纹更新。
3. 至少一条结果式 `forkguard_*` 行为测试；纯平台行为说明替代验证。
4. 上游测试因产品语义不再成立时明确标注原因，不静默删除。
5. `./scripts/fork-guard.sh --fast` 通过。

只更新 gitlink 且行为不变时，仍需更新基线、commit 和指纹；现有行为测试已覆盖时不强制新增测试。

## 4. 上游同步流程

### 4.1 同步前

```bash
git -C CodeWhale fetch upstream --tags
git -C CodeWhale branch backup/pre-vX-sync <current-fork-head>
git -C CodeWhale diff --shortstat <current-release-tag>..<current-fork-head>
./scripts/fork-guard.sh --fast
```

先核对父仓、submodule 和 worktree 状态。备份只建 branch，不删除用户 worktree 或未跟踪文件。

### 4.2 选择 merge 或 clean re-fork

以下任一成立时优先 clean re-fork：

- 上游重构 Engine、SubAgent、Prompt、Automation 或 crate 边界。
- 预计冲突超过 10 处。
- 旧 drift 超过软上限。
- 多个旧 patch 已被上游吸收。

clean re-fork 从 release tag 新建隔离分支，逐主题重表达仍必要的语义；不得把旧 fork 整包 merge 后直接把冲突结果当作新基线。

### 4.3 逐项判定

每个旧 patch 归入：上游已有、迁到 app/Skill/MCP、仍需 fork。重点检查：

| 面 | 必查内容 |
|---|---|
| embed/route | library API、`EngineConfig` 新字段、resolved route、事件结构 |
| tools/safety | canonical catalog、allowed/disallowed、宿主工具、文件上限、命令安全 |
| prompt/skills | static composer、ambient context、Skill 根、disabled 语义、fragment 上限 |
| automation | schema、conversation key、misfire、no-overlap、终态清理 |

### 4.4 同步后 gate

```bash
./scripts/fork-guard.sh --fast

cargo check --manifest-path CodeWhale/Cargo.toml -p codewhale-tui --lib --locked
cargo test --manifest-path CodeWhale/Cargo.toml -p codewhale-tui --lib --locked \
  forkguard_ -- --test-threads=1
cargo test --manifest-path CodeWhale/Cargo.toml -p codewhale-tui --lib --locked \
  --features benchmark-eval-controls forkguard_benchmark_ -- --test-threads=1

cargo check --manifest-path pinvou3-app/src-tauri/Cargo.toml --locked
cargo check --manifest-path pinvou3-app/src-tauri/Cargo.toml --all-targets \
  --features benchmark-hooks --locked
cargo test --manifest-path pinvou3-app/src-tauri/Cargo.toml --lib --locked \
  -- --test-threads=1
python3 scripts/architecture-guard.py
```

`fork-guard` 和自动测试不替代真实模型、GUI、MCP/OAuth 和定时任务端到端签收。

## 5. 上游贡献策略

- 从最新 upstream main 建净分支，一项通用语义一个 PR。
- 提交前扫描 `pinvou|qwen|vllm|gb10`，不得携带产品 fixture、私有注释或内部地址。
- 优先候选：通用 embedding route API、命令安全修复、Automation 生命周期修复。
- Pinvou 专用的提示词来源密封不直接推上游。

## 6. 发布边界

1. CodeWhale 先形成可按 4 个长期主题审阅的干净提交序列并完成底座测试；跨主题的生命周期安全收口可保留独立提交，但不得演变为未说明的 catch-up 串。
2. 父仓更新 gitlink、app 适配、`Cargo.lock`、fork 文档、guard 和升级报告。
3. 候选 review 分支可以为 PR 推送；只有获得明确授权后，才更新受保护维护分支 `pinvou3-clean` 并创建固定标签。发布前不得放宽“公开可达”验证来伪造完成。
4. 发布后复核远端 commit、不可变标签和父仓 gitlink 三者一致。
5. 清理临时 worktree/branch 是独立动作，不与升级默认捆绑。
