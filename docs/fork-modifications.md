# CodeWhale Fork 修改清单

> 术语约定：「Official」（含「Official 父仓」「官方」）指闭源官方仓 Pinvou/pinvou3；其 PR 编号（如 #2040、#2519）与 main 提交 SHA 属于该仓、不属于本开源仓，仅作同步溯源引用。不带 Official 限定的「父仓」沿用 fork-policy.md 口径指本开源仓（如 §11 父仓适配边界、§13 父仓 gitlink 门禁）；同步条目内闭源原文的裸「父仓」按其原文语境指官方仓，以条目所引 PR/SHA 归属为准。未加限定的 pinvou-agent 编号均指本开源仓。历史章节的既有用例不受本约定回溯改写：「官方 `v0.9.12`」指上游 CodeWhale tag，「官方 OpenAI」指 OpenAI 官方端点/目录。

## T6：有界模型限流恢复

底座实现已通过 CodeWhale #141 合入公开维护分支。本分支使用当前父仓维护引用，桌面和 Web 展示同一份恢复回执，并保持根轮次和子任务独立结算。运行时策略、配置默认值及恢复边界见[模型限流恢复](model-rate-limit-recovery.md)。历史候选的验证记录仅适用于其原始版本。

- 宿主转发器按子任务 `(agent_id, operation_id)` 跟踪等待回执，同一子任务并发操作互不覆盖；观测点缺失 `operation_id` 时仅在同回合匿名候选唯一可判定时复用原合成身份（绝不跨写歧义匿名项、绝不跨回合匹配匿名终态），歧义时按 per-agent 单调序号合成新身份盖回，无法匹配的匿名终态保留原 `operation_id: None` 透传而不伪造合成卡片身份或 tombstone。操作 tombstone（有界 FIFO 1024 条）只针对回合终结态回执（`recovered`/`interrupted`）与 worker 终态结算——明确不含 `cancelled`/`stopped`，因底座在同名 `operation_id` 上可能在超时 future 丢弃或内层重试停止后重新打开该操作（同一操作的 `waiting → cancelled → waiting` 保持活跃）；迟到的 waiting 重放只对已 tombstone 操作拒绝而不阻塞同 agent 新操作。pending 表上限 256 条、键长上限 128 字符；超出上限淘汰最旧 pending 项时同步产出并入队 `stopped` 结算回执与行，不遗留未关闭卡片；worker 终态结算该 agent 全部剩余在途操作并记录终态计时。
- 恢复回执的计时持久化由转发器独占的单条有序后台写线程串行执行，不占事件循环线程；实时通知同步发出并入队而不等待全局 `scheduled_mutation`，写线程入队失败与线程创建失败记录 `eprintln!` 诊断（入队失败每写线程只记一次）。正常事件流关闭的 `finalize` 先把剩余子任务等待结算为 `stopped` 并同步发出/入队，再在有界超时（2s）内刷空写线程，全部发生在写 `assistant_done`/发 `chat:done` 之前；`TurnComplete` 与回收路径同样在写 `assistant_done`/`chat:done` 前等待有界写线程刷盘/排干（回收经按会话注册的 writer `watch` 完成信号在有界预算内等待已关闭写线程排干，超时任优雅降级记日志继续终态，绝不卡死 UI）。abort/`Drop` 同步结算并入队剩余 `stopped` 通知并立即关闭 sender，而 `join()` 放到分离的 teardown 线程执行，运行期 worker 与被中止任务回收绝不阻塞在磁盘 IO 上。
- 前台恢复回执继续按当前回合 `turn_id` 过滤（仅 `agent_id` 缺失时生效）；子任务回执持久化在独立 `agent:<id>` 组，携带来源回合 id 也不被前台过滤器丢弃。前台分组在入队准入时捕获：准入时的 `Some(turn_id)` 在该轮次结束后仍归属原轮次，准入时的 `None` 在写入时绝不重新归因到后续新轮次（`record_model_recovery_with_group` 对前台 `None` 跳过落盘，仅旧版 `record_model_recovery` 保留写时活跃轮次查询）。

## T1：临时模型沿用宿主 HTTP 策略

- [Pinvou/CodeWhale#151](https://github.com/Pinvou/CodeWhale/pull/151) 提供内存专用的宿主策略。Official PR #2472 使用冻结路线的 `Config.model_http_policy`，主模型、HTTP/1 回退和独立视觉都继承同一策略。视觉模型配置保留原有三个字段。
- 临时模型公网分类、DNS 工作预算、地址快照及代理、重定向限制留在 App。详细契约文档随对应 App 代码批次另行回流，此处不重复展开。

## 已集成底座契约与宿主接入：终态错误来源（T1，2026-11-11）

- 同一 `TurnComplete.error` 可来自模型请求/流，也可来自本地 REPL、预算或 panic；宿主不能从采集点、路由、advisory 错误或文字还原来源。最小来源契约已由 CodeWhale [Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142) 并入公开维护分支；本 PR 在现有 `TurnErrorSource` 契约上接入宿主诊断，不替换真实模型 client 或改变预检/路由生命周期。
- `run_turn` 内的选中错误与 `TurnErrorSource` 成对保留、清空和覆盖；只在终态失败选定时写入本轮 `TurnContext`，随同一 `TurnComplete` 交付。实际 client 请求/流错误为 Model，本地请求准备、REPL、预算等为 Runtime；其他终态及未知来源为 None。panic、取消、重试、错误文本和既有结果状态保持原契约，无跨轮错误缓存。
- 仅内部 Engine 事件增加可选来源，不扩展 wire/遥测字段；现有 protocol projection 明确忽略它。宿主保留模型原错误后才合并本地持久化错误，ACP 只在当前 prompt 失败边界赋予来源，普通终态保守降级；诊断写入按任务→诊断锁顺序验证当前已接纳 attempt、turn、租约及同源上下文；历史消息观察不能为待接纳提交选择 turn，匹配 attempt 的接纳事件才建立或校正归属。新增私有 attempt 缓存字段缺省兼容旧缓存，不扩展遥测字段。本地受控模型 transport 经真实 Engine，验证初始请求错误、流读取错误、provider error frame、真实 Python REPL CSV EOF 及下一用户回合恢复；默认 bash 工具增加实际 shell 语法错误与非零退出事实，退出码由宿主 shell 决定（Windows 默认 PowerShell 不是 Bash）。测试边界不是 live provider/Linux 原事故或发布构建。
- 父仓 gitlink 对齐公开维护提交 `6f7a3a748f408568468ace45aa5cdbb34f882d73`，保留 [Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142) 的终态来源契约以及之后的维护修复。原本地候选仅为历史审核来源；未移动任何 CodeWhale 维护分支或标签，`verify-public-submodule.sh` 的公开可达性门禁保持不变。
- Official 侧完整 fork guard 显式选择带 `behavior-telemetry-test` 的独立 `behavior_telemetry` 测试目标（该目标接线为 Official 独有，开源侧 `fork-guard.sh` 无此目标），并以完整测试路径和恰好一次执行校验生产者来源回归；普通 `--lib forkguard_` 不包含该目标，`--fast` 仅检查指纹。严格终态校验仍编入真实 lib 测试目标；来源与采集点断言同时覆盖模型、ACP prompt 及两类本地运行时。

## 本轮同步接线：冷启动所有权与有界拆除（2026-10-13）

- 按用户最新确认，本轮为远控 v1 接入主模型 Responses（含原生图片输入），不扩视觉兜底协议。显式 openai_responses 与官方 OpenAI GPT 目录路线均导出正确 wire，B 与 Relay 独立复算；伪造 Chat/Responses 标签拒绝，不改写原 SavedModel 预设，不改 CodeWhale 源码。视觉兜底仅接受 Chat；远程 Responses 主模型不会被 Chat-only image_analyze 自动复用，原生图片路径不受影响。普通本地 Responses 行为保留。
- 独立审核发现的协议劈叉由纯 core/model_wire.rs（Official 独有路径，开源侧与钉定底座 gitlink 均无此文件）收敛：既有 host/prefix 规则原样提取，传输路线的 host/vendor/preset/model 协议判定与 bridge 实际落点一致；DeepSeek host 与 vendor 优先级纳入校验。锁定任务不再读取 B 宿主的 PROVIDER/MODEL 环境钉来压制 wire，普通本地环境优先级保留。覆盖主模型接纳/运行时物化、伪造 wire/vendor、Chat 视觉兜底、原生图片、环境隔离及跨 JS/Rust 共享正负向夹具；未发布协议直接同批更新 allowlist 与固定合同摘要，不留开发协议兼容分支。

- Official 仓 main 的 #1808（Official 独有编号，开源侧无对应 PR/提交）的有界提交、终态落盘 join 和 Shutdown 拆除，与远控栈的冷启动守卫共存。会话加载仍在 spawn 前；新引擎以 `ColdEngineCustody`（Official 独有类型，开源侧无）托管，非阻塞 SyncSession 入队后才公开 entry。加载失败不生成引擎；同步失败、取消或公开冲突不得发布不完整引擎。
- 不复用 main 原来的 load-after-spawn 错误分支：其 wrapper 已无调用前提，改由守卫覆盖全部未公开退出路径。Drop 同步 cancel、abort forwarder、按 CancelSubAgents→Shutdown 尝试入队；仅 Shutdown 未送达时，在不持 turn gate 的后台接入 main 的 `bounded_teardown_shutdown`（首发最多 5s，后续重试最多 60s）。含 CancelSubAgents 的剩余操作仍按原 FIFO 有界重试；闭包持有旧 AppEngine，保留其 bridge/私有 Skills，不引用 pool 或新实例。
- 保留 main 两个 Shutdown 通道结果测试；将旧“两处 hydration wrapper 调用”静态钉迁到 preload→spawn→custody→try_sync→publish 顺序和守卫实际有界接线，并补充真实 AppEngine mailbox 满载/单剩 Shutdown、资源托管及不误伤 resident 回归。无 runtime 时继续同步 best effort、不 panic；入队不等于 provider 已 join，持续卡死仍可能留下旧引擎任务。

## T2 增补：工具 schema 策略独立于工具调用选择（依赖 CodeWhale #176/#179，均已合入公开维护分支）

- 状态：已随底座合入（依赖解除）。[Pinvou/CodeWhale#176](https://github.com/Pinvou/CodeWhale/pull/176) 与 [Pinvou/CodeWhale#179](https://github.com/Pinvou/CodeWhale/pull/179) 均已合入公开维护分支；父仓 gitlink 改钉实际公开维护提交 `75b08f7e4379652b4b862ff7e40767ba082ccf15`（含 #176 的 Moonshot 工具契约改动与 #179 的策略拆分，v0.9.12 上游之上 142 个提交），过渡窗口与候选 gitlink 登记（原 `d46430704359cd41817811054188803f280c091d`）随之回收；公开维护头与父仓基线仍以第 0 节为准。
- 底座策略：`tool_schema_policy = "auto" | "relaxed"` 独立于 `strict_tool_mode`。`auto` 保留逐工具 `strict` 值及既有严格准备流程；`relaxed` 在 Engine 层将每个选中工具设为 `Tool.strict = Some(false)`，跳过额外严格 schema 准备并保留选中 schema，且不改变 `tool_choice`。父请求、deferred 激活、preview 与子代理共用同一投影；显式 `Op::SetToolSchemaPolicy` 负责运行时 reload，普通 route install 不覆盖宿主自有 `EngineConfig` 策略。Provider 各自的 schema normalization 与 strict 字段移除规则继续生效，因此不宣称所有 provider 都收到 `function.strict = false` 或逐字不变的 wire schema。
- 宿主接入：Pinvou 固定 `strict_tool_mode = false` 与 `tool_schema_policy = ToolSchemaPolicy::Relaxed`，即自动工具选择与宽松 schema 解耦；仅在显式 `EngineConfig` 构造处设置，不复制到 `DtConfig` 形成第二事实源。新增 `forkguard_relaxed_tool_schema_preserves_automatic_tool_choice`，同时钉住两项配置。此策略不改变工具白名单、权限或执行边界。
- guard 同步：APP 指纹钉宿主 `Relaxed` 构造与结果测试；T2 指纹钉 `ToolSchemaPolicy::Relaxed` 投影、策略/tool_choice 独立性、Moonshot registry-to-wire 及子代理 surface。第 2 层新增三个非 `forkguard_` 命名测试的 pinned runner，逐一要求 `1 passed`，防止改名或删除后静默 no-op。
- 验证边界：CodeWhale #179 的完整 Clippy 与排除既有环境失败后的 workspace 测试证据由该 PR 记录；宿主侧实际执行 `forkguard_relaxed_tool_schema_preserves_automatic_tool_choice`（1 passed）、`cargo fmt --check`、`./scripts/fork-guard.sh --fast`（全部新旧指纹通过，仅候选 gitlink/提交数与尚未推进的公开基线检查不符）及后续父仓适用门禁。未进行 live provider 调用；候选通过不等于公开维护头或最终集成树已验收。

## 已合入维护分支：压缩检查点角色兼容性

- T7：将带类型的 Agent 拓扑检查点放到最近一次真实用户输入之后、该轮 assistant/tool 链之前，包括压缩摘要位于链尾的情况。Chat Completions 发送前把结构化识别的当前格式摘要移到其保留轮次之前，并把该摘要与拓扑检查点合并进这条 user 出站消息；普通用户引用摘要标记不会触发重排。修复范围是压缩流程自身产生的尾部 `tool -> user`，客户报错原文为 `SSE stream request failed: HTTP 400 Bad Request: response_role: "user"`（SSE 载体）；存储历史及工具调用/结果 ID 不变，会话固定的系统前缀也不变。
- T7 后续批次（2026-09-22/23，[Pinvou/CodeWhale#63](https://github.com/Pinvou/CodeWhale/pull/63)–[Pinvou/CodeWhale#76](https://github.com/Pinvou/CodeWhale/pull/76)）：[Pinvou/CodeWhale#73](https://github.com/Pinvou/CodeWhale/pull/73) 把检查点识别族迁至 `history_recognition` 叶模块（行为不变，识别族与 `compaction/last_round.rs` keep/recompact 过滤的关联已注明）；[Pinvou/CodeWhale#65](https://github.com/Pinvou/CodeWhale/pull/65) roster 列举宿主 profiles（该主题后续归入 T8，见第 10 节）；restore 载体 provenance 锚定（原 [Pinvou/CodeWhale#74](https://github.com/Pinvou/CodeWhale/pull/74) 已批准，因服务端分支丢失事故脱绑）由 [Pinvou/CodeWhale#76](https://github.com/Pinvou/CodeWhale/pull/76) 按同一内容重建并经确认随本批合入（`61cb769be`）。
- 未覆盖的相邻真实 user：多次压缩后保留的**真实**用户消息之间因中间轮次被裁掉而在出站线上相邻（`retained_user_messages` 默认保留 20k token 的用户消息，测试 `compaction_does_not_merge_unrelated_adjacent_user_messages` 固定 `[user, user(summary+prompt), assistant, tool]`）。本修复刻意不合并真实用户轮次——那会改变模型看到的轮次边界——因此若某路由的模板同样拒绝相邻 `user -> user`，该路由在多次压缩后仍会 400。现有证据只有上面那条尾部形态的报错原文，未做客户服务重放，无法判定模板对相邻**真实** user 的容忍度；该场景需要路由相关的出站测试与修复，属本 PR 范围外。
- 父仓配套：`pinvou3-app` 的模型服务错误分类把两种载体的 role/模板 400 都归为请求格式卡片且不提示重试——SSE 包装的 `HTTP 400 ... response_role: "user"` 与流式之外的 `Invalid request (400): ...`（`LlmError::InvalidRequest` 的 Display 文本）。卡片文案只说明请求格式被拒，不声称具体线形已修复，因此上述未覆盖场景不会误导用户。分类器按文本形态匹配、刻意保持宽松：含 `server error` 字样的 400 体仍归可重试的 `server` 类，带引号的 JSON-KV 形态 `{"response_role":"user"}` 不命中 `response_role\s*:` 分支而落回未分类。这两处宽度已登记，如需收紧另开改动。
- 父仓配套（pinvou-agent#911，2026-11-25）：`pinvou3-app` 的展示层现在按结构识别带 provenance 戳的压缩检查点载体（恰好两个文本块：首块以摘要头开头、次块逐字节等于出处戳），在历史重放、codex 原生 lane 水合、`/edit` 切片边界与子代理转录投影处把它们还原为系统通知或跳过（自动标题与 steer 匹配消费同一展示文本分类器）。识别族在 `shared/bridge-messages.js`（classic）与 `shared/internal-message.mjs`（ESM）逐语义孪生，`features/conversation/deepseek-conversation.js` 的序号跳过口径同步对齐；8 组 parity 矩阵（1 个 stamped 正例 + 7 个对抗形态：裸摘要头、旧版标记、伪造戳、多余块、非文本首块、cache_control、正文引用）由 `tests/code_native_lane.test.mjs` 双侧钉住，历史重放（`tests/history_replay_model_facing_text.test.mjs`）、原生 lane 水合与 `/edit` 边界（`tests/interaction_write_routing.test.mjs`）各有专属行为测试。远程准入只间接消费该族：stamped 载体的展示文本读为空，末条用户文本去重不再把它当作用户轮次，该处没有专属检查点测试。识别阈值刻意收窄到 stamped 形态：裸载体（用户粘贴摘要头）保持上屏，与同 PR 引入的场景载荷还原「宁可少剥也不吞用户内容」口径一致；display-only，落盘消息、模型上下文与导出归档不受影响。
- 这是可复用的 CodeWhale 修复，已在 `Pinvou/CodeWhale#62` 通过审核并 squash 合入 `pinvou3-clean`（`2ab5e64b5`）；审核证据取自候选分支 head `abadae45d`（其已把维护分支 `92427bd8d` 并入），候选树与 squash 提交树同为 `32880a95`，内容等价。修复前持久化的会话由该修复在会话载入/恢复时自动修正，不再要求新建会话，也没有独立的迁移工具。父仓 gitlink（`7fc36e587`）已包含该提交，公开可达性门禁按过渡期口径验证通过。
- 回归测试 `forkguard_compaction_topology_preserves_tool_round_boundary` 覆盖空/活跃 Agent 拓扑及重复压缩；`forkguard_compaction_tool_round_has_valid_chat_wire_roles` 校验完整出站角色序列和工具 ID；`compaction_marker_quoted_by_user_keeps_wire_order` 覆盖普通用户引用标记；`forkguard_restored_pre_fix_session_has_valid_chat_wire_roles`、`restore_replaces_a_pre_provenance_carrier`、`replay_replaces_a_restored_topology_carrier_instead_of_stacking` 覆盖修复前会话的恢复修复，`restore_keeps_a_user_turn_that_quotes_the_summary_header` 与 `compaction_checkpoint_is_never_the_edit_target` 覆盖恢复层删除边界与 `/edit` 归属。既有拓扑测试继续覆盖终态和用户仿冒消息。
- 审核跟进 `0d679a5e8`：检查点 carrier 改按结构识别（首块以摘要头开头、其余块为引擎写入的来源块），恢复层把遗留 carrier 移到放置锚点、再次压缩丢弃被取代的已恢复 carrier 而不是叠加第二份；保存期放置、恢复修复与请求期重排现在共用同一套锚点定义（此前三份实现已在「哪些消息算 prompt」上漂移）；0.9.6 之前的旧 header carrier 同样被识别与重排；普通用户粘贴完整摘要头不再在恢复时被静默删除，且在被覆盖统计豁免的路径上也不丢；程序生成的检查点不再被 `/edit` 当成可编辑轮次。
- 范围边界：本 PR 不额外提供历史迁移入口；修复前持久化的会话在会话载入/恢复时按上述结构识别与放置锚点自动修复。手动 `/compact` 的旧风险（恢复后的拓扑检查点仍留在工具结果之后）随之消失；本 PR 不覆盖已载入内存副本的在线迁移，也不做客户服务重放验证。压缩流程之外，后台子 Agent 的完成、失败或等待事件，以及 LSP 诊断、步骤预算、子 Agent 协调、输出截断和基准预算提示，都可能在工具结果后产生 `tool -> user`。真实用户的中途补充和中断恢复也可能形成相同序列，但不能在不改变用户意图的前提下重排。这些独立场景需另行设计路由相关的出站测试与修复；CodeWhale 仓库未启用 Issues，暂记录在本清单与 PR 审核讨论中。
- 已知后续项（CodeWhale 侧，非本 PR 阻塞，同样记录于此）：`is_compaction_summary_text` 在 `0d679a5e8` 之后失去最后调用者成为死代码（`pub`，无编译告警）且其文档注释仍描述为在用；`chat.rs` 中退化孤儿 tool-result 分支的注释仍称该请求保留严格模板拒绝的线形，实际会丢弃孤儿并只发一条 `user`；以精确 header 开头的真实轮次在「无系统提示检查点」的恢复路径、以及 `retained_user_messages` 生成的单块保留副本在下一次压缩时被丢弃这条链路，仍缺回归测试。

> 本文是 Pinvou 对 CodeWhale fork 的单一现状清单。
> 维护策略见 [`fork-policy.md`](fork-policy.md)，升级证据见 [`codewhale-upgrade-0.9.5-to-0.9.12.md`](codewhale-upgrade-0.9.5-to-0.9.12.md)。
> English: [`fork-modifications.en.md`](fork-modifications.en.md)

## T2: shell environment guidance (integrated upstream as CodeWhale [Pinvou/CodeWhale#50](https://github.com/Pinvou/CodeWhale/pull/50))

- Integration status: resolved by the 2026-09-11 backlog batch. [CodeWhale PR #50](https://github.com/Pinvou/CodeWhale/pull/50) merged the re-ported candidate as `1d9ee26e6` (a re-port of [fork PR #42](https://github.com/Pinvou/CodeWhale/pull/42) onto v0.9.12 r1), and parent PR [pinvou-agent#482](https://github.com/Pinvou/pinvou-agent/pull/482) advanced the parent gitlink to `ae7e3fb36f89486f30d41b28ae0eaaa516ae4740`, which includes it. The public-submodule gate passes in transition mode: the immutable `pinvou-v0.9.12-r1` tag stays at `1fafee7e26b60a59457a43bce50c63aa2ad9dbaf` while the gitlink rides the public maintenance branch ahead of it, so this PR no longer pins a separate candidate ref.
- Review: [Pinvou/CodeWhale#42](https://github.com/Pinvou/CodeWhale/pull/42), from `zhuowp/CodeWhale:fix/shell-environment-guidance`. The reusable upstream contribution is [Hmbown/CodeWhale#5900](https://github.com/Hmbown/CodeWhale/pull/5900); its source review and compiled verification are separate from the fork integration that has now landed.

- The `Bash` tool description and `command` parameter now share guidance from the existing execution dispatcher. PowerShell, cmd, POSIX sh, Bash, zsh, and other custom shells receive matching syntax guidance. Tool names, permissions, execution, aliases, and read-only argv behavior remain compatible. On the v0.9.12 re-port, the model-visible lowercase `bash` contract surface is unchanged; extending the aligned guidance to that surface is a separate scope decision for review.
- The shell guidance fix is one of the registered post-r1 commits (CodeWhale PR [Pinvou/CodeWhale#50](https://github.com/Pinvou/CodeWhale/pull/50), `1d9ee26e6`) inside parent gitlink `ae7e3fb36f89486f30d41b28ae0eaaa516ae4740`; at review time the candidate drifted 3 files, +207/-2 above the r1 head. Upstream main still contained the login-shell-only description when inspected on 2026-09-05.
- Coverage: `shell_guidance_matches_each_interpreter`, `forkguard_shell_catalog_guidance_matches_execution`, and the opt-in `export_shell_guidance_eval_fixture` for live model comparisons. The application removes Unix-specific default examples from shared instructions, browser HTTP verification, and attachment analysis guidance.
- Live-model methodology, measured results, and verification limits: [shell guidance evaluation](shell-guidance-evaluation.md).
- Review follow-up: preserve zsh's `=command` warning and provide Bash/POSIX quoting, pipelines, heredocs or syntax exclusions, and utility-portability guidance. Unix `$SHELL` paths represented as `Custom` receive the same guidance as built-in Bash/sh variants; cmd and fish have their own syntax notes. Covered by `shell_guidance_preserves_unix_shell_contracts`.
- Guidance selection uses one `match`, with a PowerShell-family guard shared with execution and a dedicated text constant. This structural refactor preserves custom PowerShell detection and model-visible wording.
- All shell-specific guidance now lives in named constants, including cmd, fish, and the shared fallback. A before/after comparison across 14 shell cases confirmed identical output after constant extraction.
- Following the 40-call curl ablation, remove the tool-level curl alias reminder only. Preserve the other PowerShell guidance and application instructions used in that experiment; both arms achieved 19/20 correct executions with no shell mismatch errors.

## Web JSONPath upstream backport (integrated; historical candidate evidence, #756)

- [上游 #7046](https://github.com/codewhale-hq/Codewhale/pull/7046) 于 2026-10-22 以 `b9619942905ac4b62752a579ca8937467d0486fc` 合入。`4164aa6fd` 在公开维护提交 `083cebfd9` 上通过 `git cherry-pick -x` 保留原补丁、消息及贡献者署名；包含该 pick 的候选分支 tip `4bf5e0894` 保留在 `integration/jsonpath-upstream-7046`，用于历史溯源。实际维护分支通过 CodeWhale#117 的 squash `ea9fdc90f` 集成，父仓已由 Official #2087（community#750 的回流 PR）消费此基线。此项属于既有 T2，不新增 fork 主题。
- 边界：本次回移只对齐上游 Web schema 文案和真实 parser 契约，不改变 parser、网络策略或执行。更完整的双引号键/非负索引/ASCII 点字段/对象通配符说明及既有带引号键内 `]` 扫描限制留作后续；当前状态、计数和测试由既有基线登记负责。

## T3 增补：技能索引幻影工具修复（#56 已合入为 `72e98fd89`）

- 状态：[Pinvou/CodeWhale#56](https://github.com/Pinvou/CodeWhale/pull/56) 已合入为 squash `72e98fd89`（2026-09-17），并随 2026-09-17 批次把公开 `pinvou3-clean` 推进至 `92427bd8d`（候选分支原 `ae7e3fb36` 之上共 8 个提交：事故现场 `c34c3a430`、同类清扫 `f81528358`、两段式激活收口 `a2e21fcf9`、拼车剥离 `18f7c7b15`、复审去重与守护加固 `9f46ac5f0`、复审第五轮收口 `be2b2fe92`、复审第六轮同类收口 `4eb487cd3`、复审第七轮一致性收口 `dc1f391d6`）；父仓侧白名单/常载与指令适配随父仓 PR #490。候选期 `CANDIDATE_HEAD` 登记随落地回收，父仓 gitlink 恢复指向公开维护分支头，`verify-public-submodule.sh` 恢复绿。
- 问题（品悟「运动打卡」会话实测）：底座渲染的技能索引 Usage 教模型直接调 `load_skill(name="list")`，但 `load_skill` 是 deferred 工具、不在首轮目录；子代理 prompt 的 `## Skills` 段同样教它调 `load_skill`，而子代理首轮活动集按设计不含该工具（技能经 `tool_search` 发现）。模型陷入「索引说有、工具列表里没有」的思维链混乱。
- 修复：Usage 首条补兜底——`load_skill` 不在当前工具列表时先用 `tool_search` 激活；子代理技能段改为教 `tool_search` 发现路径。`tools/skill.rs` 在 r1 线上已无 File-family 引用，本次不改动该文件。复审补齐同类残留：底座内置 `mcp-discovery` 技能的 `registry_sync` 命令加工具存在性自条件，并停引退役别名 `exec_shell`（目录名为 `bash`）；子代理 `## Skills` 头串对连 `tool_search` 也缺失的空工具集子代理保持诚实；技能省略尾行补同一 `tool_search` 兜底；新增 engine 回归把 `MCP_REGISTRY_FIRST_INSTRUCTION` 与注册 `ToolSpec` 名互钉，任一侧改名即红，防宿主白名单耦合静默失效。对抗复审补齐提交（PR 第二个提交）继续收口同类残留：`mcp-discovery` 步骤 1 改为「先 `tool_search` 激活、激活不到再如实宣布不可用」的统一话术（原生 host 上该工具 deferred 可搜索，旧文案会教模型放弃可达能力），教带 `query` 的可成功调用并如实描述八条评分匹配契约，前言停称「常驻 active surface」，步骤 3 对 `start_registry_mcp_server` 加门控；插件来源索引行与省略尾行补 `tool_search` 兜底，Usage/尾行对 `tool_search` 也缺失的表面（ACP、allowlist 收缩 exec）保持诚实；子代理头串覆盖第三类子代理（显式 allowlist 留 `tool_search` 但过滤 `load_skill`）；捆绑 `pdf`/`help` 技能停引隐藏兼容别名 `File`（改引 `read`），`best-of-n` 对 `create_goal` 加存在性门控（子代理注册表整体移除该工具）；新增捆绑技能退役/隐藏名清扫回归与 best-of-n 门控回归。第三轮对抗复审补齐提交（PR 第三个提交）修正上轮门控自身的可见性误降级：`mcp-discovery` 步骤 3 对 `start_registry_mcp_server` 改用与步骤 1 相同的两段式（激活不随 `registry_sync` 联动，逐名激活），前言如实披露 start 工具还依赖 MCP pool 初始化，步骤 4 补「连接的工具次轮会再 deferred、先 `tool_search` 再调」；`best-of-n` 为 `create_goal`（每个存量 host 首轮都 deferred）补 `tool_search` 激活路径，并对子会话整体缺席保持诚实；父上下文子代理结果提示改引首轮必活的 `read`/`bash`（原文引用隐藏别名 `File`——其 `list` 动作实为 FileTool 真实可分发的 action，缺陷在别名本身永不进入模型可见目录而非动作不存在；测试钉一并反转并纳入 forkguard 集）；捆绑技能 denylist 删除误列的活工具 `list_dir`、补齐注册表隐藏别名与 canonical 退役名；`MAX_REGISTRY_MATCHES` 与「eight」文案编译期互钉。复审第四轮（第五提交 `9f46ac5f0`）做提示词去重与守护加固：技能索引 Usage 首条与 `mcp-discovery` 步骤 1 保留为激活兜底的唯一教学点，插件索引行、技能省略尾行与 `mcp-discovery` 步骤 3 改为按引用复用（`as in step 1`）不再重复整句兜底，子代理 `## Skills` 头串压缩为同一单句模式——降低模型上下文占用且信息无损；`mcp-discovery` 前言精确化（pool 初始化只辖 start 工具，`registry_sync` 仅需 MCP 支持即注册）；捆绑技能 denylist 删除从未存在于任何注册表的臆测名 `Read`/`Write`/`Edit`、补齐 `git_diff`/`git_log`/`git_show`/`git_blame`/`agents/coordinate` 退役名并订正跟踪注释，注释披露 BUNDLED_SKILLS 扫描范围不含 `v4-best-practices`/`feishu`；「eight」文案的指令侧与 `registry_sync` schema 侧补测试钉（与编译期常量钉共同锁三处）；父上下文提示测试注释的「every stock host」表述订正为「默认原生活动集注册处」。复审第五轮（第六提交 `be2b2fe92`）修正第四轮去重后的两处过强声明并补齐同类残留：技能索引 Usage 与子代理 `## Skills` 头串此前称 `tool_search` 也失败时「本会话无法加载技能」，实际已注册的 deferred 工具被直接点名会当场注水并提示重试（`maybe_hydrate_requested_deferred_tool`），两处改为「仍缺就照名字直接调——已注册工具按需注水——该调用也失败才继续无技能」；GOAL_CONTINUATION_PROMPT 停止无条件命令 `update_goal`（存量 host 首轮 deferred，host 侧 `/goal` 建的目标会因工具缺席而静默失效），改为教 `tool_search` 激活路径；父上下文子代理提示的 `handle_read` 引用补同样的激活路径；mcp-discovery 测试钉的空输入归因订正（schema 必填 `query` 字段、拒绝空值的是 host 侧校验）与 `MAX_REGISTRY_MATCHES` 断言文案订正（「eight matches」而非「eight scored matches」）；新增 `forkguard_goal_continuation_names_tool_search_activation`、`forkguard_omitted_skills_line_stays_short`（承接第四轮退役的省略尾行守护）等守护钉。复审第六轮（第七提交 `4eb487cd3`）收口全新对抗扫描发现的同类残留与证据契约缺口：`MCP_REGISTRY_FIRST_INSTRUCTION` 此前以「must call」命令两个存量 host 均 deferred 的工具（`registry_sync`/`start_registry_mcp_server`）且无激活教学、无可用性门（注入面为全部启用 MCP 的会话系统提示词），现改为教两步激活、不可达时如实降级本地工具，并披露 start 工具激活不随 `registry_sync` 联动；附在 `registry_sync` 结果上的 `REGISTRY_FIRST_PROMPT` 补 start 工具激活路径；worker 记录中配对 `transcript_handle` 与 `handle_read` 的全部 prose（takeover 目标、会话投影、transcript artifact 描述、各 `handle_read` 推荐状态的 reason）经共享常量 `HANDLE_READ_ACTIVATION_HINT` 统一携带激活提示（takeover/投影两句重复文案同时抽为共享函数）；`/agent` 派发简报与 bare `/goal` 简报补 `handle_read`/`create_goal` 激活教学；`GOAL_CONTINUATION_PROMPT` 与父上下文提示在 `tool_search` 之外补直呼兜底（allowed_tools 收缩会剥掉 `tool_search` 本身）；web/fetch 溢出元数据补 `evidence_available: true`，使引擎按 shell 截断溢出的同一契约在次轮自动激活 `retrieve_tool_result`（溢出尾行早已点名该工具，此前却不会被激活）。复审第七轮（第八提交 `dc1f391d6`）修复全文审阅后的剩余一致性缺口：`/agent` 派发简报与 bare `/goal` 简报此前只教两段式 `tool_search` 激活，而 allowed_tools 显式收缩会剥掉 `tool_search` 本身（目标续轮与父上下文提示的守护钉早已要求直呼兜底），两处补第三级直呼兜底并扩测试钉；`HANDLE_READ_ACTIVATION_HINT` 提为 `pub(crate)`，父上下文提示改为复用常量（渲染文本逐字节不变）；fetch_url 的 `evidence_available` 实际覆盖该工具写入的全部 artifact——二进制 PDF/媒体保存路径也打标（行为正确：否则保存指针行是死路），注释与断言消息由「溢出专属」订正为如实描述契约；捆绑技能幻影 denylist 提升至模块级并新增 canonical 清单（`RETIRED_TOOL_NAMES`/`HIDDEN_COMPAT_TOOL_NAMES`）子集锚定回归，未来新增隐藏别名不再静默漏扫；订正一处测试断言消息的续行空格事故。
- 覆盖：`forkguard_skill_index_usage_names_tool_search_activation`、`forkguard_subagent_skill_catalog_uses_tool_search_discovery`、`forkguard_mcp_discovery_skill_conditions_registry_commands`、`forkguard_registry_first_instruction_names_registered_tool_specs`、`forkguard_bundled_skills_cite_no_hidden_or_retired_tool_names`、`forkguard_best_of_n_goal_tool_is_availability_gated`、`forkguard_subagent_context_hint_names_active_tools`（由既有 `subagent_results_are_summarized_before_parent_context_insertion` 反转钉入 forkguard 集）、`forkguard_goal_continuation_names_tool_search_activation`（第五轮）。省略尾行兜底随去重并入 Usage 单点教学，`forkguard_omitted_skills_line_carries_tool_search_fallback` 随之退役，第五轮以 `forkguard_omitted_skills_line_stays_short` 重建守护（防去重静默回潮）；第六轮新增 `forkguard_registry_first_prompt_teaches_start_tool_activation`、`forkguard_worker_record_hints_teach_handle_read_activation`、`forkguard_slash_agent_dispatch_teaches_handle_read_activation`（另为 registry-first、目标续轮、父上下文提示、bare `/goal` 与 web 溢出测试补断言）；第七轮新增 `forkguard_phantom_denylist_covers_canonical_lists`（slash-agent 与 bare `/goal` 两钉补直呼断言）；fork-guard T3 指纹相应为 33 条（新增 34、随去重退役 1）。
- 搭车披露（已剥离）：PR 首个提交（`c34c3a430`）曾同时携带基线门禁修复（engine/tests.rs clippy `map(Ok)`、CHANGELOG 切片重同步、v0.9.11→v0.9.12 事实文件刷新）。按 CONTRIBUTING 的 changelog 政策（PR 携带 changelog hunk 会被要求剥离）与车道核查（facts/web 检查只在 master/main 触发），候选第四提交已将其整体剥离，移入专门的 [CodeWhale#60](https://github.com/Pinvou/CodeWhale/pull/60)；#56 净 diff 现为纯主题。已知遗留（第四轮订正描述）：`workflows/stopship.workflow.js` 侦察简报仍引用隐藏别名 `File` 的 `search_content` 动作。实证现状比此前登记的更严重：真实子代理会话的执行入口 `execute_from_surface` 对不在该子代理 policy-filtered 目录中的名字直接失败，而 `File` 因 `model_visible=false` 进不了任何模型可见目录，故该调用在活会话中会被目录闸拒绝（explore gate 首步必失效）；「按别名可分派」仅在绕过目录闸的直接 `registry.resolve` 层（如回放测试）成立。它属仓内发布验收 fixture 而非随附模型文本，修复需协议级重做（教 `tool_search`→`grep_files` 两步激活并重测角色响应预算），已按该口径落地并合入为 `92427bd8d`（[CodeWhale#61](https://github.com/Pinvou/CodeWhale/pull/61)）：侦察轮改为三响应（`tool_search` 激活 → `grep_files` 同 alternation 搜索 → verdict），步数与 token 上限不变，并以两条 forkguard 测试分别钉住 scout 表面的两步激活路径（活动 `tool_search` + deferred 可搜索 `grep_files` + 无 `File`）与 fixture 文本只引用目录可见工具名。

## T9：Custom 路线的配置 wire 直达运行时（父仓 [pinvou-agent#625](https://github.com/Pinvou/pinvou-agent/pull/625) × CodeWhale [Pinvou/CodeWhale#79](https://github.com/Pinvou/CodeWhale/pull/79)）

- 状态：已随 2026-10-08/09 批次收口。底座侧 [Pinvou/CodeWhale#79](https://github.com/Pinvou/CodeWhale/pull/79) 以 squash `3035a022e`（`fix(route): honor custom wire on runtime routes`，2026-10-08）合入 `pinvou3-clean`，并随该批次把登记头推进至 `0bc868ff0`（当时上游 v0.9.12 之上 57 个提交；现值见第 0 节）；候选期结束——该批次父仓 gitlink 即公开维护分支头，当时 `scripts/fork-guard.sh` 的 `EXPECTED_HEAD`/`EXPECTED_COMMITS=57` 为该历史批次登记值，候选重钉义务解除。候选评审史：round-5 收口于 `86dd8e8d2`（方言别名单点解析、身份 scope 读取、app-server ingress 关门、preflight 按表方言校验、捕获/回放边角与 fixture/helper 整理，别名表共享与方言警告收窄）；round-6 十一路从零复审再收口于 `842c4a4bb`（authority-glued query URL 指纹碰撞闭合、wire 绑定客户端内部重解析钉、方言警告表名与发射钉、/provider 行协议钉、endpoint 指纹降级方向文档）；本节登记随父仓 [pinvou-agent#625](https://github.com/Pinvou/pinvou-agent/pull/625) 落地。
- 问题：命名 `[providers.<name>]` 表的 `wire = "responses"` 从不到达真正服务轮次的客户端。`RouteRequest` 没有 wire 通道，`candidate.protocol()` 恒为 Custom 的向后兼容静态策略（`Fixed(ChatCompletions)`），而 [上游 #3384](https://github.com/codewhale-hq/Codewhale/issues/3384) 宿主解析路线架构下每个 `Op::SendMessage` 都携带宿主解析的路线、`install_resolved_runtime_route` 经 `DeepSeekClient::from_candidate`（绑定 `candidate.protocol()`）重建客户端——配置写着 Responses、实际 POST `{base}/chat/completions`。认得该覆盖的只有环境性 spawn 客户端（`DeepSeekClient::new` 经 `provider_wire_format_for_config`）与 `provider_capability_with_wire`，二者都不在逐轮传输路径上。品悟父仓 PR [pinvou-agent#625](https://github.com/Pinvou/pinvou-agent/pull/625) 以命名表把 GPT 目录模型改走 Responses 线，三轮评审未察觉，正因运行时路径零测试钉（评审第四轮以可执行探针实证 `candidate.protocol() == ChatCompletions`）。
- 修复：`RouteRequest.wire_override`（仅 `ProviderKind::Custom` 认，内建保持描述符策略）；tui 路线层 `custom_wire_override_for` 读活动表方言（与 `provider_wire_format_for_config` 同一 `provider_wire_dialect` 来源，三处构造性一致），客户端内 `rebound_for_model_protocol`/逐请求路由/限额查找钉传输自身 wire，端点域客户端不因引擎内换模型被降级。加密推理捕获从 Codex 专属放宽到所有发送 `include: ["reasoning.encrypted_content"]` 的 Responses 路线（Codex + Custom 表；DeepSeek 明文 `reasoning_text` 与 Concentrate 契约不变）；回放门按捕获 provider 串匹配，并收窄到提供方身份（命名表为 `custom/<table>`，一张表的加密推理不再回放到另一张表）；捕获随之放宽到所有发送该 include 的 Responses 路线（OpenCode Zen 花名册一并纳入，include 与捕获按构造覆盖同一路线集）。round-5 评审跟进收口剩余缝隙：方言别名表在 config crate 单点解析（`wire_dialect_override`；拼错的方言保持降级到旧 Chat 策略，已钉），运行时路线从身份 scope 后的配置读覆盖（非当前 custom 身份不再借用全局选中表的 wire），app-server `/v1/chat/completions` 入口线程同一方言使其 Chat-only 守卫对 `wire = "responses"` 表关门而非把 chat body 打向 Responses-only 端点，preflight（`route_is_valid_for_model`）按表自身方言校验，捕获/回放边角（Chat wire 不捕获；缺失或空 `encrypted_content` 跳过且流不断）均为突变验证过的钉。消费者普查：环境客户端、capability 报告、运行时候选三者对同一表方言构造性一致；config-free 的 `resolve_route_candidate*` 包装保持静态策略（仅校验/展示，不建客户端）。
- 覆盖：config 侧 `custom_wire_override_mints_a_wire_true_candidate`、`wire_override_is_ignored_for_builtin_kinds`、`custom_wire_override_edges_stay_fail_closed`；tui 侧 `forkguard_named_table_wire_responses_reaches_the_runtime_candidate`、`forkguard_named_table_wire_anthropic_reaches_the_runtime_candidate`、`forkguard_named_table_without_wire_keeps_the_chat_default`、`forkguard_named_table_unrecognized_wire_keeps_the_chat_default`、`forkguard_identity_pinned_route_reads_the_pinned_tables_wire`、`forkguard_ambient_wire_override_does_not_leak_onto_pinned_chat_tables`、`forkguard_custom_responses_route_turn_client_posts_to_the_responses_endpoint`（wiremock 断言 POST 路径 `/v1/responses` 与 `store:false`/`include`/逐字模型）、`forkguard_custom_anthropic_route_turn_client_posts_to_the_messages_endpoint`、`forkguard_custom_responses_stream_captures_encrypted_reasoning_as_opaque_state`、`forkguard_custom_responses_captured_state_replays_on_the_next_turn`、`forkguard_custom_responses_replays_only_exact_model_opaque_reasoning_state`、`forkguard_fixed_endpoint_legacy_state_without_fingerprint_keeps_replaying`、`forkguard_repointed_builtin_legacy_state_without_fingerprint_fails_closed`、`forkguard_custom_chat_stream_does_not_capture_encrypted_reasoning`、`forkguard_custom_responses_capture_tolerates_missing_or_empty_encrypted_content`。guard 指纹 14 条（T9）。
- 父仓配套（同 PR）：`uses_responses_wire` 增加 `DEEPSEEK_MODEL` 环境钉让位与官方 OpenAI 端点边界（非官方宿主保持 Chat，`openai_responses` 预设组是任意端点的显式 opt-in）；`findCloudProviderForModel` 自定义组仅匹配同 preset 记录（vm 实证回归钉）；`RESPONSES_ROUTE_PROVIDER` 注释改述真实引擎落点。round-5 评审收口 gate/落地劈叉：`provider()` 的 `OpenaiResponses` 臂施加与 wire 门相同的操作员压制（裸 `DEEPSEEK_MODEL` 钉把该组落回 vendor "openai" Chat 路线，gate 成为唯一裁决者，双向钉死）；官方宿主判定先小写再剥 `/v1` 后缀（`https://api.openai.com/V1` 计为官方）；新增测试钉 chat 时代存储的 `off` 仍逐字上线（引擎映射为 low）。app 侧无法直读候选协议（`ResolvedRuntimeRoute.candidate` 为 `pub(crate)`），wire 真值由底座测试与 guard 指纹承载。
- PR #909 后续配套：显式 `openai_responses` 强制 Responses，识别的 Chat/Messages 声明只压制 Responses 并继续 vendor/preset 路由；未知 `endpoint_mode` 元数据保持旧的派生路由，避免把既有 Responses 配置静默降级为 Chat。模型身份按同一实际 wire 归类，`anthropic` 与 `anthropic_messages` 不再形成同线重复行或跨线假冲突。行为钉：`explicit_endpoint_mode_wins_on_the_responses_wire`、`upsert_identity_uses_effective_route_for_mode_aliases`、`upsert_folds_explicit_default_ports`、`upsert_preserves_case_sensitive_url_userinfo`，并登记 APP 指纹。

## 2026-10-15：引擎自起轮次保留同模型宿主限额（CodeWhale [Pinvou/CodeWhale#108](https://github.com/Pinvou/CodeWhale/pull/108)）

- [Pinvou/CodeWhale#108](https://github.com/Pinvou/CodeWhale/pull/108) 已合入公开维护提交 `13ee4dfd2349f8ece3d2b7169031d09189cc9ec7`；候选 `d2ad2895497f898f5801b74acf85a24244aa2416` 与合入提交同树 `06f4b017cb9cff784268a30906a07aa31c9d1736`，不把候选 SHA 用作父仓 gitlink。
- 在既有 [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) 客户端修复之上，`current_runtime_route` 为 `/edit` 重发、subagent 完成恢复、空闲 shell 唤醒和 goal 续跑重新推导路由时保留已安装的宿主限额。仅当限额绑定当前 session model、重新解析的 wire model 相同且新旧限额确有差异时重申；模型漂移、wire 漂移与值相同路径保持原有解析。未新增 App 侧限额状态或替代底座能力。
- `active_route_limits_model` 随每个限额写点同步；identity-keyed resolver 仅向 crate 内开放。该修复不改变 [Pinvou/CodeWhale#54](https://github.com/Pinvou/CodeWhale/pull/54) 的多根 `workspace_roots` 授权，也不替代 [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107)；既有能力与指纹全部保留。`Cargo.lock` 相对 `803e672bb` 同 blob `ea9bd73310d193445f6d7852b3b383e6f551b29b`，没有依赖升级。
- 四条原结果测试：`current_runtime_route_carries_installed_host_limits`、`current_runtime_route_does_not_carry_limits_across_wire_drift`、`current_runtime_route_does_not_carry_limits_across_model_drift`、`current_runtime_route_leaves_matching_limits_unstamped`。父仓补充这些测试的源码指纹；源码存在、同树 CI 和本轮实际运行结果须分别披露，静态计数不能当作执行通过。
- 合入前公开 review/inline 列表为空；PR 作者提供了测试与突变验证说明，后续评论同时披露既有全套并发 flaky。不能据此声称本轮重跑完整 Rust 或已获独立外审批准。当前适用门禁和父仓完整原生 CI 仍以对应精确 head 的实际结果为准。

## T10：Tachyon（驭光）本地引擎思考强度方言（CodeWhale [Pinvou/CodeWhale#113](https://github.com/Pinvou/CodeWhale/pull/113)，随 2026-10-20 批次收口）

- 状态：已随 2026-10-20 批次收口。[Pinvou/CodeWhale#113](https://github.com/Pinvou/CodeWhale/pull/113) 以 squash `083cebfd9`（`feat(provider): add Tachyon reasoning controls`，2026-10-20）合入 `pinvou3-clean`，登记头随之推进至 `083cebfd9`（当时上游 v0.9.12 之上 76 个提交；现值见第 0 节）。同批次 [Pinvou/CodeWhale#112](https://github.com/Pinvou/CodeWhale/pull/112)（`fix(tui): align model-facing text with actual behavior`）为模型面文本与实现对齐的修复批次（RLM 元数据只教真实 REPL 面、工具描述失实声明逐项更正），不单列主题。
- 问题：引擎团队《思考强度对接》通知（2026-10）：Tachyon 本地引擎 wire 与 vLLM 同族（`chat_template_kwargs.enable_thinking` + `reasoning_effort`），但有效档为 none/low/medium/xhigh——`high` 会被产物模板 400 拒绝，最深档是 `xhigh`。复用 vllm 方言会把 max/xhigh 硬降级为 `high`（不可上线），未识别 provider 名又兜底 DeepSeek 方言，任何取值都变不出 `xhigh`。
- 修复（Pinvou 私有方言，不回馈上游）：config 侧注册 `ProviderKind::Tachyon` 与 provider 元数据（registered-only，不进 ALL 可选目录；`[providers.tachyon]` 表、`TACHYON_BASE_URL` 环境钉、keyless CredentialHelp、golden route ids/export 同步，登记数 49）；设置序列化统计 registered-only 表，内建上下文窗口校验纳入 Tachyon，inventory 仅认活跃/显式配置的路线（registered-only 身份与免密默认不推断可运行服务）。tui 侧 `ApiProvider::Tachyon` 查表/槽位/免密/持久化全链；`apply_reasoning_effort` 三档位族：off 族 `enable_thinking=false`，low~high 族 low/medium 透传且 `high` 防御性映射 medium（永不发 high），xhigh/max 族直发 `reasoning_effort=xhigh`（不复用 vllm 的 max→high 降级）；`provider_accepts_reasoning_content` 纳入 Tachyon——目录内推理 id 回放为 ON（与 vllm 的刻意差异，本条即 T10 登记），目录未知 id 解码依赖宿主显式 `separate_field` 配置；`TransportKind::for_kind` 补 Tachyon→LocalRuntime；`should_skip_secret_store_for_provider`、`route_declares_unknown_output_ceiling`、pricing/scorecard/route_billing 本地免计费与输出天花板名单、`providers_sorted_for_display` 过滤（registered-only 意图）、provider_picker 价格标签与流可见性、model_inventory 本地标签与默认模型、doctor 鉴权标签均补臂；round-2 加固：`root_deepseek_model_is_foreign_to_direct_provider` 的"可宿主 DeepSeek 模型 id"组在 tui 与 config 两处镜像名单补 Tachyon，route_billing 本地免计费回归循环补 Tachyon，workspace `.env` 凭据白名单排除 `TACHYON_API_KEY`（keyless 默认；shell 环境与 provider 表仍可用，取舍加注）；评审后段加固：`normalize_for_route` 补 Tachyon 臂（High→Medium、Max→XHigh、其余恒等——未编目 Tachyon 不再落入通用收缩），回执/档位别名（minimal/ultra）归一到生效线上档。
- 覆盖：当时登记头处 8 个 `forkguard_tachyon_*` 测试——tui 侧 `forkguard_tachyon_effort_ladder_never_emits_high`、`forkguard_tachyon_max_maps_to_xhigh`、`forkguard_tachyon_stream_separates_reasoning_for_unknown_model_ids`、`forkguard_tachyon_picker_preserves_normalized_effort_on_reopen`、`forkguard_tachyon_thinking_capability_is_route_scoped`、`forkguard_tachyon_fleet_accepts_explicit_reasoning_for_served_ids`、`forkguard_tachyon_inventory_requires_an_active_or_configured_route`（inventory 仅认活跃/显式配置路线），config 侧 `forkguard_tachyon_only_provider_table_survives_config_store_save`（仅配置 Tachyon 的设置经 ConfigStore save/reload 与二次重写存活；复退旧实现四测失败）；config 侧零上下文窗口拒绝参数化；route_billing 本地免计费回归。forkguard 门禁命令（`cargo test -p codewhale-tui --lib --locked forkguard_ -- --test-threads=1`）在登记头 `083cebfd9`（Linux）实测 214 过/0 挂；[Pinvou/CodeWhale#113](https://github.com/Pinvou/CodeWhale/pull/113) 合并评审记录为 212。guard 指纹 2 条（T10）：`forkguard_tachyon_effort_ladder_never_emits_high`（tui `client.rs`）、`forkguard_tachyon_only_provider_table_survives_config_store_save`（config `tests.rs`），随 2026-10-25 parity 批次补入 `fork-guard.sh` 指纹层（目标行为均已在同一 gitlink `ea9fdc90f1` 中，仅补登记）。

## T2：保留 Windows Python 标准流默认编码（已合入；原候选验证记录，CodeWhale#115）

- 每次普通 shell 执行都会叠加 hook/task 环境（包括空映射）。旧 `CommandSpec::with_env` 会替换整个构造器映射，丢弃 `PYTHONIOENCODING=utf-8`，导致 Python 回退到 Windows 本地编码，而 PowerShell 和工具输出读取器仍期望 UTF-8。修复改为合并叠加值，并按 Windows 大小写不敏感规则处理显式覆盖；环境清理器、显式覆盖值及 Python 文件/默认文本编码策略不变。
- 共用 shell 构造器覆盖前台、后台/PTY、交互式和编码 PowerShell 重试。既有直接 `CommandSpec::program` 消费方（只读命令的直接 argv 路径及 `codew sandbox run`）从未设置此 shell 默认值，不在本修复的覆盖声明内。
- 已合入：公开维护头 `42a4a9833` 已包含 [Pinvou/CodeWhale#115](https://github.com/Pinvou/CodeWhale/pull/115)–[Pinvou/CodeWhale#122](https://github.com/Pinvou/CodeWhale/pull/122)、[Pinvou/CodeWhale#114](https://github.com/Pinvou/CodeWhale/pull/114)/[Pinvou/CodeWhale#125](https://github.com/Pinvou/CodeWhale/pull/125) 与 [Pinvou/CodeWhale#123](https://github.com/Pinvou/CodeWhale/pull/123)/[Pinvou/CodeWhale#124](https://github.com/Pinvou/CodeWhale/pull/124)/[Pinvou/CodeWhale#129](https://github.com/Pinvou/CodeWhale/pull/129)/[Pinvou/CodeWhale#131](https://github.com/Pinvou/CodeWhale/pull/131)/[Pinvou/CodeWhale#133](https://github.com/Pinvou/CodeWhale/pull/133)/[Pinvou/CodeWhale#134](https://github.com/Pinvou/CodeWhale/pull/134)/[Pinvou/CodeWhale#135](https://github.com/Pinvou/CodeWhale/pull/135)、[Pinvou/CodeWhale#136](https://github.com/Pinvou/CodeWhale/pull/136)/[Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142)/[Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148)/[Pinvou/CodeWhale#150](https://github.com/Pinvou/CodeWhale/pull/150)/[Pinvou/CodeWhale#152](https://github.com/Pinvou/CodeWhale/pull/152)、[Pinvou/CodeWhale#156](https://github.com/Pinvou/CodeWhale/pull/156)、[Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157) 与限制审计 [Pinvou/CodeWhale#154](https://github.com/Pinvou/CodeWhale/pull/154)，当前 gitlink 见第 0 节；原候选提交的测试证据仍按下述执行边界保留。
- 父仓祖先门禁回归同时隔离 fixture Git 命令与门禁子进程的继承 `GIT_*` 变量；污染环境指向独立临时仓库时，三种真实拓扑条件仍得到预期结果，外部仓库、工作区和索引逐字节不变。明确断言拓扑/指纹分界，避免静默跳过新插入的层。
- 默认 Windows 子进程环境回归持有进程环境锁，在空/无关叠加测试前设置 GBK 哨兵，防止继承 UTF-8 设置而掩盖缺陷。探测使用实际 shell 语法，仅 PowerShell 执行编码命令，并强制 30 秒超时及子进程清理。此前作者在外层 `PYTHONIOENCODING=utf-8` 下恢复旧替换逻辑，强化回归失败（0 通过、1 失败），恢复最终源码后通过。
- 原生端到端回归覆盖实际小写 `bash` 工具和后台 ShellManager，在 GBK 父环境下检查 Python stdout/stderr 及 64 KiB 前置输出。需 PATH 中的 Windows Python 和 PowerShell dispatcher；从 PowerShell 或 cmd 运行且取消 `SHELL` 设置。显式命令：`cargo test -p codewhale-tui --lib --locked forkguard_windows_python_stdio -- --ignored --test-threads=1`，可用 `CODEWHALE_TEST_PYTHON` 选择解释器。
- 既有作者本地 Windows 验证：`cargo test -p codewhale-tui --lib --locked sandbox::tests -- --test-threads=1` 通过 23 项（19 项 `sandbox::tests::*` + 4 项 `repl::sandbox::tests::*`；Linux 因 cfg 差异选择 26 项）。两个显式工具测试分别用系统 Python 3.14 和捆绑 Python 3.13.14 通过（共四次），另一个 Git Bash 环境探测通过一次。此前恢复原构造器时，两个工具测试在两种解释器下均失败，表现为 Python 中文乱码而 PowerShell 中文正常。格式、架构和快速指纹检查通过。这些是既有作者证据，不代表后续文档修订重新执行了原生测试。
- 父仓 Windows regression 步骤新增执行默认值合并、shell 默认值接线及大小写覆盖三个确定性筛选器；每个筛选器都要求至少执行一项测试。`91e262ba2`（父仓提交，公开对象库不可解析，以下游 Actions run 为据）的远端 [Windows regression job](https://github.com/Pinvou/pinvou-agent/actions/runs/39761405525/job/119767350755) 已实际执行并通过这三个筛选器；该证据对应这个旧头及不变的底座，不代替后续提交的 CI。两个需 Python 的显式测试仍为作者本地证据。`pinvou3-clean` CI 仅 Ubuntu，不运行 Windows 限定回归。Linux 上的 `windows_shell_default_env_forces_python_pipe_stdio_utf8` 只验证 helper 返回值，不验证构造器接线；Windows 大小写覆盖逻辑也需原生 Windows 回归。上游 codewhale-hq/Codewhale#7041 是未来上游 Windows CI 的贡献路径，不证明该 CI 已执行。未验证客户设备、PowerShell 7 或安装包发布。

## T2 增补：Bing 搜索 RSS-first 双通道与 ensearch 定向相关性重试（随 2026-12-10 批次登记）

- 状态：随本父仓 PR 把 gitlink 推进至 `7ae1f6545df0cf21d35d09418a39106344561453`，fork 线在 2026-12-11 公开维护头 `8f6cdac70f` 之上新增 16 个带 DCO 签署的 fork 携带提交（已随本 PR rebase 到该维护头之上；第 15/16 个为复审两轮，见本节末）；**该批已于 2026-12-15 前经 CodeWhale 侧公开 PR 合入 `pinvou3-clean`，过渡窗口关闭**——父仓本批对齐按过渡规则恢复为公开维护头等式（现头 `feda321208`，见第 0 节）。该批以 [Code
- 问题（大陆出口实测，2026-12-03）：大陆 cn edge 把多词中文查询按首词分段，只返回首字符的字典页（"三体 刘慈欣" → "三" 字字典页），HTML SERP 解析"成功"但内容与查询无关；`ensearch=1` 国际索引只在 RSS 通道可靠可达；零结果页会原样回显查询文本，查询含标记词（如"验证码 平台"）时旧挑战检测把自己的回显误读为挑战页。
- 修复：
  - RSS-first 双通道：`format=rss` 首选（固定尺寸 item、直链、约百 KB 级 HTML 的替代），空结果/传输错/非 2xx 时静默回退请求形状不变的 HTML SERP——RSS 是优化不是要求。
  - ensearch=1 定向相关性重试：首结果集非空但判定为 Han 首词塌缩时，在 RSS/HTML 通道上追加一次 `ensearch=1` 重试；塌缩判定刻意保守——非 Han 查询不判、空白分词少于 2 token 不判（"三体刘慈欣" 无空格整串是单 token，任何正确答案标题都不可能包含整串，旧规则会误判并烧掉无谓重试）；预算门 `elapsed*2 < timeout`（剩余不足一半不重试，最坏延迟约两次尝试）。
  - 挑战检测短路：`is_bing_challenge` 先剔除查询回显再按同一标记表匹配（大小写不敏感不变）；空结果门控下，RSS 挑战直接短路报告、不再用同一被拦指纹继续砸 HTML 通道，DDG→Bing fallback 的双挑战先报具体的 Bing 措辞。
  - RelevanceRetry 收据：重试成功经 `DegradedReason::RelevanceRetry { backend: Bing }` 写入搜索回执，降级事实模型可见、不静默。
  - schema 引导：web_search 的 query/`q` 属性与 `search_query` item 字段描述补一句引导——中日文多词查询用空格分词——使无空格查询落进既有塌缩检测 + `ensearch=1` 重试保护，而非卡在检测器的单 token 盲区（实测 "三体刘慈欣" 无救援、"三体 刘慈欣" 可被救援）。
- 保留的既有契约：`forkguard_api_provider_chain_tail_is_bing`（API 搜索链直接以 Bing 收尾）不变；locale→`mkt`/`setlang` 参数逻辑与 `prune_fallback_locale_ignored` 不变；抓取 UA（`BROWSER_USER_AGENT`）与 doctor 可达性探针不变；DuckDuckGo 链与其 Bing fallback 不变。
- 覆盖：`forkguard_bing_rss_channel_is_tried_first`（RSS 首选、传输失败回退 HTML 的两次请求参数断言）、`forkguard_bing_relevance_retry_records_receipt`（ensearch 命中国际索引返回相关结果并携带收据）、`forkguard_bing_challenge_is_actionable_not_silent`（RSS 挑战短路不回退 HTML）；另有塌缩判定/预算门/RSS 解析的非 forkguard 命名回归随源码保留。fork-guard 指纹 3 条（T2，钉 `web_search.rs`）。
- 复审修复轮（2026-12-11，随本父仓 PR 复审两个 P2，提交 `e52ed3c403`）：`format=rss` 探测加半剩余时长的切点（`bing_probe_budget`，停摆的探测不再把整个尝试拖成 Timeout）；探测携带的普通 2xx 文本解析为零结果且无挑战指纹时补发一次形状不变的 HTML SERP 请求再判空（挑战指纹保持单请求契约）；调用方域约束前置——批接受与重试替换都要求批内保有一致域条目，全出域的 RSS 批改走 HTML 通道，不可用的重试答案不再顶替含命中批（收据仍记 Failed）；新增 6 条 wiremock 回归（探测停摆/携带空重取/携带挑战单请求/出域批回退/不可用重试拒替/域内重试照替）与显式 Bing pin 更新，bing 电池 52/0。
- 复审跟进轮（2026-12-11，提交 `7ae1f6545d`）：携带答案的域门补全——携带批解析为非空但全出域时同样放行 plain SERP 请求（旧判定只测空批，会让调用方终滤后全丢且未试通道）；可用携带批照旧直接采纳，挑战指纹保持零解析页单请求契约；慢通道相关性重试 fixture 按复审规格重形（RSS 快速回空 → 延迟 HTML 过中点落地，断言保留答案/两通道请求/无 ensearch/无重试收据），陈旧 fixture 修复；`tools::web_search` 电池 115/0。

## 2026-12-18 复审跟进：guard pinned runner 与真实引擎测试栈（PR #1021）

- guard 第 3 层新增 `run_pinned_identity_and_recovery_tests`：按完整模块路径、`--exact` 与整行 `test result: ok. 1 passed; 0 failed` 逐一执行 #909 的四条身份测试与 #830/T6/APP 的两条恢复测试——`features::assistant::platform::bridge::tests::explicit_endpoint_mode_wins_on_the_responses_wire`、`platform::prefs::tests::upsert_identity_uses_effective_route_for_mode_aliases`、`platform::prefs::tests::upsert_folds_explicit_default_ports`、`platform::prefs::tests::upsert_preserves_case_sensitive_url_userinfo`、`features::assistant::engine::forwarder::tests::model_recovery_forwarder_abort_settles_only_waiting_children`（`forwarder.rs` 由 `engine.rs` 以 `#[path = "forwarder.rs"] mod forwarder;` 挂载，必须使用 `engine::forwarder` 全路径）与 `features::assistant::timing::tests::model_recovery_roundtrips_on_current_timing_turn`（#1032 复审跟进另增补同模块的 `concurrent_child_recovery_operations_same_agent_are_all_settled`，共三条恢复测试）。这些测试均非 `forkguard_` 命名，不受第 2/3 层过滤器选中；源码指纹已在第 1 层登记，改名会先由 `--fast` 或精确路径执行守卫击红。pinned runner 只在手动完整 `./scripts/fork-guard.sh` 运行，CI 的 fast-gate 仅运行 `--fast` 指纹层（Linux 全量 lib 测试仍直接执行这些测试）。同批把 `run_pinned_tool_schema_policy_tests` 收紧为完整路径、`--exact` 与精确结果行判定。
- 真实引擎测试栈对齐：CI 的 `rust-test`、`windows-rust-test`、`macos-rust-check` 移除 job 级 `RUST_MIN_STACK`，编译期栈仍仅经 `RUSTC_WRAPPER`（`rustc-stack-wrapper` / `.exe`）注入，避免泄漏到所有 libtest 线程和运行时子进程（`tests/compiler_stack_contract.rs`）。真实引擎测试显式使用 16 MiB harness：`platform::test_support::run_engine_test` 供 `route_wire_cap_tests`、`multiagent_regression_tests` 与 `marketplace_uninstall` 使用；Windows 原生 `forwarder_native_tests` / `uninstall_native_tests` 经 `run_on_engine_thread` 的 harness 线程与 tokio multi-thread worker 均设置 16 MiB 栈。`test_ci_gate_policy.py` 钉死 workflow 任意活动位置无 `RUST_MIN_STACK`（含 workflow 级、带引号键、flow mapping 与 shell 赋值）、三 job 的 `RUSTC_WRAPPER` 路径及上述 16 MiB 补偿 harness。
- merge_group no-op 门：`dco.yml` 与 `dependency-review.yml` 的 checkout 与 `ci-memory-setup` 步骤在 `merge_group` 跳过（与 secret-scan 同形），只保留队列状态 echo 步骤；策略测试钉死全部步骤条件并更新两处过时注释。

## 0. 当前状态（2026-12-23/24）

> 本轮收口（评审 P2 确认，r17 复核仍立）：`verify-public-submodule` 是失败关闭门——gitlink 必须等于公开维护分支头；审计分支头（`1668e914f`）在 CodeWhale#154 上游合并前不可作为父仓钉面。本 PR 因此按既有过渡规则跟随公开维护头为子仓钉面（本波 rebase 时该头为 `44142616a`，即 #926 对齐后的公共面，含晚到用量持久化修复；本节下方的历史快照节按其各自时点原样保留），子仓侧限制审计随上游 #154 合并后在后续消费批进入；父仓侧限制改动（本节及 §3 的父仓登记）不受影响。本 PR 随后的父仓钉同步提交按同一规则把该头跟随至 rebase 时点的公开维护头 `cf38ab2c8`（见下）。

- 当前 fork 携带头与父仓 gitlink：`feda3212085caa8282dcf12d7bc9b44ec85c0b31`（2026-12-23/24，公开维护头等式；消费公开提交 [#215](https://github.com/Pinvou/CodeWhale/pull/215)/[#216](https://github.com/Pinvou/CodeWhale/pull/216)/[#217](https://github.com/Pinvou/CodeWhale/pull/217)/[#219](https://github.com/Pinvou/CodeWhale/pull/219)/[#222](https://github.com/Pinvou/CodeWhale/pull/222)/[#220](https://github.com/Pinvou/CodeWhale/pull/220)/[#213](https://github.com/Pinvou/CodeWhale/pull/213)/[#214](https://github.com/Pinvou/CodeWhale/pull/214)/[#221](https://github.com/Pinvou/CodeWhale/pull/221)/[#227](https://github.com/Pinvou/CodeWhale/pull/227)/[#183](https://github.com/Pinvou/CodeWhale/pull/183)/[#231](https://github.com/Pinvou/CodeWhale/pull/231)/[#228](https://github.com/Pinvou/CodeWhale/pull/228)/[#208](https://github.com/Pinvou/CodeWhale/pull/208)）。此前 2026-12-17 的公开头（`a4ece58d9e`，#211/#210/#212/#203）见本节 2026-12-17 记录。
- 实测历史：上游 v0.9.12 `dcd4c200f` 之上 184 个提交，r1 `1fafee7e2` 之上 169 个；180 个带 DCO sign-off。未签名的提交仍为 [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) `f27672935`、[Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) `e9a7f48da1`、[Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157) `687358f7e` 与 [Pinvou/CodeWhale#126](https://github.com/Pinvou/CodeWhale/pull/126) squash `302187fa4`（仓内 squash 合入未携带签署；父仓侧跟进提交带签署）；其余历史批次全部带签署，未签集合已不能由历史上两个提交所概括。保留已发布历史，不改写维护分支。
- 不可变 tag `pinvou-v0.9.12-r3` 仍在 `61cb769be5b33abc64f64da4272f5b39a8b6c1fd`；r1 仍在 `1fafee7e26b60a59457a43bce50c63aa2ad9dbaf`。公开门禁仍要求 gitlink 等于维护头并验证 r3 标签，未放宽任何条件。
- 实测 drift：718 files, +280218/-74524，净增 205694；468 个独立 `forkguard_*` 行为名（crates/tui 唯一 fn 名口径；guard 全 token 口径 471，登记下限仍为 64）。原生 Windows 证据仅适用于原记录的执行提交，不扩展为本次集成树已执行；当前父仓 CI 和最终集成树审核仍须独立确认。

### 2026-12-23/24 公开维护头对齐（14 提交，`a4ece58d9e`→`feda321208`；来源 PR [pinvou-agent#1064](https://github.com/Pinvou/pinvou-agent/pull/1064)）

- 公开维护分支沿 14 个带 DCO 签署的 squash 提交从 `a4ece58d9e` 推进到 `feda321208`（合并序）：[Pinvou/CodeWhale#215](https://github.com/Pinvou/CodeWhale/pull/215)（workflow 披露筛查的脱敏覆盖 assignment 与 CJK 内嵌 secrets；native-memory 数字串与 CJK 邻接筛查随同收紧）、[#216](https://github.com/Pinvou/CodeWhale/pull/216)（shell 拒绝多连字符 npm 旗标与斜杠来源操作数）、[#217](https://github.com/Pinvou/CodeWhale/pull/217)（hooks 从失败的 ToolError 读取工具退出码元数据）、[#219](https://github.com/Pinvou/CodeWhale/pull/219)（fleet 迁移缺显式 deny 账本的遗留 launch specs）、[#222](https://github.com/Pinvou/CodeWhale/pull/222)（schema 将 type-array 兄弟分支投影到 nullable union 分支）、[#220](https://github.com/Pinvou/CodeWhale/pull/220)（route 请求准入施加于 base clients 与 `/models` 读取）、[#213](https://github.com/Pinvou/CodeWhale/pull/213)（official route 范围纳入裸 Moonshot 官方主机）、[#214](https://github.com/Pinvou/CodeWhale/pull/214)（强制 `tool_choice` 降级诊断中的 `base_url` 脱敏）、[#221](https://github.com/Pinvou/CodeWhale/pull/221)（隐藏工具别名门控并路由到宿主可用性）、[#227](https://github.com/Pinvou/CodeWhale/pull/227)（malformed-arguments 哨兵载荷限幅 4 KiB）、[#183](https://github.com/Pinvou/CodeWhale/pull/183)（DeepSeek strict shaping 收敛到文档化子集——请求级 all-or-nothing 提交）、[#231](https://github.com/Pinvou/CodeWhale/pull/231)（official route 范围纳入裸 MiniMax 官方主机）、[#228](https://github.com/Pinvou/CodeWhale/pull/228)（搜索响应体设上限、重定向保持同源）、[#208](https://github.com/Pinvou/CodeWhale/pull/208)（workspace 依赖全面刷新，见下）。基线 `a4ece58d9e` 仍是新头祖先；本批按既定公开维护头规则只更新消费点，保留 r3 标签及全部门禁。
- [#208](https://github.com/Pinvou/CodeWhale/pull/208) 的 workspace 依赖刷新单列：advisory 下限提升；breaking major 落地 rmcp 3.13 / rquickjs 0.15 / jsonschema 0.61.2 / vendored `unicode-width` 0.2.3，并以 `patches/unicode-width-0.2.3` 携带行为补丁（父仓构建保留 0.2.2 补丁；该 vendored 查表主导本批 diff 规模）；全部 provider 安装点的 TLS provider 由 ring 切换到 aws-lc-rs；fork 根 `Cargo.lock` 684→651 项（移除 36 个名字）；web 工具链刷新；MSRV 维持 1.89。本批自身 diff `a4ece58d9e`..`feda321208` 为 163 files +47441/−6058。
- 补修披露：分支上另有 1 个带签署的补修提交（`cb8230c864`，合并时折入 #208 squash）——#208 停用 ring feature 后，#220 在其分叉点之后新增的两个测试 helper provider 安装（`crates/tui/src/client.rs` 的 `concentrate_client_from_uri`/`deepseek_anthropic_client_from_uri`）仍指 `rustls::crypto::ring`，为组合树唯一编译破坏；迁至 `rustls::crypto::aws_lc_rs`，推送前以 `cargo check -p codewhale-tui --tests` 验证。
- 披露（两项均属本批新增记录）：本批移动父仓 `Cargo.lock`（`pinvou3-app/src-tauri/Cargo.lock`、`pinvou-cli/Cargo.lock`）——#208 的依赖图刷新经 path 依赖的 CodeWhale crates 传播至父仓锁面；fork guard 第 1 层指纹无需重钉，重钉树上全绿（本批未改名任何钉定测试、未移动任何钉定字面量）。
- guard 同步：登记头 `a4ece58d9e`→`feda321208`、提交数 170→184（r1 之上 155→169）、sign-off 166→180、未签名集合不变（#107/#116/#157/#126）；实测 drift 646 files +227963/−63652（净 +164311）→ 718 files +280218/−74524（净 +205694）；`forkguard_*` 独立行为名 460→468（guard 全 token 口径 463→471）；guard `EXPECTED_HEAD`/`EXPECTED_COMMITS`、两份 fork-policy 与两份修改清单、THIRD_PARTY_NOTICES 与 auto-compact/Windows 手册的 gitlink 叙事链、MCP schema 契约的钉定 gitlink（`scripts/tests/test_mcp_schema_contract.py`，重钉树上 83/83 重祝——镜像 schema 面零移动）同步翻转。

### 2026-12-17 公开维护头对齐（4 提交，`d9318226`→`a4ece58d9e`；来源 PR [pinvou-agent#1015](https://github.com/Pinvou/pinvou-agent/pull/1015)）

- 公开维护分支沿 4 个带 DCO 签署的提交从 `d9318226` 推进到 `a4ece58d9e`：[Pinvou/CodeWhale#211](https://github.com/Pinvou/CodeWhale/pull/211)（`fix(engine)`: 宿主 steer 输入绑定到所属轮次，新增逐轮 steer 提交与终态丢弃契约）、[#210](https://github.com/Pinvou/CodeWhale/pull/210)（`feat(engine)`: 接入宿主工具可用性与会话策略，`EngineHostOptions` 增加 `reserved_native_tool_names`/`mcp_tool_policy`/`search_configured_only`，新增被动 MCP 运行时快照与 `spawn_engine_with_mcp_tool_policy`）、[#212](https://github.com/Pinvou/CodeWhale/pull/212)（`test(shell)`: 隔离 glob 拒绝夹具）、[#203](https://github.com/Pinvou/CodeWhale/pull/203)（`feat(tui)`: 自定义端点拥有自身模型 ID 命名空间，覆盖 runtime API、子代理与 fleet）。基线 `d9318226` 仍是新头祖先；本批按既定公开维护头规则只更新消费点，保留 r3 标签及全部门禁。
- guard 同步：登记头 `d9318226`→`a4ece58d9e`、提交数 166→170（r1 之上 151→155）、sign-off 162→166、未签名集合不变（#107/#116/#157/#126）；实测 drift 644 files +219961/−60457（净 +159504）→ 646 files +227963/−63652（净 +164311）；`forkguard_*` 独立行为名 450→460（guard 全 token 口径 453→463）；guard `EXPECTED_HEAD`/`EXPECTED_COMMITS`、两份 fork-policy 与两份修改清单、THIRD_PARTY_NOTICES 与 auto-compact/Windows 手册的 gitlink 叙事链、MCP schema 契约的钉定 gitlink 同步翻转。
- 父仓适配：`build_engine_config` 已全字段解构并透传 `EngineHostOptions` 默认值，新增 host-option 字段默认不改变独立入口行为；同步刷新 `bridge.rs` 中 `EngineHostOptions` 注释以记录 `reserved_native_tool_names`/`mcp_tool_policy`/`search_configured_only` 默认透传（该批仅注释；后续父仓 #1022 已实际消费 `host_approval_receipts_dir` 与 `reserved_native_tool_names`，见下方 2026-12-18 补记），父仓其余调用面无需改动（以 `cargo check --locked` 验证为准）。行为面说明：#210 在默认路径上还会收紧图像搜索的网络策略与重定向、MCP 快照错误/授权过滤及空服务器启动事件（零服务器时不再发包），#203 调整自定义端点模型 ID 校验与 128 字节上限；#211 新增的 `try_steer_turn` 为附加接口，父仓仍走既有 `steer` 路径，行为不变。

### 2026-12-18 宿主状态收敛与产品工具保留（父仓 [pinvou-agent#1022](https://github.com/Pinvou/pinvou-agent/pull/1022)，不改 CodeWhale gitlink）

- 父仓开始消费 `EngineHostOptions`（#209/#210 引入）：`host_approval_receipts_dir` 指向 `paths::sessions_root()`（`$PINVOU3_HOME/sessions`），与父仓 `SessionManager::new(paths::sessions_root())` 的审批回执读取/水合及会话删除、保留清理共用同一根目录；`reserved_native_tool_names` 由 `PINVOU3_ALLOWED_TOOLS` 与 `PINVOU3_ALWAYS_LOADED_TOOLS` 全部规则组成（含 `mcp_*` 前缀通配规则），由底座的 `tool_matches_any_rule` 匹配产品工具、内置与产品 MCP 名称，阻止 `~/.codewhale/tools` 插件或 config 覆盖顶替宿主工具；父仓下发 `dynamic_tools` 为空，真实 MCP 工具仍经 MCP 池路由。
- 定时任务删除后的归档契约与锁顺序：CodeWhale `AutomationManager::delete_automation` 在持有 `<root>/.mutation.lock` 时把终态运行写入 `<root>/archive/<id>/` 并移除 live runs 与定义；父仓在该定义移除后通过 `list_archived_runs`（同一底座变更锁）读取归档，把缺失的运行并入父仓 `history-archive.json` 后才删除重复的 `<root>/archive/<id>/`。父仓按任务持有的操作锁覆盖整个删除流程；目录删除发生在 `.mutation.lock` 之外，是已提交删除后的最佳努力清理，且在父仓缺少历史条目/快照时跳过删除以免历史丢失。该路径复刻底座 `ensure_safe_storage_id` 的单 `Normal` 组件校验，支持遗留/Unicode id 并拒绝遍历与绝对路径。底座的归档目录布局与清理契约暂无 foundation-owned 删除 API，上游提供后应迁出父仓直删。
- 指纹与回归：`scripts/fork-guard.sh` 增加对应 APP 指纹（审批回执目录、工具保留、删除清理与失败删除重试历史保留）；新增/更新测试覆盖审批回执目录对齐与 reserved 规则匹配（含 `mcp_*`）、引擎归档清理边界/遍历目标/Unicode id、删除流程接线、幂等重试清理、无父仓历史时保留归档，以及失败删除重试后合并引擎归档运行。

### 2026-12-11 公开维护头对齐（2 提交，`75b08f7e4`→`285d1d99b`；来源 PR [pinvou-agent#972](https://github.com/Pinvou/pinvou-agent/pull/972)）

- 公共门禁仍要求父仓 gitlink 等于公开维护头。公开维护分支沿 2 个带 DCO 签署的提交从 `75b08f7e4` 推进到 `285d1d99b`：[CodeWhale#205](https://github.com/Pinvou/CodeWhale/pull/205) 把上游已发布的 `serde_json` 1.0.157 版本与校验和回移到 fork 根 `Cargo.lock`（清 RUSTSEC-2026-0649、RUSTSEC-2026-0650、RUSTSEC-2026-0659；fork 侧无源码改动，依赖图不变）；[#207](https://github.com/Pinvou/CodeWhale/pull/207) 对新建凭据目录的 WRITE_DAC 打开在 AV/索引器瞬态持锁时按上限 5 次重试（windows-heavy 15/16/06 连续三帧 6/6 打开失败的实际观测，见该 PR）；本批按既定过渡规则只更新消费点，保留 r3 标签及全部门禁；基线 `75b08f7e4` 仍是新头祖先。
- guard 同步：登记头 `75b08f7e4`→`285d1d99b`、提交数 142→144（r1 之上 127→129）、sign-off 139→141、未签名集合不变（#107/#116/#157）；实测 drift 633 files +184528/−51244（净 +133284）→ 634 files +184555/−51250（净 +133305）；`forkguard_*` 行为名 388→388；guard `EXPECTED_HEAD`/`EXPECTED_COMMITS`、两份 fork-policy 与两份修改清单、MCP schema 契约的钉定 gitlink 同步翻转。
- 依赖面披露：父仓三个 lockfile 的 `serde_json` 1.0.157、serde 家族去 yank（1.0.230）与 `syn` 重钉已由父仓 [pinvou-agent#968](https://github.com/Pinvou/pinvou-agent/pull/968) 先行落地，本 PR 不携带 lockfile 改动、无 `Cargo.toml` 变更；src-tauri 与 pinvou-cli 的 cargo-deny advisories 硬门在该树上为绿。
- MCP 契约镜像重钉：`_PINNED_CODEWHALE_GITLINK` `75b08f7e4`→`285d1d99b` 并附对齐注记（#205 只动 fork 自身 lock、#207 只动 `xai_credentials.rs` 的 Windows 打开重试，工具 schema 面零变化）；fast-gate 内的 gitlink tripwire 保持可红。
- 验证：`fork-guard.sh --fast`（388 个独立行为名）、`verify-public-submodule.sh` 过渡期断言、`architecture-guard.py`、`scripts/tests` 全量 python/mjs 电池（含 MCP schema 契约镜像 83/83）在重钉后的树上通过；src-tauri、pinvou-knowledge、pinvou-cli 三个 workspace 的 `cargo check --locked` 通过。

### 2026-12-15 过渡口径恢复与公开维护头对齐（4 提交，`7ae1f6545d`→`8189446354`；本 PR 的 Bing 硬化批经 CodeWhale 侧公开 PR 合入维护分支后，父仓随批消费其后并入的公开提交）

- 公开维护分支沿 4 个提交从 Bing 硬化批头 `7ae1f6545d` 推进到 `8189446354`：[Pinvou/CodeWhale#126](https://github.com/Pinvou/CodeWhale/pull/126) squash（shell 只读探测按操作数门收口；**未携带签署**）、[#140](https://github.com/Pinvou/CodeWhale/pull/140) squash（fleet 测试角色契约真话化）、[#188](https://github.com/Pinvou/CodeWhale/pull/188) squash（Moonshot 默认与别名迁移 kimi-k3）、[#204](https://github.com/Pinvou/CodeWhale/pull/204) squash（DeepSeek URL 检查自 canonical 清单派生）。基线 `7ae1f6545d`（即本 PR 钉定的 Bing 硬化批头）仍是新头祖先——过渡窗口关闭，gitlink 等于公开维护头的标准口径恢复。
- guard 同步：登记头 `7ae1f6545d`→`8189446354`、提交数 161→165（r1 之上 146→150）、sign-off 158→161（#126 squash 未签，未签集合按实增记）、`forkguard_*` 行为名随新头复测；guard `EXPECTED_HEAD`/`EXPECTED_COMMITS`、两份 fork-policy 与两份修改清单、MCP schema 契约的钉定 gitlink 同步翻转。实测以 `scripts/fork-guard.sh --fast` 本地复跑为准（见本 PR 验证评论）。

### 2026-12-15b 公开维护头再对齐（1 提交，#209；`8189446354`→`d9318226`）

- 公开维护分支沿 1 个带 DCO 签署的提交从 `8189446354` 推进到 `d9318226`：[Pinvou/CodeWhale#209](https://github.com/Pinvou/CodeWhale/pull/209) squash（feat(embed): 集中宿主配置 `EngineHostOptions`，并复用自动化任务预留与变更锁、延迟回执/改约核对；基线 `8189446354` 仍是新头祖先）。本批按既定过渡规则只更新消费点，保留 r3 标签及全部门禁。
- guard 同步：登记头 `8189446354`→`d9318226`、提交数 165→166（r1 之上 150→151）、sign-off 161→162、未签名集合不变（#107/#116/#157/#126）；guard `EXPECTED_HEAD`/`EXPECTED_COMMITS`、两份 fork-policy、两份修改清单与 MCP schema 契约钉定 gitlink 同步翻转；`_PINNED_CODEWHALE_GITLINK` 随钉（#209 为嵌入宿主配置/任务预留复用，工具 schema 契约面不变）。
- 父仓适配（跟进 PR 补记）：`EngineConfig` 新增 `host: EngineHostOptions`；父仓 `pinvou3-app/src-tauri/src/features/assistant/platform/bridge.rs` 的 `build_engine_config` 故意全字段解构，故绑定 `host` 并按默认值透传（`EngineHostOptions::default()`，该批 pinvou3 尚未消费 host-option 面，独立入口行为不变；后续 #1022 已消费审批回执目录与保留工具名，见 2026-12-18 补记）；同批刷新 `platform/prefs/model.rs` 过期 Kimi 预设注释（#188 已把底座默认翻到 kimi-k3，与父仓预设行一致），并补齐 `THIRD_PARTY_NOTICES.md`、Windows 手册与 auto-compact 手册三处 gitlink 叙事钉点（原仍写旧头 `8f6cdac70f`）。

### 2026-12-11b 公开维护头对齐（1 提交，`285d1d99bd`→`8f6cdac70f`；随父仓依赖全面刷新批次 [pinvou-agent#973](https://github.com/Pinvou/pinvou-agent/pull/973)）

- 公共门禁仍要求父仓 gitlink 等于公开维护头。公开维护分支沿 1 个带 DCO 签署的提交从 `285d1d99bd` 推进到 `8f6cdac70f`：[Pinvou/CodeWhale#206](https://github.com/Pinvou/CodeWhale/pull/206) squash，Windows 凭据目录打开被拒时仅以 DACL 权限重试，并在施加受保护 ACL 前核验目录属主为当前用户（`xai_credentials.rs` 及其测试，另含 fork-ci 文档面）；本批按既定过渡规则只更新消费点，保留 r3 标签及全部门禁；基线 `285d1d99bd` 仍是新头祖先。
- guard 同步：登记头 `285d1d99bd`→`8f6cdac70f`、提交数 144→145（r1 之上 129→130）、sign-off 141→142、未签名集合不变（#107/#116/#157）；实测 drift 634 files +184555/−51250（净 +133305）→ 634 files +184852/−51280（净 +133572；累计口径移动 +297/−30，而 #206 自身 diff 为三文件 +327/−60——其改写的部分行是 base 之后新增的行，在累计口径中相互抵消）；`forkguard_*` 行为名 388→388；guard `EXPECTED_HEAD`/`EXPECTED_COMMITS`、两份 fork-policy 与两份修改清单、THIRD_PARTY_NOTICES 与 auto-compact/Windows 手册的 gitlink 叙事链、MCP schema 契约的钉定 gitlink 同步翻转。
- MCP 契约镜像：#206 只动 `xai_credentials.rs` 的 Windows 打开/属主核验，工具 schema 面零变化；契约测试钉定 gitlink 同步翻转。
- 验证：fork-guard --fast、verify-public-submodule、check-doc-anchors、mcp-server-contract-smoke 在合并树上通过（收尾轮复核）。

### 2026-12-10 公开维护头对齐（2026-12-10 批次 7 提交，`cf38ab2c8`→`75b08f7e4`；来源 PR [pinvou-agent#971](https://github.com/Pinvou/pinvou-agent/pull/971)）

- 公共门禁仍要求父仓 gitlink 等于公开维护头。公开维护分支沿 7 个带 DCO 签署的提交从 `cf38ab2c8` 推进到 `75b08f7e4`：[Pinvou/CodeWhale#81](https://github.com/Pinvou/CodeWhale/pull/81) 共享导出 skills 安装安全检查（开放中的父仓 [pinvou-agent#653](https://github.com/Pinvou/pinvou-agent/pull/653) 拟采纳等价子集，其落地独立于本批）、[#82](https://github.com/Pinvou/CodeWhale/pull/82) memory 写入时拒绝敏感笔记、[#85](https://github.com/Pinvou/CodeWhale/pull/85) 删除 automation 时归档终端运行、[#154](https://github.com/Pinvou/CodeWhale/pull/154) 全仓 limits 审计（File 写入硬上限 64 KiB→256 KiB 并补齐缺失超时）、[#202](https://github.com/Pinvou/CodeWhale/pull/202) 移除不存在的 `api.deepseeki.com` 兼容主机、[#176](https://github.com/Pinvou/CodeWhale/pull/176) Moonshot 工具契约强化、[#179](https://github.com/Pinvou/CodeWhale/pull/179) 供应商中立 `tool_schema_policy` 拆分（默认 `auto`，引擎行为不变）；本批按既定过渡规则只更新消费点，保留 r3 标签及全部门禁；基线 `cf38ab2c8` 仍是新头祖先。
- guard 同步：登记头 `cf38ab2c8`→`75b08f7e4`、提交数 135→142（r1 之上 120→127）、sign-off 132→139、未签名集合不变（#107/#116/#157）；实测 drift 588 files +154859/−55040（净 +99819）→ 633 files +184528/−51244（净 +133284）；`forkguard_*` 行为名 388→388（[#154](https://github.com/Pinvou/CodeWhale/pull/154) 将 64 KiB 边界钉原位翻转为 256 KiB）；guard `EXPECTED_HEAD`/`EXPECTED_COMMITS`、两份 fork-policy 与两份修改清单、MCP schema 契约的钉定 gitlink、THIRD_PARTY_NOTICES 与两处文档 gitlink 叙事链同步翻转。
- MCP 契约镜像随 [#176](https://github.com/Pinvou/CodeWhale/pull/176) 和解：`strip_mfjs_advisory_keywords` 的引擎剥离集缩为注解三元组（title/$comment/$id），inclusive bounds 改为 fail-closed（`kimi_parameters_rejects_bounds_instead_of_stripping_real_constraints`）；`scripts/mcp-server-contract-smoke.py` 的 advisory 集同步缩为 3、契约测试的 bounds fixture 翻成 fail-closed 红钉并补 2026-12-10 对齐注记；捆绑 server schema 零触雷。
- 父仓同批附带（依赖收口，属 cargo-deny 硬门首次扫到 fork 侧依赖树的暴露）：`p521` 0.14.0→0.14.1（RustCrypto elliptic-curves#2010，P-521 长 prehash 确定性 nonce 复用；经 `age` 0.13→`hpke` 0.15 传入，单锁 3 行补丁级升级，fork 侧跟进留 follow-up）。

### 本分支过渡窗口状态（2026-12-10 rebase 前登记快照；后续 rebase 与复审两轮已把 gitlink 推进至 `7ae1f6545d`，当前口径见第 0 节）

- Rebase 前 fork 线头与父仓 gitlink：`32bbf9e60e823d2ce133c6c4e5971351bf4dd432`（2026-12-10 快照）。在 2026-12-10 公开维护头 `75b08f7e4379652b4b862ff7e40767ba082ccf15` 之上新增 14 个带 DCO 签署的 fork 携带提交（Bing 搜索面硬化批次及其评审修复轮与 round-4 披露跟进，行为登记见「T2 增补」节）。该批次的 CodeWhale 侧公开 PR（[CodeWhale#192](https://github.com/Pinvou/CodeWhale/pull/192)）已发布、尚在评审；`75b08f7e4` 保留父仓主线已消费的公开维护批次（含 #81/#82/#85/#154/#202/#176/#179），gitlink 处于过渡窗口——`#192` 合入公开维护分支后按登记口径重钉恢复。
- 实测历史：上游 v0.9.12 `dcd4c200f` 之上 156 个提交，r1 `1fafee7e2` 之上 141 个；153 个带 DCO sign-off。未签名的提交仍为 #107 `f27672935`、#116 `e9a7f48da1` 与 #157 `687358f7e`；main 已消费的公开维护批次与 Bing 线的 14 个提交全部带签署，未签名集合不变。保留已发布历史，不改写维护分支。
- 不可变 tag `pinvou-v0.9.12-r3` 仍在 `61cb769be5b33abc64f64da4272f5b39a8b6c1fd`；r1 仍在 `1fafee7e26b60a59457a43bce50c63aa2ad9dbaf`。公开门禁仍要求 gitlink 等于维护头并验证 r3 标签，未放宽任何条件。
- 实测 drift：634 files, +187095/-51353，净增 135742；395 个独立 `forkguard_*` 行为名（登记下限仍为 64）。原生 Windows 证据仅适用于原记录的执行提交，不扩展为本次集成树已执行；当前父仓 CI 和最终集成树审核仍须独立确认。

## 0. 历史快照（2026-11-16，已被上方 2026-11-28 节取代）

- 维护候选头与父仓 gitlink：`42a4a9833fe3fcf178fc290bca2844f931137eae`（2026-11-16，#154 round-7 修复波后；census 151）；公开维护分支 `pinvou3-clean` 仍在 `687358f7e`；#154 快进合并后分支先行越过该钉（引用时为 `19d8d12e4`，或其已签名后继），父仓以跟进 roll 至实时头随之追平（追平前公开门禁保持红色）。#123 已合入为 `e5a8af221`，#124 为 `449edbf0b`，#129 为 `4e560354c`，#131 为 `e2a0e14fd`，#133 为 `4e75c6a07`，#134 为 `8a4719fd4`，#135 为 `11cba403d`；#136 为 `37be2844f`，#142 为 `78804c83e`，#148 为 `5f15cce57`，#150 为 `e972a9a05`，#152 为 `6f7a3a748`，#156 为 `8e8d52fdb`，#157 为 `687358f7e`，限制审计 #154 为 `42a4a9833`（squash `841fe98f` + 评审修复波 r1–r7，已 rebase 到 `pinvou3-clean` `687358f7e` 之上）。本轮维护分支以限制审计分支的 rebase 跟进（见 §3 表首行），父仓 gitlink 随之跟随。
- 实测历史：上游 v0.9.12 `dcd4c200f` 之上 151 个提交，r1 `1fafee7e2` 之上 136 个；148 个带 DCO sign-off。未签名的提交为 #107 `f27672935`、#116 `e9a7f48da1` 与 #157 `687358f7e`（CodeWhale 仓 squash 合入未携带签署；父仓侧跟进提交带签署；限制审计 #154 的 51 个提交全部带签署），不能声称未签名集合有界于历史两项。保留已发布历史，不改写维护分支。
- 不可变 tag `pinvou-v0.9.12-r3` 仍在 `61cb769be5b33abc64f64da4272f5b39a8b6c1fd`；r1 仍在 `1fafee7e26b60a59457a43bce50c63aa2ad9dbaf`。公开门禁仍要求 gitlink 等于维护头并验证 r3 标签，未放宽任何条件。
- 实测 drift：577 files, +125293/-50424，净增 74869；301 个独立 `forkguard_*` 行为名（登记下限仍为 64）。原生 Windows 证据仅适用于原记录的执行提交，不扩展为本次集成树已执行；当前父仓 CI 和最终集成树审核仍须独立确认。

### 2026-12-06 公开维护头对齐（2026-12-06 批次 6 提交，`44142616`→`fc93cfb9`，含其后 2026-12-08 兼容修复 `cf38ab2c8`；来源 PR [pinvou-agent#959](https://github.com/Pinvou/pinvou-agent/pull/959)）

- 公共门禁仍要求父仓 gitlink 等于公开维护头。公开维护分支沿 6 个带 DCO 签署的提交从 `44142616` 推进到 `fc93cfb9`，其后一个已签署兼容修复（[Pinvou/CodeWhale#201](https://github.com/Pinvou/CodeWhale/pull/201) squash）收尾到 `cf38ab2c8`；本批按既定过渡规则只更新消费点，保留 r3 标签及全部门禁；基线 `44142616` 仍是新头祖先。
- 批次内容：OAuth 响应 issuer 校验（[#181](https://github.com/Pinvou/CodeWhale/pull/181)）、base-URL authority 收敛到 WHATWG 边界（[#182](https://github.com/Pinvou/CodeWhale/pull/182)）、OAuth refresh 间保留配额（[#186](https://github.com/Pinvou/CodeWhale/pull/186)）、image 工具结果保留在 wire（[#189](https://github.com/Pinvou/CodeWhale/pull/189)）、Plan 模式隐藏终端工具（[#190](https://github.com/Pinvou/CodeWhale/pull/190)）、前台执行失败保留结构化结果（[#191](https://github.com/Pinvou/CodeWhale/pull/191)）；其后的兼容修复在 legacy DeepSeek 兼容主机上保留 Chat（[#201](https://github.com/Pinvou/CodeWhale/pull/201)）。
- guard 同步：登记头 `44142616`→`cf38ab2c8`、提交数 128→135（r1 之上 113→120）、sign-off 125→132、未签名集合不变（#107/#116/#157）；实测 drift 585 files +151334/−54626（净 +96708）→ 588 files +154859/−55040（净 +99819）；`forkguard_*` 行为名 384→388；guard `EXPECTED_HEAD`/`EXPECTED_COMMITS`、两份 fork-policy 与两份修改清单、MCP schema 契约的钉定 gitlink 同步翻转。
- 父仓同批附带（依赖收口，同属来源 PR）：calamine 0.38→0.39（RUSTSEC-2026-0628，`pinvou-knowledge` optional 依赖与应用工作区，双锁重生成）；yanked pin-project-lite 0.2.17→0.2.19；age 0.12.1→0.13.0（RUSTSEC-2026-0620，curve25519-dalek AVX-512 算术缺陷；`legacy` feature 显式启用，既有调用点零改动）；`pinvou-cli` 锁随路径依赖重生成。calamine 0.39 的行边界硬化由父仓吸收：u32::MAX 行使 range 构造溢出、整 sheet 返回 Err(RowNumberOverflow) 被跳过，敌对极值从域外 u32::MAX 行移至 Excel 规范上限 XFD1048576（远端公式跨度回归保持覆盖）。
- 验证：fork-guard --fast 全过（388 个独立行为名）、architecture-guard、check-doc-anchors、ci-fork-link-check、sync-version `--check` 在合并树上通过；父仓 CI（fast-gate、gitleaks、commit-message、Signed-off commits）全绿。

### 2026-11-28 公开维护头对齐（2026-11-28 批次 7 提交，`cc2adf8`→`44142616`；来源 PR [pinvou-agent#926](https://github.com/Pinvou/pinvou-agent/pull/926)）

- 公共门禁仍要求父仓 gitlink 等于公开维护头；公开维护分支沿 7 个带 DCO 签署的提交从 `cc2adf8` 推进到 `44142616`，本批按既定过渡规则只更新消费点，保留 r3 标签及全部门禁；基线 `cc2adf8` 仍是新头祖先。
- 批次内容（全部归既有主题）：web Node 下限对齐 lint 工具链（[#172](https://github.com/Pinvou/CodeWhale/pull/172)）；印尼语指南携带 fork 注记（[#173](https://github.com/Pinvou/CodeWhale/pull/173)）；MSRV 注释与 advisory 豁免清单对齐 lock（[#174](https://github.com/Pinvou/CodeWhale/pull/174)）；TUI k3.1 上限行大小写不敏感匹配（[#175](https://github.com/Pinvou/CodeWhale/pull/175)）；schema-less MCP 工具空对象 schema 各 lane 恢复（[#177](https://github.com/Pinvou/CodeWhale/pull/177)，落点在 Anthropic Messages 适配器，不触及镜像钉住的 schema_sanitize 面）；本地默认测试栈对齐 CI 16 MiB 下限（[#178](https://github.com/Pinvou/CodeWhale/pull/178)，子模块内新增 `.cargo/config.toml`）；host 事件保留工具取消（[#180](https://github.com/Pinvou/CodeWhale/pull/180)，新增 `TOOL_CALL_CANCELLED_METADATA_KEY` 元数据常量并在 `ToolCallComplete` 事件结果携带取消标记，不修改模型工具结果）。
- guard 同步：登记头 `cc2adf8`→`44142616`、提交数 121→128、批次注释补齐；源码指纹钉点不变（fork-guard 指纹层全过）。MCP schema 契约钉重祝：`_PINNED_CODEWHALE_GITLINK` 翻转为 `44142616`，第 2 层源码面断言（anyOf cap 500、advisory strip、空 items 修复）在新物化树全过——`44142616` 保留镜像钉住的 Moonshot MFJS 规则。
- 父仓适配：无。`core/events.rs` 仅新增公开常量与文档注释，未新增或变更 `Event` 变体，forwarder 穷举 match 不受影响；`Cargo.toml` 仅注释变化，依赖要求与父仓 lock 不变。
- 验证：`git diff --check`、architecture-guard、sync-version `--check`、fork-guard 指纹层全过（384 个独立 `forkguard_*` 行为名）、MCP schema 契约测试 83/83（提交后 gitlink tripwire 转绿）、父仓 `cargo check --locked`（pinvou3-tauri + pinvou-knowledge）通过；来源 7 提交的原仓回归由其各自 PR 证据覆盖，完整集成验证由父仓 CI 与合入后最新 `main` 承担。

### 2026-11-24 公开维护头对齐（2026-11 批次 21 提交，`687358f7`→`cc2adf8`；父仓分支 build/codewhale-gitlink-cc2adf8）

- 公共 CI 的 `verify-public-submodule.sh` 仍严格要求父仓 gitlink 等于 `pinvou3-clean`。公开维护分支沿 21 个已签署提交推进到 `cc2adf8` 后，本批按既定过渡规则只更新消费点，保留 r3 标签及全部门禁；维护基线 `687358f7` 仍是新头祖先，公开维护头门禁继续生效。
- 批次内容（全部归既有主题）：T1 性与可靠性——[Pinvou/CodeWhale#127](https://github.com/Pinvou/CodeWhale/pull/127) session 元数据回退缓冲复用、[#141](https://github.com/Pinvou/CodeWhale/pull/141) 有界模型限流恢复（429 退避后按上限自行重试，`DynamicGate` 抽至 `core/capacity.rs` 共享容量模块，引擎新增 `Event::ModelRecovery` 回执事件）、[#149](https://github.com/Pinvou/CodeWhale/pull/149) 空闲引擎退役不丢工作、[#155](https://github.com/Pinvou/CodeWhale/pull/155) 路由输出预算组合共享并钉输入；T1 路由兼容——[#151](https://github.com/Pinvou/CodeWhale/pull/151) host model HTTP policies、[#143](https://github.com/Pinvou/CodeWhale/pull/143)/[#144](https://github.com/Pinvou/CodeWhale/pull/144)/[#145](https://github.com/Pinvou/CodeWhale/pull/145)/[#146](https://github.com/Pinvou/CodeWhale/pull/146) TUI schema/union 修复（Moonshot schema 按 MFJS 文档持有、Anthropic 输入 schema 原样、xAI 根联合、MiniMax reasoning_details 仅网关镜像；kimi k3.1 族识别属 #137，见 §3 表）；T2 工具面——[#160](https://github.com/Pinvou/CodeWhale/pull/160) MCP 只读分类器清单统一（session-reader 精确名匹配迁至 `core/engine/tool_preparation.rs`）；T2 依赖卫生——[#165](https://github.com/Pinvou/CodeWhale/pull/165)/[#167](https://github.com/Pinvou/CodeWhale/pull/167)/[#168](https://github.com/Pinvou/CodeWhale/pull/168)/[#170](https://github.com/Pinvou/CodeWhale/pull/170)/[#171](https://github.com/Pinvou/CodeWhale/pull/171)（rusqlite 0.43 线及其 soundness 修复、eslint 10、MSRV 感知 sweep）；其余为 T3 文档与夹具（[#139](https://github.com/Pinvou/CodeWhale/pull/139) shell stdin EOF、[#158](https://github.com/Pinvou/CodeWhale/pull/158) Unix 超时夹具子进程泄漏、[#164](https://github.com/Pinvou/CodeWhale/pull/164)、[#166](https://github.com/Pinvou/CodeWhale/pull/166)）。批次按叙事主题分组，逐行登记的权威主题以第 3 节表为准。
- guard 同步：登记头 `687358f7`→`cc2adf8`、提交数 100→121、注释更新；三条源码指纹随迁——`"mcp_session-reader_read_session"` 与 `"mcp_session-reader_list_sessions"` 钉点 `registry.rs`→`core/engine/tool_preparation.rs`（[#160](https://github.com/Pinvou/CodeWhale/pull/160) 清单统一），`pub(crate) struct DynamicGate` 钉点 `tools/subagent/governor.rs`→`core/capacity.rs`（[#141](https://github.com/Pinvou/CodeWhale/pull/141) 模块抽取）；串不变、只随代码搬家。第 2 层 pinned runner 对应既有测试仍按名通过（[#160](https://github.com/Pinvou/CodeWhale/pull/160) 保留测试名）。
- 父仓适配（[#170](https://github.com/Pinvou/CodeWhale/pull/170) 下游契约）：`libsqlite3-sys` 声明 `links="sqlite3"` 全图唯一，`pinvou3-tauri` 与 `pinvou-knowledge` 的 rusqlite 声明 0.41→0.43（bundled）同窗口跟进，双 lock 重解析（`libsqlite3-sys` 0.39.1→0.40.0、`rsqlite-vfs`/`sqlite-wasm-rs` 随版本域内前移；bundled SQLite 引擎字节不变，[#170](https://github.com/Pinvou/CodeWhale/pull/170) 已核）；rusqlite 0.43 新增空/纯注释 SQL 拒绝（`Error::Empty`）经审计不触达父仓调用面——父仓 SQL 为静态字面量或编译期选择的字面量分支，`execute_batch` 在两版均跳过空段。宿主事件适配：forwarder 穷举 match 补 `Event::ModelRecovery` 显式臂（诊断日志，暂不向前端投影恢复进度；终态仍由既有 turn/error 事件承载，[#141](https://github.com/Pinvou/CodeWhale/pull/141)）。不修改底座源码、公开维护分支或不可变 r3 标签。
- 验证按父仓门禁与原仓测试证据分开记录：父仓侧 `cargo check --locked`（src-tauri + pinvou-knowledge）、fork-guard 全层（指纹层全过、第 2/3 层 forkguard 回归执行）、fmt/architecture/sync-version 通过；21 个来源提交的原仓回归由其各自 PR 证据覆盖，不代表本批次已重跑父仓 Rust 全量集成测试，完整编译验证由父仓 CI 与合入后最新 `main` 承担。

### 2026-11-15 公开维护头对齐（[Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157)，随来源 PR [pinvou-agent#875](https://github.com/Pinvou/pinvou-agent/pull/875) 合入主线；父仓 PR #2395 同步消费同一头）

- 公共 CI 的 `verify-public-submodule.sh` 仍严格要求父仓 gitlink 等于 `pinvou3-clean`。公开维护分支以一个未签署 squash 提交推进到 `687358f7`（[Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157)）后，按既定过渡规则只更新消费点，保留 r3 标签及全部门禁；维护基线 `8e8d52fdb` 仍是新头祖先，公开维护头门禁继续生效。
- [Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157) `687358f7e` 归入 T2：一方 session-reader 只读读取面分类修复——`mcp_session-reader_read_session` 与 `mcp_session-reader_list_sessions` 以精确工具名加入引擎只读辅助名单（`is_mcp_read_helper`），按 ReadOnly/Auto/eager 分类而非保守的 `[Network, RequiresApproval]` 默认。服务端契约（游标分页、仅已完成回合、逐条截断、跨 session 前缀拒绝）使其真只读；此前被误分类为需审批的网络工具，导致 Plan 钉死的 aux lane 唯一工具即此读取时在执行前死锁。前缀冒名（如 `mcp_session-reader_read_session_export`）与其余 MCP 工具仍留在需审批侧。回归由 `registry/tests.rs` 扩展两个既有测试（`mcp_read_helpers_remain_auto_and_eagerly_loaded`、`mcp_actions_require_approval_with_exact_helper_matching`）的表驱动数据条目覆盖（+23 行，无既有行为改写，无新增 `forkguard_*` 行为名，登记数仍 301）。
- guard 同步：登记头 `8e8d52fdb`→`687358f7`、提交数 99→100、注释更新（随来源 PR [pinvou-agent#875](https://github.com/Pinvou/pinvou-agent/pull/875) 落地）；父仓 PR #2395 同步批补强：第 1 层新增两条源码指纹（`"mcp_session-reader_read_session"` 与 `"mcp_session-reader_list_sessions"`，钉 `registry.rs` 的精确名匹配分支）；第 2 层新增按名执行上述两个既有测试的 pinned runner（要求恰 1 passed，改名或删除即响红而非静默 no-op）。[Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157) 无 DCO 签署，并入未签署 squash 例外清单。
- 父仓同步 gitlink 与 guard 登记及补强条目；不触及 Cargo manifest 或锁文件，无需重生成依赖锁；不修改底座源码、公开维护分支或不可变 r3 标签。
- 验证按父仓门禁与原仓测试证据分开记录；[Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157) 的回归由其自带表驱动条目覆盖（fork-guard pinned runner 裁决），原仓已合入和已有回归不代表本批次已重跑父仓 Rust 集成测试，完整编译验证由父仓 CI 与合入后最新 `main` 承担。

### 2026-11-14 公开维护头对齐（[Pinvou/CodeWhale#156](https://github.com/Pinvou/CodeWhale/pull/156)，随来源 PR [pinvou-agent#850](https://github.com/Pinvou/pinvou-agent/pull/850)）

- 公共 CI 的 `verify-public-submodule.sh` 仍严格要求父仓 gitlink 等于 `pinvou3-clean`。公开维护分支以一个已签署提交推进后，本批只按既定过渡规则更新消费点，保留 r3 标签及全部门禁；维护基线 `6f7a3a748` 仍是新头祖先，公开维护头门禁继续生效。
- [Pinvou/CodeWhale#156](https://github.com/Pinvou/CodeWhale/pull/156) `8e8d52fdb` 归入 T2：rustc/clippy 1.100 stable（2026-11-09 发布）新 lint 的五处等价改写，无行为变化——terminal 探针测试的 `map_err(|err| io::Error::other(err.to_string()))` 在 never 类型稳定后对 `Infallible`（ratatui 0.30 `with_options` 返回 `Result<_, B::Error>`、`TestBackend::Error` 不可 inhabitable）被 `unreachable_code` 证明为死代码，改为 `map_err(io::Error::other)` 直传（类型转换 load-bearing，保留）；`fleet/manager.rs`、subagent coord ledger 与 `tui/auto_review.rs` 三处 needless_bool 收尾表达式化；`tui/transcript/tests.rs` 两处 needless_range_loop 改 `per_cell[..3].iter().enumerate()`。对照纯净 `6f7a3a748` 以 1.99.1 复跑同款命令确认五处恰为 1.100 新增；all-targets 严格面遗留的既有债务（2 处 collapsible_if 与 `cargo doc -Dwarnings` 的 rustdoc 私有链接）在 1.99.1 下同样存在，本批未触碰。首次由父仓 Windows 回归腿（codewhale-tui lib test 编译）暴露。
- 随来源 PR [pinvou-agent#850](https://github.com/Pinvou/pinvou-agent/pull/850) 补强 [Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148) todo schema 的守护：在既有两条测试名指纹（仅钉源文本）之上，新增两条 schema 字面量指纹（`"required": ["content"]` 与 Defaults to pending 描述行），guard 第 2 层新增按名执行 `todo_item_status_is_optional_with_a_pending_default` 与 `work_update_treats_a_missing_status_as_pending` 的 pinned runner（要求恰 1 passed，改名或删除即响红而非静默 no-op）。
- 父仓随来源 PR [pinvou-agent#850](https://github.com/Pinvou/pinvou-agent/pull/850) 同步 gitlink 至 `8e8d52fdb`、guard 登记头/提交数（98→99）与注释；对齐本身不修改底座源码、公开维护分支或不可变 r3 标签。开源仓侧无 2026-11-10 对齐提交，故该来源 PR 在对齐之外还携带 #152 批依赖升级的 RUSTSEC 收口：rusqlite 0.40.2→0.41.0（锁落 0.41.1 / libsqlite3-sys 0.39.1，SQLite 3.54.1，RUSTSEC-2026-0459）与 rmcp 3.9.0（RUSTSEC-2026-0462），`pinvou-knowledge`、`pinvou3-app/src-tauri` 双 manifest 与锁及 `pinvou-cli` 锁随之重生成；`forwarder.rs` 的穷尽 match 吸收 [Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142) TurnComplete 新增 `error_source` 字段（strict-mode 校验夹具补 `None`），`THIRD_PARTY_NOTICES` 同步。
- 验证按父仓门禁与原仓测试证据分开记录；原仓已合入和已有回归（来源 PR [pinvou-agent#850](https://github.com/Pinvou/pinvou-agent/pull/850) 报告五个触及模块 181 项测试通过）不代表本批次已重跑父仓 Rust 集成测试，完整编译验证由父仓 CI 与合入后最新 `main` 承担。

### 2026-11-10 公开维护头对齐（[Pinvou/CodeWhale#136](https://github.com/Pinvou/CodeWhale/pull/136)/[Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142)/[Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148)/[Pinvou/CodeWhale#150](https://github.com/Pinvou/CodeWhale/pull/150)/[Pinvou/CodeWhale#152](https://github.com/Pinvou/CodeWhale/pull/152)）

- 公共 CI 的 `verify-public-submodule.sh` 仍严格要求父仓 gitlink 等于 `pinvou3-clean`。外部维护操作推进公开分支后，旧 `11cba403d` 引用导致 fast-gate / merge-authored-audit 失败；本批只按既定过渡规则更新消费点，保留 r3 标签及全部门禁。
- [Pinvou/CodeWhale#136](https://github.com/Pinvou/CodeWhale/pull/136) 归入既有 T2/T3：对齐模型可见工具/提示与实际执行边界，迁移内置 Skill 文案并保留用户改动，补充 FIM、媒体、Shell、任务及 Skill 结果式回归。该公开提交包含行为和测试，不能表述为父仓行为完全不变或单纯改注释。
- [Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142) 归入 T1：终态选中错误携带 Model/Runtime 来源，局部恢复后不把旧模型错误当最终失败，普通路由的本地准备错误有独立类型。内部 `TurnComplete` 新增可选来源字段。父仓 forwarder 显式忽略此元数据以保持既有归类，两条 strict-mode 构造填 `None`；没有借公共引用更新混入遥测分类功能。
- [Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148) 归入 T2：`work_update` 的 todo 项 schema 不再强制 status，省略时仍由既有执行器产生 pending；content 保持必填。随公开提交消费 `todo_item_status_is_optional_with_a_pending_default` 与 `work_update_treats_a_missing_status_as_pending` 两条既有结果回归，并登记指纹，不修改底座源码来重命名测试或放宽契约。
- [Pinvou/CodeWhale#150](https://github.com/Pinvou/CodeWhale/pull/150) 归入 T1：公开导出 `route_effective_max_output_tokens`，委托既有预算组合路径供宿主一次性请求复用；父仓本批不新增调用。消费 `route_effective_max_output_tokens_matches_the_transport_composition` 的精确输入/输出回归并登记导出指纹。
- [Pinvou/CodeWhale#152](https://github.com/Pinvou/CodeWhale/pull/152) 已以 `6f7a3a748` 合入公开维护分支：rusqlite 0.41.1 / libsqlite3-sys 0.39.1、rmcp 3.9.0 与 rio-vt 0.5.29 修复相应安全通告，底座 rust-version 声明对齐锁图已有的 1.89 下限。继续使用 Official 父仓 PR #2519 已有的 manifest 与五份锁文件，不将旧候选 `a4c83ad12` 误作 squash 后公开头。公开合入同时包含 [Pinvou/CodeWhale#136](https://github.com/Pinvou/CodeWhale/pull/136)/[Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142)/[Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148)/[Pinvou/CodeWhale#150](https://github.com/Pinvou/CodeWhale/pull/150)，父仓补齐 Event 编译适配与行为登记；没有重新实现依赖升级或放宽 advisories 门禁。验证记录和当前对应 CI 另行验收；CodeWhale 已合入与静态指纹通过不代表本批宿主全平台编译、真实模型或发布验收完成。

### 2026-11-05 公开维护头对齐（[Pinvou/CodeWhale#123](https://github.com/Pinvou/CodeWhale/pull/123)/[Pinvou/CodeWhale#124](https://github.com/Pinvou/CodeWhale/pull/124)/[Pinvou/CodeWhale#129](https://github.com/Pinvou/CodeWhale/pull/129)/[Pinvou/CodeWhale#131](https://github.com/Pinvou/CodeWhale/pull/131)/[Pinvou/CodeWhale#133](https://github.com/Pinvou/CodeWhale/pull/133)/[Pinvou/CodeWhale#134](https://github.com/Pinvou/CodeWhale/pull/134)/[Pinvou/CodeWhale#135](https://github.com/Pinvou/CodeWhale/pull/135)）

- [Pinvou/CodeWhale#123](https://github.com/Pinvou/CodeWhale/pull/123) `e5a8af221` 在 T2 内释放被中断子任务永久滞留的写 claim（会话级写锁死锁根因），并让续接 spawn 继承 worktree 隔离路径规则；与 [Pinvou/CodeWhale#119](https://github.com/Pinvou/CodeWhale/pull/119) 六文件共享且 hunk 范围不相交，每项修复带红绿测试，F1 经变异验证。
- [Pinvou/CodeWhale#124](https://github.com/Pinvou/CodeWhale/pull/124) `449edbf0b` 在 T2 内固定子任务身份与完整输出恢复：精确及历史 ID 不回退同名任务，resume/mail/wait/inspect 保留捕获身份与真实结果并如实报告 gone；typed tool_call_id 与默认 artifact 命名空间分离。结构化摘要恢复 footer 收敛到共享 helper `model_context_recovery_footer`（指纹随迁至 truncate.rs）。
- [Pinvou/CodeWhale#129](https://github.com/Pinvou/CodeWhale/pull/129) `4e560354c` 在 T1/T2 内回移上游 run-completion API 与 Windows GNU LLVM bindings：两处 fork engine factory 暴露 cancel-safe 的精确 run 完成发布，exec 消费方在 Shutdown 投递与等待间共享两秒预算；rquickjs bindgen 仅对 Windows GNU LLVM 启用，无依赖版本或 lockfile 变更。
- [Pinvou/CodeWhale#131](https://github.com/Pinvou/CodeWhale/pull/131) `e2a0e14fd` 在 T3 内登记 tri-mode 安全模型引擎侧行为契约：host-armed guardrail prompts 与 authority-transition notice，含武装发布粘滞、preview 计划姿态、runtime pump 尊重 force_prompt、status 后缀只报真实翻转、窄化 provenance 轮次不误报 "(host)" 转换行等；`forkguard_*` 行为名随本批次显著净增。
- [Pinvou/CodeWhale#133](https://github.com/Pinvou/CodeWhale/pull/133) `4e75c6a07` 在 T3 内移除 fetch_url 工具描述失实的 "sandboxed" 声明，改写为注明 Bash 沙箱策略可能拒绝出站网络而 fetch_url 是进程内 HTTP 客户端；citation 与 login-wall 句保持不变。
- [Pinvou/CodeWhale#134](https://github.com/Pinvou/CodeWhale/pull/134) `8a4719fd4` 在 T3 内清扫 locale 包过时模式文案：补完 rail→workbar 改名的非英文一半，全部 value-only 替换，`en.json` 与基线逐字节一致。
- [Pinvou/CodeWhale#135](https://github.com/Pinvou/CodeWhale/pull/135) `11cba403d` 为 deps：undici 7.30.1 与 msal-node 7.1.2 的 CodeWhale 自带 npm lock 内刷新，父仓无依赖或锁文件变更。
- 父仓同步 gitlink、guard 登记头/提交数（86→93），并按 [Pinvou/CodeWhale#124](https://github.com/Pinvou/CodeWhale/pull/124) 的真实迁移把 "Engine recovery names the complete returned result" 指纹从 `context.rs` 内联文案重钉到共享 helper `model_context_recovery_footer`（`truncate.rs`）；主题声明不变。两个依赖/本地化提交不触及 Cargo manifest 或锁文件，父仓无需重生成依赖锁；不修改底座源码、公开维护分支或不可变 r3 标签。
- 验证按父仓门禁与原仓测试证据分开记录；原仓已合入和已有回归不代表本批次已重跑父仓 Rust 集成测试。

### 2026-10-29 公开维护头对齐（[Pinvou/CodeWhale#114](https://github.com/Pinvou/CodeWhale/pull/114)/[Pinvou/CodeWhale#125](https://github.com/Pinvou/CodeWhale/pull/125)）

- [Pinvou/CodeWhale#114](https://github.com/Pinvou/CodeWhale/pull/114) `fe90f72f9` 在 T2 内复用未变化的流式工具参数解析结果，保持 parser disposition、输入镜像、错误和终态失效语义；已有差分测试与真实引擎的交错、取消、网络失败和恢复回归随提交消费，不新增主题。
- [Pinvou/CodeWhale#125](https://github.com/Pinvou/CodeWhale/pull/125) `f1eb10efc` 在 T3 内对齐 Skill、宿主工具发现与 deferred-tool 指引，升级内置 MCP discovery Skill 时仍保留用户修改；配置的 Skill 根保持稳定。已有 `forkguard_skill_upgrade_refreshes_shipped_mcp_discovery_and_preserves_user_edits` 与 `configured_skill_prompt_uses_a_stable_root_in_entries_and_warnings` 等结果式回归随提交消费。
- 父仓同步 gitlink、guard 登记头/提交数及四条既有行为回归指纹，并将八条旧文案指纹更新为 [Pinvou/CodeWhale#125](https://github.com/Pinvou/CodeWhale/pull/125) 的等价契约：发现入口可用时优先使用、未被拒绝时仅按确切名称有界探测、schema 回执不代表执行或记录证据、不可用或拒绝时停止并披露限制。两个公开提交未修改 Cargo manifest 或锁文件，父仓无需重生成依赖锁；不修改底座源码、公开维护分支或不可变 r3 标签。
- 验证按父仓门禁与原仓测试证据分开记录；原仓已合入和已有回归不代表本批次已重跑父仓 Rust 集成测试。

### 2026-10-23 批次维护集成（[Pinvou/CodeWhale#115](https://github.com/Pinvou/CodeWhale/pull/115)/[Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116)/[Pinvou/CodeWhale#117](https://github.com/Pinvou/CodeWhale/pull/117)）

- Official 既有父仓回归继续保留：Community [pinvou-agent#709](https://github.com/Pinvou/pinvou-agent/pull/709) 对引擎自起 `EditLastTurn` 重发轮保留宿主申报限额的端到端覆盖，以及 `edit_last_turn` 注释与 ADR 0006 对齐，不由本轮替换。

- 父仓适配（沿用既有登记）：v0.9.12 EngineConfig、Agent/Plan 模式、逐轮 reasoning/安全、ExtraTools、owner 事件隔离、Automation v3/v4 数据兼容、rusqlite 0.40.2、Shell 任务来源对账；消费方 PR [pinvou-agent#396](https://github.com/Pinvou/pinvou-agent/pull/396)（execpolicy）、[pinvou-agent#408](https://github.com/Pinvou/pinvou-agent/pull/408)（轮次取消）、[pinvou-agent#444](https://github.com/Pinvou/pinvou-agent/pull/444)（蜂群）、[pinvou-agent#468](https://github.com/Pinvou/pinvou-agent/pull/468)（computer-use）、[pinvou-agent#472](https://github.com/Pinvou/pinvou-agent/pull/472)（一键导出）依赖已登记底座能力
- [Pinvou/CodeWhale#115](https://github.com/Pinvou/CodeWhale/pull/115) 保留 shell 默认环境并合并叠加，Windows 显式变量名按大小写不敏感覆盖；[Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) 已以 [`e9a7f48da1`](https://github.com/Pinvou/CodeWhale/commit/e9a7f48da1) 合入，将返回的失败结果标志写入实际历史并验证会话往返。两项均在 T2 内，不增加主题。
- [Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) 选择性前移上游 `2ae7460e4` 的 `is_error` 映射；该映射不在 v0.9.12 基线内，上游同一提交的取消 metadata 与 shell receipt 改动未纳入。成功返回但 `success=false` 的结果以及中断且未执行的标记记为失败，正文保留；原有执行错误、成功及 schema 加载但未执行的成功语义不变。
- 影响面为持久化历史的 `is_error`、恢复后 Anthropic 请求中的失败标志、CLI failure 计数、会话选择器预览、runtime API 会话 JSON/工具回执，以及 Pinvou 应用恢复工具卡片时由 `!is_error` 回填的成功状态（`bridge-shared-helpers.js`）。实时工具卡片与 ACP Failed 状态原已依据 `ToolResult.success`，不因这次历史标志映射而改变；CodeWhale TUI 恢复历史的渲染器不生成 ToolResult 卡片。子 Agent 记录器（`tools/subagent/mod.rs`）与 TUI `SyncSession` 镜像（`tui/ui/event_loop.rs`）原有的标志丢失仍是后续项，不声称 [Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) 已覆盖。
- 指纹同时登记 Windows 默认值/构造器/显式覆盖/原生工具测试及 `forkguard_tool_failure_flag_survives_recording_and_round_trip`。底座合入不等于客户环境或发布验证通过。

### 轮次绑定取消：宿主 stop 按轮身份分派（父仓适配，本 PR）

- 底座半边已并入登记批次：CodeWhale PR [Pinvou/CodeWhale#38](https://github.com/Pinvou/CodeWhale/pull/38)（squash `f5c68cab8`，见第 3 节提交序列与 T1 保留内容）把共享 cancel 槽升级为 `TurnCancelSlot { turn_id, token }`，并提供宿主入口 `EngineHandle::cancel_turn(turn_id, reason, mode) -> bool`（身份校验、steer 处置与 token 克隆在同一把槽锁内完成）与收口期 `EngineHandle::publish_stop_disposition(reason, mode)`（只发布 stop 处置、绝不触发任何 token）。
- 底座候选半边（复审轮新增，封闭边界 ③）：`Op::SendMessage` / `Op::EditLastTurn` 增加宿主提交关联字段 `submission_id`，由该轮的 `TurnStarted` 逐字回显；全部运行时自启路径（idle 子代理完成、后台 shell 唤醒、goal 延续、composer shell 命令）恒回显 `None`；线协议 `EventMsg::TurnStarted` 携带同一增量字段（`serde(default)` 缺省缺席，向后兼容）。回归 `forkguard_turn_started_echoes_submission_id_self_starts_stay_none` 钉死回显契约：宿主提交轮的 `TurnStarted` 回显自身令牌、自启轮恒 `None`。该提交已随 [Pinvou/CodeWhale#58](https://github.com/Pinvou/CodeWhale/pull/58) 以 squash `f05b9acfa` 合入（2026-09-17），并随 2026-09-17 批次把公开 `pinvou3-clean` 推进至 `92427bd8d`。
- 父仓配套（本 PR，与底座共同封闭 pinvou-agent#254）：`EnginePool::cancel` 的取消闭包在 `arm_pending_cancel_and_cancel` 的同一 state 锁临界区内领取 (epoch、已观察 turn_id、收口期) 同源身份快照，经 `turn_bound_cancel_action` 纯函数分派——绑定命中走 `cancel_turn_with_mode`（槽已切换时底座整体跳过、不发布处置）；目标轮尚未被 forwarder 观察到（submit→TurnStarted 窗口）与终态收口期收敛为仅 `publish_stop_disposition`、绝不开火——窗口内引擎槽可能已是延迟观察到的自主续跑轮活 token，无差别开火即 [pinvou-agent#254](https://github.com/Pinvou/pinvou-agent/issues/254)，真正在途的目标轮由同临界区内 arm 的 `pending_cancel` 在 TurnStarted 后按 turn 绑定重放取消（槽已切走则底座身份校验把重放整体丢弃）；forwarder 的 `pending_cancel` 重放改为 turn 绑定，且仅当事件回显的提交令牌与武装时记录的一致才消费重放：宿主提交路径（用户发送、多智能体、评测重放、编辑上一轮）经 `Pinvou3Bridge::next_submission_id` 统一铸造 `sub-<uuid>` 令牌并在武装时记入 lifecycle，超越自启轮的 `TurnStarted`（无令牌或异令牌）既不能消费重放、也不能把取消引到自身，宿主提交轮自身的回显到达时重放按 turn 绑定精确落地（app 回归 `overtaking_self_started_turn_started_cannot_consume_the_replay`）。消费闸门仅由提交令牌构成：武装时记录的 epoch 仅作溯源、不参与消费判定——窗口内无关自主轮可以完整跑完 start→terminal 生命周期，使目标轮自身的 `TurnStarted` 以 newly-active 身份推进 epoch，若以 epoch 为消费闸门会在回显精确匹配时误拒、静默丢失用户 stop（app 回归 `pending_stop_replay_survives_an_autonomous_lifecycle_before_the_target_starts` 按 started→terminal→目标 started 的 forwarder 顺序钉死该时序）。武装缺令牌今日不可达（全部宿主提交路径均铸造令牌），arm 站点会发出 `log::warn`，且无令牌重放与任何回显（包括 `None`）都不匹配、永不可消费（回归 `pending_cancel_armed_without_submission_id_is_never_consumed`），消费闸门因此不可能被静默重开。已知边界：① 级联取消（`Op::CancelSubAgents`）未随裁决收敛，绑定跳过时仍取消引擎当前全部子智能体（N 的遗留清理是停止契约，与 N+1 刚派生的子智能体在 app 侧不可区分）；② 入口即 idle 的 backstop（stop=clear 契约）刻意保留无绑定开火——该路径无目标轮可裁决，若引擎已自主续跑，命中其活 token 是 clear 契约的预期语义，瞄准已结束轮的 stop 入口快照为 Some、不会走到该分支；③ 原登记的追击超越窗口（自启后续轮的 `TurnStarted` 抢先消费重放并把取消引到自身、宿主 stop 静默丢失）已由本轮底座提交关联回显 + 父仓回显匹配消费闸门封闭（见上两条），该边界不再保留；④ 计划轮监督器（`wait_for_scheduled_terminal`）保留其先于 turn 绑定契约的无绑定 `cancel_with_reason(External)` 开火（自动化到期/停止权威，语义即整体叫停引擎当前活动）：开火点在观察到计划轮自身 `Started` 信号之后；先于该观察到达的取消请求会先闩锁，待 `Started` 观察到时才开火（等待超 30 秒则按 Timed out 放弃），落在该观察间隙内的自启续跑会承受这次无绑定命中——非本 PR 引入，保留原状；改走 turn 绑定 `cancel_turn` 属自动化契约变更，留作后续工作；⑤ 引擎回收（`reclaim_engine_entry` 经 `engine.cancel_current()`，删除/换模型/闲置收割）保留无绑定开火：回收即引擎拆除——条目已先行摘除、forwarder 随即中止并按需补发 Interrupted 终态、`Op::CancelSubAgents`+`Op::Shutdown` 按同通道 FIFO 收尾，轮次随引擎消亡，不存在「错误轮幸存」，若引擎已自主续跑而 forwarder 未观察，命中其活 token 属回收契约的预期语义。另一处已知有损角落：stop 武装后，若一条超越的自主续跑先跑完 start→terminal 重开 reserve 闸门、用户又在目标轮自身 `TurnStarted` 被处理前发送新消息，`reserve()` 的整体清理会丢弃该武装（重放无回显可匹配、静默失效）；窗口极窄且可恢复——目标轮真正开跑后再次 stop 即按 BoundTurn 精确命中。
- 候选登记已回收：[Pinvou/CodeWhale#58](https://github.com/Pinvou/CodeWhale/pull/58) 落地后父仓 gitlink 随登记批次重钉（回收时为 `92427bd8d`，`EXPECTED_COMMITS` 相应推进），`CANDIDATE_HEAD`/`CANDIDATE_COMMITS=29` 机制移除；其后 [pinvou-agent#552](https://github.com/Pinvou/pinvou-agent/pull/552) 批次已把登记头推进至 `7fc36e587`（`EXPECTED_COMMITS` 36，历史登记值）；指纹层保留底座回显契约回归与父仓超越序回归两条锚点；`verify-public-submodule.sh` 恢复绿（过渡期断言 gitlink = `pinvou3-clean` 分支头）。

### 本轮维护头对齐

固定维护提交 `803e672bb` 已包含 CodeWhale [Pinvou/CodeWhale#92](https://github.com/Pinvou/CodeWhale/pull/92) 的逻辑调用幂等身份契约：同一逻辑调用的重试复用 ID，不同工具循环调用生成独立 ID，沿现有 T1 宿主与模型调用边界登记。[Pinvou/CodeWhale#92](https://github.com/Pinvou/CodeWhale/pull/92) 最终 PR 树与维护合入 `0cb1aec47` 的树完全相同，25 个操作身份测试声明及已有指纹在当前维护头保留；这是源码保全证据，实际测试执行结果单独记录。主线 `3118c36b8` 尚无该能力，旧内容分支 `8b5a86390` 也不是维护头，不作为最终 gitlink。后续 [Pinvou/CodeWhale#102](https://github.com/Pinvou/CodeWhale/pull/102) 测试与未用 API 清理、[Pinvou/CodeWhale#96](https://github.com/Pinvou/CodeWhale/pull/96) 会话导出、[Pinvou/CodeWhale#103](https://github.com/Pinvou/CodeWhale/pull/103) checkpoint 与 [Pinvou/CodeWhale#104](https://github.com/Pinvou/CodeWhale/pull/104) toolbox 变更沿既有主题维护；不能仅以维护头身份代替回归验证。

## 1. 为什么本次使用 clean re-fork

旧 r13 相对 v0.9.5 修改 110 个文件。与 v0.9.12 对照时，104 个旧修改文件也被上游改动，直接三方移植预计产生 57 个冲突文件。与此同时，上游已经吸收或重构了大量旧 patch，包括会话快照/恢复、编辑上一轮、压缩后 token、provider/model 路由、原生搜索、Windows UTF-8 Shell、JSON schema 修复与任务基础设施。

因此本次从官方 `v0.9.12` tag 直接建立新分支，只重表达仍然缺失且必须位于底座生命周期内的语义；没有 merge 或 cherry-pick 旧 r13 冲突树。

## 2. 旧 r13 逐项处置

| 处置 | 能力 | v0.9.12 r1 结果 |
|---|---|---|
| 上游已有，删除 fork | 会话 snapshot/recovery、edit-last-turn、post-compaction tokens、route budget、严格直连模型大小写、JSON 容器修复、厂商原生搜索、Windows UTF-8、provider pin 等 | 采用上游实现和测试，不复制旧代码 |
| 语义迁移 | `Yolo`/`Auto` 模式、全局 reasoning、旧 custom-tools/disabled-skills 接口 | 映射到 `Agent` + approval/trust、逐轮 `Op::SendMessage` reasoning、`ExtraTools` 与显式 Skills 根 |
| 继续保留 | 宿主 facade/route limits、可靠 steer 与批量取消、MCP secret resolver、raw worker ledger、逐轮最终分发安全、256 KiB File 上限、prompt ownership（含 locale bookend 瘦身接线，只约束回复语言、不约束思考语言）、Automation conversation/schema/lifecycle | 重写到 v0.9.12 当前 Engine/Task/Prompt 结构并增加结果式测试 |
| 继续保留但默认关闭 | r13 benchmark eval controls | 在 v0.9.12 架构上恢复无歧义 missing-read-action repair；仅由 benchmark feature 显式启用，桌面默认路径关闭，父仓 `benchmark-hooks` 负责编排与观测。final-only-after-tool-budget 自 `450fb08a3`（2026-09-29，[pinvou-agent#504](https://github.com/Pinvou/pinvou-agent/pull/504)）起宿主不再 arm（工具调用轮数上限已整体移除，budget 永不耗尽，arm 是死代码），底座侧机制与其 forkguard 测试保留，作为未来上游化/删除决策的候选 |
| 继续保留 | [Pinvou/CodeWhale#35](https://github.com/Pinvou/CodeWhale/pull/35) API 搜索链直接以 Bing 收尾的覆盖 | 配置型 API backend 失败后直接落到免密 Bing。DuckDuckGo 的内部 Bing fallback 只覆盖空结果/challenge，不覆盖连接失败；在 DuckDuckGo 不可达的网络中把它作为外层尾部会提前返回错误，因此恢复直接 Bing 尾部并以结果式测试锁定全部 API provider |
| 采用上游删除 | stuck/read-repeat/coaching guards | 接受上游 `b39cf5650` 的处置：旧 stuck 指纹不含结果摘要，会把活跃 job 的重复 poll 误判为无进展；不恢复旧 guard 或相关环境开关，继续依靠有限 `max_steps`、每轮墙钟和取消边界（宿主自 `450fb08a3` 起不设工具调用轮数预算） |

### 上游测试处置注记

以下上游测试不是静默删除，而是因为 Pinvou 已登记的产品语义与上游默认语义不同而替换：

| 上游测试 | v0.9.12 r1 处置与原因 |
|---|---|
| `full_access_auto_approves_non_bypassable_registered_tools` | 高层执行测试替换为 `full_access_blocks_non_bypassable_registered_tools_without_prompting`；Full Access 不得绕过注册工具的 non-bypassable approval。上游 resolver 的低层对照测试仍保留，反转只发生在 Pinvou 最终 Engine dispatch 边界 |
| `discover_for_workspace_and_dir_merges_workspace_and_configured_sources` | 恢复上游默认 merge 路径测试；另以 `forkguard_explicit_skills_dir_excludes_ambient_workspace_sources` 覆盖 Pinvou 宿主选用的显式单根路径 |
| `system_prompt_merges_workspace_and_configured_skills_dir` | 恢复上游默认 composer 测试；另以 `forkguard_system_prompt_uses_only_explicit_configured_skills_dir` 锁定安装宿主 composer 后的 ambient workspace 隔离 |

## 3. 当前提交序列

本表按批次序列登记至 2026-11-24 批次 `cc2adf8ef`；2026-11-28 批次与现行登记头见第 0 节。

| Commit | 主题 | 说明 |
|---|---|---|
| `42a4a9833` | 限制审计 | fork 限制行为全量审计批次（squash `841fe98f` + 评审修复波，分支已 rebase 到 `pinvou3-clean` `687358f7e` 之上——#156 的 1.100 lint 适配与 #157 的 session-reader 只读分类保持为祖先）：放宽误伤真实使用的上限（MAX_SESSIONS 50→1000 且 archived 豁免清理改为只对非 archived 计数、宪法子句 280→2000 带幂等截断标记、routed-usage 64→2048 且分批持久化（16 条/批，批次仅在写盘落地后清除）、ACP 轮次 50→200、路由分类器超时 4s→15s、sandbox 钳制 600s→4h、cloud prompt 4k→64k 带标记、PR title/body 96/6000→200/60000、restored 拓扑 24→64 带省略注记、cargo-test/verifier 输出改保尾部、grep 120s/250、web 搜索 25/10、write 256KiB、file_search 1000、lsp lint 路径 16→64、finance 错误摘录 120→600、子代理证据 clip 改保头 2500+尾 1500 带截断标记、终端窗口 32KiB 且 prune_output 保真实尾部、dev-server 600s、pdftotext 300s、git 输出 100k、github 摘录阈值 32KB/64KB、fleet 证据 10MB、digest 1024、display_name 钳制不拒绝、插件安装 64MB、/workflow 8000、voice 录音 60s）；补齐缺失的活性边界（git/gh 子进程 120s/60s 且 git_history 共享 git 工具的有界 runner、hooks unix-socket emit 5s、录音管道 2s 空闲超时与 10s 启动宽限、gist（/share）300s、/update 15min、remote_env git 5s、config_bundles 120s、secrets 读/写两侧 16MiB、SKILL.md 发现读取 512KiB 与 audit 上限一致+符号链接拒绝）；删除死限制（TOOL_ACTIVATION_CACHE_MAX_* 的越界文案机制——sentinel-disabled 强制执行代码保留、cfg(test)-only WALK_DEPTH、config.example.toml 30s 陈旧注释、max_subagents=10 示例注释化）；扩展侧 vscode 10s/列表 50、verifiers harness 1800s fail-closed、computer-use exec 截断标记（UTF-8 字节真实计数）、facts-drift 200；修复波另含：retention 扫描移出 lifecycle-edit 保存路径（save 路径 janitor 以 60s 最小间隔节流）、零位截断标记按纯文本解析、删除过时的 grep/file_search 预算镜像注记、forge 上界钉改 const-assert；技能文档补续跑指引。父仓同批更新 T2 指纹（write 上限：随 CodeWhale#154 消费，钉面现行 256 KiB——`WRITE_FILE_MAX_CONTENT_BYTES`，见 §0 的 2026-12-10 批次与 guard 指纹）、会话/定时保留 500、检查点与回退备份 20→100、记忆 pending/organize 20→200 与 timed TTL 钳制 90→3650 天（字面量钉）、产物读取 50MiB 有界、archive ingest 50→200、review 与 voice 上限、CLI voice 裁剪披露、知识库 offset 分页与 skippedByExcluder 披露、vite 启动字节门曾随各轮 rebase 重测上调（492k→495k→496k→498k，web 129k 不变）；r17 评审裁定撤除——main 的 #912（2026-11-24）已删除同一机制并以测量-重构制替代每 PR 上调仪式，两文件已回到 main 的 #912 后形态（字节一致）、提交主题 72 字符（#154）；round-5 修复波（#154 评审 r5）：搜索超时改用 walk 本地 child token（不再取消共享 per-turn token 毒化整轮）、结算快照在 settles 之后同一 mutation 锁内重建（in-gap staged usage 存活）、PR 正文 summary 轴预算化（receipts 永不被截断）、updater drain 16MiB 捕获上限、remote_env 钻取测试重现真实 grandchild 场景并记录线程/fd 保留权衡、voice Disconnected 退出 kill + tick-cap 前置、证据 clip 不再物化整块、hooks emit 失败 debug 日志、dispatch show prompt 行有界、字面量钉（digest 1024/lint 64/github 32k+64k/宪法 12-13 位边界/secrets 读取侧 16MiB）、会话 save split 文档守卫；round-5 声称的消息改写（DCO 身份一致 + 描述 ≤50 字符）经 round-6 复核证实未落地——12 个提交保留非规范作者身份（`asto` ×11、`users.noreply.github.com` ×1）、20 个主题超 50 字符；全部签署与邮箱一致、仓 DCO 门通过，已在 #154 正文披露修正而不改写历史（避免搅动各节引用的 SHA），最终树字节同一 `03ca781265`；round-6 修复波（#154 评审 r6）：监控失败结算路径 `settle_claimed_turn_failure` 改在 settles 之后同一 mutation 锁内重建快照并保存（round-5 只修了 happy path 的同形缺口——失败路上 detached-child lease 维持注册的 sink 在间隙内投递的 staged usage 曾被陈旧快照写回加 stage 清除静默抹除，且 sink 返回 true 无 journal 兜底）+ 确定性 wiring 测试（在 item-failure emit 内经 event_emit 锁停驻、持 lease 经生产投递路径注入、旧序实证红/新序绿，钉存活/空 stage/无 journal 侧）、PR 正文 summary 截断标记仅在真截断时附加（原无条件附加使每条短摘要谎报截断）、`remove_turn` 经 `turn_mutation` 与 staged append 串行化（堵 append 慢路径载入-插入窗口的幽灵 stage 条目）、computer-use exec 原始块拼接单次解码且截断丢弃尾部不完整序列（不再在管道块接缝与切断处伪造替换符；CJK 测试钉精确保留前缀 33 字符/99 字节）、宪法 12 位天花板钉武装化（恰满上限的正文使 `<=`→`<` 变异可杀）、`save_session` 文档写明保留扫描副作用与 lifecycle 编辑必须走 `save_session_edit`；round-7 修复波（#154 评审 r7）：五个 stdout-as-result git 工具点位（git_status/git_diff/git_log/git_show/git_blame）把 drain_truncated OR 进 truncated 元数据（drain 截断的输出不再被报告为完整）、computer-use exec 的错误事件诊断移出捕获上限（超限 stderr 下 spawn 错误仍可见）、verifiers harness 补挂起预检钉（版本检查/安装两个 fail-closed 路径）、exec 捕获补块拆分 join 钉（单次解码契约）、四处过时边界注释修正 |
| `cc2adf8ef` | T2 修复 | 工具 schema 收口（即 `builtin-toolset-contract.md` 的 T11 主题）：Moonshot 工具 schema 按已发布 MFJS 文档精确重写——advisory 关键字剥离（`strip_mfjs_advisory_keywords`）、空 items 修复（`remove_empty_mfjs_items_schemas`）、scalar const→enum 转换（string/number/integer 含类型推断；bool/null/object/array 仍失败关闭）、预算对齐 walle conf.go 默认值（anyOf 10→500 等），嵌套多分支 allOf 保持失败关闭（`UnsupportedNestedAllOf`）；pptx schema fixture 与 engine 测试随附。父仓同 PR 完成 close-out re-pin：guard 登记头/census、镜像与单元测试注记、gitlink 钉一并翻转至已发布面；[Pinvou/CodeWhale#147](https://github.com/Pinvou/CodeWhale/pull/147)（DeepSeek 面）上游已关闭未合并，不在本镜像范围 ([Pinvou/CodeWhale#143](https://github.com/Pinvou/CodeWhale/pull/143)) |
| `e14f25733` | T2 修复 | Anthropic 输入 schema 原样下发（verbatim），Anthropic wire 不再经 Moonshot 面改写；provider 面收尾之一 ([Pinvou/CodeWhale#146](https://github.com/Pinvou/CodeWhale/pull/146)) |
| `d39ebb862` | deps | rusqlite 0.43.0（soundness fixes 线；rust-version 1.89 地板同步）；父仓同 PR 抬 `pinvou3-app/src-tauri` 工作区的 `pinvou-knowledge` 声明并重锁（bundled libsqlite3-sys 带 links 键，双 major 不能共存）([Pinvou/CodeWhale#170](https://github.com/Pinvou/CodeWhale/pull/170)) |
| `78e7b7227` | deps | [Pinvou/CodeWhale#165](https://github.com/Pinvou/CodeWhale/pull/165)/[Pinvou/CodeWhale#167](https://github.com/Pinvou/CodeWhale/pull/167) 之后的依赖卫生收尾 ([Pinvou/CodeWhale#168](https://github.com/Pinvou/CodeWhale/pull/168)) |
| `9ef9e7d26` | perf | session 元数据回退缓冲复用（session_manager 内部，省重复分配）([Pinvou/CodeWhale#127](https://github.com/Pinvou/CodeWhale/pull/127)) |
| `a665e7296` | T1/T2 | 宿主模型 HTTP 策略：引擎 Config 增 `model_http_policy`/`vision_model_http_policy`，以 in-memory trusted capabilities 在配置快照重载后存活回放；引擎内部接线，宿主结构体无新必填字段，父仓无适配 ([Pinvou/CodeWhale#151](https://github.com/Pinvou/CodeWhale/pull/151)) |
| `582b3adb5` | T9 修复 | MiniMax `reasoning_details` 仅在网关 wire 镜像 ([Pinvou/CodeWhale#145](https://github.com/Pinvou/CodeWhale/pull/145)) |
| `d2ab9650b` | T2 修复 | shell stdin EOF：无 payload 的前台与 sync 运行正确收流（shell.rs 扩展 + 大量回归）([Pinvou/CodeWhale#139](https://github.com/Pinvou/CodeWhale/pull/139)) |
| `e0ba28a8e` | deps | web linting 迁至 eslint 10 ([Pinvou/CodeWhale#169](https://github.com/Pinvou/CodeWhale/pull/169)) |
| `4712e8a91` | T2 修复 | xAI：object 分支的根 union 直通（根组合扁平化对 typed object 分支放行）([Pinvou/CodeWhale#144](https://github.com/Pinvou/CodeWhale/pull/144)) |
| `062840b27` | T9 修复 | vendor routes 识别 kimi k3.1 家族（agent/config/provider 判定面）([Pinvou/CodeWhale#137](https://github.com/Pinvou/CodeWhale/pull/137)) |
| `d309dcc3e` | T2 修复 | 统一 MCP 只读分类器名单：dispatch/tool_preparation 等多处名单收敛单源，只读判定不再漂移 ([Pinvou/CodeWhale#160](https://github.com/Pinvou/CodeWhale/pull/160)) |
| `6f7ef960e` | CI 同步 | Unix 超时夹具子进程泄漏修复（hooks/executor、mcp stdio_client；测试稳定性）([Pinvou/CodeWhale#158](https://github.com/Pinvou/CodeWhale/pull/158)) |
| `6ca7ed618` | T1/T2 | 路线输出预算组合共享并钉住输入（context/route_budget/client；[Pinvou/CodeWhale#150](https://github.com/Pinvou/CodeWhale/pull/150) 宿主暴露面的内部收口）([Pinvou/CodeWhale#155](https://github.com/Pinvou/CodeWhale/pull/155)) |
| `e352de6e6` | T4 修复 | idle 引擎退役不丢工作（`idle_shutdown` 新模块；subagent/shell 协同面与回归扩展）([Pinvou/CodeWhale#149](https://github.com/Pinvou/CodeWhale/pull/149)) |
| `1998eec4b` | 文档 | contributing 指向 fork 贡献分支 pinvou3-clean ([Pinvou/CodeWhale#166](https://github.com/Pinvou/CodeWhale/pull/166)) |
| `69a00277e` | T2 fix | 嵌套 if 收拢与 rustdoc 链接修复（等价改写无行为变化）([Pinvou/CodeWhale#164](https://github.com/Pinvou/CodeWhale/pull/164)) |
| `77d411d06` | deps | 清理 dependabot 遗留安全通告 ([Pinvou/CodeWhale#171](https://github.com/Pinvou/CodeWhale/pull/171)) |
| `809f88b8c` | deps | 维护线 node 卫生与范围内升级 ([Pinvou/CodeWhale#167](https://github.com/Pinvou/CodeWhale/pull/167)) |
| `4656c0a21` | T6 新增 | 有界模型限流恢复：client 重试/退避与 `core/capacity` 新模块（T6 launch gate `DynamicGate` 自 governor.rs 迁入此处，guard T6 指纹随之迁移）；config.example.toml 增限流恢复段；新增 `Event::ModelRecovery` 事件（含 `RecoveryReceipt`），父仓 assistant forwarder 穷尽 match 同 PR 补臂（info 日志，对齐 parity 的 Status 面；UI 面留作后续产品决策） ([Pinvou/CodeWhale#141](https://github.com/Pinvou/CodeWhale/pull/141)) |
| `534d1f47e` | deps | 依赖分节如实化与 MSRV 门控锁清扫 ([Pinvou/CodeWhale#165](https://github.com/Pinvou/CodeWhale/pull/165)) |
| `687358f7e` | T2 | 一方 session-reader 只读读取面分类修复：`mcp_session-reader_read_session` 与 `mcp_session-reader_list_sessions` 加入引擎只读辅助名单——服务端契约（游标分页、仅已完成回合、逐条截断、跨 session 前缀拒绝）使其真只读，此前被误分类为需审批的网络工具，Plan 钉死的 aux lane 唯一工具即此读取时在执行前即死锁；名单精确匹配使前缀伪装（`mcp_session-reader_read_session_export`）仍留在需审批侧。registry/tests.rs 以数据条目扩展既有只读面测试（无新增 `forkguard_*` 行为名，登记数仍 301）；父仓无镜像分类，透明 ([Pinvou/CodeWhale#157](https://github.com/Pinvou/CodeWhale/pull/157)) |
| `8e8d52fdb` | T2 | rustc/clippy 1.100 stable（2026-11-09）新 lint 适配五处，等价改写无行为变化：terminal 探针测试的 `map_err(\|err\| io::Error::other(err.to_string()))` 对 `Infallible`（ratatui 0.30 `with_options` 返回 `B::Error`、`TestBackend::Error` 为 uninhabited）调用 `to_string()` 被稳定 never 类型后的 `unreachable_code` 证明为死代码，改为 `map_err(io::Error::other)` 直传（转换 load-bearing 保留）；`fleet/manager.rs` needless_bool 化简为 `Ok(started)`；subagent coord ledger 与 `tui/auto_review.rs` needless_bool 收尾表达式化；`tui/transcript/tests.rs` ×2 needless_range_loop 改 `per_cell[..3].iter().enumerate()`。对照纯净 `6f7a3a748` 以 1.99.1 复跑同款命令确认五处恰为 1.100 新增；all-targets 严格面遗留 2 处 collapsible_if 与 `cargo doc -Dwarnings` 的 4 处 rustdoc 私有链接错误在 1.99.1 下同样存在（既有债务，未触碰，留待后续）。首次由父仓 Windows 回归腿（codewhale-tui lib test 编译）暴露 ([Pinvou/CodeWhale#156](https://github.com/Pinvou/CodeWhale/pull/156)) |
| `6f7a3a748` | deps | 升级 rusqlite 0.41.1 / libsqlite3-sys 0.39.1（捆绑 SQLite 3.54.1，关 RUSTSEC-2026-0459）、rmcp 3.9.0（关 RUSTSEC-2026-0462）、rio-vt 0.5.29（关 RUSTSEC-2026-0430）；子模块 MSRV 声明抬至 rust-version 1.89（低于父仓 1.90 下限，父仓无需动作）([Pinvou/CodeWhale#152](https://github.com/Pinvou/CodeWhale/pull/152)) |
| `e972a9a05` | T1/T2 | 引擎 route 输出预算对宿主暴露：新增公共只读包装供宿主查询各路线输出预算；纯增量、父仓透明 ([Pinvou/CodeWhale#150](https://github.com/Pinvou/CodeWhale/pull/150)) |
| `5f15cce57` | T2 | todo 工具条目 status 默认值移出 required schema，恢复端可省略 status；相对上游的显式 fork-distinct schema 偏差，随本行登记；fork-guard 以 schema 指纹×2（`"required": ["content"]` 与含 Defaults to pending 的描述行）加两条 [Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148) 测试的按名 pinned 执行钉守护（二者不以 `forkguard_` 命名，改名/删除即响红）(评审 JensenChen28 5871983071) ([Pinvou/CodeWhale#148](https://github.com/Pinvou/CodeWhale/pull/148)) |
| `78804c83e` | T1 | 保留终态错误的真实来源：内部 `TurnComplete` 增 `error_source: Option<TurnErrorSource>`（Model/Runtime 产方证据；不进线协议，parity 测试钉死 wire JSON 无该键）；父仓 forwarder 以 `error_source: _` 吸收 ([Pinvou/CodeWhale#142](https://github.com/Pinvou/CodeWhale/pull/142)) |
| `37be2844f` | T3 | 残余模型面文案修复（2026-10-07 审计批次）：TUI 文案/工具描述/skills/fixtures 失实声明逐项更正；另携带三处行为变更——fim_edit 锚点歧义由静默取首选改为拒绝并报出现次数（新增 Prefix/SuffixAmbiguous 错误）、bundled skill 代际 12→13 强制刷新（legacy v4 正文按摘要退役）、commands 条目 schema 收紧 `additionalProperties: false`；父仓透明 ([Pinvou/CodeWhale#136](https://github.com/Pinvou/CodeWhale/pull/136)) |
| `11cba403d` | deps | undici 7.30.1 与 msal-node 7.1.2 的 npm lock 内刷新，关闭 `pinvou3-clean` 当时全部 4 条 open Dependabot 高危告警；仅 lockfile，无 manifest 或源码改动（[Pinvou/CodeWhale#135](https://github.com/Pinvou/CodeWhale/pull/135)） |
| `8a4719fd4` | T3 本地化 | 清扫 locale 包过时模式文案：补完 rail→workbar 改名的非英文一半（11 个语言包 88 个 rail 词键），补齐多月未随英文发布的 must-translate 键并新增缺失门禁；全部 value-only 替换，`en.json` 与基线逐字节一致（[Pinvou/CodeWhale#134](https://github.com/Pinvou/CodeWhale/pull/134)） |
| `4e75c6a07` | T3 | fetch_url 工具描述移除失实的 "sandboxed" 声明：改写为注明 Bash 工具的沙箱策略可能拒绝出站网络，fetch_url 本身是进程内 HTTP 客户端；citation 与 login-wall 句保持不变（[Pinvou/CodeWhale#133](https://github.com/Pinvou/CodeWhale/pull/133)） |
| `e2a0e14fd` | T3 底座登记批次 | tri-mode 安全模型（Plan/Auto/YOLO + 会话级 ask-on-guardrail 开关）引擎侧行为契约：host-armed guardrail prompts 与 authority-transition notice。武装发布粘滞、preview 计划姿态、runtime pump 尊重 force_prompt、status 后缀只报真实翻转、窄化 provenance 轮次不误报 "(host)" 转换行、Auto-Review 窄化降级结构化回执、协议 crate ChangeMode 载荷 serde 钉与隔离运行时诚实姿态回执等，经逐轮评审收敛；`forkguard_*` 行为名随本批次显著净增（[Pinvou/CodeWhale#131](https://github.com/Pinvou/CodeWhale/pull/131)） |
| `4e560354c` | T1/T2 | 回移上游 run-completion API 与 Windows GNU LLVM bindings：两处 fork engine factory 暴露 cancel-safe 的精确 run 完成发布（正常/异常完成在自有 run future drop 后发布，直接构造器报告 NotObserved），exec 消费方在 Shutdown 投递与等待间共享两秒预算，替代原无界 Shutdown send 并保留原任务结果；rquickjs bindgen 仅对 Windows GNU LLVM 启用。无依赖版本或 lockfile 变更（[Pinvou/CodeWhale#129](https://github.com/Pinvou/CodeWhale/pull/129)） |
| `449edbf0b` | T2 | 固定子任务身份与完整输出恢复：精确及历史 ID 不回退同名任务，resume/mail/wait/inspect 保留捕获身份与真实结果并如实报告 gone；typed tool_call_id 与默认 artifact 命名空间分离，classic session 输出复用不可变写入防规范化碰撞；partial FIFO 投递以仅测试编译的确定性钩子验证。结构化摘要恢复 footer 收敛到共享 helper `model_context_recovery_footer`（指纹随迁至 truncate.rs）（[Pinvou/CodeWhale#124](https://github.com/Pinvou/CodeWhale/pull/124)） |
| `e5a8af221` | T2 | 释放被中断子任务永久滞留的写 claim（会话级写锁死锁根因）并让续接 spawn 继承 worktree 隔离路径规则；与 [Pinvou/CodeWhale#119](https://github.com/Pinvou/CodeWhale/pull/119) 六文件共享且 hunk 范围不相交，每项修复带红绿测试，F1 经变异验证（[Pinvou/CodeWhale#123](https://github.com/Pinvou/CodeWhale/pull/123)） |
| `38dd961ea` | T1 | 重建 v0.9.12 宿主 facade、路由与嵌入边界 |
| `a5c12e203` | T2 | 保留工具兼容、MCP secret 与执行期安全入口 |
| `7dc1a429a` | T3 | 恢复宿主静态 prompt 所有权 |
| `02c0faa27` | T4 | 保留 Automation 与 Task 的 Pinvou 运行归属 |
| `b4c02616b` | T1–T4 收口 | 可靠 steer、受限控制面、最终分发、ambient 隔离、宿主 prompt-only profile/显式 Skills 根、生命周期回归及当前 Rust 发布 lint 兼容 |
| `dbd1b7cb3` | T1/T2/T4 评审修复 | 恢复 feature-gated benchmark eval controls，并补齐 64 KiB 写入、session cancel、终态删除、受限轮 idle deferral 与 MCP 隐藏/拒绝的结果式守护 |
| `fe0cd7551` | T1/T2/T3 评审收口 | 恢复上游对照测试并注明产品反转；增加 steer 真实 channel/turn-loop 回归；登记 Permissions fragment 上游化债务 |
| `ff299f94b` | T2 复审修复 | 恢复配置型 API 搜索链的可达 Bing 尾部；移除空的 benchmark observability feature；补回评测兼容路径的设计理由注释 |
| `54819b0d6` | 发布门禁 fast-follow | 为手动精确 SHA CI 补齐 migration manifest 比较基线；修正 rustdoc 私有链接与过时步数说明；将 18 个仅供下游宿主兼容的宽 facade 从生成 API 文档中隐藏，不改变编译 API 或运行行为 |
| `ff9959bfc` | 发布门禁跟进 | 删除已由当前阻断结果式回归替代、且产品语义已明确反转的上游 Full Access 比较 helper；不抬高 dead-code 预算 |
| `6615af7ca` | 文档复审收口 | 删除 4 处指向不存在的 fork-policy 小节引用，直接说明测试所锁定的产品反转与显式宿主边界 |
| `409138dbe` | 运行时契约发布门禁 | 精确登记官方 v0.9.12 `automation`/`tasks` 路由字段与 Agent 精简的净增长，以及 Pinvou r1 写入上限和 host prompt-only profile 的模型可见增长；只抬高 Act/Operate full 的真实上限，同时收紧 active 与 Plan full，工具 identity 不变 |
| `881cf4444` | 精确 SHA CI 收口 | macOS npm wrapper 在可选 sccache 丢失后的冷启动 release build 可使用 60 分钟上限，并以 wiring 回归锁定例外只作用于该 job |
| `baa87f4de` | T4 复审修复 | offline-misfire skip 只作用于 recurring，使过期一次性任务仍精确持久入队一次后暂停 |
| `1fafee7e2` | T2 复审修复 | 所有搜索后端不可用时恢复可操作且脱敏的 provider/config 配置提示 |
| `a7215d3c4` | 门禁修复 | 恢复 pinvou3-clean 分支保护的必需合并检查（[Pinvou/CodeWhale#49](https://github.com/Pinvou/CodeWhale/pull/49)） |
| `bf435e5e8` | T4 修复 | artifact 清理失败时保持终端任务内存一致（[Pinvou/CodeWhale#47](https://github.com/Pinvou/CodeWhale/pull/47)） |
| `c3a35216e` | T2 文档 | 模型面工具描述与提示词对齐实际行为，36 个工具文件（[Pinvou/CodeWhale#41](https://github.com/Pinvou/CodeWhale/pull/41)） |
| `a89048184` | T2 修复 | finance 工具接入网络策略闸门（fail-closed）、verifier 不再教退役工具名、notify 配置方法合同钉、fleet-manager 技能补 `resume`/`stop --all`（[Pinvou/CodeWhale#31](https://github.com/Pinvou/CodeWhale/pull/31)） |
| `ff4add43e` | T2 增强 | execpolicy phase-2：cmd.exe 单字母斜杠旗标跳过、deny 中段通配符、`.exe` 后缀折叠、绝对路径规则精确匹配、规则集跨克隆活共享、subagent 工具调用过同一 execpolicy 门（[Pinvou/CodeWhale#37](https://github.com/Pinvou/CodeWhale/pull/37)） |
| `f5c68cab8` | T1 修复 | 共享取消槽绑定轮次身份：`TurnCancelSlot` 原子换装、`cancel_turn(turn_id)` 身份校验+处置+令牌同锁、`publish_stop_disposition` 收口期只发处置不开火（[Pinvou/CodeWhale#38](https://github.com/Pinvou/CodeWhale/pull/38)，修 [pinvou-agent#254](https://github.com/Pinvou/pinvou-agent/issues/254) 底座半边） |
| `3f8a25eef` | 文档 | CHANGELOG 补记 API 搜索链直接无 key Bing 尾部与大陆网络成因（[Pinvou/CodeWhale#39](https://github.com/Pinvou/CodeWhale/pull/39)） |
| `dd7b7785f` | T6 新增 | subagent 自适应限流：`DynamicGate` 可缩容 launch gate + `RateLimitGovernor` 60s 滑窗 AIMD（≥2 事件或 >30% 减半、≥4 暂停、时间驱动探活自愈），429 重试尊重 Retry-After/全抖动退避（[Pinvou/CodeWhale#43](https://github.com/Pinvou/CodeWhale/pull/43)） |
| `1d9ee26e6` | T2 修复 | Bash 工具指引与执行同一 shell dispatcher 派生（Windows PowerShell 不再收到 login-shell 指引）（[Pinvou/CodeWhale#50](https://github.com/Pinvou/CodeWhale/pull/50)，取代 r13 线 [Pinvou/CodeWhale#42](https://github.com/Pinvou/CodeWhale/pull/42)） |
| `68461e84e` | T2 增强 | 工具结果经 `metadata.images` 携带图片：与用户附件同路径的 `<image>` 三元组、单结果上限 2 张、坏图降级不失败轮次（[Pinvou/CodeWhale#48](https://github.com/Pinvou/CodeWhale/pull/48)，computer-use 截图回传基础） |
| `09ebba3fa` | T5 新增 | 会话全保真 tar.xz 导出：`session_export` 模块 + `codewhale sessions export` CLI，liblzma 静态压缩，刻意不脱敏与 `/export` 互补（[Pinvou/CodeWhale#51](https://github.com/Pinvou/CodeWhale/pull/51)） |
| `6ae5b1734` | T1 修复 | GLM-5.3/5.3-Flash forced-thinking：`disabled` 改写为 `enabled`+`low`，effort 别名映射到 low/high/max（[Pinvou/CodeWhale#52](https://github.com/Pinvou/CodeWhale/pull/52)，默认 Z.ai 模型 `off` 档必现报错的修复） |
| `ae7e3fb36` | T1 修复 | BigModel 通用端点 `open.bigmodel.cn/api/paas/v4` 纳入第一方 Chat 路由谓词，推理控制在两 host 统一（[Pinvou/CodeWhale#53](https://github.com/Pinvou/CodeWhale/pull/53)） |
| `72e98fd89` | T3 修复 | 模型面文本停指不存在的工具：技能索引 Usage 与子代理 `## Skills` 头教 `tool_search` 两段激活与直呼注水兜底、mcp-discovery 注册命令按可用性自条件并停引退役 `exec_shell`、best-of-n `create_goal` 存在性门控、父上下文提示改引首轮必活 `read`/`bash`、捆绑技能退役/隐藏名清单清扫、web/fetch 工件元数据补 `evidence_available: true`（web_run 溢出、fetch_url 全部落盘工件）使 `retrieve_tool_result` 次轮自动激活、`MAX_REGISTRY_MATCHES` 与「eight」文案编译期互钉（[Pinvou/CodeWhale#56](https://github.com/Pinvou/CodeWhale/pull/56)） |
| `f05b9acfa` | T1 新增 | `TurnStarted` 回显 host 提交的 `submission_id`（SendMessage/EditLastTurn 携带、全部自启续轮路径一律 `None`、wire 事件同步加字段），主机侧可区分在途提交与越前自启（[Pinvou/CodeWhale#58](https://github.com/Pinvou/CodeWhale/pull/58)，[pinvou-agent#254](https://github.com/Pinvou/pinvou-agent/issues/254) 回放越窗收口的底座半边） |
| `102da17a1` | T3 修复 | `<project_instructions>` 与 repo constitution 来源标签相对化：共享渲染助手统一系统提示与上下文报告，未变更内容的大小写重读不再产生伪 `<context_update>` 追加，绝对路径退出 provider 边界标签（[Pinvou/CodeWhale#59](https://github.com/Pinvou/CodeWhale/pull/59)，自 [Pinvou/CodeWhale#54](https://github.com/Pinvou/CodeWhale/pull/54) 拆出；祖先链/项目规则标签维持绝对路径，遗留见父仓 [pinvou-agent#514](https://github.com/Pinvou/pinvou-agent/issues/514)） |
| `889fc2f99` | 门禁修复 | 基线重同步（自 [Pinvou/CodeWhale#56](https://github.com/Pinvou/CodeWhale/pull/56) 剥离的搭车修复）：TUI CHANGELOG 切片补 DDG→Bing 记录、v0.9.12 事实文件与生成页刷新、engine/tests.rs clippy 冗余闭包、telemetry 信任文案改钉 0.9.11 历史 ask-first 先例并以契约测试锚定（[Pinvou/CodeWhale#60](https://github.com/Pinvou/CodeWhale/pull/60)） |
| `92427bd8d` | T3 修复 | stopship 发布验收侦察轮改走两段激活：一次 `tool_search` 激活 deferred `grep_files` 后按原证据契约检索、第三响应出 verdict，简报停引隐藏别名 `File` 与退役 `search_content`，表面/fixture 文本/行为三条 forkguard 互钉（[Pinvou/CodeWhale#61](https://github.com/Pinvou/CodeWhale/pull/61)） |
| `2ab5e64b5` | T7 修复 | 压缩交接保持工具轮边界：chat wire 角色合法性校验（压缩轮保持合法 assistant/tool 序列）、重压缩保真实用户边界、压缩轮跨恢复保留、生成式压缩摘要识别、restored 拓扑合并限域，7 条 forkguard 互钉（[Pinvou/CodeWhale#62](https://github.com/Pinvou/CodeWhale/pull/62)） |
| `ce783728c` | T2 修复 | computer-use 插件：zoom 后按裁剪区在父尺度重绑 raster 帧偏移（子栅格坐标不再错配全图）、ssh 下元素状态宿主侧记忆与 `state_wrong_computer` 校验、recording 与 switch_display/left_mouse_down 在 ssh 显式 fail-closed 并给出可操作原因、zoom 在 ssh 可用（远端裁剪源注入+宿主侧几何重绑）（[Pinvou/CodeWhale#57](https://github.com/Pinvou/CodeWhale/pull/57)） |
| `7fc36e587` | T6 重构 | DynamicGate 重建于 tokio `Semaphore`（取消授权重派、陈旧等待者跳过不漏槽、缩容低于在途后续再准入），抽取 `is_governor_reported_rate_limit` 谓词并以 forkguard 钉 QuotaExhausted 不进治理窗，删除按成功/限流比例缩门的 ratio 启发式（治理窗缩容只认绝对阈值）、清理失实注释与死分支（[Pinvou/CodeWhale#55](https://github.com/Pinvou/CodeWhale/pull/55)，[Pinvou/CodeWhale#43](https://github.com/Pinvou/CodeWhale/pull/43) 评审收尾） |
| `c4e6caf94` | T2 修复 | Windows PowerShell 执行策略兼容：所有 dispatcher 构造的 PowerShell 调用统一携带进程级 `-ExecutionPolicy Bypass`，10 条行为回归迁入 `forkguard_` 前缀；`-EncodedCommand` 内联重跑当前仅引擎同步内部分支可达、尚无生产调用方，组策略/AppLocker 场景待重试门接入前台执行车道后覆盖（与插件 `.ps1` 车道同类的后续改动）。父仓 Windows Rust 门禁执行两个 PowerShell 回归过滤器并拒绝零匹配，`fork-guard` 以 14 条源码/行为指纹固定该主题（[Pinvou/CodeWhale#66](https://github.com/Pinvou/CodeWhale/pull/66)） |
| `8e5988119` | CI 同步 | CNB 镜像在 `CNB_GIT_TOKEN` 未配置的仓库探针跳过而非红检（[Pinvou/CodeWhale#64](https://github.com/Pinvou/CodeWhale/pull/64)） |
| `6f780290f` | T1/T2/T3 修复 | agent/search/vision 工具面与运行时对齐，MCP boot 失败/恢复简报区分处理，直呼兜底话术并入 `HANDLE_READ_ACTIVATION_HINT` 共享常量（[Pinvou/CodeWhale#67](https://github.com/Pinvou/CodeWhale/pull/67)），fork-guard 两条指纹随之更新 |
| `d349f2537` | T4 修复 | 有限超时治理（21 面审计高影响集）：外部工具审批与 `request_user_input` 人工等待不再 300s 自动拒绝并移出轮墙钟预算，后台空闲判定把运行中工具视为进展，MCP `tools/call` 预算 60s→1800s 且 `read_timeout` 继续约束快速请求，OAuth 回调 300s→900s，审批取消发 `approval.decided{interrupted:true}`（[Pinvou/CodeWhale#63](https://github.com/Pinvou/CodeWhale/pull/63)） |
| `c5fadb86d6` | T8 新增 | subagent roster 动作列出宿主呈报的 profile：roster `profile_query` 支持过滤宿主 profiles，修复 `get()` 混同 host id 的去重（[Pinvou/CodeWhale#65](https://github.com/Pinvou/CodeWhale/pull/65)） |
| `594860ce9` | T1/T3 修复 | 评估 [Pinvou/CodeWhale#67](https://github.com/Pinvou/CodeWhale/pull/67) 与上游重叠面并采纳上游四处做法：恢复历史隐藏内部运行时 handoff（保留 MCP system cell 显式例外）、read 结果按预算自限后免二次压缩（metadata 记实际字节为对上游的有意偏离）、行摘要器输出有界 child 路由回执（[Pinvou/CodeWhale#68](https://github.com/Pinvou/CodeWhale/pull/68)） |
| `37c658da7` | T1 修复 | MCP boot 流式就绪：pending 连接逐个 settle 即时上架、boot 窗口内 turn catalog `tool_search` 重查、空结果与未配置区分并给 boot-aware 提示，收窄 boot 追加与 pool 诊断（[Pinvou/CodeWhale#69](https://github.com/Pinvou/CodeWhale/pull/69)） |
| `7a7f65e8fd` | T3 修复 | fresh-review 残差收口：rlm `handle_read` 配对描述教激活路径（stdout 预览与截断标记同范），registry 上限 pin 列出第四个 eight 侧并加编译期+运行时双钉，submission 回显 forkguard 补齐全部四条自启路径（[Pinvou/CodeWhale#71](https://github.com/Pinvou/CodeWhale/pull/71)） |
| `7f04c907d1` | T3 修复 | 祖先链与项目规则来源标签仓库相对化（git root 相对、正斜杠），checkout 移动/大小写改变不再扰动 pinned 系统提示前缀，双 checkout 字节一致回归（[Pinvou/CodeWhale#70](https://github.com/Pinvou/CodeWhale/pull/70)） |
| `ba2243edd5` | T2 修复 | computer-use `screenshot(region)` 按裁剪区在返回 raster 上绑定原点：darwin/linux/win32 三后端坐标映射修正，zoom 契约延伸到截图路径（[Pinvou/CodeWhale#72](https://github.com/Pinvou/CodeWhale/pull/72)） |
| `ba2a07768f` | T7 重构 | 压缩检查点识别族（摘要标记、provenance 常量、header 谓词、checkpoint 识别）原样迁至 `history_recognition` 叶模块，解除 `compaction`⇄`runtime_handoff` 依赖环，`compaction` re-export 保持路径兼容（[Pinvou/CodeWhale#73](https://github.com/Pinvou/CodeWhale/pull/73)） |
| `684a93101c` | T2 修复 | Windows cfg(test) 门控：`tools/process.rs` 的 unix 专属测试 helper（`use super::*` 与 `shell_command`）随唯一 `#[cfg(unix)]` 测试一起门控，修复父仓 windows-rust-test 的 `-D warnings` 编译失败（[Pinvou/CodeWhale#77](https://github.com/Pinvou/CodeWhale/pull/77)） |
| `61cb769be` | T7 修复 | restore 载体 provenance 锚定：带戳载体存在时仅锚定/删除真实载体，无戳遗留历史保留松散替换，粘贴摘要不再被误删或窃锚；镜像 wire 侧双序回归测试（[Pinvou/CodeWhale#76](https://github.com/Pinvou/CodeWhale/pull/76)，替换因服务端分支丢失事故无法合并的 [Pinvou/CodeWhale#74](https://github.com/Pinvou/CodeWhale/pull/74)） |
| `44921cf02` | T2 修复 | 浮动 stable 工具链（1.99.0，2026-10-01 滚出）编译与 lint 复绿：`mark_taken` 的 `Atomic::fetch_update` 已更名 `try_update` 并弃用，MSRV 1.88 无新名，唯一调用点 `#[allow(deprecated)]` 并注明缘由（对旧工具链惰性）；顺带清掉 1.99 clippy 对存量代码的三处新发现（`agent_plugin` 单元素 `for key in ["args"]` 循环展开、错误串逐字节不变；`workflow_panel` 两处非捕获 Copy 闭包的多余 `&bounded` 借用）；首证于父仓 windows-rust-test `codewhale-tui` 编译红（[Pinvou/CodeWhale#80](https://github.com/Pinvou/CodeWhale/pull/80)） |
| `3035a022e` | T9 修复 | 逐轮路由解析尊重自定义 wire：`RouteRequest` 增加 `wire_override`（仅 Custom 生效，内建保持 descriptor 策略），tui 路由层从活动 provider 表带出 dialect，客户端内部 rebind/请求/限额解析钉住传输自身 wire，receipts/preflight/逐轮客户端读同一协议；此前具名 `[providers.<name>]` 表配 `wire = "responses"/"anthropic"` 会被逐轮路径静默降级为 Chat Completions（[Pinvou/CodeWhale#79](https://github.com/Pinvou/CodeWhale/pull/79)） |
| `41a039268` | T7 修复 | restore 无检查点不得删史：`restore_compaction_checkpoint` 的载体删除扫描改为仅在存在 provenance 带戳载体时运行，无戳历史的松散匹配不再把以摘要头开头的真实用户轮误删（[Pinvou/CodeWhale#88](https://github.com/Pinvou/CodeWhale/pull/88)） |
| `3788c4161` | T5 修复 | 会话归档导出封闭在会话存储内：`session_artifacts_dir` 不再信任拼接后的 `<sessions>/<id>/artifacts` 路径（`is_dir` 跟随符号链接会把归档遍历重定向出会话存储），目录级收口先于成员级符号链接跳过生效；`write_session_archive` 第二参数语义改为会话存储根、由引擎侧自行推导并收口 artifacts 目录（[Pinvou/CodeWhale#89](https://github.com/Pinvou/CodeWhale/pull/89)） |
| `182f85411` | T4 修复 | [Pinvou/CodeWhale#63](https://github.com/Pinvou/CodeWhale/pull/63) 超时审计复审收口（十轮评审）：snapshot restore/history 解析器拒绝截断 git 捕获、plugin 面 drain 上限记为截断证据、app-server 流失败写回 consumed seq、任务初始化失败先做陈旧锁清扫、丢弃的 forced-approval publish 记日志不再吞掉、尾部 drain 跳过活性心跳、超时 gate 不伪造 exit code、陈旧 ref-update 锁清扫，及 mcp/runtime/tasks/subagents 十余处文档如实披露（[Pinvou/CodeWhale#75](https://github.com/Pinvou/CodeWhale/pull/75)） |
| `0bc868ff0` | T4 修复 | drain-cap 测试的五个名字（`drain_pipe`/`DRAIN_CAPTURE_CAP`/`DRAIN_CAP_TRUNCATED_NOTE`/`Arc`/`Mutex`）不再经 tests mod 的 unix 门控 glob（[Pinvou/CodeWhale#77](https://github.com/Pinvou/CodeWhale/pull/77) 同形）解析，改为显式导入：测试本身平台无关（tokio duplex），Windows lib test 编译此前 7 处 E0425/E0433（[Pinvou/CodeWhale#95](https://github.com/Pinvou/CodeWhale/pull/95)） |
| `906ffa979` | T5 修复 | Windows 硬链接计数改走稳定句柄 API：`number_of_links` 仍 unstable（`windows_by_handle`），父仓 Windows 腿 E0658；以 `GetFileInformationByHandle` 读取（与 Runtime store 身份检查同机制），无法打开/查询按单链接放行、由归档写入端的流式读取大声暴露真实问题；unix/fallback 臂仅增加未用 path 参数保持单一调用点（[Pinvou/CodeWhale#94](https://github.com/Pinvou/CodeWhale/pull/94)） |
| `7624cd3db` | T4 特性 | human-wait 墙钟暂停（自主 [Pinvou/CodeWhale#75](https://github.com/Pinvou/CodeWhale/pull/75) 剥离，按 12-agent 对抗复审重建）：可交付决策面（runtime API 的 `decide_approval`/`submit_user_input`）上的审批/用户输入等待窗暂停任务墙钟并让 idle 时钟窗闭后全新重计，TUI 私有任务运行时无投递通道故不武装该窗、墙钟照常到期；聚合 24h fail-safe 上限跨整任务求和，超限以 `HumanWaitTimeout` 终态；parked 轮询自 200ms 捕获节奏倍退至 2s 上限、决策到达广播提前唤醒；逐 claim 突变验证红绿互钉（[Pinvou/CodeWhale#78](https://github.com/Pinvou/CodeWhale/pull/78)） |
| `f27672935` | T1 修复 | 同 wire model/protocol 的 model-aware 请求及 subagent/fleet rebind 保留宿主冻结 route limits，避免无宿主 overrides 的静态重解析将声明输出额度降回未知模型 8192 默认钳制；跨模型/协议继续重建（[Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107)，公开提交未含 DCO trailer） |
| `7d2636993` | T2 fix | Preserve shell defaults when task environment overlays are merged; explicit Windows names override case-insensitively. CodeWhale#115 adds generic overlay and Windows foreground/background Python stdio regressions; child-env sanitization and public signatures are unchanged. |
| `e9a7f48da` | T2 fix | Preserve failed tool results as `is_error:true` during history recording. Existing upstream round-trip regression covers HTTP/tool errors, success and schema-loaded non-execution. CodeWhale#116; no public signature/dependency change. |
| `ea9fdc90f` | T2 help/contract | Document the already supported Web JSONPath subset; one schema-description string changes, with a resultful parser-contract regression. No execution/parser/API/dependency change (CodeWhale#117). |
| `a96fdec8e` | T2 修复 | 恢复可取回的完整工具输出：回移 [上游 #6619](https://github.com/codewhale-hq/Codewhale/pull/6619)（`3e39820f5`，Hmbown）的 recoverable output-budget 切片——header 重的 Web 响应保留答案或可用 full-output 引用，route budget 在 engine/Web/provider wire/TUI 间共享；适配 fork 两条执行路径、保留有界 child 摘要与 legacy ownership 取回、拒绝冲突的 full-output 回放、区分正文证据与响应 envelope（[Pinvou/CodeWhale#118](https://github.com/Pinvou/CodeWhale/pull/118)） |
| `5861912a3` | T1 修复 | 子智能体会话名生命周期与 wait 超时面：会话名仅由活 child（running 或带可唤醒 checkpoint 的 interrupted）持有，settled（completed/failed/cancelled/budget-exhausted）即释放，同名重试解析到重试而非读到歧义；`action=wait` 重新广告 `timeout_secs`（范围与文案钉到运行时常量，`timeout` 别名保持可解析）；spawn 拒绝文案按 holder 状态给出可操作建议，roster/`type` 枚举/工具描述如实披露各角色 scope 认领规则（[Pinvou/CodeWhale#119](https://github.com/Pinvou/CodeWhale/pull/119)） |
| `f12299e69` | deps | CodeWhale 自带 `web/` 与 `telemetry-ingest/` npm lock 的安全刷新（next 16.4.3、vite、vitest），父仓不消费这两个目录（[Pinvou/CodeWhale#120](https://github.com/Pinvou/CodeWhale/pull/120)） |
| `c2fdfd3e2` | CI 同步 | CodeWhale 自身 CI：恢复 `pinvou3-clean` PR 的 telemetry-ingest 车道（[Pinvou/CodeWhale#121](https://github.com/Pinvou/CodeWhale/pull/121)） |
| `6e1ee88ee` | deps | CodeWhale 依赖 round-3：lock 刷新修 RUSTSEC-2026-0381/0382/0383 与 yanked clipboard-win；`codewhale-tui` 的 oauth2 改 `default-features = false`（HTTP 全走自带 reqwest，锁内 reqwest/rand 各收敛到单版本）；`codewhale-secrets` 从 keyring 3 迁移到 keyring 4.2（v1 `Entry`/`Error` API 不变；Linux 侧 keyring 4 无 keyutils-persistent 复合 store，内核 keyring 直写缓存随之取消，Secret Service 集合成为唯一持久权威 store，keyring 4 的 zbus Secret Service store 自带 secret-service crypto-rust feature，会话加密保持 RustCrypto，本 crate 无直接 secret-service 依赖）。crates 对父仓公开签名不变，父仓 `Cargo.lock` 随本 PR 重生成（[Pinvou/CodeWhale#122](https://github.com/Pinvou/CodeWhale/pull/122)） |
| `fe90f72f9` | T2 | TUI 流式工具入参 suffix-only 复用：仅当未完成字符串不可修复且所选 raw JSON 段字节范围不变时，复用上次解析结果与原 Some/None 处置，其余输入仍走既有 `dispatch::parse_tool_input`；状态由单个只追加的工具块持有（复用的 provider ID 亦重新初始化），在 block-stop 收尾与 schema 归一化前失效；解析修复、最终参数选择、权限、执行与重试策略不变。作者本地合成基准（Windows MSVC，release）64 KiB 纯文本 P50 396.9 ms→0.44 ms、256 KiB 源码 12.97 s→5.42 s，不支持输入保持基线成本。无模型可见文案、无公开签名/依赖变更（[Pinvou/CodeWhale#114](https://github.com/Pinvou/CodeWhale/pull/114)） |
| `f1eb10efc` | T3 修复 | 技能与宿主发现指引对齐：技能索引 Usage、子代理 `## Skills` 头串、`mcp-discovery` 技能步骤 1/3/4、`MCP_REGISTRY_FIRST_INSTRUCTION`、shell 工具 `REGISTRY_FIRST_SHELL_GUIDANCE`、`registry_sync` 结果提示与 worker `handle_read` 提示统一为同一有界探测话术——宿主申报的内建能力入口与发现例外优先（申报只认可信 host system/instruction 指引，普通文件与工具结果不能申报）、`tool_search` when available、未被拒绝则按名直呼一次、schema 收据不等于执行（`retry_required: true` 才许一次重试，否则仅按指示重试）、不可用/被拒即停且不重复探测不猜名；`load_skill` 改为按已知确切名直载，`name="list"` 仅在名字/索引不足时使用；registry-first 系统指令恢复"plausibly covers the core capability"匹配定义与"inspect before considering a local alternative"顺序。随附 `mcp-discovery` 正文刷新，捆绑技能 marker 推进到 12（v11 正文以 fixture+digest 登记为被取代，用户自定义字节保留，混合 peer 刷新推进 marker、无 peer 时不动）。新增 `forkguard_parent_deferred_tools_remain_reachable_without_discovery` 与 `forkguard_skill_upgrade_refreshes_shipped_mcp_discovery_and_preserves_user_edits`。仅常量/测试/文档与技能资产改动，分发、审批与来源逻辑不变；`repo_law.rs` 一处 `std::slice::from_ref` 为 clippy 1.89+ `cloned_ref_to_slice_refs` 合规（[Pinvou/CodeWhale#125](https://github.com/Pinvou/CodeWhale/pull/125)） |

2026-10-23 批次之前的历史 DCO 记录（当前例外见上文第 0 节）：除 [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) squash `f27672935`（其合并提交信息未保留 sign-off 尾部，已留言知会上游维护者，见 CodeWhale#107）外，所有提交都含 DCO `Signed-off-by`。`b4c02616b` 包含大部分跨主题收口，历史粒度确实不利于 bisect；分支公开进入评审后没有为历史美化 force-push，而是追加带 sign-off 的提交修复评审和发布门禁问题，并用本表、指纹和行为测试弥补审计粒度。不可变 tag 已创建，后续不得重写。

## 4. T1 — 宿主嵌入与路由边界

### 保留内容

- 对宿主公开 `AppMode`、`ApprovalMode`、Automation、Task、route 和 worker ledger API。当前兼容 facade 还包含 18 个 `pub mod`，父仓全部 Rust 源码（`pinvou3-app/src-tauri`、`pinvou-knowledge`、`pinvou-cli`）中有 62 个文件、456 处 `deepseek_tui::<facade>` 直接引用（字面 grep 口径，2026-12-09 复点）；这些模块作为不稳定下游兼容桥刻意不进入生成 API 文档。这是已登记的收窄债务，不在本次热修中做破坏性改名。
- `resolve_runtime_route_with_limits` 保留 wire model、context/output 上限与 embedding alias。
- [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) 的 `client.rs` 保留同模型请求及同 wire model/protocol rebind 的冻结宿主额度；跨模型仍重解析，协议改变仍走既有重建路径。本轮随集成分支继承已合入的底座修复，gitlink 无独有增量，不修改底座源码、配置或依赖；保留已有下列两条结果式测试和对应指纹，不新增底座测试。
- `EngineConfig.session_id` 在 Engine spawn 前绑定，所有子智能体/工作流事件带 owner session 并由宿主按 owner 过滤。
- `EngineHandle::steer` 返回 opaque id；`withdraw_steer` 区分已撤回与非 pending；中断、停止、压缩、换会话和 Engine drop 都使每个 id 恰好进入 committed/dropped 终态。
- `CancelSubAgents` 对当前 session 的子智能体做幂等批量取消。
- 共享取消槽带轮次身份（`TurnCancelSlot`）：`handle_send_message` 与用户 `!` shell 轮先铸 turn id 再原子安装令牌；宿主 `cancel_turn(turn_id)` 在槽锁内做身份校验、steer 处置发布与令牌解析，失配零副作用，陈旧代际的取消不再误杀引擎自启（空闲子代理完成/后台 shell 唤醒/goal 续轮）的新轮。`cancel_with_mode` 保留发射当前令牌语义给单用户前端；`publish_stop_disposition` 供宿主收口期履行 stop=clear 合同而不开火任何令牌（[Pinvou/CodeWhale#38](https://github.com/Pinvou/CodeWhale/pull/38)，修 pinvou-agent#254 底座半边）。
- Z.ai 第一方 Chat 路由谓词覆盖 `api.z.ai` 两产品与 BigModel 通用端点 `open.bigmodel.cn/api/paas/v4`（tui 侧谓词委托 config crate 单一实现）；GLM-5.3/5.3-Flash 为 forced-thinking：`thinking.type: "disabled"` 改写为 `enabled` + `reasoning_effort: "low"`（厂商迁移建议），effort 别名映射到 low/high/max，未知值省略由 API 默认接管；work_graph 收据约束同路由不得声称 API 未接受的 effective off（[Pinvou/CodeWhale#52](https://github.com/Pinvou/CodeWhale/pull/52)/[Pinvou/CodeWhale#53](https://github.com/Pinvou/CodeWhale/pull/53)）。
- 模型侧仍以 v0.9.12 的封闭角色集为执行姿态；仅允许宿主在当前 route Config 中显式注入的 prompt-only profile 贡献身份、描述和人设。Personal/Workspace/Plugin profile 及 model/provider/reasoning/permission/delegation pin 均 fail closed。

### 关键测试

- `forkguard_embedding_route_limits_preserve_wire_alias`
- `client::tests::model_aware_same_model_request_keeps_host_declared_route_limits`
- `client::tests::rebinding_the_same_model_keeps_host_declared_route_limits`
- `forkguard_steer_lifecycle_withdrawal_is_bounded_and_prevents_commit`
- `forkguard_steer_lifecycle_late_withdraw_reconciles_committed_state`
- `forkguard_steer_channel_commits_live_and_drops_withdrawn_input_in_turn_loop`
- `forkguard_cancel_all_running_is_session_scoped_and_idempotent`
- `forkguard_host_profile_overlay_is_config_only_and_prompt_only`
- `forkguard_cancel_turn_binding_spares_unnamed_turns_and_hits_the_observed_turn`
- `forkguard_idle_subagent_completion_self_start_ignores_a_stale_previous_turn_cancel`
- `engine_handle_stop_disposition_publishes_without_firing_any_token`
- `zai_forced_thinking_models_never_send_thinking_disabled`
- `restored_zai_forced_thinking_models_cannot_claim_effective_off`
- `zai_bigmodel_adjacent_routes_stay_fail_closed`
- `zai_chat_route_matching_is_exact`

## 5. T2 — 工具兼容与命令执行安全

### 保留内容

- `ExtraTools` 允许 app 在 Agent/Plan 原生注册宿主工具，不复制底座工具循环。
- MCP secret 只经宿主 resolver 注入；不写进程环境或普通配置文件。
- `SetDisallowedTools` 是逐会话/逐轮的权限塑形：更新后继续在该会话的 catalog 和最终调用边界拒绝匹配工具，但不热断开共享 `McpPool` 中已经建立的 server 连接。全局断连会干扰仍获授权的其他会话；底层连接由正常 pool/session 生命周期回收，安全边界由 catalog + 最终 dispatch 的 fail-closed 双检提供。
- `TurnToolSecurityPolicy` 把精确工具白名单、只读动作与 trusted external paths 下沉到每轮执行。
- 受限轮禁止动态工具、MCP、子智能体和未授权控制操作；新的显式用户消息才可安装替代权限。
- 工具在最终 backend dispatch 前再次做 exact/read-only 校验；Full Access 也不能绕过 non-bypassable approval。
- `File` 的旧/低层写入入口保留硬上限（2026-12-10 批 [CodeWhale #154](https://github.com/Pinvou/CodeWhale/pull/154) 将 64 KiB 放宽为 256 KiB，工具描述同步）；受限日志和审计不记录参数、结果或错误私密内容。
- execpolicy deny 表达力 phase-2（[Pinvou/CodeWhale#37](https://github.com/Pinvou/CodeWhale/pull/37)）：cmd.exe 单字母斜杠旗标（`/f` 形）可跳过而多字符 `/tmp` 类 POSIX 路径保持位置匹配；规则中段 `*` 通配零或多个命令令牌（DFS 有界）；deny 命令词单向折叠一个 `.exe` 后缀；rooted（`/`、`~/`、Windows 盘符）File 路径规则经分隔符/大小写折叠后精确匹配工作区外调用；规则集经 `Arc<RwLock>` 跨克隆活共享（`set_ruleset` 对全部派生执行器生效），`approved_for_session` 刻意克隆私有；subagent 工具调用在执行信封之后过与主线相同的 execpolicy 门（`Block` 镜像主线拒绝文案，`Prompt` 按继承的 auto-approve 姿态裁决），堵住「主线被拒转交子代理」的绕过口。均为嵌入方通用能力，候选上游化。
- 工具结果可经 `ToolResult.metadata["images"]`（文件路径数组）把图片产物交给视觉模型（[Pinvou/CodeWhale#48](https://github.com/Pinvou/CodeWhale/pull/48)）：引擎回合循环按与用户附件相同的 `<image path>` 三元组追加到工具结果消息，单结果上限 2 张、5 MB 共享上限、坏图/超数降级为纯文本并 `warn`，错误路径结果不附图；wire builder、会话持久化、压缩与非视觉路由剥离因走既有 `ImageUrl` 块路径而零改动。computer-use 截图回传的基础。
- 模型面文档与工具门控对齐（[Pinvou/CodeWhale#31](https://github.com/Pinvou/CodeWhale/pull/31)/[Pinvou/CodeWhale#41](https://github.com/Pinvou/CodeWhale/pull/41)/[Pinvou/CodeWhale#50](https://github.com/Pinvou/CodeWhale/pull/50)）：finance 工具两端点 host 前置过 `NetworkPolicyDecider`（`Deny`/未决 `Prompt` fail-closed，与 web_search/speech 同构错误形状）；verifier 背景 metadata 不再教退役工具名 `exec_shell_wait`；notify 工具对 `[notifications].method = "off"` 的合同有回归钉（配置 off 静默但工具结果仍报成功、settings 安装时机、方法变体 round-trip）；Bash 工具描述与 `command` 字段指引由与执行同一 shell dispatcher 派生（PowerShell/Bash/sh/zsh/cmd/fish 各有具体语法指引，Windows PowerShell 不再收到 login-shell 措辞）。

### 关键测试

- `forkguard_tool_failure_flag_survives_recording_and_round_trip`
- `forkguard_exact_dispatch_rejects_forged_backends`
- `forkguard_read_only_turn_rejects_write_at_final_dispatch`
- `forkguard_restricted_tool_audit_redacts_private_payload`
- `forkguard_restricted_planning_log_redacts_private_input`
- `forkguard_queued_control_op_keeps_restricted_turn_authority`
- `forkguard_queued_goal_edit_and_mcp_keep_restricted_authority`
- `forkguard_restricted_turn_defers_idle_subagent_completion_until_new_message`
- `forkguard_restricted_turn_defers_idle_shell_wake_until_new_message`
- `forkguard_denied_mcp_is_absent_from_catalog_and_blocked_at_execution`
- `forkguard_denied_mcp_tool_error_matches_the_unknown_tool_error`
- `forkguard_api_provider_chain_tail_is_bing`
- `all_unavailable_returns_actionable_error_without_private_details`
- `forkguard_mcp_secret_resolver_supplies_values_without_process_env_writes`
- `forkguard_write_primitive_enforces_the_256kib_boundary`
- `forkguard_write_file_enforces_the_256kib_boundary`
- `forkguard_benchmark_controls_are_explicit_and_default_off`
- `forkguard_benchmark_repairs_only_unambiguous_read_actions`
- `forkguard_benchmark_repairs_read_schema_and_attachments`
- `forkguard_benchmark_budget_truncates_batch_and_clears_followup_tool_surface`
- `forkguard_benchmark_final_only_rejects_repeated_tool_only_responses`
- `forkguard_benchmark_turn_repairs_file_aliases_before_execution`
- `forkguard_subagent_execpolicy_deny_matches_main_line`
- `forkguard_tool_result_images_reach_model_as_image_blocks`
- `forkguard_tool_result_without_images_key_is_unchanged`
- `forkguard_tool_result_bad_images_degrade_to_text_only_result`
- `forkguard_tool_result_images_are_capped_per_result`
- `finance_fails_closed_when_network_policy_denies_endpoint_host`
- `finance_fails_closed_on_prompt_when_default_is_prompt`
- `settings_installs_configured_method_from_config`
- `forkguard_shell_catalog_guidance_matches_execution`

## 6. T3 — 嵌入上下文与 Skills 来源

### 保留内容

- app 安装静态 prompt composer 后，底座不再追加 ambient AGENTS/project context、repo law、用户 constitution、continual harness 或重复 core profile。
- 显式 `skills_dir` 是唯一文件系统 Skills 根；插件 Skills 只能通过显式 registry 合并。
- Permissions/World State 指令片段有独立 100 KiB 窄上限，其他片段仍用 40 KiB 默认上限。
- working-set 路径分析只剥离前导内部 `<system-reminder>`，不改变发送给模型的正文。

### 关键测试

- `forkguard_runtime_loader_ignores_ambient_project_authority`
- `forkguard_explicit_skills_dir_excludes_ambient_workspace_sources`
- `forkguard_instruction_fragment_preserves_explicit_host_budget`
- `forkguard_working_set_ignores_leading_system_reminder_paths`

## 7. T4 — Automation 与运行生命周期

### 保留内容

- 每个 Automation 的 id 作为稳定 `conversation_key`；每次 run 仍是独立 Task。
- Task writer 使用上游 v3；reader 仅额外接受历史 Pinvou v4，v5 及以后 fail closed。
- `ThreadCreated` 在 turn 链接前持久化真实线程；`ExecutionTask` 只公开宿主所需 getters。
- 离线超过 60 秒的 recurring slot 不补跑；存在 queued/running attempt 时不重叠，直接推进到首个未来 slot。调度去重刻意扫描保留期内的完整 run 历史，而非只看最近一页，避免同一 scheduled slot 或较早 active run 被较新的终态记录挤出窗口后重复执行；有限保留策略约束扫描成本。
- 终态 run 清理对应 terminal Task；删除 Automation 不复活记录，也不遗失已经 enqueue 的 run。

### 关键测试

- `forkguard_automation_enqueue_preserves_settings_and_conversation_owner`
- `forkguard_scheduler_skips_offline_backfill_and_overlapping_runs`
- `forkguard_once_schedule_missed_while_offline_enqueues_exactly_one_run`
- `forkguard_accepts_legacy_v4_but_rejects_newer_task_schema`
- `forkguard_terminal_task_delete_refuses_active_and_is_idempotent`
- `forkguard_terminal_automation_run_delete_refuses_active_and_is_idempotent`

## 8. T5 — 会话全保真导出归档（追加减量主题）

### 保留内容

- `session_export` 模块 + `codewhale sessions export <id> [--output] [--compression 0-9] [--skip-artifacts] [--force]` CLI 子命令（[Pinvou/CodeWhale#51](https://github.com/Pinvou/CodeWhale/pull/51)）：把 `SavedSession` 全量（standalone system prompt、含 thinking/tool_use/tool_result 的全部轮次、branch journal、hydration 后的 approval receipts）流式打包为 `.tar.xz`（liblzma 静态压缩，vendored 镜像 mimalloc 先例）。
- 归档布局（格式版本 1）：`session.json`（`/load` 全保真恢复）、`container.json`（版本容忍 `/resume` 导入对话层）、`artifacts/**`（仅常规文件；符号链接跳过防跨界读取；成员按记录尺寸有界读，导出中途缩水则整次失败而非零填充错位）、`manifest.json` 最后写入。
- 输出经同父目录临时文件 + rename 原子落盘；CLI `--force` 才覆盖已存在目标。内容刻意不脱敏（属主完整日志，与分享向且脱敏的 `/export` Markdown 互补），模块文档与登记写明该区分。
- 上游化意图：归档格式、CLI 子命令与测试为通用基础能力，作为整体推上游后消除 drift。

### 关键测试

- `forkguard_session_archive_export_roundtrips_full_context`
- `forkguard_session_archive_includes_artifacts_and_respects_skip`
- `forkguard_session_archive_rejects_artifact_shorter_than_recorded_size`
- `session_archive_replaces_existing_output_atomically`
- `session_archive_rejects_out_of_range_compression_level`

## 9. T6 — 蜂群限流自适应调度（追加减量主题）

### 保留内容

- `DynamicGate` 取代固定容量 `Semaphore` 作为 launch gate（[Pinvou/CodeWhale#43](https://github.com/Pinvou/CodeWhale/pull/43)）：容量可运行时缩放（允许低于活跃持有数，超额持有者自然跑完），许可经 oneshot 预计数交接，取消安全的两条路径（未授予陈旧队列条目由授予方跳过、已派发许可由 Drop 再释放）杜绝丢唤醒。
- `RateLimitGovernor` 共享于 engine 并经 `SubAgentRuntime` 派生树继承（manager 单一 spawn 咽喉点盖章）：60s 滑窗内 ≥2 次限流事件或 >30% 比例（带 attempts≥2 体积守卫）容量减半，≥4 次暂停新发射（容量 0，在飞不受影响）；每 3 次连续成功 +1（AIMD）；暂停只能由窗口排空解除，外部限流变更不可静默解除；队列侧 5s 周期 `recover_if_window_drained` 时间驱动探活防「在飞全跑完、无成功信号、冻结到墙钟」。
- 429 重试尊重 `Retry-After`，无则 250ms 起 120s 封顶的全抖动指数退避防同源惊群；`QuotaExhausted` 不当瞬时限流，保留既有致命/checkpoint 路径；治理器只观察不延迟在飞调用。配置的 launch_concurrency 经治理器应用（`update_runtime_limits` 立即生效于活 gate）。
- 配套消费方为父仓蜂群模式（PR [pinvou-agent#444](https://github.com/Pinvou/pinvou-agent/pull/444)）；治理器本身为嵌入方通用能力。

### 关键测试

- `forkguard_rate_limit_governor_pauses_and_time_recovers_after_window_drains`
- gate cancel-before-dispatch 与多任务 abort/pause 压力测试（限时排空回满容量，丢唤醒/许可泄漏/陈旧条目吞槽均红）

## 10. T8 — roster 列出宿主呈现的 prompt-only profiles（追加减量主题）

### 保留内容

- 底座 `agent` 工具的 `action=roster` 在既有内置 `members` 之外，额外列出引擎 fleet 名册中宿主呈现的 prompt-only profiles：新增增量载荷键 `host_profiles`（按 member id 排序，上限 48）、`host_profile_count` 与 `host_profiles_truncated`；内置 `members` 的既有键保持不变。
- 无分页面上的发现通道：roster 广告化 `profile_query` 关键词过滤（roster 作用域、大小写不敏感子串匹配 member id 与展示描述，在截断前生效），48 条上限外的宿主 profiles 可继续被发现；`host_profile_count`/`host_profiles_truncated` 如实描述过滤后的集合，空白或非字符串输入不过滤。广告 schema 由此 12→13 字段（`SUBAGENTS.md` 已同步）。
- 动机：底座契约本就允许宿主呈现 profile id（嵌入方经 `fleet.profiles` 配置注入），但没有面向模型的发现通道，注入的 profiles 因此不可被模型发现；roster 扩展补上这一通道，模型经 `profile=<member_id>` 直接选定；profile 池超过列表上限时，`profile_query` 保证截断尾部仍可发现。
- 配套消费方为父仓蜂群模式二期（一期为父仓 PR [pinvou-agent#444](https://github.com/Pinvou/pinvou-agent/pull/444)）；roster 增量载荷为嵌入方通用能力，适合上游化。

- 落位：本主题原以五个提交随父仓蜂群二期 PR 携带——`8b132a182`（roster 增量载荷键 `host_profiles`）、`9322fc5f6`（广告化 `profile_query` 发现通道）、`df5df5f24`（评审钉点补测）、`0576deb2c`（fleet 宿主 id 按 `get()` 解析键确定性去重）、`4767c2816`（`load` 在 `merge_member` 之前的同键去重对齐）——[Pinvou/CodeWhale#65](https://github.com/Pinvou/CodeWhale/pull/65) 经 squash 合入为 `c5fadb86d`，波次 SHA 不再单独公开可达（第 13 节教训登记）。

### 关键测试

- `agent_roster_lists_host_presented_profiles_spawn_resolves`（roster 列出的 member_id 与 `resolve_spawn_role_with_host_profiles` 接受的 `profile=` 逐字配对）
- `agent_roster_never_lists_ids_that_spawn_a_different_profile`（大小写/空白变体 id 碰撞：列表不得广告解析到他人 prompt 的 id，每个展示 member_id 均解析回自身）
- `fleet::roster::tests::from_host_config_collapses_ids_that_get_resolves_together`（`from_host_config` 按 `get()` 解析键确定性去重、保留首中成员）
- `agent_roster_truncates_host_profiles_at_the_listing_cap`（50 个 profiles 截断到 48，`host_profile_count`/`host_profiles_truncated` 如实上报）
- `agent_roster_profile_query_discovers_members_beyond_the_listing_cap`（50 个 profiles 截断到 48 后，`profile_query` 按描述与 id 关键词发现截断尾部的第 49+ 个成员、零匹配与空白输入如实上报、发现 id 经 `profile=` 可解析）
- `agent_tool_schema_bounds_fields_by_explicit_action`（roster 分支广告 `profile_query`）
- `agent_roster_action_and_spawn_resolve_the_same_roles`（无宿主 profiles 时空列表形状稳定，内置 `members` 键不变）

## 11. 父仓适配边界

- `pinvou3-app` 负责产品工具白名单、AppMode 到 approval/trust 的映射、reasoning effort、会话 owner 过滤和定时会话创建。
- bridge 保留 v0.9.12 的有限 `max_steps` 轮次预算、read denylist、bubblewrap、MCP OAuth、goal loop 与 telemetry 安全默认值；产品构建不再叠加基准专用的每轮工具上限（见 §2 的 `450fb08a3` 行），runaway 防护由底座的步数/墙钟/取消边界承担。
- 自 2026-09-15 起，宿主把每轮模型步数预算统一为 2,000（`HOST_STEP_BUDGET`）：主 turn 默认值不再跟随底座 `EngineConfig::default()` 的 200；`build_dt_config` 向 `[subagents] default_max_steps` 注入 2,000（等于底座 `MAX_SUBAGENT_STEPS` 硬上限，显式正值亦被钳制到同一上限；显式 `max_steps: 0` 仍是底座的无界哨兵，宿主不改写工具参数）。`advanced.max_steps` 仍可显式覆盖主 turn。GUI、CLI 与 benchmark 共用 `build_engine_config`/`build_dt_config`，由 `engine_config_defaults_to_unified_step_budget_and_respects_override` 锁定。这是 fork 侧默认值（非宿主强制的硬上限），属登记的 fork 独立行为。
- `session_id` 必须在 `Engine::spawn` 前进入 `EngineConfig`；不得事后依赖事件猜归属。
- 旧的全局 disabled-skills 调用已删除；包开关通过显式 bundle/registry 和每会话 disallowed tools 生效。
- Shell 任务对账优先使用快照与完成事件携带的稳定 `origin_tool_call_id`（上游 v0.9.12 行为，Hmbown/CodeWhale [Hmbown/CodeWhale#5869](https://github.com/Hmbown/CodeWhale/pull/5869)）：host monitor 与 Tauri/Web 桥优先回写来源工具卡，仅对无来源旧任务按命令文本回退；来源卡被压缩或重载清除的已识别终态根任务不追加到当前时间线尾部，运行中任务保持合成状态卡可见（`shell_task_projection.test.mjs`、`forkguard_shell_monitor_assigns_identical_commands_by_stable_origin`）。host monitor 与前端 `shared/shell-tools.mjs` 固定同一份规范 shell 工具名集合（含历史 `shell`/`exec_shell_wait`/`exec_wait`/`task_shell_start`/`task_shell_wait`/`Bash`，比较前去除首尾空白）；已退役交互别名 `exec_shell_interact`/`exec_interact` 仅用于前端历史记录展示，不进入运行时任务追踪；跨语言集合由 `shell_task_projection.test.mjs` 互钉。
- 来源范围语义：shell 任务的 `origin_tool_call_id` 是产生它的唯一 root 轮内工具调用；子智能体任务只携带 `owner_agent_id`、来源为空，走无来源对账路径。只读 `multi_tool_use.parallel` 子调用虽共享包装调用的来源，但 shell 工具带 `ExecutesCode`、不能进入只读并行，该共享对 shell 任务不会发生。消费方必须保留 owner 区分，且不得让一个任务抢占已绑定另一任务的卡片。
- 持锁副作用 await 上界：会话 turn gate 持有期间的四类副作用 await 以 `TURN_GATE_AWAIT_TIMEOUT`（5s）为上界（issue [pinvou-agent#255](https://github.com/Pinvou/pinvou-agent/issues/255)）——取消阶段二级联 send、shell 清理 join、回收 shutdown send 与 shell reclaim finalize。超时放弃该次副作用并记日志：被放弃的级联 send 因 tokio mpsc send 的取消安全语义未入队，且所有持锁发送方与下一轮 `SendMessage` 串行于同一把 turn gate，不会迟到误杀经 gate 提交的新轮（引擎自治轮不经 gate 启动、由 forwarder 在 `TurnStarted` 时认领，属既有窗口）；超时的 reclaim finalize 转入后台继续收尾并保守预置 cleanup_failed，不会永久卡死会话的 active scope（rebind 与 delete 重置 registry 可解）；panic 的 finalize 如实判为「未结算」并以一次全新的 detached 收尾重试替代（finalize 幂等），终态绝不因收尾中途死亡而谎报已验证的干净 shell 状态——detached 收尾落定前，会话的下一发可能以 scope 未关瞬态失败、落定后重发即成功（rebind 与 delete 会重置 registry，天然免疫）。清理调用不再经 turn gate 串行，重叠的击杀梯次与后台 worker 清扫一律由 registry 级 cleanup gate 串行——否则并发的 `cleanup_scope_once` 会对 `PendingKill.attempts` 双计数、在任务尚在退出时耗尽 `MAX_KILL_ATTEMPTS` 永久停止重试。回收 shutdown send 超时后，未送达的收尾 op 由不持 gate 的 detached 任务按原 FIFO 顺序重试补投（每个 op 以 60s 为上界）：engine 自持有 tx_op 克隆、entry 摘除不会关闭其 ops 通道，run loop 只能经正常 `Shutdown` 路径退出，不补投则引擎任务存活到进程退出；重试亦超时则放弃并记日志，此时引擎任务滞留是持续卡死本身的结果，delete/evict 已先行返回时，滞留引擎迟到的终态落盘会在已删除的会话目录下留下孤儿文件（无害：会话列表只读顶层 `<id>.json`，不会出现幽灵会话）。提交侧的持锁等待亦已上界（issue [pinvou-agent#525](https://github.com/Pinvou/pinvou-agent/issues/525)，[pinvou-agent#255](https://github.com/Pinvou/pinvou-agent/issues/255) 残余的发送半边）：用户/评测/重发消息的提交 send 以 `TURN_GATE_AWAIT_TIMEOUT` 为上界，超时即以干净错误令预约失败（tokio 有界 reserve/send 的取消安全语义保证超时的 op 未入队、轮次确定未启动；transcript 规则随预约 Drop 回滚，已准备的 shell scope 由其自身 Drop 弃置），向已卡死引擎发新消息不再经 gate 重新阻塞 evict/delete；spawn 失败拆除的 Shutdown send 同受上界，未送达的 op 交由不持 gate 的 detached 重试补投；reclaim 终态落盘 join 受上界，超时终态如实预置 Failed（未经核实的落盘不得谎报干净，detached 落盘仍可稍后落定）；forwarder abort-join 受上界，超时 detach 放任（forwarder 不持 gate/pool/会话表状态，无法再阻塞 evict/delete）。仍无界的持锁等待不止 scheduled 轮的整轮 gate 持有与其无界 send（既有设计，[pinvou-agent#525](https://github.com/Pinvou/pinvou-agent/issues/525) 明示不在范围内）：冷 spawn 时在 gate 下物化会话 skill 的 spawn_blocking join、以及每次提交经 `prepare_turn` 读取 shell 基线任务清单的 spawn_blocking join 同样不经引擎通道，暂依赖磁盘/互斥锁健康假设（后者仅对锁健康敏感），后续可按同一上界收口。行为测试 `forkguard_cancel_holds_turn_lock_boundedly`、`forkguard_bounded_join_reports_panicked_task_as_not_settled`、`forkguard_bounded_join_detaches_task_that_outlives_budget`、`forkguard_reclaim_shutdown_sends_bounded_and_retried`、`forkguard_reclaim_shutdown_retry_gives_up_within_patience`、`forkguard_reclaim_cleanup_failed_preset_clears_on_success`、`forkguard_background_cleanup_sweep_takes_cleanup_gate`、`forkguard_reserved_submit_send_fails_cleanly_on_wedged_engine`、`forkguard_spawn_failure_teardown_shutdown_bounded_and_retried`、`forkguard_reclaimed_persistence_join_detaches_task_that_outlives_budget` 由 fork-guard 第 3 层执行。
- 定时会话 `EngineCumulative` 令牌核算内核（对齐官方构建 `624c384941` 会话侧改动的本仓移植版，随 [pinvou-agent#865](https://github.com/Pinvou/pinvou-agent/pull/865) 回流落地，详见 `docs/scheduled-token-accounting.md`）：`ScheduledTokenAccounting` 增补 `EngineCumulative { base_total_tokens, engine_total_tokens }` 变体，由 `persist_scheduled_engine_state` 的配对匹配消费。编码合同：base + engine 经 `scheduled_lifetime_total` 饱和相加后**替换**（不累加、也不取 max）持久化总额；过期 base 允许把总额调低，因此每次重 spawn 必须从持久化总额重读基线。生产 `SessionUpdated` 路径维持 `PreservePersisted`（与主支行为一致），该变体在本树与官方构建都仅由测试构造。本仓超出上游块的加固：两条持久化路径共享同一 `scheduled_lifetime_total` 编码（上游为两处裸 `saturating_add`），以及上游没有的回归钉（跨重启重读、首落 125、同引擎不双计 140、过期基线 105、`u64::MAX` 饱和——含 `persist_scheduled_token_total` 直写路径的两条腿）；官方构建同批被判定破坏性的 workspace 字段半块改动刻意不取。登记动机：主支 `60dba2f64` 死代码清扫曾把单变体枚举整体删除一次；在生产者接线（应用侧后续 PR，#856–#868 系列不含）落地之前，本条与 APP 指纹防止清扫轮或未来对齐同步再次无声移除内核。由 `scheduled_engine_token_accounting_preserves_persisted_totals_across_restarts` 锁定，枚举与共享编码登记为 fork-guard 的 APP 指纹。

## 12. 软上限评估与后续减量

历史净增 17336 行（该数字测量于 2026-09-22/23 批次波次头 `4767c2816`——该波次头现已不在公开 refs 上，沿开源仓同文口径沿用；登记头 `13ee4dfd2`（历史测量头，现行登记头见 §0）时点的 drift 为 `445 files, +67393/-21049`、净增 46344，`252 files, +36785/-5754`、净增 31031 为 `0bc868ff0` 时点值）；当前净增以第 0 节登记为准，超过 1500 行软上限；`engine.rs`、`turn_loop.rs` 和 `engine/tests.rs` 也超过单文件 200 行提示线。原因是状态机、最终分发安全、“完整专家人设仅进入被选子智能体”的 spawn 边界、bundle Skills 排除 ambient 文件源的权限边界，以及评审要求的结果式生命周期/评测回归必须和 v0.9.12 原生 Engine 同步，拆成 app 侧镜像会形成更危险的双状态源。当前 Rust/Clippy/rustdoc 兼容只包含等价重写、`Default` 补全、窄 lint 说明、文档可达性修复和无调用测试 helper 清理，不改变公开函数签名或新增运行语义。

后续减量顺序：

1. 将可靠 steer lifecycle 与逐轮 exact/read-only dispatch 作为通用 host API 上游化。
2. 将 Automation misfire/no-overlap/conversation ownership 上游化。
3. 将 execpolicy phase-2 表达力（斜杠旗标/通配符/`.exe` 折叠/绝对路径）与 subagent 接线作为通用 deny 语义上游化。
4. 将 T5 会话归档导出（格式 + CLI + 测试）作为整体上游化。
5. 将 T6 限流治理器作为通用 fan-out 调度上游化。
6. 将 GLM-5.3 forced-thinking 方言与 BigModel 路由谓词随 provider 方言族上游化。
7. 将 `FragmentId::Permissions` 的显式 100 KiB 宿主预算做成通用的可配置 fragment limit，上游化后删除固定例外。
8. 父仓先迁移到明确 re-export API，再分批收窄当前 18 个 `pub mod` 兼容 facade。
9. 上游提供完整 static-composer/explicit-skills-root 契约后删除 T3 patch。
10. 每次上游 release 重新核对已吸收项，不保留兼容壳。

### 有意分歧登记

以下各项是父仓（闭源仓）相对开源仓的有意行为分歧：双方可共存、不构成同步缺陷，也不进入上述减量顺序；每项登记分歧内容、取舍口径与钉定位置，避免后续同步或回流时被当作漂移“修复”。部分条目引用闭源侧文档或文件，本仓并无对应物；此类引用均已随文标注（Official 独有、开源侧无）。

1. 行为/设备遥测：开源仓经社区决议（Pinvou/pinvou-agent#616）移除 opt-in telemetry client；闭源仓按企业口径保留该客户端与设备运营统计链路（`pinvou3-app/src-tauri/src/features/behavior_telemetry.rs`（Official 独有文件，开源侧无）为 [pinvou-agent#616](https://github.com/Pinvou/pinvou-agent/pull/616) 对应的 opt-in client，`pinvou3-app/src-tauri/src/platform/telemetry.rs`（Official 独有文件，开源侧无）为设备登记/用量统计，设计见 `docs/设备运营统计-初版.md`，闭源仓文档、开源侧无），随行的 access-policy 差异一并保留。此分歧属发布面差异，不回流、不上游化。本轮在 Official 父仓扩展双端远控观测：`features/behavior_telemetry/remote_execution.rs`（Official 独有文件，开源侧无）保留受授权代际约束的本地上下文，以实际执行回合绑定模型/工具观测；启动恢复、关闭和删除沿用原采集边界。Relay 的 `remote-control-relay/remote-telemetry.js`（Official 独有文件，开源侧无）按匿名任务键归并 A/B 事实，并复用已有贡献裁剪与被动端活跃排除，详见 `docs/remote-control-telemetry.md`（闭源仓文档，开源侧无）。这些改动均在 app/Relay 层，不新增 CodeWhale 底座分歧，不改变 gitlink 或引擎指纹；行为覆盖由独立遥测测试及 Relay 聚合回归承载。
2. 语音 closeVoice/dismissVoice 语义分化：闭源对完成态语音通知的 dismiss 保留草稿 provenance、仅进行中录音视为显式取消，与开源的 dismissal-sweep 时序不同；该时序适配由 `pinvou3-app/tests/voice_operation_lifecycle.test.mjs`（Official 独有版本，开源侧同名测试钉定的是开源时序）钉定，不随开源实现回移。
3. （已退役，2026-10-23 [pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) 对齐 T4b 改写）原登记「开源 bridge shared-cluster 机制本仓无此文件、闭源有意不采纳」已与现状不符：开源仓自 [pinvou-agent#566](https://github.com/Pinvou/pinvou-agent/pull/566) 起持有 `pinvou3-app/src/shared/bridge-shared-helpers.js`（Official 侧对应 PR #2040），[pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) 对齐（T0–T4b）后桥接面已全面对齐上游 shared-cluster 形态——共享函数以 helpers 单源 + 两 lane 委托壳为准，不再按「逐 lane 内联镜像」口径同步。该条不再作为分歧保留，同步以共享簇为准；仅 §12 其余条目登记的 lane 级 F 面（遥测、桥消息谓词等）继续按各条口径保留。
4. wire DTO 闭源超集：闭源 wire DTO 字段为开源面的超集，以本条登记为准，此处不展开字段清单（原引 Pinvou/pinvou3#463 与本条无关，已移除）。
5. settings 簇行为遥测/分析供给 12 函数为闭源服务面（[pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) 对齐 F 登记补录，原 docs 全树无账）：`tauri/bridge/settings.js` 的行为遥测 5 函数（`loadBehaviorTelemetryStatus`/`setBehaviorTelemetryEnabled`/`behaviorTelemetryControlPending`/`behaviorTelemetryStatusNeedsPoll`/`scheduleBehaviorTelemetryStatusPoll`）、分析/提供商面（`analyticsOperationId`/`analyticsProviderKey`/`hasConfiguredUserModel`/`trackProviderSetup`/`testSearchProvider`/`getEffectiveModelConfig`）及 `saveSettingsAndRestart`。上游无对应物（配套 Rust `features/behavior_telemetry.rs`，Official 独有文件，开源侧无，同属此面），对齐批次不得跟删；`saveSearchSettingsAndRestart` 开源侧 `settings.js` 有同名实现，不属此面。原登记的 llmApi 账号/供给/管理面（约 22 函数，`refreshLlmApi`/`prepareBackendManagedModel`/`modelAvailabilityError` 等）已随 Official 侧 Account Platform 集成（Official PR #2053）整体退役：llmApi JS 面全部删除、配套 Rust `features/llmapi_hub/` 一并处置、对应 F-B1 钉子撤销，两树现行代码均无此面，故自本登记移除。
6. web access/relay、remote proxy 会话视图、materializeSession 为闭源必须保留面（函数级点名，防对齐批次误删）：web access/relay 6 函数 `refreshWebAccessStatus`/`enableWebAccess`/`disableWebAccess`/`rotateWebAccessLink`/`getWebRelaySettings`/`setWebRelayAddress`（上游已分轮删除：web 四函数随 [pinvou-agent#566](https://github.com/Pinvou/pinvou-agent/pull/566)/[pinvou-agent#576](https://github.com/Pinvou/pinvou-agent/pull/576) 的死代码清理移除，relay 设置两函数见 [pinvou-agent#684](https://github.com/Pinvou/pinvou-agent/pull/684)/[pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701)）；remote proxy 会话视图 9 函数 `isKnownRemoteProxy`/`isRemoteProxyView`/`isListedRemoteProxy`/`readRemoteProxyHistory`/`isRemoteProxyReadCurrent`/`selectRemoteProxyHistory`/`deleteRemoteProxyHistory` 及同域 2 函数（随 Windows 双端远控文档族）。读取按 navigation/background/view 隔离意图，采用前通过 `isRemoteProxyReadCurrent` 必需接线复核；同 epoch cursor 防回退，不以请求序判断快照新旧，真实模块回归见 `remote_proxy_navigation.test.mjs`（官方独有测试，开源侧无）；`materializeSession`（Official 独有函数，开源侧 `tauri/bridge/sessions.js` 无此符号；团队接力等显式工作入口依赖的稳定 session id 物化）。
   remote proxy 的显式安全放弃属于本地持久处置：history 中经后端证明从未发送的任务在离线或连接恢复中仍可放弃，保留动作 busy 互斥及精确身份；unknown 不提供放弃或重发入口。`tests/remote_offline_abandon_smoke.mjs`（官方独有测试，开源侧无）从完整 ChatView 的实际点击经过真实桌面 JS bridge 验证成功刷新、失败再试与互斥，native IPC 使用受控 mock，不替代后端持久证明或真实远控发布验收。此行为留在 app 层，不新增 CodeWhale 主题或改变 gitlink。
7. `src/shared/bridge-messages.js` 两谓词登记保留面：`isContextUpdateRuntimeMessage`（CodeWhale prompt-cache delta 以 user-role 持久化的识别，`bridge-messages.js` 与 `shared/internal-message.mjs` 镜像）、`isKnownInternalMetadataBlock`（`<turn_meta_unchanged/>`/turn_meta 块识别）。两符号两侧均有：本仓自 [pinvou-agent#782](https://github.com/Pinvou/pinvou-agent/pull/782) 起在 `bridge-messages.js` 与 `bridge-shared-helpers.js` 持有同名谓词并以之就地过滤元数据块（[pinvou-agent#836](https://github.com/Pinvou/pinvou-agent/pull/836) 曾调整），与官方 lane `userMessageDisplayText` 的就地过滤语义一致；两侧实现存在措辞级差异（`startsWith` 与 `indexOf(...) === 0`），行为等价。登记点：跨仓对齐不得弱化或移除该就地过滤语义，T7 压缩检查点主题不覆盖其点名保留。
8. Official PR #2030 披露的 Rust/前端保留面（原仅存 PR 正文，现落 docs 为持久 registry）：①`discard_aux_session` 历史保留面（JS facade `auxChatDiscard` 已随 [pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) 删除，本轮复核确认其 Rust 命令与 `WebSessionOperation` 死变体无调用且不在 allowlist，已一并移除登记与变体）；②`UserPrefs::save`；③`run_captured_with_timeout`/`CLI_RUN_TIMEOUT`（连接器超时钳制，闭源连接器面不回流）；④engine_pool send 门 + reserved 包装、`load_for_engine_spawn`；⑤`pet_window` 再导出；⑥SettingsView reasoningEffort；⑦icons.jsx 既有导出面；⑧AcpRuntimeNotices i18n 回退；⑨ChatView 工作台引用；⑩`test_ci_gate_policy.py` helpers（Official main #1973 重写后有新消费）；⑪ima 同意门测试定位（Official PR #2605 起 ima 测试迁至 features/connectors/ima.rs、skill-gate 测试迁至 features/connectors/skill_gate.rs，grant_revoke_commit_tests 仍在 app/connector_consent_tests.rs（Official 独有路径，开源侧无）；上游在 ima.rs/skill_gate.rs）；⑫extraction 内联 `__pycache__` 判定（避免 runtime_bundle→marketplace 环边）；⑬`tests/team_relay_avatar.test.mjs`（官方独有测试，reduced-motion 钉）；⑭acp_providers_contract/protocol_tests 两断言按官方保留面适配；⑮remote-control Web chat 预准入折叠面（fork 专有通道，open 无对应；本 PR 修饰）：`web_access_first_turn`/`web_access_create_session_and_chat_with_model` 的模型选择失败改走 `web_session_result(CreateSession)` 稳定码折叠、busy 锚点仅保留在真正的 turn 准入臂（`web_command_bodies_fold_errors_at_the_boundary` + `web_access_first_turn_model_selection_folds_as_create_session` 双源钉），附件句柄经 `attachment_handle_is_well_formed` 形状门（open 三件套采纳）后才进错误链。以上均为语义映射保留面、非遗漏。
9. webpki 证书图分叉：开源侧 `docs/webpki-roots-exception.md` 的已审核精确图为 `webpki-roots 0.26.11 + webpki-root-certs 1.0.11`（[pinvou-agent#777](https://github.com/Pinvou/pinvou-agent/pull/777) 起，三套产品锁文件均解析到 1.0.11）；Official 侧维持 `webpki-root-certs 1.0.10`，服从其集成边界。这是两侧各自已审核的事实分叉，不构成同步缺陷，不进减量顺序。

## 13. 发布与回退

- 公开回退点是不可变 tag `pinvou-v0.9.5-r13`；本地 `backup/pre-v0.9.12-sync` 不是发布前提。
- r3 已收口（2026-09-23）：不可变 `pinvou-v0.9.12-r3` 切在合并头 `61cb769be5b33abc64f64da4272f5b39a8b6c1fd`，`pinvou3-clean` 分支头、tag 与父仓 gitlink 三方相等，以 `scripts/verify-public-submodule.sh` 验证公开可达性；回退点保持 `pinvou-v0.9.12-r2`（钉在其收口 `6f780290f1c35e8a3c5dff86b4f76da142744b0c`）；r3 tag 在父仓引用前因 [Pinvou/CodeWhale#77](https://github.com/Pinvou/CodeWhale/pull/77) 修复自 `ba2a07768f` 重切；下次过渡期自 r3 起，按 `docs/fork-policy.md` 第 0 节豁免执行。
- r2 已收口：不可变 `pinvou-v0.9.12-r2` 切在合并头 `6f780290f1c35e8a3c5dff86b4f76da142744b0c`，`pinvou3-clean` 分支头、tag 与父仓 gitlink 三方相等，以 `scripts/verify-public-submodule.sh` 验证公开可达性；回退点保持 `pinvou-v0.9.12-r1`（钉在 r1 收口 `1fafee7e2`）；下次过渡期自 r2 起，按 `docs/fork-policy.md` 第 0 节豁免执行。
- 教训登记（2026-10-15）：gh squash 合并自定义 body 只保留主题列表、丢失 sign-off 尾部，使 [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) squash `f27672935` 成为 71 个登记提交中唯一未签者；「全部带签」的失实由 [pinvou-agent#705](https://github.com/Pinvou/pinvou-agent/pull/705) 写入、经 [pinvou-agent#712](https://github.com/Pinvou/pinvou-agent/pull/712) 延续，跨两个登记批才在 [pinvou-agent#706](https://github.com/Pinvou/pinvou-agent/pull/706) 订正。squash 合并必须把 `Signed-off-by:` 尾部写进提交信息；每个登记批必须按 `git rev-list --grep=^Signed-off-by:` 实数签数，不得沿用上一批的计数叙述。
- 发布过程中只为精确 head 的受保护分支更新临时移除无法在该维护分支触发的 required status contexts，完成快进后立即恢复原保护配置；未关闭 force-push 防护，也未重写已发布 tag。
- 教训登记（2026-09-23）：[Pinvou/CodeWhale#65](https://github.com/Pinvou/CodeWhale/pull/65) 原计划随父仓蜂群二期 PR 保持提交落位合入（不 squash），实际经 squash 合入——曾钉定的波次头 `4767c2816` 自公共 refs 悬空、fast-gate 可达性校验红，蜂群二期分支当日重钉到维护分支头恢复 gitlink=公开分支头相等。后续底座合入一律在合入后立即把 gitlink 重钉到公开分支头，不得钉定合入前的波次 SHA；r3 收口已恢复三方相等，公开可达性继续以 `scripts/verify-public-submodule.sh` 验证。
- 后续发布仍不得降低公开校验或把本地 object 当成发布成功。

## 14. 2026-10-22 [pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) 桥接面对齐（T0）

- T0-a（纯搬运，本批）：官方 `pinvou3-app/src/shared/bridge-shared-helpers.js` 以下游缺失的 community 合并面对齐。搬运基准取 community `ef98a715ee`（[pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746) `0baf7fa6c` 的父提交，即 [pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) 落定、[pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746)/[pinvou-agent#749](https://github.com/Pinvou/pinvou-agent/pull/749) 未入的版本）；[pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746)（tool 卡重放索引/toolMeta LRU）与 [pinvou-agent#749](https://github.com/Pinvou/pinvou-agent/pull/749)（artifact replay 查找快路径）对 helpers 的全部 hunk 本批不搬运，分别留待 T2/T3 行为 PR。共搬入 77 个共享函数（a1 清单 73 个 C1 + auxChat 簇依赖 + 4 个 C1 消费者强依赖的小函数：`upsertRecentRunRow`、`readDraftWorkspaceRecents`、`writeDraftWorkspaceRecents`、`sessionMentionSplitter`），新增 `auxChat` cluster、`STATE_SLICE_FIELDS` IIFE 静态导出，cluster 导出名单补齐至上游口径；sharedBridgeBase 作用域随搬运补入上游常量 `DRAFT_WORKSPACE_RECENTS_KEY`、`REBIND_RECONCILE_WINDOW_MS`、`PinvouFU`+`fmtMiB`/`fmtKiB`/`fmtDuration`/`fmtTok`。共享函数计数 238 → 315。官方 lane 文件与 index.html 本批零改动（内联残留壳化、lane deps 接线与 `STATE_SLICE_FIELDS` 消费方改指留待 T0-c/T0-d/T0-e）；`FORWARDER_DEP_NAMES` 补 9 个 lane 前向器名，官方 lane 传入的同名 deps 继续覆盖共享实现，运行时行为不因本批改变。
- 同名 body 漂移按 a1 处置：6 处以官方 lane 新版语义修正 helpers 陈旧副本（`isAbsPath` UNC 分支、`queuedPayloadEnvelope` block-aware fallback、`rebuiltQueuedPayload`/`rebuiltQueuedMetaPayload` 委托 `rebuiltQueuedFromEnvelope`、`applyDeletedSession` listener fan-out、`clearVoiceInput` 补 `abandonCompletedVoiceResult("recognition")` 并保留 cell `.value` 形态）；`mergeScheduledTaskRecentRuns`、`loadScheduledTaskRecentRuns`、`loadSettings`（[pinvou-agent#468](https://github.com/Pinvou/pinvou-agent/pull/468) computer_use 主开关冷启动回填，`state.computerUse` 判空守卫）以上游为准。
- F 保留（裁决项，T0 期间一律保守保留）：① `personaName` 的 `cn_name` 兜底保留官方版，不随上游删除；② tauri lane `loadEffectiveModelConfig` 的 `modelAvailabilityError` 熔断（Official 侧 `tauri/bridge/settings.js` 与 settings 可变槽位，开源侧无此符号）零触碰，helpers 新增的是上游状态写版，T0-c 壳化时必须作为 lane 差异保留，否则官方设置页熔断回归。官方独有 12 符号（X/F：compactNow、markResolved、dismissVllmSetup、getEffectiveModelConfig、clearVoiceInput 及 7 个导出面残差）本批不删，清理留待 T0-c。
- 测试面：`bridge_domain_protocol.test.mjs` 的 `expectedSharedBaseHash` 随 helpers 扩容重算（`4e63e15a…` → `96fda42a…`，仅换期望常量并注明新增 10 个 invoke 命令面）；`scheduled_tasks_unit.test.js` 的 `scheduledTaskBackendInput(input)` 计数钉 helpers 1 → 2（createScheduledTask/updateScheduledTask 均入 helpers，官方两 lane 本地副本壳化前保留）。全量 `npm run test:node` 与基线持平无新增失败；helpers 文件 eslint 0 error（warning 621 → 1003，+382 全部为上游正文逐字带入的风格/复杂度告警，T0-c 壳化后预计回落）。

### 14.1 T0-b（合并簇抽取，本批）

- 抽取基准与 T0-a 一致（community `ef98a715ee`，[pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746)/[pinvou-agent#749](https://github.com/Pinvou/pinvou-agent/pull/749) 未入）。11 个 C2 合并簇中 6 个符号随本批进 helpers（全部与上游正文逐字一致，函数级 diff 校验通过）：`rerenderFromMessagesCore(lane, opts)`、`liveChatItemKeptForHydration`、`resolveMemoryCandidate(command,args,…)`、`loadPersonaEventsForSession`、`loadPinvouReviewsForSession`、静态面 `buildAssistantDoneTimelineRecord`（挂在 `root.PinvouBridgeShared`，与 `STATE_SLICE_FIELDS` 同模式）；共享函数计数 315 → 320（另 +1 静态面）。
- `rerenderFromMessagesCore`：web/bridge.js 与 tauri/bridge.js 两份 237/279 行镜像合并为参数化 Core，lane 差异（steer 标记、toolMeta 重建/清理策略、careful_blocked 卡形状、未决工具 sweep）按上游样板经 lane hooks 注入，两 lane 的 `rerenderFromMessages` 改为薄包装（保留 `pe` 快照嵌套工厂 `web:189622`/`tauriMain:99856`）。**不带** [pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746) tool 卡索引、**不带** [pinvou-agent#749](https://github.com/Pinvou/pinvou-agent/pull/749) 产物快路径。随合并对齐一项 web lane 既有行为：web 重放时 `userMessageDisplayText` 第二参由 `isScheduledRunSession(activeSessionId)` 收敛为恒 `true`（上游 [pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) 形态，内部信封重放时始终剥离；桌面 lane 原已如此）。
- 其余委托化：web/tauri 的 `liveChatItemKeptForHydration` 过滤内联改委托（web 随之对齐桌面的“后台 Shell 运行卡在权威重载时保留”语义）；web ×3 + tauri memory ×3 的 confirm/ignore/never MemoryCandidate 合并为 `resolveMemoryCandidate` 薄包装（`candidateCardPatcher` = lane `patchItemByIdFor` 以非碰撞名注入 web 与 tauriMemory cluster）；`buildAssistantDoneTimelineRecord` 统一后 tauri chat-events.js 与 web turn-terminal.js 只留转发；侧车读失败上报 `reportSidecarReadFailure` 随 loaders 引入（web/tauriMain/tauriSessions cluster 各注入，官方 loaders 由静默吞错变为 console.warn 后降级 []）；`tauri/bridge/sessions.js` 的 workspace-recents 经典脚本镜像（remember/maybePrune/forget + 本地 storage key）改为 tauriSessions cluster 前向器，双真相源在桥侧合一（`shared/workspace-recents.js` ES 模块按上游保留）。deps 解构补回 `candidateCardPatcher`、`reportSidecarReadFailure`（T0-a 按 C2 面剔除，本批随抽取回补）。
- 显式不做：`applyToolItemResult`（[pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746) 抽取，留 T2）；`sessionMentionSplitter`（helpers 内部消费 T0-a 已就位，上游无导出无 lane 委托点；三份 lane 函数副本内的 window-global 内联查找随 T0-c 壳化收敛；`persistMessagesFor` 标题提取两处内联上游亦保留）；`upsertRecentRunRow`（helpers 符号 T0-a 已入、web cluster 已导出，web/tauri scheduled 的 lane 本地 `mergeScheduledTaskRecentRuns` 副本壳化属 T0-c）；`reportSidecarWriteFailure`（上游 scene 迁移写路径专用，官方 scene sync 形态不同，不在本批簇内）。两处 F（`personaName` cn_name 兜底、tauri `modelAvailabilityError` 熔断）零接触；官方独有 12 符号未动。
- 测试面：`bridge_domain_protocol.test.mjs` 重算三钉——`expectedSharedBaseHash`（`96fda42a…` → `67958905…`，74 签名：helpers 新增 `get_session_persona_events`/`get_session_pinvou_reviews`/`invoke(command, args)` 参数化入口）、memory 域摘要（三支 pending-memory invoke 移入 helpers）、sessions 域摘要（两支 sidecar invoke 移入 helpers）；`chat_turn_error_isolation.test.mjs`（terminalSandbox 补载 helpers、live 过滤钉改“lane 委托 + helpers 谓词体”双钉）、`artifact_deliverable_logic.test.js`（isDeliverable 门控钉改 helpers + lane 委托钉）、`web_access_contract.test.mjs`（plan_card 分支钉同款改法）——均为实现移位引发的钉点适配，测试逻辑未改写。全量 `npm run test:node` 与基线持平（1769 pass / 0 fail / 19 skipped）；全部改动文件 eslint 0 error，warning 7300 → 7110（净 −190，lane 镜像删除抵消 helpers 新增）。

### 14.2 T0-d（tool-store-events 搬迁 FFE4-1，本批）

- 新增 `src/shared/tool-store-events.js`（与上游 `ef98a715ee` 逐字一致）：`window.PinvouToolStoreEvents = Object.freeze({notifyComposerToolsChanged, notifyChatRoundCommitted})`，事件名 `pinvou:tools-changed` / `pinvou:chat-round-committed` 为跨层契约；`src/index.html` 在 bridge-messages 与 bridge-shared-helpers 之间装载（脚本相对序与上游 index.html:225 一致）；`knip.json` entry 同步。旧位 `src/features/tools/tool-events.js` 收缩为 re-export（上游逐字 + 1 条 organizeImports 抑制，导出序被 web_access_contract 钉定），feature 侧消费面（ToolStoreView、CodexAcpView、composer-shared）经 re-export 零改动。web/bridge.js ×5、tauri interaction.js ×2、chat.js ×1、chat-events.js ×1 共 9 处桥接裸 `CustomEvent` 内联派发改指 helper（Official #2030 因缺载该脚本白屏的前科，载入序为硬约束）。
- 官方独有消费语义保留：ChatView 对 `pinvou:web-connection` 的额外补刷监听（round-13 minor 3）；web 首轮提交处 `notifyChatRoundCommitted()` 之后的内联语音遥测收尾；web_access_contract 的双 lane `>=7/>=1` 计数钉。
- 测试同步：chat 域摘要 `2d422ec1…→9f3c8bdd…`（chat-events 监听体改经 helper，invoke/listen 命令面无增删）；session_mention 中继腿钉改双端钉（上游逐字）；web_access_contract tools-changed 重派发正则改 helper 形态 + FFE4-1 shared 钉。

### 14.3 T0-e（测试换装 + lane 依赖门，本批）

- **换装（9）**：`session_nav_race_web`（上游整版，+3 个 web 权威重载/后台 shell 卡保留/discardPlan 回写行为测试，分块下载桩与 bridge-messages vm 装载随迁）、`chat_usage_context_window`（includes 现代化 + tauri monitor 钉落点迁 helpers）、`bridge_state_domains`（上游版 + 官方 RemoteProxy 惰性镜像测试回填）、`tauri_bridge_state_identity`（[pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) `loadSessionModel(null)` 驱动段换装，保留官方 L47 正则适配、remote-control 微任务沉降与 [pinvou-agent#727](https://github.com/Pinvou/pinvou-agent/pull/727) 单修订发布块）、`pinvou_scene_sidecar`（官方基座 + 上游 persona/review 共享装载器段：委托钉 + helpers 本体执行；上游 scene/steered 字节对比段因官方 bridge.js 核心壳化 defer 于 T4 不采纳）、`send_draft_restore_logic`（上游 voice override + 语音任务受理块，受理断言按官方双冻结形态展开）、`multiagent_plan_normalize`（spawned_at_ms 间距钉放宽至上游 4800）、`monitor_bridge_format`（上游结构 + web 侧 pollBackendStatus 重入守卫钉；桌面守卫属 Official #2030 F8 skipped 面，随行为批移植后补钉）、`markdown_bridge_fallback_safety`（includes 现代化；Case 4 官方双 lane 内联 escapeHtml 钉保留至 T4 壳化）。
- **语义合并已完成确认（5）**：`zap_withdraw_window`、`turn_error_display_contract`、`chat_turn_error_isolation`、`rebind_artifact_reconcile`、`session_mention`、`session_message_block`、`voice_input_error_logic`（官方版已含上游全部可适用钉 + fork 适配，逐文件比对确认无缺）；`chat_draft_workspace_logic` 与上游逐字一致。**换装 defer（1）**：`voice_operation_lifecycle` 上游 harness 以上游形沙箱直驱 lane 本体，官方 voice lane 保留 completeVoiceSubmission/trackVoiceTerminal 遥测调用点与双受理冻结（F 面），27/29 红为大面积 harness 重铺，defer 至语音 lane F reconcile 批。
- **移植（2+1 defer）**：`voice_mode_parity.test.mjs` 整版移植（web lane `normalizeVoiceMode` 携带上游 round-9 别名修复——官方 web 副本正是该测试要防的漂移体，`voice_input_error_logic` 同名钉同步改别名形态）；`bridge_lane_deps.test.mjs`（836 行 AST 门）整版移植后按官方现状重 derive：`sharedFnCount` 312→313（+官方基座 `clearVoiceInput` 合并体）、`tauriArtifacts` 无 `hasCommand`（官方 legacy listDeliverableIndex 不经 v2 协商，共享体带 typeof 守卫）、`tauriScheduled` +`createScheduledTask`（遥测 F 面）、`tauriMain` +`reportSidecarReadFailure`（官方独有）、`web` 簇 86 键官方集（+9 路由前向器/createScheduledTask，−上游 24 个官方未消费键）、`web:247496`（nestedRestoreUiTurnState）官方无装载点、随 web C 面批次补，`EXPECTED_FORWARDER_DEP_NAMES` 32 = 上游 23 + 官方 9 路由名（收缩与 web create 瘦身同批）。偏移别名 key（`tauriChat:31666`/`tauriMain:99856`/`tauriSessions:47342`/`web:158313`/`web:189622`）两仓逐字相同——数字为随代码携带的历史标签，无需重算；fork lane 文件 team-relay.js/desktop-remote-control.js（Official 独有 lane，开源侧无）无 create( 装载点（25 个站点扫描实证），不入簇表。`deliverable_index_scan_error.test.mjs` defer 至 TB（官方 v2 命令面随 T0-fix 决议延后，先行移植必红）。
- **src 对齐（3 处，均为上游既有行为/结构，上游 web/状态表面缺口）**：web/bridge.js `discardPlan` 成功路径补 `planResolutionConfirmed` 回写一行（桌面 interaction.js 已有，上游 [pinvou-agent#701](https://github.com/Pinvou/pinvou-agent/pull/701) 同形）；web/bridge.js `normalizeVoiceMode` 补 voice_edit/draft_edit 别名（上游 round-9 修复，桌面/策略已在位）；`STATE_SLICE_FIELDS` 消费方改指——tauri/bridge.js 与 web/bridge/domain-adapter.js 删本地表改消费 `window.PinvouBridgeShared.STATE_SLICE_FIELDS`（闭源仓在其共享表另补 5 个闭源域条目：chat.remoteProxyDraftError、settings.behaviorTelemetry、llmapi、teamRelay、desktopRemoteControl，属其 fork-distinct 面，开源共享表不含）。
- **X 残差收口**：helpers 7 个零消费导出面残差（isTmpPath/memoryWriteLabel/memoryWriteStatusLabel/normalizeMemoryCandidateText/refreshPersonas/stripInternalToolRuntimeSuffix/upsertPendingMemoryCandidate）从 web/tauriMain/tauriArtifactTracker/tauriMemory/tauriPersonas 五簇导出名单移除（基座定义与内部消费保留，与上游导出面一致）；官方侧 `tests/helpers/native-tool-output-harness.mjs` 脚本清单正则补 `shared/tool-store-events.js`（index.html 载入序；该 #2061 适配开源侧未携带）。协议摘要与 expectedSharedBaseHash 为 invoke/listen 命令签名面，本批无命令增删，实测全量协议测试通过、无需重算。
- 测试结果：全量 `npm run test:node` 1857 tests / 1840 pass / 0 fail / 17 skipped（较 T0-d 基线 1835 净增 5：voice_mode_parity +1、bridge_lane_deps +1、session_nav_race_web +3）；ui_smoke 58/58、kb_smoke 55/55（build:ui 后）；biome 改动文件 0 error；architecture-guard passed。

### 14.4 T2（community#746 tool 卡重放索引回流，本批）

下列 T2 说明与计数保留 Official main #2076 当时的历史语境，包括当时的 llmapi 启动桩差异；它们不是当前 Account 组合的新增验收，也不恢复已退休的旧模型权威。

- 移植基准 community `0baf7fa6c`（[pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746) 合并版）对 helpers 的全部 4 个 hunk，落到 T0 之后的树（helpers 簇即 [pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746) 前夜 `ef98a715ee` 形态，逐字落位、零冲突）：① `updateToolItem` 的结果写入器抽为共享私有函数 `applyToolItemResult`（web+tauriTerminal 簇内）；② `rerenderFromMessagesCore` 重放期建 `firstToolItemById` Map 并经 `backfillToolItem` 回填——普通 string toolId 走 Map 首卡匹配（与 `updateToolItem` 语义一致，不再全量扫描 chatItems），legacy 非 string ID 委托 lane.updateToolItem 保留严格相等扫描；③ 重放工具卡 `addChatItem` 时登记首卡；④ careful 拦截与 load_skill 两处结果回填改走 `backfillToolItem`。官方挂起回流项 #2044（community#746）由此解锁。无 invoke/listen 命令面增删，`bridge_domain_protocol` 全量实测通过，expectedSharedBaseHash 无需重算。
- 测试移植（3 文件 + 1 新文件）：`conversation_replay_tool_backfill.test.mjs` 上游逐字新文件（tauri/web ×7 共 14 tests，真实 helpers + host hooks vm 装载：完整卡保序/首重复卡/工具卡 meta 生命周期、legacy ID 严格相等、结构化输出身份、专用卡排除、重放/renderer 失败后索引重建、string 回填不回扫先序卡、host 特有未决 sweep）；`session_nav_race_web` +1（web 冷重放重复 ID 首卡匹配 + 缓存会话导航往返）；`tauri_bridge_state_identity` 追加重放段（桌面公开冷载路径 + 重复 ID + 不可变订阅 + 旧发布工具卡不被后续导航变异）。
- 官方 F 面适配（本批唯一 fork 差异点）：官方 tauri 启动链独有 llmapi 刷新循环（上游无 `refreshLlmApiOnStartup`），且 vm 沙箱注入的是真 `setTimeout`——追加段逐字桩对 `get_llmapi_status` 返 `null` 时该循环以 2s/5s/10s/30s 封顶间隔永不退出，钉死 `node --test` 子进程（全套件挂死）。桩对该命令改应答 `{}`（`llmApiBackendUserState` 兜底判 `not_exists` 已知终态，循环即退出），与本文件既有段"未接管命令返 `{}`"的桩约定一致；其余逐字保持。
- lane 依赖门：`bridge_lane_deps` `sharedFnCount` 313→314（上游 [pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746) 后 312→313 + 官方基座 `clearVoiceInput`；新增 `applyToolItemResult` 为私有、仅参数依赖——AST 范围审计 `updateToolItem` 只新增该 helper、replay 另加标准 Map，无新簇依赖/导出/转发，REQUIRED 不变）。官方 F 面与 T0 固化形态零回退：cn_name 兜底、modelAvailabilityError 熔断、clearVoiceInput 门注释均保持；[pinvou-agent#749](https://github.com/Pinvou/pinvou-agent/pull/749) artifact 快路径仍按拆批边界留 T3。
- 测试结果：全量 `npm run test:node` 1872 tests / 1855 pass / 0 fail / 17 skipped（较 T0-e 基线 1857/1840/0/17 净增 15 且全过：conversation_replay_tool_backfill +14、session_nav_race_web +1；build 产物就位后 skip 数持平）；build:ui 后 ui_smoke 58/58、kb_smoke 55/55；biome 改动文件 0 error（tests 目录在 biome 忽略域，helpers 实测通过）。

### 14.5 T3（community#749 重放期 artifact 查找跳过回流，本批）

- 移植基准 community `fa00cc870`（[pinvou-agent#749](https://github.com/Pinvou/pinvou-agent/pull/749) perf: skip absent artifact lookups during replay 合并版，父提交即 T2 基准 `0baf7fa6c`）对 helpers 的全部 4 个 hunk（35+/7−，与上游逐字一致仅行号偏移）：`rerenderFromMessagesCore` 开建 `artifactBasenames` membership 集合（惰性分配、单次重放生命周期、失败重放不留索引），配 `mayHavePresentedArtifact`/`appendReplayedArtifact`/`findReplayedArtifact`/`updateReplayedArtifact` 四个私有包装——membership 只证明 miss，可能命中仍走 live helpers 的精确路径优先/basename 兜底/更新边界；5 处 artifact append 位点全部登记，restore/gap-fallback/write 兜底的 7 处查找与追加改走包装。官方挂起回流项 #2058（community#749）由此解锁。[pinvou-agent#749](https://github.com/Pinvou/pinvou-agent/pull/749) 提交面其余为纯新增，无 lane/协议面改动；无 invoke/listen 增删，`bridge_domain_protocol` 全量实测通过，expectedSharedBaseHash 无需重算；`bridge_lane_deps` 新增 4 函数均为 `rerenderFromMessagesCore` 内嵌私有，sharedFnCount 门不受影响（实测通过）。
- 测试与文档移植（2 新文件，上游逐字）：`tests/artifact_replay_lookup.test.mjs`（tauri/web ×18 共 36 tests：membership 惰性分配、负查找不回扫普通卡、显式卡保序/稳定 ID/绝对路径升级、user 边界与 output 续卡语义、unsupported 路径强转与过滤禁用、跨重放/renderer 失败不残留索引；harness 以 `.rerenderFromMessagesCore({`…`}, opts);` 字面量切片装载真实 host lane hooks——实测本树 tauri/web lane 钩子对象与上游 `fa00cc870` 逐字一致，零适配）；`docs/artifact-replay-performance.md` 随迁。
- 官方 F 面与 T0/T2 固化形态零回退：cn_name 兜底、modelAvailabilityError 熔断、clearVoiceInput 门注释、tool-store-events 载入序（含官方 native-tool-output-harness 正则已含 `tool-store-events.js` 的 #2061 适配形态，开源侧未含）均未触碰。
- 测试结果：全量 `npm run test:node` 1908 tests / 1891 pass / 0 fail / 17 skipped（较 T2 基线 1872/1855/0/17 净增 36 且全过：artifact_replay_lookup 新文件；build:ui/build:web 产物就位后 skip 持平）；build:ui 后 ui_smoke 58/58、kb_smoke 55/55；biome 改动文件 0 error（tests 目录在 biome 忽略域，helpers 实测通过）。

### 14.6 T4b（tauri 桥核心壳化 + 定案裁决清理，本批）

- 上游参照 community `349569ac6`。tauri/bridge.js 核心壳化（T0-c defer 清偿）：`escapeHtml` 内联体删除（安全原语单源进 helpers，注释改写为上游转发形态）、`renderMarkdown`/`onSessionEvent`/`subscriptionStateValue` 换簇委托壳（与上游 `return pinvouSharedtauriMain().x(...)` 形态逐字对齐）；桌面 `listDeliverableIndex` 恢复壳化（T0-fix defer 清偿：官方 v2 命令已随 TB 入主线 `src-tauri/src/app/commands/artifacts.rs`，KnowledgeView 已是 accept-both 双形状，lane 委托 helpers v2 协商核，version-locked 桌面不传 `hasCommand` 按 v2 可用处理）。三个 lane 本体按 F 保留并加登记注释：`bt`（官方叠 uiDictionary 懒载兜底，zap_withdraw_window 钉住）、`persistMessagesFor`（官方按 user 轮次顺延命名，scheduled_tasks_unit 场景 1b 钉住，与 T4a web lane 同判）、`userMessageDisplayText`（isKnownInternalMetadataBlock 桥消息 F 面，见 §12 分歧 7）。
- 定案裁决落地（a7-f-registry §6）：裁决③ helpers 合并体 `clearVoiceInput` 整删（定义+web/tauriMain/tauriVoice 三簇导出+deps 解构 `abandonCompletedVoiceResult` 回收；两 lane 本地覆盖与 facade、voice domain 契约面按上游原意保留——features/voice-composer 活消费，上游同形）；`dismissVllmSetup`/`markResolved` 经 T0-c 已清零，本批复核无残留。裁决⑤ `openExternalUrl`/`openInSystem`/`clearAttachments` 全桥面删除（tauri artifacts.js、tauri facade、web bridge.js、domain-adapter artifacts/attachments 域、`bridge_domain_contract` 两清单；clearAttachments 的 `finishAttachmentTelemetry` 包装位随迁，遥测函数本体因 removeAttachment/上传路径仍消费而保留）；Rust `open_in_system`/`open_external_url` 命令有 features 层活消费（main.jsx/ToolStoreView/KnowledgeView；team-relay 为 Official 独有 lane），按"只删 JS 面"执行、Rust 零改动。
- 测试钉点同步（实现移位适配，逻辑未改写）：`bridge_domain_protocol` artifacts 域摘要重算（`fc915765…`→`e4cd72cc…`：list_deliverable_index/list_workspace_files 回 helpers 共享基座、open_in_system/open_external_url 包装位删除）；`bridge_lane_deps` `sharedFnCount` 314→313（=上游 [pinvou-agent#746](https://github.com/Pinvou/pinvou-agent/pull/746) 后值，clearVoiceInput 删除）+ tauriArtifacts 注释更新；`markdown_bridge_fallback_safety` Case 4 改上游双 lane 转发钉；`markdown_syntax_highlight` 渲染器钉改 helpers+桌面转发钉。
- M1/M3/M4/M5 补登记随本 PR 落 §12（分歧 5-8）；分歧 3 同 PR 改写退役。M6 以最小存在性门禁落地：`scripts/fork-guard.sh`（Official 侧 guard，开源侧无此指纹组）APP 指纹层补 F-A1/F-A2/F-A3/F-B1/F-B2/F-B3/F-B4/F-C1（F-B1 两条钉已随 Official 侧 Account Platform 集成（Official PR #2053）退役撤销，见分歧 5） 及裁决①②保留面的 grep -F 存在性钉（--fast 层即生效）。
- voice harness 重铺实测：上游 `voice_operation_lifecycle.test.mjs` 直驱官方语音 lane = 2/29（红全部为 harness 级：官方 lane 保留 completeVoiceSubmission/trackVoiceTerminal 遥测调用点、双受理冻结、本地 clearVoiceInput 覆盖等 F 面，上游 harness 以上游语音结构切片）——官方 83/83 版本保持，结论登记为"上游 harness 依赖上游语音结构，官方语义等价保留"，非失败项。
- 测试结果：全量 `npm run test:node` 1890 tests / 1871 pass / 0 fail / 19 skipped（与 T4b 前 HEAD 基线 1871/0/19 持平，无新增失败）；build:ui 后 ui_smoke 58/58、kb_smoke 55/55；biome 改动文件 0 error；architecture-guard passed。

## 2026-10-23 consumed baseline: Python stdio environment defaults (T2)

CI public-baseline verification detected maintenance head `7d2636993` replacing `083cebfd9`. This parent consumes the already merged CodeWhale#115; it does not create another foundation patch or behavior topic. `CommandSpec::with_env` now merges through `with_env_var` so shell defaults survive empty/nonempty task overlays. On Windows, explicit environment names override earlier spellings case-insensitively; child environment sanitization still applies. Public signatures and dependency files are unchanged, so no app API adapter is needed.

Existing upstream regressions cover generic overlays, Windows shell defaults and both Python execution lanes. Fingerprints pin those tests. Native Windows execution belongs to the corresponding upstream/parent CI; local Linux checks do not claim to exercise those cfg(windows) tests. The immutable r3 closure tag remains `61cb769be`. Recount:77 registered commits /76 commits with a signoff (the historical [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) exception is unchanged).

## 2026-10-23 consumed baseline: failed tool result flags (T2)

The live maintenance head advanced again to `e9a7f48da` (CodeWhale#116) while [Pinvou/CodeWhale#115](https://github.com/Pinvou/CodeWhale/pull/115) validation was running. The only production change passes `(!output.success).then_some(true)` into the existing history-content builder instead of discarding the failure flag. The added upstream regression persists/restores HTTP failures, execution errors, success and schema-loaded non-execution. Public signatures, stored schema and dependencies are unchanged; no app adapter or new fork patch is needed. The existing T2 tool-result boundary owns this fix.

Recount at this head:78 registered commits,76 with a signoff; [Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116)'s squash message introduces a second missing-footer exception alongside historical [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107). This inventory records the public commit as observed; it does not claim an upstream report or rewrite. The parent repository's own commits remain signed. The immutable closure tag is unchanged.

## 2026-10-23 consumed help-only baseline: JSONPath subset (T2)

The public verifier advanced to `ea9fdc90f` (CodeWhale#117) between the parent and child pushes. The entire production delta from `e9a7f48da` is one Web `fields.description` string; execution, parsing, public signatures, dependencies and persisted schema are unchanged. The added resultful test drives advertised selectors through the real parser and verifies unsupported recursive descent/filters. The new fingerprint is under existing T2; no new fork patch/topic is introduced. Recount79 registered/77 signed commits; [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107)/[Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) remain the only missing-footer exceptions.

The preceding e9 execution regressions are retained as such. This help-only update is checked through current consumer compilation, Clippy and the current foundation schema/fork contracts; retained prior full-suite counts must not be presented as fresh runs at this documentation-only head.

## 2026-10-26 consumed baseline: tool-output recovery, subagent name lifecycle, deps round-3 (T2/T1)

The public maintenance branch advanced by five reviewed squashes — [Pinvou/CodeWhale#118](https://github.com/Pinvou/CodeWhale/pull/118) `a96fdec8e`, [Pinvou/CodeWhale#119](https://github.com/Pinvou/CodeWhale/pull/119) `5861912a3`, [Pinvou/CodeWhale#120](https://github.com/Pinvou/CodeWhale/pull/120) `f12299e69`, [Pinvou/CodeWhale#121](https://github.com/Pinvou/CodeWhale/pull/121) `c2fdfd3e2`, [Pinvou/CodeWhale#122](https://github.com/Pinvou/CodeWhale/pull/122) `6e1ee88ee` — and this parent consumes them with reference and lock updates only; it creates no new fork topic.

- [Pinvou/CodeWhale#118](https://github.com/Pinvou/CodeWhale/pull/118) (T2) backports the recoverable output-budget slice of [Upstream #6619](https://github.com/codewhale-hq/Codewhale/pull/6619) (`3e39820f`, Hmbown): header-heavy Web responses keep their answers or a usable full-output ref, the route budget is shared across engine/Web/provider wire/TUI, conflicting full-output replays are rejected, and body evidence is distinguished from response envelopes. The parent-side consumer work for this slice is tracked separately and is not part of this bump.
- [Pinvou/CodeWhale#119](https://github.com/Pinvou/CodeWhale/pull/119) (T1) releases session names when their child settles (completed/failed/cancelled/budget-exhausted), resolves a retried name to the live holder then the newest settled record, re-advertises `timeout_secs` for `action=wait` with the `timeout` alias still parse-accepted, and aligns spawn-refusal guidance and roster/tool text with the actual scope-claim rules. The subagent worker-ledger surface consumed by the parent keeps its shape; the roster gains no new field (the 14-field surface count was already current).
- [Pinvou/CodeWhale#120](https://github.com/Pinvou/CodeWhale/pull/120)/[Pinvou/CodeWhale#121](https://github.com/Pinvou/CodeWhale/pull/121) are CodeWhale-internal (its own `web/`/`telemetry-ingest/` npm locks and its CI lane); the parent consumes neither directory.
- [Pinvou/CodeWhale#122](https://github.com/Pinvou/CodeWhale/pull/122) (deps) fixes RUSTSEC-2026-0381/0382/0383 via an in-range lock refresh, drops oauth2's bundled reqwest client from `codewhale-tui` (`default-features = false`; all HTTP still goes through the tui's own client), and migrates `codewhale-secrets` from keyring 3 to keyring 4.2. The v1 `Entry`/`Error` API is unchanged, so no parent adapter is needed; on Linux the keyutils-persistent write-through cache is dropped and the Secret Service collection becomes the single durable store (keyring 4's zbus Secret Service store enables secret-service's crypto-rust feature itself, so session encryption stays RustCrypto with no direct secret-service dependency in the crate). The parent `Cargo.lock` is regenerated in the same PR because the oauth2 feature set and the keyring major both move inside the parent's dependency graph.

Recount: 84 registered commits above v0.9.12, 82 with a sign-off; [Pinvou/CodeWhale#107](https://github.com/Pinvou/CodeWhale/pull/107) `f27672935` and [Pinvou/CodeWhale#116](https://github.com/Pinvou/CodeWhale/pull/116) `e9a7f48da1` remain the only missing-footer exceptions. Measured drift at this head: 520 files, +89901/-39349, net +50552; 253 distinct `forkguard_*` names (floor 64). The immutable r3 closure tag remains `61cb769be`. CodeWhale-side review receipts for [Pinvou/CodeWhale#118](https://github.com/Pinvou/CodeWhale/pull/118)/[Pinvou/CodeWhale#119](https://github.com/Pinvou/CodeWhale/pull/119)/[Pinvou/CodeWhale#122](https://github.com/Pinvou/CodeWhale/pull/122) live in their CodeWhale PRs; this register records the consumed public state and does not re-claim those execution boundaries for the parent tree beyond the parent gates run in this PR.

证书图守卫两侧已真实分叉，按分歧登记（见 §12 分歧 9）：开源侧 `docs/webpki-roots-exception.md` 的已审核精确图为 `webpki-roots 0.26.11 + webpki-root-certs 1.0.11`（[pinvou-agent#777](https://github.com/Pinvou/pinvou-agent/pull/777) 起，三套产品锁文件均解析到 1.0.11）；Official 侧维持 `webpki-root-certs 1.0.10`。两侧各自服从本仓守卫，不以对侧的证书图解析互相覆盖，同步批次不得把一侧的解析带入另一侧。本次仅消费底座公开维护实现及必要依赖迁移，不扩大证书图守卫。

### [Pinvou/CodeWhale#118](https://github.com/Pinvou/CodeWhale/pull/118) 已集成输出恢复的范围与守护（pinvou-agent#757）

- 本节描述公开仓 pinvou-agent#796 已消费的公开 [Pinvou/CodeWhale#118](https://github.com/Pinvou/CodeWhale/pull/118) squash `a96fdec8e`（由当前父仓 gitlink `6e1ee88ee` 包含），不是候选引用升级。只恢复到达引擎的返回正文；生产端上限继续保留：`git.rs`/`git_history.rs` 各为 40,000 字符，`test_runner.rs` 每流 40,000 字符，`verifier.rs` 每 gate 的 stdout/stderr 各为 16,000 字符，`shell_output.rs` 的 `MAX_OUTPUT_SIZE` 为 30,000 字节；`tasks.rs` 构造 gate DTO 前将每流 summary 限制为 900 字符。无 active task 时 `log_path` 为空，不保存完整命令日志；引擎 artifact 只保全返回 DTO，不能恢复生产端此前丢弃的尾部。有 `log_path` 时，该路径才是单独的命令日志。
- 已集成的不可变 artifact 私有创建覆盖全引擎保全路径，不限于 Web：Unix 临时 inode 在写入正文和通过硬链接发布之前以 `0600` 创建（umask 仍可进一步收紧）；不追溯修改既有文件权限，Windows 沿用继承 ACL。本 PR 记录现有行为，不新增权限变更。
- 已集成实现有意保留的上游差异：`evidence_available` 预览仅在当前路由预算内原样透传，超限时复用原引用重新缩放，上游 `3e39820f5` 为无条件透传；子代理逐行摘要（含 route/handle 投影）保留固定边界；`run_verifiers` 最多保留 12 项 gate、每项 600 字符 detail，不采用上游缩放，也不输出 parsed 级或逐 gate 的 `log_path`；`run_tests` 按剩余预算分配输出流，不设上游逐流 600 字符下限。既有 `task_gate_run` 的 `log_path` 保留。
- 原生搜索回答链仍为 2,048/4,096 token 上限，本切片未增加 provider length-stop 标记。Responses 新执行使用引擎视图，但没有新增旧历史 wire 兜底；Chat Completions 旧历史兜底与路由无关。历史 `tool_result_max_bytes` 配置在内联预算中按 Unicode 标量解释，不是 UTF-8 字节上限；兼容迁移尚未完成。
- 后续边界分别由公开仓 pinvou-agent#769（可选检索摘要校验）、pinvou-agent#770（极小预算尾行、字符/字节及恢复后 route/wire）、pinvou-agent#771（artifact 配额、transcript 重复、保留/七天检索到期）、pinvou-agent#772（生产端上限、planner 可达性、上游差异，以及 composer-bang 保存失败、相对路径大小观测、旧行数回退和 /status 指标）跟踪；没有把这些后续项冒称已完成。native_memory、handle、lsp 和子代理协调在引擎前丢弃的尾部也不能恢复；完整首次 fetch 信封不保证后续路由缩小时所有 Web 信封重新发布引用。
- 本节回流只在 Official main 已有指纹之外补充 24 项 T2 检查，均与当前 gitlink `6e1ee88ee` 匹配。它们覆盖结构化结果遗漏、恢复提示、真实 gate/子代理 DTO、完整 fetch 信封、不可变 artifact、检索激活及串行/并行/聚合派发合同；不改生产代码、gitlink、维护计数、已有谓词或执行层。既有底座原生测试/变异证据仍只属于其原提交；本轮指纹检查不等于重新执行这些原生测试，也不构成发布验证。
- 历史变异验证工作流保留在 CodeWhale 的验证专用分支 `validation/returned-result-20261024`，提交为 `b4eb108335a99556429b11191b9a2dabadbd23c8`（六项指定测试 × 正常分支及三个反例）。它相对当时源码提交只改验证工作流，不属于已合入的生产 CI，也不在本 PR 引入；本次核实该公开分支仍指向此提交，不将旧执行回执扩展为当前底座重新执行。

> Historical candidate review record (pre-integration). The counts and heads below
> belong to their dated checkpoints. They are superseded for current consumption by
> the [2026-10-28 consumed baseline](#current-consumed-baseline) below (`f1eb10efc`, CodeWhale#125 merged).
> The former draft/dependency instructions no longer apply. The approved result landed on 2026-11-02 — see the 2026-11-02 section below in this register for the landing record; the sections below are retained as historical review evidence.

## 2026-10-23 local prompt candidate (T3; unpublished)

The prompt-optimization worktree now consumes the registered `6e1ee88ee` gitlink
and keeps the published topology intact; prior frozen measurements used `ea9fdc90f`. Its local CodeWhale diff updates model guidance only:
known Skills load by exact name; missing tools require discovery and an honest
unavailable fallback; transcript hints no longer recommend calling absent tools.
Registry-first guidance and the bundled discovery Skill now respect a host's
explicit built-in entry points before applying the Registry default. Ordinary
repository work and the existing external-capability discovery flow are retained.
No tool registry, allowlist, approval rule, Skill source validation, or execution
loop is changed. The existing Skill-index, child-catalog, transcript-hint and
Registry instruction tests cover the guidance; corresponding fingerprints track
these contracts. This is a local candidate, not a published fork baseline.

Author: Codex; model: GPT-6 (exact variant and reasoning level unavailable).

The same candidate advances the bundled Skill catalog from generation 11 to 12
and records the exact superseded discovery-body digest. Existing unmodified
installs receive the host-aware discovery guidance; user edits and intentional
deletions retain the installer's existing protection. A regression fixture and
upgrade test cover the old shipped body and a user-customized body. This install
migration does not alter the prompt text used by the frozen fresh-home model
comparison. Author: Codex; model: GPT-6 (exact variant and reasoning level unavailable).

## 2026-10-27 prompt guidance review candidate (T3; CodeWhale#125)

The parent review gitlink is `50a42c38edf81e45019403d33ac05ef87da77555`; public maintenance then remained
`6e1ee88ee8f8ea28eec7be3d8add3a591468412a`. This adds one DCO-signed commit
(14 files, +173/-47) in T3. It advances bundled Skills from generation 11 to 12,
records the exact old discovery-body digest, and keeps existing user-edit/deletion
protection. An old-body fixture and installer regression fail without the fix
and pass restored. The one-line `repo_law.rs` borrow cleanup is test-only, made
after model timing to satisfy all-target Clippy; its existing behavior test passes.

Upstream already implements [exact-name Skill guidance](https://github.com/codewhale-hq/Codewhale/blob/7fe0cc2b4f41e45a71e833ffa302d60c4dc52613/crates/tui/src/skills/mod.rs#L1996)
and [available-capability-first discovery](https://github.com/codewhale-hq/Codewhale/blob/7fe0cc2b4f41e45a71e833ffa302d60c4dc52613/crates/tui/src/core/engine.rs#L149);
this is a narrow maintenance adaptation, not a duplicate upstream proposal.
Model comparisons use the combined Pinvou candidate and cannot isolate this
foundation patch. See [V2.4.5 evaluation](prompt-optimization-evaluation/report-v2.4.5.md)
and [verification provenance](prompt-optimization-evaluation/verification-v2.4.5.json).
The public-head verifier is unchanged and is expected to reject this pending
review gitlink. After foundation integration, update the parent to the actual
squash SHA, recount/fingerprint it, and rerun the gates before marking ready.

Author: Codex (OpenAI); model: GPT-6 (exact variant/reasoning level unavailable).

### Parent adaptations for the prompt review candidate

The existing T3 candidate also has application-side adaptations: eager ordinary-mode
artifact presentation with code-mode denial still winning, unattended question-tool
exclusion, and target-root rule discovery with pinned scope labels. Behavior checks:
`artifact_delivery_is_loaded_without_widening_code_mode_tools`,
`unattended_shield_tests::unattended_turn_denies_scheduled_task_write_family` (and the existing
unattended shield tests), and
`project_rules_keep_additional_roots_for_on_demand_discovery`. The latter also
checks that an unbound session does not receive a rule-scope label. These app
changes reuse foundation policy/session mechanisms; they do not add a turn loop.

Author: Codex (OpenAI) / GPT-6 (exact variant/reasoning level unavailable).

## 2026-10-27 review revision R1 (T3; CodeWhale#125)

R1 review gitlink: `e4ef5570bc26e73df8b82c4ffca7200da3c8765b`; public maintenance then stayed `6e1ee88ee`.
The two review commits total 17 files, +296/-49. Candidate topology is 86 commits
above v0.9.12, 71 above r1, 84 signed; only the two registered historical squashes
lack a footer. Drift: 522 files, +90219/-39420, net +50799; 255 distinct guard names.

R1 restores a bounded documented-name probe when discovery is unavailable and
access has not been denied. It preserves the exact-allowlist embedding path and
again agrees with the existing Goal-family fallback. Schema receipts do not
establish execution/transcript evidence. The new
`forkguard_parent_deferred_tools_remain_reachable_without_discovery` exercises
real catalog narrowing/hydration and denial controls. Host declaration channels
and the standalone default are documented; Registry-result guidance now respects
the same carve-out. Historical bundled-body coverage and peer-marker limits are
documented without a blanket overwrite. No dispatch/approval loop is changed.

The parent fixes browser error-code and evidence-authority wording, strict Plan
and unattended constraints, and additional-root labels. The original model matrix
remains the immutable pre-review V2.4.5 measurement, not a score for R1. See
[review verification](prompt-optimization-evaluation/review-r1-verification.json).
At this checkpoint the app PR remained draft pending the actual maintenance squash.
The consumed baseline below records the subsequent repin and public-head verification.

Author: Codex (OpenAI) / GPT-6 (exact variant/reasoning level unavailable).

## 2026-10-28 review revision R2 (T3; CodeWhale#125)

Historical review gitlink: `643e5e1b3ea6667f5c2ceb8eb70b06241c6cdda6`; public maintenance then remained
`6e1ee88ee`. The three review commits total 18 files, +376/-60. Recounted
candidate history: 87 commits above v0.9.12, 72 above r1, 85 signed; only
the registered #107/#116 squashes lack a footer. Drift: 522 files,
+90147/-39279, net +50868; 255 distinct guard names.

The bundled discovery Skill now applies discovery, one permitted exact-name
probe, and schema-receipt/refusal rules in steps 1, 3 and 4. Shell and Registry
result guidance agree. A receipt with `retry_required: true` explicitly licenses
one retry with its schema; it is not execution or transcript evidence. The
primary instruction restores must-call wording, local/custom/manual execution
coverage, scored snapshot and full-catalog boundaries. The tool description
now agrees with exact-name-first Skill loading. Goal-family wording remains
outside this alignment and is disclosed without claiming the new probe bounds.

The denial regression removes only the two deferred targets and verifies eager
`read` remains permitted and active. Existing Skill/Registry/shell pins cover the
restored guidance. The unreleased generation stays 12, and the exact generation-11
fixture/digest and customized-body protections are unchanged. Historical R1 and
V2.4.5 sources/measurements remain frozen; no fresh live-model score is claimed.

Fresh checks and source boundaries are recorded in
[review-r2-verification.json](prompt-optimization-evaluation/review-r2-verification.json)
and [source-manifest-review-r2.json](prompt-optimization-evaluation/source-manifest-review-r2.json).
At this checkpoint the unchanged public verifier still required an actual maintenance
squash. That repin and verification are recorded in the consumed baseline below.

Author: Codex (OpenAI) / GPT-6 (exact variant/reasoning level unavailable).

## 2026-10-28 review revision R3 (application guards and evidence)

The foundation review gitlink remains `643e5e1b3`; no foundation behavior or
inventory changes in this revision. Correct the R1 historical drift to 522 files,
+90219/-39420, net +50799; R2 remains +90147/-39279, net +50868. Restore the
English historical local-candidate section and synchronize the current-state date.

The parent restores stable read-before-edit, write-verification and foreground
bash guidance, distinguishes user home from the primary execution root, and pins
the guidance in bundle/Node contracts. Browser error documentation now requires
production error constructions rather than test-fixture literals. Symlink-rule
controls reject both the link and its resolved target and retain a primary-file
positive control. The opt-in evaluation example rejects empty home configuration
and malformed mode/root options; its isolation guard is runtime-only. All eight
exact digest paths receive real positive/negative Gitleaks controls; the allowance
is unchanged. Report indexes, alias-diagnostic boundaries, current artifact hashes
and review history are reconciled without changing frozen model data/manifests.

See [R3 verification](prompt-optimization-evaluation/review-r3-verification.json)
and [R3 source manifest](prompt-optimization-evaluation/source-manifest-review-r3.json)
for fresh checks and their limits. Prior measured scores are not R3 results.
At this checkpoint CodeWhale#125 was open and the app stayed draft. The actual
maintenance squash has since been consumed and public verification passes, as recorded below.

Author: Codex (OpenAI) / GPT-6 (exact variant/reasoning level unavailable).

## 2026-10-28 approval-review follow-up R4 (T3; CodeWhale#125)

The approval [at `643e5e1b3`](https://github.com/Pinvou/CodeWhale/pull/125#pullrequestreview-5677804087)
confirmed all prior requested changes. The small follow-up candidate is `0af53af6c0648b544e4b79194acc9e4f408ef7a4`;
public `pinvou3-clean` then remained `6e1ee88ee`. It restores the system-level core-capability
match definition and inspect-before-local ordering, qualifies discovery on availability,
clarifies shell query/receipt flow, and independently pins host declarations and the
exact-name-first tool description. The installer is unchanged; its existing regression
now also covers a preserved custom body beside an unchanged peer whose refresh advances
the marker. The disclosed historical-body, Goal-wording and strict release-Clippy
exclusions remain outside this follow-up.

Candidate history: 88 commits above v0.9.12, 73 above r1, 86 signed;
the same two historical squashes lack footers. Drift: 522 files, +90186/-39279,
net +50907; 255 distinct guard names. Fresh checks and deletion controls are in
[R4 verification](prompt-optimization-evaluation/review-r4-verification.json), with a
separate [R4 source manifest](prompt-optimization-evaluation/source-manifest-review-r4.json).
No new model result or fresh full application/native-platform regression is claimed.
At this checkpoint the app stayed draft pending integration. The consumed-baseline
record below supersedes that dependency; the actual squash is now pinned and verified.

Author: Codex (OpenAI) / GPT-6 (exact variant/reasoning level unavailable).

<a id="current-consumed-baseline"></a>

## 2026-10-28 消费基线：流式工具入参复用与发现指引对齐（T2/T3）

公开维护分支以两次评审 squash 前进——#114 `fe90f72f9`、#125 `f1eb10efc`——父仓仅以引用与登记更新消费；不新增 fork 主题，也不改父仓 `Cargo.lock`（两次 squash 均不改 fork 的 `Cargo.toml`/lock，crates 对父仓公开签名不变）。

- #114（T2）为流式工具入参引入 suffix-only 复用：每次 JSON delta 只做后缀证明，在未完成字符串不可修复且所选 raw 段字节范围稳定时复用上次解析结果；其余不确定/不支持输入保持既有解析路径。作者本地合成基准为 64 KiB 纯文本 P50 396.9 ms→0.44 ms 等参数处理收益；非整轮或模型延迟声明。
- #125（T3）把七处发现/技能指引统一为同一有界探测话术（宿主申报优先 → `tool_search` when available → 未拒绝按名直呼一次 → schema 收据不等于执行 → 不可用/被拒即停），`load_skill` 改为按已知确切名直载；随附 `mcp-discovery` 正文刷新（marker 推进到 12，v11 登记为被取代，用户自定义字节保留）。`pub(crate)`/`pub(super)` 面与公开签名不变，父仓无需适配代码。
- 父仓登记：`fork-guard.sh` 的 8 条 T3 文案指纹随 #125 真实措辞重钉（技能索引 Usage ×2、子代理 `## Skills` 头串、mcp-discovery 步骤 1/3、registry-first 指令 ×2、worker `handle_read` 提示），并新增 2 条 T3 可执行回归指纹（父级 deferred 工具可达、技能升级刷新保留用户编辑）与 2 条 #114 T2 指纹（suffix-only 模块意图、交错工具端到端回归）。

重算：上游 v0.9.12 `dcd4c200f` 之上 86 个登记提交，84 个带 sign-off；#107 `f27672935` 与 #116 `e9a7f48da1` 仍是仅有的缺 footer 例外。本头实测 drift：525 files, +91397/-39288，净增 52109；255 个独立 `forkguard_*` 行为名（下限 64）。不可变 r3 收口 tag 仍为 `61cb769be`。#114/#125 的 CodeWhale 侧评审证据在各自 CodeWhale PR；本登记只记录消费的公开状态，不在父仓树上重新声称那些执行边界，超出本 PR 父仓门禁的执行一概不声称。

## 2026-10-29 review revision R5 (evaluation correctness and integrated state)

The consumed foundation remains `f1eb10efc`; its candidate/squash patch identity
and all 164 unaffected parent-file patches were independently verified before
following the maintainer's `1aac7942c` replay. No foundation source changes.
Current public verification and fork inventory replace the old candidate dependency.

The app pins eager ordinary-mode delivery with code denial, unattended exclusion,
bound-root discovery including an empty primary rule chain, canonical Plan submission
and exact browser error-code boundaries. The scope label remains fixed at spawn.
The evaluator shares ID-paired settled presentation events and exact numeric tokens;
new rows carry a grader revision covering the delegated source chain. Existing
suite-specific acceptance/browser policies remain versioned rather than silently
regrading historical rows. Bytecode-cache exceptions use path components.

Current CI runs the exact digest allowance controls and provider-free namespace
acceptance explicitly. Report binaries/figures are retained, with generated assets
excluded from textual diffs. Frozen model receipts, scores and grader copies retain
their original source boundary; there are no new model results. See
[R5 verification](prompt-optimization-evaluation/review-r5-verification.json) and
[R5 sources](prompt-optimization-evaluation/source-manifest-review-r5.json).

Author: Codex (OpenAI) / GPT-6 (exact variant/reasoning level unavailable).

## PR799 review R6 follow-up (2026-10-29)

Foundation inventory and gitlink remain at consumed public squash `f1eb10efc`;
this follow-up changes only the parent application, evaluation tools and CI.

- Secret-scan explicitly prepares Python 3.x before importing the exact digest
  controls (`tomllib` requires Python 3.11+). The CLI regression lane executes
  the `prompt_eval` example's two unit tests explicitly. Namespace preparation
  precedes discovery and retries package downloads; exhausted failures remain red.
- Grader identity includes lateral `prompt_eval_*` imports and the selected runner
  adapter. Resume validates existing rows before tail repair or manifest creation.
  Both aggregators and adjudication reject mixed revisions and legacy/current
  mixtures; wholly legacy frozen corpora remain readable.
- Numeric controls reject alternative totals and code-consult substrings, allow
  whole-number decimal notation, and retain disclosed semantic-review limits.
  Ambiguous overlapping IDs remain unsettled; missing turn prompts and deleted
  preservation sentinels fail checks rather than crashing the auditor.
- Restore explicit protected-directory, unavailable-browser, scheduling-lifetime,
  memory-UI and authorization wording. Align five shipped Skill files with ordinary
  presenter exposure when the backend is healthy. No permission, dispatch, engine
  loader, foundation or frozen-score behavior is changed.
- Three additional APP fingerprints pin the restored authorization and browser
  boundaries. The short zh/en commit inventories now both list #114/#125; the
  detailed Chinese section 3 already listed both squashes before R6.

Current verification and source boundaries are recorded in
[prompt-optimization-evaluation/review-r6-verification.json](prompt-optimization-evaluation/review-r6-verification.json)
and [source-manifest-review-r6.json](prompt-optimization-evaluation/source-manifest-review-r6.json).
Earlier receipts retain their original sources and execution counts. No fresh
model run, per-request token measurement or native-platform CI result is implied.

## PR799 approved-review follow-up R7 (2026-10-30)

The provenance unit fixture stubs namespace command construction and restores
shared grader imports, including the prepare wrapper, on success or failure.
The real Linux namespace opt-in remains separate. Forward/reverse fixture order
and a bwrap-unavailable control cover the two approved-review infrastructure nits.

The evidence README distinguishes the approved R6 checkpoint from the historical
replay, parallel scoring branches, receipt-derived request counts from proxy-side
attempt totals, and the separate scheduled-origin follow-up. The visual-design
Skill explicitly describes healthy ordinary-mode presenter exposure and retains
the Code-mode deny boundary. The presenter receipt verifies existence/size and
handoff, not content correctness or a visible native card.

Foundation gitlink/inventory and the 283 fingerprint entries / 255 distinct
foundation guard names are unchanged in R7. The PR's overall additions are 8 APP
and 11 T3 entries; R6's three APP entries were a per-round count. Evidence-retention
policy remains a maintainer decision; no new retention threshold is inferred.
See [R7 verification](prompt-optimization-evaluation/review-r7-verification.json)
and [R7 sources](prompt-optimization-evaluation/source-manifest-review-r7.json).
## 2026-10-31 消费基线：宿主武装守卫提示与权威转换通告（T2）

CodeWhale #131 已以 squash `e2a0e14fd` 合入公开维护分支（分支头 `11cba403d`，其上另含 #133/#134/#135）；评审候选链的根 `998ffe27ebd9e1641ac228407d0c4c01c77e7eb9`（宿主武装守卫提示 + 权威转换通告，基于 `f1eb10efc`）经二十七个后续提交展开，其内容以该 squash 合入，候选链上的合并提交 `fe190d285aae311dc70a8c7760cae4021f74740c` 与 squash 树逐字节一致（同为 `ea3d9e576`）。初稿曾把根提交的描述与这棵树的一致性并写到候选期登记头 `eea741fcdd1d0eedeebea8cdec74e750a736cdb9` 一个哈希上——经字节核对，该提交（`fix(engine): prefer summary origins over positional layout in baseline rebase`，树 `f45d8eee7`）不是二者中的任何一个，本轮按字节证据勘正此引用（候选期 `EXPECTED_HEAD` 确曾指向它，见下行括注）。合入后父仓 gitlink 与 `fork-guard.sh` 的 `EXPECTED_HEAD` 已随 main（#831）重钉到 `11cba403d`；本 PR 的树携带同一状态，diff 对 `CodeWhale` 为空。#131 的评审史为已登记单提交 `998ffe27e` 加二十七个后续提交（计数更正：到 round-5 为止共 11 个提交即十个后续，再加 round-6 两个提交、round-7 两个提交、round-8 至 round-13 各一个提交、round-14 修复对两个提交、round-15 修复三三个提交、round-16 编译修复一个提交与 round-17 基线重锚定修复一个提交）（复审加固 `41eab46f2` 补 6 条测试钉 + 评审修复 `04c1f7843` 收敛评审发现 + 复审修复二 `5c13fc561` 收敛复审发现：发布粘滞、preview 计划姿态、4 条新钉 + clippy 修复 `10b28ef5f` + 复审修复三 `f972884e5` 收敛第三轮 fresh-review 发现：runtime pump 尊重 force_prompt、status 后缀只报真实翻转、2 条新钉 + 复审修复四 `b94cc3175` 收敛第四轮 fresh-review 发现：协议 crate 遗留载荷 serde 钉、session 同步与隔离运行时的诚实姿态回执、pump 审批卡携带 force_prompt 旗标、武装面谓词合并 + 复审修复五 `1785dae15` 收敛第五轮 fresh-review 发现：窄化 provenance 轮次不再误报「(host)」转换行（抑制 emits、不污染 standing baseline）、Auto-Review 窄化降级补结构化回执、2 条新钉 + round-6 集成修复对 `fd066bf2e` + `47ada186f` 收敛 809 评审发现：摄取点全新 text-fallback 调用 id（相邻回退响应不再共用 `xml_tool_N` 回执身份）、审批决策确认式 disposition（决策句柄在引擎侧校验并持久提交后才返回；回归测试为普通命名、不入 T2 普查）+ round-7 修复对 `20b00e0ef` + `28c0a0449` 收敛第六轮评审发现：慢审批 ack 的最终超时明确为 outcome unknown 并等待 settle 窗口收敛（本地 bridge 不再把未知终态当 failed 上报；回归为普通命名、不入 T2 普查）、edit_last_turn 历史截断后恢复上一权威姿态基线（被替换轮次的权限转换通告不再丢失；同前不入 T2 普查）+ round-8 修复 `2be1ca3c1` 收敛第七轮评审发现：standing baseline 栈按可编辑 user 轮次对齐（非权威运行时轮次不再入栈，跨运行时轮次编辑的截断基线恢复不再错位；回归为普通命名、不入 T2 普查）+ round-9 修复 `fb4f5e63f` 收敛第八轮评审发现：baseline pop 按编辑目标所有权门控（inject_steer 等无栈记录的可编辑消息不再错取上一轮基线，编辑 steer 不再重复渲染宿主转换通告；回归为普通命名、不入 T2 普查）+ round-10 修复 `d80f1c37a` 收敛第九轮评审发现：standing baseline 条目挂接真实历史位置（同文本消息按身份而非值相等判定编辑目标，首轮用户消息与同文 steer 的编辑不再错取对方基线；回归为普通命名、不入 T2 普查）+ round-11 修复 `555ab0852` 收敛第十轮评审发现：历史变更时 standing baseline 重锚定（/purge 等替换历史不再遗留错位索引条目，purge 后编辑仍恢复正确基线；回归为普通命名、不入 T2 普查）+ round-12 修复 `3cf2cdff9` 收敛 809 评审发现：子审批缓存键按操作作用域（子弹卡的传输化身不再兼任 exact 与 grouping 两个缓存键，改按操作推导，等价子操作得以复用会话授予与精确拒绝；回归为普通命名、不入 T2 普查） + round-13 修复 `8c4e8e7aa` 收敛 809 评审发现：SSE 兼容面 `approval.required` 信封补带 `approval_force_prompt` 旗标（外部客户端由此可与 pump 载荷同口径区分武装同意卡与普通审批；事件循环早已解构该旗标，仅接线缺口；回归为普通命名、不入 T2 普查）+ round-14 修复对 `cce7f7b75` + `746c883ea` 收敛第十一轮评审发现：手动 PruneOnly 机械压缩不再清空全部 standing baseline 条目（区分局部机械裁剪与真实历史重写，保留的权威用户轮基线保持关联，压缩后编辑仍正确报告 A→B 通告；远端 unknown 审批通告本地化；回归为普通命名、不入 T2 普查）+ round-15 修复三 `7c735bebd` + `5420b3e08` + `fec1193f2` 收敛 809 评审发现：子审批缓存键绑定生效执行上下文（exact 与 grouping 两个键都携带与 grouping 侧对 patch 家族已用的长度前缀 `@root` 标签一致的上下文绑定，一个 workspace 根下判出的授予或拒绝不再覆盖另一根下的同一操作；同上下文家族键保持一致，force_prompt 仍只随自身事件字段应答、不经任一缓存）、summary 压缩跨 summary 路径保持 standing baseline 关联（builder 的 origin 映射把保留轮条目随迁到新槽位，summary 路径压缩后编辑仍正确报告 A→B 通告）、PruneOnly 回归的夹具钉住固定 system prompt（阈值越过不再随机器漂移；仅测试，无产品变更；回归为普通命名、不入 T2 普查））；#131 已合入，父仓 gitlink 与 `EXPECTED_HEAD` 已重钉到维护头 `11cba403d`（重钉由 main 侧 #831 落地，本 PR 的 diff 不再携带重钉本身、只携带其上的功能提交），`scripts/verify-public-submodule.sh` 由此保持绿（它断言 gitlink 等于公开维护分支头）。评审期凭据（`fork-guard.sh --fast` 第 0+1 层在候选检出的树上为绿）保留为候选期记录。本次消费不新增 T2 之外的 fork 主题，重钉批本身也不改父仓两份 `Cargo.lock`（重钉后实测 `git diff origin/main...HEAD` 对 `Cargo.lock` 与 `pinvou3-app/src-tauri/Cargo.lock` 为空）。

- （a）宿主武装守卫提示（ask_on_guardrail）：会话级武装旗标经 `Op::ChangeMode`（`Option<bool>`，serde 缺省缺席 = 不变）携带，`LiveRuntimeAuthority` 遵循同一教义，轮次安装重录会话值且绝不回滚已发布的武装。武装后（宿主保证有人能应答）：Full Access 之下的 non-bypass hold（rlm/rlm_eval/start_mcp_server）变为携带显式 `approval_force_prompt` 的审批（防御 #3866 自动批准反转）；repo-law ask hold 由硬拒改为提示；带类型的 ask-rule Prompt 在 auto_approve 下仍被尊重；沙箱升级走 Suggest 式审批路径；execpolicy deny 面（denied 前缀 + 带类型 deny，完整匹配语义不动）升级为携带匹配证据的审批；`Never` 与 Auto-Review 姿态在全部面上仍一律拒绝（武装豁免显式排除这两姿态）；composer `!` 保持未武装（输入本身即审批）。子代理镜像：武装下的 delegated typed-ask 即使继承 auto-approve 也拒绝；held-call hold 路由臂为 fail-safe 前瞻（Bypass 下 plan decision 收敛为 Block，评审修复如实标注）。transition 通告在轮块只渲染一次并被消费，preview 重算同一引擎值（(b) 收敛/preview 句的孪生句，补入以保持镜像 1:1——round-20 评审 minor）。未武装行为与既有教义逐字节相同；scheduled/无人值守会话保持确定性 allow/deny、永不提示。
- （b）权威转换通告：引擎记录每次渲染的 `<turn_meta>` 姿态；宿主在轮间改变 mode/posture/武装时，下一块恰好渲染一行 `Authority transition (host): agent (Full Access, guardrail prompts armed) -> agent (Ask, guardrail prompts disarmed); reason: host_authority_change`；轮中翻转收敛为一次转换；未变轮次保持字节稳定；`/preview-request` 渲染引擎算出的同一行（preview 一致性由 hash 钉住）。
- 父仓登记（#131 合入后的重钉批）：`fork-guard.sh` 头部 →93、`EXPECTED_HEAD`→`11cba403d…`、`EXPECTED_COMMITS`=93、`MAINTENANCE_BASE`=`11cba403d`（候选期曾为头部 114、`EXPECTED_HEAD`→`eea741fcd…`、`MAINTENANCE_BASE` 刻意保持 `f1eb10efc`——候选领先公开维护，重钉批一并归一）；新增 26 条 T2 指纹——24 条新测试钉按名登记（`forkguard_armed_full_access_forced_hold_resolves_to_prompt`、`forkguard_authority_transition_between_renders_the_host_change`、`forkguard_armed_deny_face_becomes_guardrail_prompt_unarmed_stays_block`、`forkguard_turn_meta_authority_transition_renders_only_on_change`、`forkguard_live_turn_meta_builder_reads_the_pending_transition`、`forkguard_armed_full_access_hold_prompts_instead_of_blocking`、`forkguard_armed_child_refuses_delegated_typed_ask_even_under_auto_approve`、`forkguard_armed_sandbox_escalation_prompts_instead_of_failing_closed`、`forkguard_armed_full_access_typed_ask_rule_prompts_instead_of_auto_running`、`forkguard_armed_repo_law_hold_prompts_instead_of_blocking`、`forkguard_preview_manifest_hashes_the_same_authority_transition_line_the_wire_sends`、`forkguard_turn_authority_install_never_rolls_back_published_arming`、`forkguard_apply_change_mode_status_suffixes_report_the_arming_change`、
  `forkguard_turn_start_detector_records_the_posture_and_renders_the_transition_once`；复审修复二 `5c13fc561` 补 4 条：`forkguard_pending_arming_survives_arming_free_authority_publishes`、`forkguard_armed_composer_shell_keeps_the_hard_deny_face`、`forkguard_armed_auto_review_escalation_stays_fail_closed`、`forkguard_preview_transition_uses_the_planned_posture_not_the_stale_session`；复审修复三 `f972884e5` 补 2 条：`forkguard_pump_never_auto_approves_a_force_prompt_hold`、`forkguard_a_not_started_turn_neither_consumes_nor_records_the_transition`；复审修复四 `b94cc3175` 补 2 条：`forkguard_sync_session_clears_the_recorded_turn_meta_posture`、`forkguard_an_isolated_turn_neither_consumes_nor_records_the_transition`（本波第三项修复扩展已登记 pump 钉的载荷断言、不新增钉名）；复审修复五 `1785dae15` 补 2 条：`forkguard_a_provenance_narrowed_turn_neither_emits_the_host_line_nor_pollutes_the_baseline`、`forkguard_an_auto_review_turn_narrowed_by_provenance_still_records_its_narrowing`；round-6 集成修复对、round-7 修复对、round-8 至 round-15 修复均不新增 `forkguard_` 命名钉（回归测试为普通命名、不入 T2 普查））），外加两条生产字面量指纹：模型可见文案钉住 `crates/tui/src/core/authority.rs` 的渲染字面量 `Authority transition (host): {} -> {}; reason: {}`，unknown-outcome 分类器文案钉住 `crates/tui/src/core/engine/handle.rs` 的 `approval decision outcome is unknown` 字面量（round-9 收口批（重基前 `ff12bde51`、现行链孪生 `df9a90aa3`，patch-id 逐字节一致）追加；本段此前漏计该条、"25" 总数不实，随 round-10 评审更正）。`docs/safety-modes.md` 由本 PR 新增为设计文档；会话在未绑定工作车道默认 Auto、app 在 spawn/热同步时转发武装旗标、审批面与 Floor/Full 规则档及三态 UI 属父仓侧适配（详见 `docs/safety-modes.md` 与父仓 PR，此处不重复），T2 不在既有 APP| 指纹之外新增父仓侧指纹。

重算（重钉后基线）：维护头 `11cba403d` 在上游 v0.9.12 `dcd4c200f` 之上 93 个登记提交，91 个带 sign-off；#107 `f27672935` 与 #116 `e9a7f48da1` 仍是仅有的缺 footer 例外。维护头实测 drift：540 files, +119210/-49666，净增 69544；301 个独立 `forkguard_*` 行为名（下限 64）。不可变 r3 收口 tag 仍为 `61cb769be`，r1 仍为 `1fafee7e2`。底座门禁 `cargo test -p codewhale-tui --lib --locked forkguard_ -- --test-threads=1` 在维护头实测 285 过/0 挂（候选头 `eea741fcd` 曾为 114 个提交、112 个带签，drift 529 files/+98997/-39431、279 个行为名、实测 264 过/0 挂，其中 24 钉为本候选新增；候选期数字保留为候选期记录，差值 21（285−264 的实测通过数差；行为名差为 301−279=22，round-16 评审消歧）来自随 #123/#124/#129/#133/#134/#135 合入的既有钉）。#131 的 CodeWhale 侧评审证据在其 CodeWhale PR；本登记记录合入与重钉状态，不在父仓树上重新声称 CodeWhale 侧执行边界——凭据是维护头 forkguard_ 285/0 与父仓测试组，父仓全量测试组状态以父仓 PR checklist 为准，超出本 PR 门禁的执行一概不声称。

## 2026-10-26 普通对话提交事务补齐（Community [pinvou-agent#785](https://github.com/Pinvou/pinvou-agent/pull/785)）

Official 已有引擎快照写入/通知的同事务提交、代际写入存活标记、mutation 门内启动基线和 `ColdEngineCustody`（Official 独有类型，开源侧无）未公开引擎回收，本次保留这些实现与远控生产 CAS。仅补齐乐观准入显示消息回退：`persist_admitted_chat_display_with_commit` 在同一 mutation 门内检查代际、落盘并通知，版本不匹配时通知现有 durable 版本而不覆盖。转发器三条保存路径均使用原引擎存活标记，退休回退不再写入或发布。既有无回调接口保留。

行为回归：`display_fallback_publishes_in_transaction_and_refuses_retired_writers`、`queued_engine_snapshot_checks_retirement_under_the_mutation_gate` 与 `transcript_persist_pins`；生命周期及已有回收方 5 秒兜底边界见 `docs/chat-transcript-commit-lifecycle.md`。不修改底座 gitlink 或底座行为。

## 2026-10-28 可链 panic 钩子收尾（Community [pinvou-agent#780](https://github.com/Pinvou/pinvou-agent/pull/780)）

Official 已有 `core::panic_hooks::chain` 互斥注册器本体与远控/computer_use 三个消费方（`pub(crate) mod panic_hooks`、`install_worker_panic_redaction` 走 `chain`），本次补齐来源 PR 的收尾件：模块头补记消费者契约（互斥注册 + `Once` 单次安装、逆注册顺序快照分发、无属主回落安装前钩子、panic 路径零分配、append-only 语义、双 panic 即中止）；`HANDLERS` 从 `OnceLock` + 访问器收敛为 `LazyLock` 静态（等价，少一层间接）；`late_registration_preserves_active_redaction_without_a_default_hook_gap` 按来源强化为属主线程作用域处理器 + `run_isolated_child` 60s 看门狗，并补第二/第三阶段断言（后注册属主赢第二个 panic、无属主 panic 仍达默认钩子）；`computer_use/backend.rs` 新增 `worker_thread_panics_are_redacted_and_other_panics_forwarded`（隔离子进程内验证 worker 线程 panic 载荷被脱敏且恰好一次、无属主 panic 转发默认钩子），并把两处 `panic_payload_summary(&panic)` 修正为 `&*panic`（Box 先解引用，避免把 Box 本体 unsize 成 `&dyn Any` 导致 downcast 全失败）。远控 `panic_scope.rs` 两个作用域的既有注册与行为不变。

行为回归：`late_registration_preserves_active_redaction_without_a_default_hook_gap`、`worker_thread_panics_are_redacted_and_other_panics_forwarded`；后者登记为 fork-guard APP 指纹。不修改底座 gitlink 或底座行为。

## Official PR #1995 的补充指纹门禁

- 本轮真实冲突整合消费 Official 独立主线回流 #2385 已登记的 CodeWhale `11cba403`；整合目标为 Official main `ad87467c`。本 PR 不另行推进维护分支、创建或移动标签，也不在底座追加源码。公开头、祖先、不可变 r3 与行为名下限沿用目标主线契约；新组合的实际验证另记，不能沿用旧 `f1eb10ef` 冻结树的执行结论。
- 目标 main 的 `fingerprints` 真实 Bash 数组包含 353 条（261 条 CodeWhale + 92 条 APP），全部保留；补充 8 条目标尚未登记的存在性门禁后为 361 条（269 条 CodeWhale + 92 条 APP）。主线这 353 条包含 15 对重复文件/固定串，唯一检查为 338 项；追加 8 项后为 346 项。本轮不顺手整理主线重复，不把历史去重记录表述为当前数组无重复。
- 最终组合同步快照（2026-11-12）：Official main `6600dfde525398992a8cf58cf8c85d412da9372f` 的实际数组为 360 条（267 条 CodeWhale + 93 条 APP）、345 项唯一文件/固定串检查；Official 评审 head `0e3cca1e1fd3a4fdf32fe3a430f7d30bfe28d0b5` 保留全部主线条目并补充上述 8 条后为 368 条（275 条 CodeWhale + 93 条 APP）、353 项唯一检查。上一条的计数仍准确对应历史目标 `ad87467c`，不代表本次最终组合；本次仅补同步登记说明，不新增或修改 CodeWhale 源码。
- 8 项仍覆盖结构化恢复尾行及路由预算、Web 正文 artifact 与完整信封、ID 形会话名选择、活动/终态名称优先级、中断子 agent 名称保留、OAuth issuer 不匹配与缺 issuer 兼容、各 wait 入口的非法超时拒绝。主线 CodeWhale [Pinvou/CodeWhale#124](https://github.com/Pinvou/CodeWhale/pull/124) 已改变 ID 形名称的选择契约：裸持久 ID 保持原对象，复用名称须使用显式 `name` 选择；相应的旧测试锚点重钉到现有 `id_shaped_session_name_requires_an_explicit_name_selector`。这是消费主线已合入语义的登记，不能称为旧行为等价改名，不恢复旧歧义解析。
- 除上述明确重钉，其余 7 项保留原路径和固定串；不通过删除失败项来让守卫通过。存在性指纹不等于重新执行底座原生行为测试；隔离平台、宿主新组合、外部 runner 信任证明与原生 Windows 验收仍须按各自范围确认。

## 2026-11-02 模式与交付提示词对齐（Community [pinvou-agent#799](https://github.com/Pinvou/pinvou-agent/pull/799)）

Official 的骨架拆分 composer、受限 AGENTS.md 注入链、无人值守 shield 与 `mcp_pinvou3_present_artifact` 交付通道均已自持，本次按来源 PR 的语义移植行为核心；来源的评测基建（`docs/prompt-optimization-evaluation/`、`scripts/prompt_eval_*`、`eval-prompt-*`、`pinvou-cli` 的 prompt_eval 示例及配套 CI/secret-scan 改动）不移植。bundle prompt 五文件按来源 head 整文件覆盖（来源 base 与 Official pre-image 逐字节同基线）：共享骨架新增「验证与交付」「最终回复」两节并把成品条位移入「验证与交付」；work 段确立「普通模式文件任务的完成条件：写入并核对成品 → 调用 `mcp_pinvou3_present_artifact` 交付 → 最终回复」；work-bound 改为绑定目录语义；code 段改为按请求决定是否修改文件、不调用产物卡；`present_artifact_server.py` 措辞随新语义；visual-design 内置技能与 government-writing/pptx/visualizer 市场技能文案同步更新。

Rust 行为按 Official 现状手工落位：`tool_policy::PINVOU3_ALWAYS_LOADED_TOOLS` 增加 `mcp_pinvou3_present_artifact`（deny 仍优先；code 模式由 `SessionPolicy::unavailable_tools` 隐藏，不扩权）；`engine.rs` 的 `SCHEDULED_TURN_REMINDER` 换为三行无人值守契约（目标不改写、授权范围内直接推进且不发起等待用户确认的操作、缺条件或授权时如实报告阻塞后结束本轮），`unattended_disallowed_tools` 与对应 shield 测试增加 `request_user_input`（保留 Official 既有 MESSAGING/registry 条目）；`session_policy.rs` 的 `PLAN_REMINDER` 换为 todo_write 提交方案步骤契约并补三处文案断言；`bridge.rs` 在 project rules 注入后、execution root 已绑定时追加 `pinvou3:project-rule-scopes` inline 注入（已加载规则按来源路径作用域生效 + 附加根与更深层规则按需发现的 caveat，中英双语），新增 `project_rules_keep_additional_roots_for_on_demand_discovery` 并按来源改写 symlink/多根断言；`runtime_bundle/platform/mod.rs` 的 `MODE_EXECUTE_MD` 改为跟随本轮 `<turn_meta>` 权限/沙箱姿态、拒绝后仅在授权或运行时条件实际变化时重议且不换通道绕过，`MEMORY_SECTION_MD`/`MEMORY_OFF_NOTICE_MD` 改为「未取得保存结果前不断言已持久保存」，composer/canonical 测试随新语义改写（骨架占位顺序含「验证与交付」节、code 模式不再携带 auto-approval 宿主注、canonical 断言按新骨架）。

行为回归：`artifact_delivery_is_loaded_without_widening_code_mode_tools`、`unattended_turn_denies_scheduled_task_write_family`（含 `request_user_input`）、`plan_reminder_is_same_text_for_both_modes_for_now`、`project_rules_keep_additional_roots_for_on_demand_discovery`、`code_session_project_rules_rejects_symlinked_agents_md`（含附加根不注入）、`shared_skeleton_keeps_mode_placeholder_rows_in_place`、`code_instructions_preserve_core_permissions_without_a_host_override`、`mode_execute_defers_to_read_only_turn_reminders`、`work_instructions_use_canonical_tools_without_hidden_bash_surface`、`work_instructions_include_browser_capability_section`。fork-guard 指纹层新增 10 条 T3（钉 CodeWhale 字符串，gitlink `f1eb10ef` 已含全部目标串）与 8 条 APP 指纹；来源的「Registry start preserves bounded fallback」needle Official 已有等价登记，未重复添加。不修改底座 gitlink 或底座行为。bundle 版本处置：instructions 四文件受 `BUNDLE_INSTRUCTIONS_HASH` 覆盖，`BUNDLE_VERSION` 哈希位随内容自动变化，已装机启动即整包刷新；`present_artifact_server.py` 与内置技能内容不参与哈希，但前者每次启动按 `write_if_changed` 内容比对重写（同 0.35 登记），后者随本次版本变化一并刷新，故不 bump 语义版本槽位（与来源 PR 及 mod.rs 版本登记惯例一致）。

## 2026-12-01 packaging and script changes (split out of #941)

#941 was a test-corpus port that also carried production-script changes. Those
changes are split into this PR so the script behavior can be reviewed on its
own; #941 keeps the corpus. Live stack topology: #963 (head
`sync/scripts-20261201`) is based on #940 (`sync/app-20261201`); #977 (head
`split/prod-realign-20261211`) is based on #963's branch `sync/scripts-20261201`;
and #941 (head `sync/tests-20261201`) is based on #977's branch
`split/prod-realign-20261211` — not stacked directly on this branch.

- `scripts/tauri/build.js`: the NSIS validated-staging gate skips
  `stage-runtime.ps1` and the runtime resource overlay on the `bundle:nsis`
  path. The gate is fail-closed — `assertValidatedNsisStaging` verifies the
  staged tree on disk (required paths, manifest schema 3, mapping coverage,
  staged file set, the staging config's hook reference and its null-only
  resource overrides) and build.js refuses instead of falling back to the
  legacy double-staging path. The staging-config suffix comparison is
  case-insensitive and separator-normalized.
- `scripts/tauri/codex-bridge.js`: the Windows child-process entrypoint patch
  uses a function replacer, so `$`-sequences in the replacement literal are
  inert.
- `scripts/audit-compat.mjs`: detection-semantics rewrite — a context walk that
  suppresses false positives inside custom-property values, plus a regression
  guard for that walk (a `--`-prefixed ident opens a custom property only at a
  declaration position, so a closed nested selector compound cannot mark the
  enclosing frame and a `{}` component block inside a custom-property value
  cannot re-open rule-list position). The same rewrite carries three smaller
  detection fixes: the stripper consumes an escaped `\X` as one token, the
  `url()` body no longer double-counts copied whitespace (line/excerpt
  attribution drifted for every later violation in the same file), and
  `layer(` inside an `@import`'s `supports(...)` condition is no longer
  flagged. The `@import` prelude reader is hand-rolled like the walk (the
  base regex scan there was already linear; the single-pass cursor trades a
  ~7x constant factor at the audited sizes — <25 ms measured — for the
  detection semantics and a never-exponential
  prelude), and the per-violation line lookup in `auditDistCss` is no longer
  quadratic. The sibling inset scan still ran on the raw code at this point
  (a `content:"…;inset:…"` string or a license comment could phantom-match);
  recorded as a follow-up and closed in the round-5 wave below by running
  that scan over the stripped copy (the stripper already preserves offsets
  1:1, so attribution is unchanged).
- `scripts/engine-startup-report.mjs`: ingests `engine_turn_started_timestamp`
  (`src-tauri/src/features/assistant/timing.rs`) and reports
  `ready_to_turn_started_ms` / `turn_started_to_first_output_ms`. Both stamps
  are `chrono::Utc::now()` in the same OS process, so `inverted > 0`
  indicates an ordering/attribution anomaly rather than two clocks
  disagreeing (a same-process wall-clock step backward such as an NTP
  correction can also invert a pair): the duration is clamped at 0 per
  sample and the anomaly stays visible through
  `ready_to_turn_started_inverted` / `turn_started_to_first_output_inverted`,
  the per-distribution `inverted_count`, and the `(n=…, inverted=…)` cell
  printed next to every P95 column (the `inverted=…` suffix prints only when
  the count is non-zero). The clamped samples still participate in their
  distributions, so the cells stay honest only together with the
  `inverted=` annotation; excluding inverted samples from the distributions
  is part of the recorded follow-up below.
- `scripts/validate-pet-assets.mjs`: keeps reading no environment variable
  (the pre-split #941 drafts had an ambient root override; it is not
  carried), and the asset root is derived from the script's own location
  because it is the release asset gate (`src-tauri/tauri.conf.json`
  `beforeBuildCommand` runs it with `--release`). The unregistered-atlas
  scan rejects symlinked entries (message paths separator-normalized) and
  compares the `.webp` extension case-insensitively.
- `src/shared/bridge-shared-helpers.js`: one `||` expression collapsed onto a
  single line with its `biome-ignore` comment moved — a behavior-neutral
  reformat required by the aux-isolation ruler pin in
  `tests/chat_send_session_contract.test.mjs` (stacked #941).
- `docs/engine-startup-observation.md` documents the two new columns.
- Behavior tests for the above ship in this PR:
  `tests/tauri_effective_config.test.js`,
  `tests/tauri_cross_build_gate.test.js`,
  `tests/nsis_resource_staging_contract.test.js`,
  `tests/compat_audit.test.mjs`,
  `tests/engine_startup_report.test.mjs`,
  `tests/pet_asset_validation_gate.test.mjs`.
- Round-5/round-6 review pins that belong to this PR:
  `tests/tauri_effective_config.test.js` pins the real `bundle:nsis` argv
  through the validated-staging detector together with its fail-open
  `endsWith` boundary (round-1 wording; superseded from round-4 — the match
  runs on the RESOLVED spec plus the identity loop, and suffix-matching
  non-canonical specs are refused, not failed open), both directions of the
  on-disk verification, and `--validate-only`'s exit code; `tests/nsis_resource_staging_contract.test.js`
  gains the statement-anchored `Assert-ChildPath` containment-guard pin (that
  test still stubs `stageRuntime`, so the gate itself stays unobservable there);
  `tests/pet_asset_validation_gate.test.mjs` pins the scan's missing-atlas leg
  as a fail-closed outcome fixture (in the current validator the per-id read
  loop refuses with ENOENT even if the scan's exact-set comparison were
  relaxed to a subset check, so the fixture pins the outcome, not the scan
  leg in isolation) and discloses the stray-`cover.webp` and non-`.webp`
  exemptions in its scope header; `tests/engine_startup_report.test.mjs` adds
  out-of-order fixtures pinning the `Math.max(0, …)` clamp on both turn_started
  pairs; `tests/compat_audit.test.mjs` carries the regression guard for the
  context walk (a closed nested selector compound must not suppress a sibling
  `@layer`).
- Recorded follow-up, not fixed here: `engine_turn_started_timestamp` is bound
  through `VecDeque::back_mut()` in
  `src-tauri/src/features/assistant/timing.rs`, so the report can only surface
  an attribution anomaly. Binding the stamp by the engine-echoed
  `submission_id` (epochs already cover reserved sends) would make the
  anomaly impossible for submitted turns instead of merely visible;
  `ActiveTurnTiming.turn_id` is host-minted and never echoed by the engine
  event, so it cannot serve as the binding key. The same follow-up should
  exclude inverted samples from the clamped distributions and may extend the
  clamp discipline to the pre-existing acquisition pairs (a negative
  `total_ms` still enters them un-clamped today). Two audit-compat polish
  items ride in the same follow-up bucket: build the per-file line index
  lazily on the first violation (it currently costs O(lines) even for clean
  stylesheets), and reuse that index on the JS-side `auditSource` push path
  (still per-violation `lineOfOffset`). Round-6 note: the adjacent
  suppression lookup inside `auditSource` WAS converted to the shared
  `indexedLineNumber` index in this PR (perf-only, behavior-identical —
  disclosed in the round-5 section's ride-along bullet, whose itemization
  round-6 completed); only the violation push
  path remains per-violation.
- `tests/pet_asset_validation_gate.test.mjs` stages a complete app root
  (`scripts/`, `src/features/pet/`, `src/assets/pet/`) in a temp directory and
  runs the staged copy. `PINVOU_CI_FIXTURE_ROOT` is test-only: it can redirect
  that base, it defaults to `os.tmpdir()` when unset, and no production script
  reads it. The stacked corpus PR #941 carries the variable only inside its
  pre-split seed copies of these fixtures (its `tests/helpers/fixture-scope.mjs`
  is a receipt/close-budget helper that deliberately reads no environment);
  the restack onto this branch supersedes those seed copies, and the
  shared-helper integration of the variable lands with #965.
- Two base contract tests pin `build.js` text, so their anchors move with the
  gate in this PR: `tests/windows_runtime_packaging_contract.test.js` (the
  dev-only ONNX staging arm, and the positive build/bundle arm which now pins
  the gate's hoisted detector result — the ternary
  `validatedNsisStaging ? describeWindowsRuntime() : stageWindowsRuntime()`
  reading the single `usesValidatedNsisStaging(args)` call — and) and
  `tests/windows_rust_toolchain_contract.test.js` (the toolchain-before-staging
  ordering anchor, and the Tauri-entry wrapper injection anchor which now pins
  `return runTauri(...)`). The stacked corpus PR carries the rest of
  `windows_runtime_packaging_contract.test.js`'s ported content;
  `windows_rust_toolchain_contract.test.js` is fully carried here
  (byte-identical on the stacked tree).
- Round-2 review hardening (same PR): `windowsBundleTargets` now consumes the
  full space-separated value run after `--bundles`/`-b` (the pinned CLI takes
  `[<BUNDLES>...]`, space or comma separated) and recognizes the `-b=` and
  attached-short spellings, so `--bundles nsis msi` can no longer read as
  nsis-only and walk through the target gate. `usesValidatedNsisStaging`
  refuses when the resolved bundle targets are not exactly nsis (the staging
  config's nulled resource mappings must never leak into another bundle) and
  `assertValidatedNsisStaging` refuses an empty staged inventory (stricter
  than the ps1 authority's mapping-coverage check); the detector JSDoc now
  maps the unnormalized dot/separator spellings to their real outcomes
  (dot segments that are the only deviation resolve canonical and apply the
  gate, other out-of-tail deviations resolve elsewhere and are refused,
  anchor-breaking spellings fail open). New pins:
  `tests/tauri_effective_config.test.js` covers the target refusals (combined
  comma and space spellings, non-nsis, and default config-driven targets),
  the `-b=`/attached nsis spellings keeping the skip path, and the empty
  inventory, `tests/codex_acp_windows_contract.test.js` pins the entrypoint
  patch's function-replacer shape,
  `tests/knowledge_host_packaging.test.mjs` pins the development-marker
  function-replacer shape, `tests/pet_asset_validation_gate.test.mjs` gains
  the release-mode placeholder fixture and the registry-injection replacer
  shape pin, and `tests/compat_audit.test.mjs` gains a wall-clock pin keeping
  the per-violation line lookup off the quadratic prefix scan.
  `scripts/tauri/knowledge-host.js` switches its development-marker injection
  to a function replacer. `unicorn/no-unsafe-string-replacement` (error level
  on `scripts/`) forces the function-or-inline-literal shape and forced the
  `codex-bridge.js` conversion; it does not check `$`-freeness, so the
  remaining constant string-replacer sites in `scripts/` are verified
  `$`-free by review, and the function shape keeps any future literal
  verbatim regardless.
- Test-file ride-alongs in this PR, beyond the functional pins above:
  `tests/tauri_cross_build_gate.test.js` and
  `tests/tauri_effective_config.test.js` carry a pure English→Chinese
  translation of pre-existing test names, comments and assertion messages
  (behavior-neutral; production-text anchors stay verbatim — the Chinese
  `预构建` error anchors included). The ported
  cross-build gate file also carries the corpus's CRLF normalization of the
  `build.js` source read (Windows `autocrlf` checkouts previously failed the
  `main()` entry-point anchor misleadingly) plus a `\r?\n`-tolerant
  `main()` extraction regex as belt-and-braces on top of the read-time
  normalization. The translation pass is partial
  by boundary: the newly added functional sections stay English, and
  finishing the sweep belongs to the corpus PR #941 (stacked above #977 in the
  topology described at the top of this section).
- `scripts/tauri/build.js` Chinese error strings disclosure: the wrapper's
  refusal checks emit three Chinese literals (referenced by symbol and
  content; line positions move with wrapper edits):
  - `configValueMissingError` returns `new Error("--config 缺少配置值")` for a
    configuration flag missing its value;
  - `collectBundleRun` throws `` new Error(`${flag} 缺少 bundle 类型`) `` when an
    empty value token appears inside a space-form bundle value run;
  - `windowsBundleTargets` throws `` new Error(`--bundles 值不包含任何 bundle 类型: ${explicit.join(", ")}`) ``
    when explicit bundle tokens filter down to zero valid bundle types.

Round-3 review wave (2026-12-09, same PR): a fresh 14-lane re-review found the
gate's refusal reachable only through the `bundle` subcommand, so a staging
config carried by `tauri build` (or `dev`, or no subcommand) walked the legacy
path, where the wrapper re-injects the runtime overlay ahead of the caller's
`--config` and the staging config's null overrides then delete the runtime's
resource mappings from the merged config — installers packaged silently
without the runtime, exactly the outcome the gate refuses. `npm run
build:nsis:stage` passes no staging config and `bundle:nsis` uses the `bundle`
door, so no documented flow changes. Fixes and additions:

- `usesValidatedNsisStaging` now performs the suffix match, the canonical-path
  check, and its refusals on every subcommand: a suffix-matching config on any
  door other than `bundle` + exactly-nsis + a verified staging is refused, and
  the canonical-path check fires regardless of subcommand. The detector JSDoc
  states the door contract.
- `tauriCommandIndex`'s value-flag skip (`TAURI_VALUE_FLAGS`: `--bundles`,
  `--config`, `--features`, `--target`, `-b`, `-c`, `-f` — so `--config build`
  can no longer shadow a real subcommand) is now disclosed here for the first
  time (it shipped with the split commit) and pinned directly in
  `tests/tauri_effective_config.test.js`.
- `extractBundlesNone` absorbs the attached-short `-bnone` spelling (its
  JSDoc's "mirror `windowsBundleTargets`" claim was false for that spelling —
  the wrapper read `-bnone` as a `none` target while the absorber left it for
  the CLI to reject) and the conflict scan covers `-bnone deb`;
  `windowsBundleTargets` refuses explicit value tokens that filter to nothing
  (`--bundles ,`, `-b=`) instead of resolving an empty target list.
- Pinned: the build/dev-door refusals (including nsis-targets-on-`build` and
  the subcommand-agnostic canonical check), the empty value-run refusals, the
  `-bnone` absorption and its continuation conflict, and the
  `tauriCommandIndex` value-shadow shapes.
- `tests/compat_audit.test.mjs` tightens the wall-clock pin bounds (inset
  lookup 2000→1000 ms, import-prelude 5000→2000 ms): the pass side keeps a
  14-100× margin while the reverted quadratic implementations (measured
  5.3-13.7 s and ~6.4 s) now fail by >3x on a fast CI host too.
- Comment precision: the hand-rolled-walk rationale now grounds the rejection
  of parser-based auditing on the never-throw requirement and byte-level
  independence (postcss in fact parses the four detection cases correctly);
  the walk's declaration-state field is renamed `nextIdentAtDeclStart` and the
  frame-state encoding documented; the fourth inverted-pair comment hedges
  like the other three; the knowledge-host pin comment no longer misattributes
  the `$`-hazard to the searched source.
- Documentation: the observation doc states that inversion depth is not
  retained on any output surface (only the clamped value and the flag) and
  that the `-` cell prints only when every row in the group is legacy; the
  detector JSDoc's prose outcome mapping (there is no literal table) is
  corrected as above. The pet-gate test header
  now also lists what lies beyond the gate's claim: WebP container semantics
  beyond header dimensions, extra `pet.json` keys, cross-wired registry
  loader paths, cover distinctness, and the Windows-side filesystem semantics
  of the symlink/case legs.
- Recorded follow-ups, not fixed here: cross-check the staged tree against
  the runtime descriptor's `stageId` (a re-stage with a different runtime lock
  between `build:nsis:stage` and `bundle:nsis` ships the old staged runtime
  while the descriptor describes the new one — the two validators never check
  each other, and the documented flow runs them adjacently); validate that
  each registry loader's import path points at its own pet's assets;
  `auditHtmlInlineScripts`' inline-script regex is quadratic on many
  `<script` prefixes without `>` (measured ~5.8 s on 140 KB of repeats;
  pre-existing, realistic dist HTML is small), and `suppressedLines` still
  does a per-marker prefix scan (same class as the disclosed JS push-path
  debt).

Round-4 review wave (2026-12-09, same PR): a fresh 16-lane re-review (rebased
onto the parent's round-7 wave, `c1f08d8e2`) found the gate's argv-side
matching bypassable by OS-equivalent spellings — the raw-string end-anchor
missed `nsis-stage/./tauri…`, in-tail `..`/`//` and trailing-`/` spellings
that the pinned CLI loads as the same file, and the attached-short `-c=v` /
`-cv` config spellings were invisible to `configSpecs` entirely — so a real
staging config silently degraded to the legacy double-staging path: the
re-injected overlay lands ahead of the caller's `--config` and the null
overrides delete the runtime's resource mappings (`mergeConfig` proven with
the repo's own `composeEffectiveConfig`), the exact silent-runtime-less
outcome the round-3 fix closed for the canonical spelling. Fixes and
additions:

- `usesValidatedNsisStaging` matches on the RESOLVED spec: `path.resolve`
  collapses dot segments, duplicate separators and trailing separators before
  the end-anchor comparison, so every lexical OS-equivalent spelling engages
  the gate and refuses on foreign doors. (Two alias classes still missed —
  symlinked parent segments and Win32 normalization names — closed in the
  round-5 wave below.) The JSDoc outcome map is rewritten accordingly.
- `configSpecs` recognizes the clap-legal attached-short config spellings
  (`-c=v`, `-cv`; probed on the pinned CLI: both reach the config reader) and
  refuses an empty `-c=` like a missing `--config` value, so the gate and the
  effective-config artifact see the same specs the CLI applies.
- `main()` runs the detector on every subcommand and platform instead of
  gating it behind `hasTauriBuildCommand && win32`: the door refusal is now
  the documented contract end to end (previously `dev`/`info` doors never
  reached the detector), and the ternary reads the single hoisted result.
- `TAURI_VALUE_FLAGS` gains the pinned CLI's remaining value-taking flags
  (`-t`, `-r`, `--runner`; `-t build bundle` previously mis-detected the
  subcommand index). The set is exported and pinned member-by-member —
  deleting any member previously passed the whole suite silently.
  Round-6 note: that first pin iterated the set itself, so deleting a
  member only shrank the loop; it was replaced by a hard-coded membership
  `deepEqual` (see the round-6 wave).
- The `--bundles none` conflict scan covers the attached-short real-type
  spellings (`-bmsi`, `-bnsis,deb`): unscanned, they sat next to the injected
  `--no-bundle`, where the CLI silently lets `--no-bundle` win and the
  requested bundles disappear at exit 0 (probed). Case variants stay behind —
  upstream rejects them loudly at arg-parse.
- `assertValidatedNsisStaging` constrains the staging config's key set to
  exactly what `stage-resources.ps1` writes (`bundle` → `resources` +
  `windows.nsis.installerHooks`): a tampered staging config could otherwise
  widen the merge (e.g. re-add `bundle.targets`) from inside the config the
  skip path trusts, past the argv-verified exactly-nsis gate. The staged-tree
  walk refuses symlinks — the ps1 stages via `robocopy /E`, which follows
  links rather than refusing them, so this walk is the only symlink refusal
  in the staging pipeline — and the verification JSDoc states the residual
  local-tamper TOCTOU window.
- `validate-pet-assets.mjs` extends the symlink discipline to the read legs:
  a registered `cover.webp`/`spritesheet.webp`/`pet.json` slot pointing
  outside the tree is refused by `lstat` before `readFile` follows it, and a
  symlinked asset ROOT is refused (the scan's refusal was one level deep).
  The registry-injection comment and its test pin now state the correct
  causality: `$'` corrupts the module loudly; `` $` `` is silent only while
  the import line is the file's first; `$&` slips inside the JSON string and
  corrupts the inlined manifest copy silently — the worse direction the old
  string replacer allowed. (Closed as of round 9: the injection replaces
  through a function, so `$`-sequences in the inlined manifest JSON are
  inert and none of the three legs can corrupt the inlined copy anymore;
  the causality above is the record of what the conversion eliminated.)
- Round-9 production change, recorded in place with the hazard it closes:
  the registry injection in `scripts/validate-pet-assets.mjs` replaces the
  import line through a function —
  `` () => `const manifest = ${JSON.stringify(manifest)};` `` — instead of a
  string replacement, so `$`-sequences in the inlined manifest JSON are
  inert: `$&`/`$$`/`` $` `` cannot corrupt the inlined copy any more than
  the loud `$'` leg can (the silent direction the string replacer above
  still allowed).
- Fingerprints: the registered script behaviors above now carry APP-side
  anchors in `scripts/fork-guard.sh` (14 needles across the gate, the
  parsers, the report clamp, the walk, the pet legs and the replacers) —
  previously `scripts/` had zero fingerprint coverage, so the guard was
  blind to exactly the behaviors this register documents.
- Pinned: the OS-equivalent spellings (gate applies on `bundle`, refuses on
  `build`), the attached `-c` forms, the empty `-c=`, the attached-short
  none-conflicts, every `TAURI_VALUE_FLAGS` member, the key-set refusals,
  the staged-tree symlink refusal, the symlinked registered slots and asset
  root, a `$`-bearing manifest description passing the gate (behavioral, on
  the staged copy), the `main()`-level exit-code propagation shim, the
  equal-timestamp non-inversion boundary, and all five P95 columns printing
  through `metricCell`. The cross-build `main()` refusal test now skips
  itself explicitly on a host that carries a real `nsis-stage` tree instead
  of trusting the documented host-state assumption.
- Also shipped in this wave (previously misfiled under the follow-ups
  bullet): the pet-gate suite now runs on the `windows-codex-runtime-test`
  CI leg (its symlink fixtures skip themselves on a runner without symlink
  privilege), closing the earlier red-nowhere gap for the `\\`→`/`
  separator normalization — the case-insensitive `.webp` compare is
  platform-independent and was already exercised on Linux; the
  spelling-completeness matrix in `tests/tauri_effective_config.test.js`
  nets every CLI-applied spelling of each wrapper-owned token to its owning
  scanner; the audit-compat attribution pins cover newline-carrying `url()`
  bodies and hex escapes.
- Recorded follow-ups, not fixed here: extract the hand-maintained argv
  spelling mirror (`tauriCommandIndex`/`configSpecs`/`windowsBundleTargets`/
  `extractBundlesNone`) into one classification pass (this PR's own history
  — space-form, `-bnone`, `-c=`, and in round-5 the combined-short groups —
  shows the drift cost); scope `tauriCommandIndex`'s value-flag mirror to
  build/bundle argv or extend it to the dev subcommand's value flags (it
  currently mirrors `tauri build --help` only, so a dev value flag whose
  value reads `build` mis-detects the subcommand); teach the four argv
  scanners to stop at a bare `--` separator; extract the on-disk
  staging verifier into `scripts/tauri/nsis-stage.js` (the staging path is
  currently encoded three times in build.js); a staging-config COPY carried
  at another path (or inline JSON with null-override content) still rides the
  legacy path by design (round-4 wording; since round-8 the AFTER-position
  inline-JSON shape refuses via the position-aware gate — the residual is
  the BEFORE position and a copy at another path) — the gate's contract is
  the staged file's identity, so this belongs with the recorded `stageId`
  cross-check above.
  `isAtRulePosition`'s backward whitespace walk was recorded as
  worst-case quadratic; measurement (round-5) shows it is amortized-linear
  (the walk stops at the previous non-space byte, and `@` is non-space —
  worst measured spike 39 ms at 4 MB), so it is not a debt.

Round-5 review wave (2026-12-09, same PR): a fresh 16-lane re-review on the
restacked tree (`f2959989a`) found the round-4 closure incomplete on two
spelling axes and the new pet gate's CI leg red on Windows. Every fix below
was probed personally before landing (live pinned-CLI argv probes, an
end-to-end symlinked-parent replay, and the Windows CI logs); the new pins
are RED against the pre-fix code and PASS on the fixed tree:

- `scripts/tauri/build.js` (alias spellings, probed end-to-end): a staging
  config reached through a symlinked parent segment (`alias → src-tauri`,
  spelled `-c alias/target/release/nsis-stage/tauri.nsis-stage.conf.json`)
  lexically missed the resolved-spec end-anchor while the CLI's file reads
  opened the real staging config — the gate silently returned false and the
  legacy path produced the installer without the runtime. The same class
  covers the Win32 normalization names (`trailing dot/space`, `::$DATA`,
  8.3 short names). The matcher now compares `fs.realpathSync.native()`
  identity for every spec whose basename resembles the staging config's
  (case-folded, `::$DATA`-stripped, trailing dots/spaces stripped): a spec
  that realpaths to the canonical config engages the gate on any spelling;
  an alias that realpaths elsewhere keeps riding the legacy path by design
  (the gate's contract stays the staged file's identity — the recorded
  copy-at-another-path follow-up is unchanged); a non-existent file stays
  false (the CLI cannot open it either). The round-4 JSDoc claim that the
  only fail-open shape is "a genuinely different file" was false for these
  classes and is rewritten. (Worded accurately as of round 6: the
  basename-resemblance pre-gate described here silently excluded a
  differently-named symlink AND the 8.3 filename aliases from the identity
  pass — both rode the legacy path while the CLI opened the real staging
  config; the round-6 wave below drops the pre-gate so the identity check
  runs on every existing spec.)
- `scripts/tauri/build.js` (combined-short groups, probed on the pinned
  CLI): clap merges boolean shorts with one value-taking short in a single
  token — `-dc x`, `-dcx`, `-dc=x` all feed `x` to `--config`, and `-db
  nsis`/`-dbnsis` feed `nsis` to `--bundles` — and none of the four argv
  scanners saw them, so a staging config carried as `-dc <path>` was
  invisible to the gate and door refusal alike (the same silent legacy
  degradation). A shared `shortGroupValue` expansion now feeds the group
  values into `configSpecs`, `windowsBundleTargets` and
  `extractBundlesNone` (a value short in the first position still owns the
  whole remainder; another value short before the scanned one suppresses
  the member, mirroring clap); the `--bundles none` conflict scan covers
  the group spellings next to the injected `--no-bundle`
  (`attachedOrGroupBundleValues` for the attached forms,
  `isSpaceFormGroupBundles` for the space forms); empty group values
  (`-dc=`, `-db=`) refuse like their standalone spellings, and the long
  `--config=` empty value refuses too (it used to push an invisible `""`
  spec).
- `scripts/validate-pet-assets.mjs` (the Windows CI red + hardening):
  the ENOENT/pet.json catch legs embedded Node's raw error, whose paths
  render with native separators on Windows — the gate's own CI leg failed
  on `langlang\spritesheet.webp` while the fixture pinned the
  forward-slash form (the round-2 fix normalized only the symlink
  messages). Both catch legs now normalize like their siblings. The
  registered-slot `lstat` legs additionally require a REGULAR file:
  `readFile` on a FIFO with no writer blocks forever and wedged the
  release build (probed). `webpDimensions` refuses a RIFF declared size
  larger than the actual file and requires a real `VP8 `/`VP8L` payload
  chunk before returning VP8X canvas dimensions (a header-valid stub with
  junk bytes once passed both modes, probed). The release-mode placeholder
  loop guards a non-array manifest (a scalar manifest crashed with a bare
  TypeError, discarding every accumulated error, probed), and unknown argv
  refuses with exit 2 instead of silently running normal mode (a typo'd
  `--Release` relay used to skip the placeholder and SHA legs at exit 0).
  The `$`-causality comment is corrected again (`` $` `` is silent only
  while the import line is first; `$$` corrupts silently too — probed).
- `scripts/engine-startup-report.mjs`: `optionalNumber` is strict (a
  finite JSON number or null). `Number(true)`/`Number([])` fabricated 1/0 ms
  samples from corrupt sidecar values (probed); corrupt stamps now degrade
  to legacy rows, the same fail-visible direction as the clamps.
- `scripts/audit-compat.mjs`: the inset scan runs over the stripped copy
  (closing a recorded follow-up) — a `content:"a;inset:0"` string, a
  license header quoting `;inset:`, and a `url( ;inset:0 )` body no longer
  phantom-match; attribution is unchanged by the 1:1 offset invariant.
  The residual false-negative classes on malformed input are documented
  in the scan rationale (an unterminated `(`/`[` component swallows the
  rest per CSS error recovery; a bare ident token ending right before `@`
  is not a rule start — `q@layer …`; neither shape is emitted by
  lightningcss). The `isAtRulePosition` "worst-case quadratic" record is
  downgraded: measurement shows the walk amortizes linear (39 ms at 4 MB).
- `scripts/tauri/build.js` comment corrections: the staged-tree walk's
  "the ps1 authority refuses reparse points" rationale was unsupported
  (the ps1 stages via `robocopy /E`, which follows links — the walk is the
  only link refusal), and the `-bnone deb` continuation comment claimed a
  multi-value upstream reading the pinned CLI does not have (probed:
  `bundle -bnsis msi` rejects the trailing token at arg-parse — the
  conflict throw is belt-and-braces over-refusal).
- `.github/workflows/pr-check.yml` comments corrected: the pet gate's
  Linux-unobservable legs are the `\\`→`/` message normalization and the
  unprivileged-symlink skip path (the symlink and case fixtures themselves
  run and pass on Linux).
- `docs/engine-startup-observation.md`: the `-` cell condition is
  restated (a row carrying `engine_turn_started_timestamp` but no first
  output is excluded from the second column without being legacy; a
  smaller `n=` is itself a signal).
- Pinned (all RED against the pre-fix tree): the combined-short matrix
  rows (config × 3 forms engaging the gate and refusing on `build`; bundle
  × 3 keeping the skip path; `-dbnsis,msi` refusing; `-dbnone`/`-db none`
  absorption; `-dbnsis`/`-db nsis` conflicts next to `--no-bundle`; empty
  `-dc=`/`--config=` refusals), the symlinked-parent alias (engages on
  `bundle`, refuses on `build`, engages through `-dc`, lexical control
  — skips itself without symlink privilege), the VP8X-only stub refusing
  in both modes, the RIFF declared-size refusal, the FIFO slot refusal
  (skips itself without `mkfifo`), the release-mode scalar-manifest
  report, the unknown-argv refusal, corrupt timestamps degrading to
  legacy rows, the inset stripped-copy suppressions, the widened
  unterminated-prelude wall-clock fixture (the 8k shape left the
  reverted implementation only ~3x over the bound — a faster CI host
  could absorb it; 24k fails it >10x), the widened multiline `url()`
  attribution fixture (a 2-space body could never cross the newline under
  the reverted padding; 48 does), the strengthened symlinked-pet.json pin
  (asserts the cross-check errors are absent, distinguishing the per-id
  lstat from the scan's identical message), the two short comma-list rows,
  and the `PINVOU_CI_FIXTURE_ROOT` base creation.
- This register now also carries the comment/test-only ride-alongs the PR
  body itemized without a register entry (the pinned-version reference
  bumps 2.12.4→2.12.6 / 2.10.4→2.10.6, the `parseArgs` anchor tightening,
  the cross-build shared `TEMP_ROOT` with `test.after` cleanup — a property
  CARRIED from the parent tip, not introduced here — the six
  `tauri_effective_config.test.js` harness adaptations (the
  default-architecture `buildArgs` fixture, the `stageRuntime` overlay-string
  stub, the `windowsDescriptorArgs` combined-order move, the `.then()`
  exit-code chains, the dev `noRuntime` hermeticity stubs whose disclosed
  side effect is dropping this file's only implicit pin of
  `stageWindowsRuntime`'s off-win32 null guard, and the conditional
  Windows-overlay validation block asserting the generated runtime manifest
  destinations incl. `runtime/7zip`), and the one production zh→en comment in
  `validate-pet-assets.mjs`) — behavior-neutral, listed so the register is
  the single complete source of truth. Round-6 completes the itemization
  with what round-5 missed: the `#665 TW4` comment reword (both sites, no
  issue reference), the `auditSource` suppression lookup's conversion to the
  shared `indexedLineNumber` binary-search index (production, perf-only,
  behavior-identical — the violation push path stays per-violation
  `lineOfOffset` per the recorded follow-up), the stack-wrapper
  injection-ordering pin in `tauri_effective_config.test.js`, and the
  `compat_audit.test.mjs` CRLF line-offset fixture with its `minify` helper.
- Recorded follow-ups, not fixed here: everything carried from round-4
  (the `stageId` cross-check; the copy-at-another-path and inline-JSON
  rides by design — since round-8 only the BEFORE position and a copy at
  another path, the AFTER position refuses; the `nsis-stage.js` extraction; the argv
  classification-pass extraction, now with the combined-short history as
  further drift evidence; `tauriCommandIndex` dev-flag scoping and `--`
  handling), plus: exclude inverted samples from the clamped distributions
  and extend the clamp discipline to the pre-existing acquisition pairs
  (`ready_to_first_output` and the send pairs still clamp silently without
  an inverted counter, so a decomposition sum mismatch cannot be
  attributed); gate the report's verdict-driving `total_ms` against
  negative/absurd producer values (a corrupted producer currently yields
  the healthiest verdict — probed); `auditHtmlInlineScripts`' quadratic
  inline-script regex and the `suppressedLines` per-marker scan (both
  pre-existing, measured, bounded).

Round-6 review wave (2026-12-10, same PR): a fresh 14-lane re-review on the
tree rebased onto the parent's current tip (`f3acdab56`) found one MAJOR
spelling hole left in the gate's identity pass, one HIGH extraction gap, the
pet gate's own new Windows CI leg red, one mutant-insensitive fingerprint,
and an incompletely itemized register. Fixes (every behavior fix probed
against the pinned CLI or a live fixture; the new pins are RED against the
pre-fix code):

- `scripts/tauri/build.js` (MAJOR, probed end-to-end): the alias-spelling
  identity pass was pre-gated on exact basename resemblance, so a
  DIFFERENTLY-NAMED symlink to the canonical staging config (reproduced:
  `stage.json` → the staging config made the gate return false while the CLI
  opened the real config; with no `-b` the default targets `[msi, nsis]`
  shipped an MSI without the runtime) and the Win32 8.3 filename aliases
  (`TAURIN~1.JSON` — the runner's own `RUNNER~1` shows the class is live)
  never reached the realpath comparison and silently rode the legacy path.
  The pre-gate is gone: the `fs.realpathSync.native()` identity check now
  runs on EVERY existing spec, so identity — not name — decides; a spec
  that realpaths elsewhere (a copy under another name) or that does not
  exist still rides the legacy path by design, and the suffix-anchored
  spellings behave exactly as before. The JSDoc's "8.3 short names are
  closed" claim is now true.
- `scripts/tauri/build.js` (HIGH, probed on the pinned CLI): `-t <triple>`,
  `-t=<triple>` and the attached `-t<triple>` are legal and applied by the
  CLI, but `targetTriple` read only `--target`/`--target=` — a `-t` cross
  build returned null, `crossBuildViolations` let it through, and the
  package shipped with host-architecture overlays and sidecars (the silent
  wrong-package direction the gate exists to prevent). `targetTriple` now
  reads all five spellings, and the empty `-t=`/`-t`-without-value throw
  like their long forms.
- `scripts/tauri/build.js` (probed): `-dc=`/`-db=` with a FOLLOWING token no
  longer consume it — the CLI strips the `=` and fails on the empty value,
  never applying the next token (`bundle -dc= x` dies on the empty config
  value), so the scanners refuse the attached-empty value instead of
  verifying a config the CLI never loads (`-dc x`/`-dcx`/`-dc=x` unchanged).
  The `-c=`/`-dc=` comment verdicts now name the real CLI stage (config
  read, not the "a value is required" arg-parse error), the
  `CLI_BUNDLE_TYPES` JSDoc states the set is a deliberate platform-gated
  SUPERSET (probed: `-b dmg`/`-b all` fail arg-parse on Linux; only
  `updater` applies everywhere; over-matching in the none-conflict scan
  only refuses argv the CLI rejects anyway), and the `-bnone deb`
  continuation comment quotes the real probed verdict (value validation
  "invalid value 'none'" precedes positional detection).
- `tests/pet_asset_validation_gate.test.mjs` (the PR's own Windows CI red):
  the FIFO fixture probed mkfifo AVAILABILITY, but Git-for-Windows runners
  ship an mkfifo whose FIFO is not Node-visible — the creation "succeeded",
  the gate rightly reported ENOENT, and the leg failed. The fixture now
  probes EFFECTIVITY (stage a probe FIFO, require `lstat(...).isFIFO()`,
  skip loudly when it is not one), and `linkOrSkip` returns after the skip
  instead of throwing (the throw rendered the skip as a diagnostic failure
  line). The suite also gained an npm script (`test:pet-asset-gate`) so the
  Windows CI step uses the sibling `npm --prefix` pattern, and the gate's
  three global catch legs (`cannot read manifest`, `cannot load registry`,
  `cannot scan pet assets`) now normalize separators like every per-pet
  message, with the three identical symlink-refusal strings consolidated
  into one `symlinkRefusal` helper.
- Pins: the differently-named-symlink alias rows (engage on `bundle`, refuse
  on `build` — RED against the basename pre-gate), the `-t` extraction rows
  (space/attached/`=` forms, last-wins across long+short, the missing-value
  and empty-`-t=` refusals, the loongarch64 mapping row), the hard-coded
  `TAURI_VALUE_FLAGS` membership pin (the per-member loop iterated the set
  itself, so deleting `-t`/`--config` passed the whole suite silently —
  mutation-proven), the `-dc=`/`-db=` attached-empty-with-next-token
  refusals, and the FIFO effectivity probe.
- Fingerprints: 3 new APP anchors pin the `-t` attached-short arm, the
  attached-empty group return, and the shared symlink-refusal helper; the
  inset-scan anchor is repinned from the shared `const scan = …` declaration
  (which pre-existed at base and survived a behavior revert) to the unique
  `exec(scan)` behavior line — 99 anchors total.
- Recorded follow-ups added, not fixed here: a per-file sha256 in the
  staging manifest would close the content-swap window the name-set
  verification cannot see (fold into the recorded `stageId` cross-check);
  strict-parse the report's `user_start` timestamp like the three startup
  stamps (a corrupt `true` currently fabricates a plausible sample; closed
  in the round-8 wave below); hard-code the unbounded number flags' range
  tails in the `parseArgs` message anchors (substring anchors currently
  admit a finite-max mutant; closed in the round-8 wave below).

## Round-7 review wave (2026-12-11)

A fresh 14-lane review on the tree re-planted onto the parent's round-10 tip
(`4fca8ae85`) reproduced one P0 and one MAJOR scanner hole plus a set of edge
classes; every fix below landed with its own pin (mutation-checked where
noted), and the first bullet supersedes the round-6 verification narrative
about the Windows CI leg:

- `.github/workflows/pr-check.yml` (P0, record correction): the round-6 CI
  commits spelled the app directory `pinvu3-app` (missing the `o`) on 9
  lines — the self-heal step, the pet-gate step, the post-runtime
  diagnostic, and a no-op-looking rewrite of the ACP smoke line. The real
  directory is `pinvou3-app`, so `git checkout -- pinvu3-app` exited 1 on
  every run (a pathspec error even on a pristine tree), the pet-gate and
  ACP steps pointed at a nonexistent directory, and every `Test-Path`
  diagnostic was born typo'd and printed False on every run. The
  "intermittent Windows npm ENOENT" that started the round-6
  vanishing-files investigation was this typo: the first misspelled commit
  landed one commit before the run its successor cites, and the sibling
  invocations that "read it fine" were the correctly spelled ones. The
  host-side deleter and runner-image theories, the pre/post bisect, and
  the "#940 owes the fix" hand-off are invalidated by this — the claimed
  "pre-runtime diagnostic reports both paths True" cannot have come from
  any run of these commits. The self-heal and diagnostic steps are removed
  (their premise is gone), the ACP smoke line is restored, and the pet
  gate runs through the sibling `npm --prefix` pattern (which also makes
  the round-5 bullet above true). #940 owes no fix for this.
- `scripts/tauri/build.js` (MAJOR, probed on the pinned CLI):
  `targetTriple` missed the combined-short group spellings (`-dt X`,
  `-dtX`, `-dt=X`) — round 6 closed the bare short forms and stopped
  there, while `configSpecs`/`windowsBundleTargets`/`extractBundlesNone`
  all carry the group expansion. A `-dt <triple>` cross build returned
  null and shipped host-architecture overlays and sidecars with a
  cross-arch main binary — the same wrong-package direction. The group arm
  now reads all three forms (an attached-empty `-dt=` refuses like `-t=`
  and never consumes the next token), with last-wins, loongarch64 and
  `-bt` suppression rows. Mutation-checked: the new rows are RED against
  the round-6 shape.
- `scripts/tauri/build.js`: all four argv scanners (`tauriCommandIndex`,
  `configSpecs`, `windowsBundleTargets`, `targetTriple`) stop at a bare
  `--` and `extractBundlesNone` switches to pass-through there (it builds
  the argv the CLI receives). Post-`--` tokens are positionals upstream,
  so `bundle -- --config <staging> --bundles nsis` used to engage the gate
  on a merged config that carries no staging overrides — installers
  without the runtime. Refusing to see post-`--` flags is the safe
  direction on every door; this closes the bare-`--` follow-up recorded
  under round-4. Mutation-checked.
- `scripts/tauri/build.js`: `windowsBundleTargets` no longer refuses a
  dangling `--bundles`/`-b` at end-of-argv — `[<BUNDLES>...]` is a
  multi-value option upstream and a zero-value request proceeds with the
  default targets (probed); an explicit empty-string token stays refused.
  The old refusal pins are inverted to pin the CLI-accurate verdict.
- `scripts/tauri/build.js`: dev detection is value-aware —
  `args.includes("dev")` (any flag VALUE spelled `dev`) became a
  `tauriSubcommand` scan that skips value-taking-flag values, skips flag
  tokens and stops at `--`; `tauriPhase` reads the same scan, so
  `tauri -v dev` no longer logs `phase=command`.
- `scripts/validate-pet-assets.mjs`: the release placeholder loop also
  guards null (non-object) array elements (a `[null]` manifest still
  crashed with the bare TypeError the round-5 comment claims was fixed);
  the WebP chunk walk stays inside the DECLARED RIFF container (a
  VP8X-only declared region followed by a trailing fake VP8L used to
  return the fake chunk's dimensions — a header-valid junk file could pass
  the cover leg outright; the fixtures' `vp8xWebp` builder was itself
  under-declaring by the 4-byte WEBP marker, which the old walk masked);
  the unregistered-atlas scan flags non-regular entries (a stray FIFO
  named `*.webp` was silently invisible while the slot legs refuse the
  same entry type); the manifest and registry reads refuse symlinks
  through the shared helper; and a registry without a `PET_LOADERS`
  export reports a formatted refusal instead of a bare TypeError.
- `scripts/audit-compat.mjs`: `completesAtKeyword` accepts the anonymous
  statement `@layer;` (valid CSS per css-cascade-5; the base scan flagged
  it) — a directly-attached `;` is a token boundary while identifier
  characters still extend the keyword. The walk's rationale comment
  records the two conservative malformed-input divergences (a bare `{}`
  component block in a plain declaration value re-opening rule-list
  position; mismatched closers popping arbitrary frames) alongside the
  documented false-negative direction — both fire in the base scan too,
  so neither is a regression.
- Pins: the runTauri exit-code propagation is pinned by value (both fake
  children emitted `exit(0, null)`, so a constant-0 mutant passed the
  whole suite silently while `main()` writes exactly that resolved value
  to `process.exitCode`); the remaining three `linkOrSkip` call sites now
  return after the skip (an unprivileged host used to render
  `not ok … # SKIP` with a green exit, masking real regressions in those
  legs; round-8 census correction: the suite has SEVEN `linkOrSkip` call
  sites in total — one fixed in round 6, these three in round 7, and the
  other three already returned); the pet suite gains a skip-tally guard
  (round-8 bound correction: nine legitimately skippable sites — seven
  symlink `linkOrSkip` legs plus two mkfifo probes; growth past that is
  red, not green-but-hollow); the
  cross-build host-state `t.skip` returns instead of running on; the
  conditional runtime/7zip block and the staged-symlink mutation skip
  loudly (the latter via a privilege probe) instead of silently not
  running or false-failing on unprivileged hosts; a win32-gated probe
  pins `fs.realpathSync.native`'s Win32 normalization classes (8.3 short
  name, trailing dot, `::$DATA`) that the realpath identity closure stands
  on; the windows-runtime step anchor is `$`-anchored
  (`test:windows-runtime-manifest` shared the prefix); the
  nested-compound guard pins the `@layer` violation kind; and the vacuous
  `engineTurnStarted` sample assertion (a field production never emits)
  is dropped.
- Corrections in place: the round-1 ternary wording now names the hoisted
  form it actually pins; the round-4 `TAURI_VALUE_FLAGS` pin bullet notes
  the round-6 hard-coded replacement superseded the iterating loop; the
  round-1 pointer to the suppression-lookup disclosure now names the
  round-5 ride-along bullet; the `knip.json` `ignoreBinaries: ["mkfifo"]`
  ride-along (the pet fixture spawns mkfifo, and knip parses entry sources
  for spawned binaries) is itemized here for the first time; and the
  round-5 anchor batch is now counted (8 needles — 74 base + 14 + 8 + 3 =
  99 before this wave).
- Fingerprints: 14 new APP anchors pin the `--` stops, the bundles value
  run, the attached-short none absorption and config spellings, the target
  group arm, the dev scan, the WebP declared-container clamp, the
  non-regular scan leg, the manifest lstat, the loader-map guard, the
  `[null]` guard, the anonymous-`@layer` acceptance and the inverted cell;
  the walk anchor is repinned from the shared `nextIdentAtDeclStart`
  variable (13 matches — a partial revert of one registered walk behavior
  kept it green) to the unique declaration-classification decision line,
  and the space-form group-conflict anchor is repinned to its call site
  (the bare call name matched its own dead declaration) — 113 anchors on
  this wave's tree; the APP layer counts 115 with the parent's
  relaxed-schema pair (round-11 of #940, advanced through this rebase).
- Recorded follow-ups added, not fixed here:
  `assertValidatedNsisStaging` validates manifest/config self-consistency
  only, never against the base config — a crafted pair that consistently
  lies about a nulled source key passes verification and silently drops
  that resource from the merge (a distinct vector from the recorded
  per-file sha256; same local-tamper trust family, fold together).

## Round-8 review wave (2026-12-12)

A fresh 18-lane review on the tree planted at the parent's round-11 tip
(`f843385189`). All fixes below were probed against the pinned CLI 2.12.6
or live fixtures before landing; the new pins are RED against the pre-fix
code (mutation-checked) and PASS on the fixed tree.

- `scripts/tauri/build.js` (P2, probed end to end): a second `--config`
  spec merging AFTER the staging config neutralized the gate — an inline
  JSON `{"bundle":{"windows":{"nsis":{"installerHooks":null}}}}` (schema-
  valid after the merge) passed next to the staging config engaged the
  skip path while the last-wins merge deleted the hooks key: makensis ran
  hookless, the staged resources were never embedded, exit 0. The refusal
  is position-aware by design: the wrapper's own platform config merges
  BEFORE the caller's staging config on the real `bundle:nsis` flow, and a
  spec merging before cannot neutralize (every staging key wins the
  last-wins merge), so only non-matching specs after the LAST staging
  match are refused; duplicate spellings of the staging config itself are
  idempotent and stay allowed.
- `scripts/tauri/build.js` (P2, probed): `TAURI_VALUE_FLAGS` mirrored only
  `tauri build --help` — the dev-only value flags
  (`--additional-watch-folders`, `--port`) were missing, so a dev folder
  named `build` flipped a dev run into the build branch (probed: `dev
  --additional-watch-folders build` passes CLI arg-parse and the wrapper
  read `build` as the subcommand; a staging config carried the same way
  engaged the skip path on a dev run). The set now covers all three
  subcommand helps, and a new differential test
  (`tests/tauri_cli_flag_differential.test.js`) pins both classification
  tables against the installed CLI's own `--help` output at CI time.
- `scripts/tauri/build.js` (probed on the pinned CLI): the group space
  form is the same multi-value option upstream (`build -db nsis msi` dies
  on 'msi' as the SECOND bundles value), but the scanner read only the
  first value — the round-2 space-form hole reborn in group form, walking
  the exactly-nsis gate on an nsis+msi request on Windows. The group form
  now consumes the run like the bare flag, a valueless group (dangling
  `-db`, `-db -c x`) resolves the default targets like the bare dangling
  flag, and `-d=c` (`=` behind boolean shorts, CLI-rejected) passes
  through unclassified. An empty token anywhere in a multi-value run is
  refused, not only in the immediate-next position.
- `scripts/tauri/build.js` (probed): `-`-leading tokens can never be flag
  values upstream (`build --target -d` → "a value is required"), so the
  config and target scanners refuse them instead of classifying a
  flag-looking token as a value; a repeated `--target` is refused — the
  pinned CLI is single-valued there ("cannot be used multiple times",
  unlike cargo's own `--target`) and the old last-wins extraction silently
  rewrote that verdict. Subcommand scans skip a combined-short group's
  space-form value (`tauriSubcommand(["-dc","dev","build"])` returned
  "dev"; upstream applies "dev" as the config value).
- `scripts/tauri/build.js`: hard links are path-invisible to realpath, so
  a hard link to the canonical staging config rode the legacy path while
  the CLI opened the same inode — the silent runtime-less direction. The
  identity pass gained an inode comparison (nonzero inodes, equal device
  ids) beside the realpath pass, and the staged-tree walk refuses
  non-regular entries (a name-consistent FIFO used to pass and would have
  wedged makensis `File /a /r` forever). The copy-case and realpath-cost
  JSDoc claims that the round-8 audit falsified are rewritten.
- `scripts/engine-startup-report.mjs`: `user_start` is strict-parsed like
  the three engine stamps (a corrupt `true` used to fabricate a 1 ms
  sample through Number-coercion).
- `tests/pet_asset_validation_gate.test.mjs` (round-8 audit): the
  skip-tally guard allowed five skips while its own comment counted seven
  symlink legs — the real census is nine skippable sites (seven symlink
  `linkOrSkip` legs + two mkfifo probes), and the bound now matches it
  (the old bound false-red a symlink-unprivileged runner).
- `tests/compat_audit.test.mjs`: the inset wall-clock fixture resized
  32k → 100k violations — the reverted scan measured only ~3.4x over the
  1000 ms bound at 32k on the round-8 host; at 100k it fails by >10x while
  the pass side stays in the tens of milliseconds.
- `scripts/audit-compat.mjs` (comment-only): the residual-divergence note
  now enumerates the round-8 malformed-only false-positive shapes (a
  `--x:{…}` block inside an at-rule grouping frame or at the stylesheet
  top level; an escape-led `\--x:{…}` custom property) — all
  conservative-direction and unreachable from lightningcss output.
  Round-9 recording adds two clause-side residuals here in the register
  (doc-only recording — the script's residual-divergence comment is not
  edited), both not previously listed: the pre-existing clause regex cannot see `)layer(`
  when the token before the clause is a media query's closing paren rather
  than the URL (`@import url(a) screen and (min-width:1px)layer(nav);`
  scans clean — the URL peel leaves the media query's own parentheses in
  the remainder, and the regex requires whitespace or line start before
  `layer`), unreachable from the audited producer because lightningcss at
  the safari14 floor rejects media-query layered imports outright; and the
  malformed-only boundary `x{}@layer(...)` — the token-boundary legs
  (`{`, and the round-7 `;`) do not extend to a directly-attached `(`, the
  shape is invalid CSS grammar (the layer function exists only as an
  `@import` clause form), and the direction is the usual conservative
  false negative.
- Pins: the group space-run refusal (RED against the first-value scanner),
  the valueless-group default-target rows, mid-run empty refusals, the
  `-`-leading value refusals (config long/short/group, target long/short/
  group), the `-d=c` no-spec row, the repeated-`--target` refusal matrix
  (inverting the false last-wins rows), the dev-flag subcommand rows, the
  group-value subcommand rows, the multi-config refusal (after-position,
  both inline-JSON and file shapes) with the before-position boundary row
  and the duplicate-staging allowed row, the hard-link engagement rows,
  the FIFO and symlink walk-refusal message pins (effectivity-probed), the
  full-tail parseArgs anchors plus the no-upper-bound row, the corrupt
  `user_start` legacy-row fixture, and the enlarged inset wall-clock
  fixture. The comment-accuracy sweep corrected the copy-case justification
  ("the CLI opens the copy"), the hard-link rationale, the "Complete set"
  flag comment, the mid-run empty-token comment, and the realpath-cost
  arithmetic, and restored the module.exports order the round-6 commits
  had re-sorted (behavior-neutral noise).

### CLI bump re-validation runbook

The pins prove wrapper/CLI parity only at authoring time. When
`@tauri-apps/cli` moves (the dependency is pinned `^2.12.6`, so bumps
arrive via routine lockfile refresh), re-validate in this order:

1. `node --test tests/tauri_cli_flag_differential.test.js` — the
   differential pin parses the new CLI's own help output and fails on any
   value-flag drift; update `TAURI_VALUE_FLAGS`/`SHORT_VALUE_CHARS` and
   the membership pin together with it.
2. Re-probe the spelling matrices against the new CLI and update the rows
   (config × long/short/attached/`=`/group; bundle × same + none-family +
   multi-value run; target × same + repeats; dangling values; bare `--`).
   A grammar change makes rows silently wrong, not red — this step has no
   automated net.
3. Re-check the verdict-stage comments quoting CLI error strings (config
   read vs arg-parse stage, `invalid value` wordings) — they drift with
   the CLI's internal failure ordering.
4. Re-probe the door/merge semantics the gate leans on: config merge
   order (last wins), inline JSON acceptance, optional-multi `-b`/`-f`
   shapes, post-`--` positional rules.
5. `./scripts/fork-guard.sh --fast` pins build.js text, not the CLI — no
   CLI-coupled churn there, but run it after any build.js edit.

Recorded follow-ups added in this wave, not fixed here: extend the
content-based classification idea (checking the merged effective config
via `composeEffectiveConfig` instead of mirroring argv) from an
extraction follow-up to the target design — it would make the gate
spelling-agnostic by construction and delete the mirror's load-bearing
role; fold the register's sha256/`stageId`/consistently-lying-pair trust
family into it. The Windows identity classes (drive-letter case, `\\?\`
prefix forms) are handled at the code level — drive-letter case folds
through `samePath`'s win32 case-folding and the `\\?\` prefix forms
collapse in the realpath equality leg — but unlike the
8.3/trailing-dot/`::$DATA` classes they carry no dedicated win32-gated
probe, so they remain probe-level residuals only. Recorded residual, kept
intentionally: `usesValidatedNsisStaging` munges backslashes to forward
slashes before `path.resolve` on every platform, and on POSIX a literal
backslash is a legal filename character, so a locally crafted
backslash-named config could engage the gate on a different file than the
CLI opens. The munge stays: win32 is the deployment target where it is
correct, the shape requires deliberately crafted local filenames, and it
sits inside the gate's documented local-tamper model (the same trust family
as the recorded verification TOCTOU window and the sha256/`stageId`
follow-ups).

## Round-9 review wave (2026-12-12)

A brand-new from-scratch review (20 independent lanes) confirmed the
round-8 tree sound (no P0, no functional P1) and this wave lands the
findings worth fixing. Production behavior changes, each with its
behavior tests landed in the same PR:

- `scripts/tauri/build.js` — the dev positional boundary (round-9 P2,
  probed on the pinned CLI 2.12.6): clap's `dev` streams every token
  after its first bare positional to the runner (`tauri dev build -c x`
  runs dev with `-c` streamed, unvalidated), so a bare `build`/`bundle`
  spelled after `dev` is a runner argument, never the subcommand. The
  command index now reads the subcommand slot only
  (`tauriSubcommandIndex`), the value scanners bound their loops at
  dev's runner region (`tauriDevArgsStart` + `tauriScanLimit`, with the
  bundles/features inline-value family `bundlesFeaturesInlineValues`
  consuming the greedy multi-value runs), dev overlays inject at the
  subcommand slot inside dev's own flag region, and a `dev` spelled
  after `--` injects nothing. This closes the false-red staging-gate
  refusals on legal dev argv (`dev --no-watch build -c <staging config>`
  refused while upstream ran plain dev), the build-preparation misfire
  behind `npm run dev -- build`, and the runner-arg overlay splice. The
  door contract is unchanged: a staging config in dev's own flag region
  still refuses, now naming the real subcommand. Also: the
  none-continuation conflict scan splits comma segments and counts a
  repeated `none` (`--bundles none deb,rpm`, `--bundles none none` —
  previously the wrapper absorbed only `none` and lost the upstream
  arg-parse error that names `--bundles`), and three comment-accuracy
  corrections (the lone `-` config value fails at the config read, not
  arg-parse; the Linux `-b` arg-parse set includes `nsis`; the `-dt=`
  empty-value failure stage recorded as probed).
- `scripts/engine-startup-report.mjs` — the strict-number migration now
  covers `total_ms` and the stage values (a corrupted sidecar can no
  longer fabricate a 1 ms acquisition sample from `true` or merge a
  garbage stage as 0; a corrupt stage omits its key so the stage's own
  distribution count shrinks — fail-visible, like the legacy pairs), and
  the CLI entry guards `argv[1]` like `audit-compat.mjs`.
- `scripts/validate-pet-assets.mjs` — the unregistered-atlas scan
  refuses a directory named `*.webp` (it used to recurse through while a
  same-named FIFO was refused), `webpDimensions` cross-checks an
  extended-format VP8X canvas against the real image chunk's dimensions
  (renderers honor the canvas, so a crafted canvas≠payload cover passed
  the exact-size check; the real assets have canvas == payload, probed),
  and the symlink refusal prints an absolute separator-normalized path
  when the target escapes the asset tree (inside-tree shapes unchanged).
- `scripts/tauri/codex-bridge.js` — the exported `validateNodeRuntime`
  gives its `spawn` option the sibling's default, so a no-options call
  no longer crashes on `spawn` being undefined.
- `.github/workflows/pr-check.yml` — the pet-gate explanatory comment
  moved above the step it describes (no step or filter line changed).
- Tests: 18 dev-boundary rows in `tests/tauri_effective_config.test.js`
  (all RED against the scan-anywhere and unbounded-limit mutants), the
  manifest-side installer-hooks leg, the mapping-inventory consistency
  leg, and the upper-case suffix-decoy engagement row (each RED-checked
  against its own mutant); five comma/repeated continuation rows in
  `tests/tauri_bundles_none.test.js`; the else-arm, NSIS root-literal,
  codex-acp anchoring, short-membership and real-skip pins (each
  RED-checked); corrupt `total_ms`/stage rows; the webp-named-directory
  and canvas-mismatch fixture rows.
- `scripts/fork-guard.sh` — the register now floors its own fingerprint
  count (CI runs the repo's own copy; without a total floor, mass anchor
  deletion stayed green), malformed entries with an empty pattern fail
  loudly with their line number instead of `grep -qF ""` matching every
  file, a missing anchor file reports distinct from a vanished pattern,
  and five anchors pin the round-9 helpers plus the pet registry
  function replacer. The "Audit accepts the anonymous layer statement"
  description was renamed to "reports" (the statement is flagged; the
  pattern is byte-identical).
- Docs corrections recorded above in place: the registry replacer
  production bullet and closed-hazard tense, the two round-6 follow-ups
  annotated as closed in round 8, the probe-level-only wording for the
  Windows identity classes, the two audit clause-side residual shapes,
  and the POSIX backslash-spec recorded residual.

Recorded in this wave, binding as the next stacked change rather than an
open follow-up: the content-based redesign — wrapper-owned staging
injection (append the staging config last in `prepareTauriArgs`),
`assertStagedRuntimeSurvivesMerge` over the composed effective config at
the existing `composeEffectiveConfig` seam, and a single
`classifyTauriArgs` pass for the three residual scanners — promoted from
the extraction follow-up above to the committed direction; the round-9
boundary model keeps the mirror faithful until it lands, and the
differential pin keeps it honest at CLI bumps.

## Round-10 review wave (2026-12-12)

A brand-new from-scratch review (24 independent lanes, no prior-round hints)
ran on the branch re-planted onto the parent's round-12 tip (`f3462230c`).
Verdict: no P0, no current-code functional P1; scope-clean (all 115 hunks
disclosed or mechanical support); two reproduced P2 code fixes and a set of
narrow coverage/hardening gaps. Every fix below was probed before landing
(the pinned CLI 2.12.6 for the argv semantics, live repro harnesses for the
crash class), and the new pins are RED against the pre-fix code except where
noted as mutant-survivability nets.

- `scripts/tauri/build.js` (P2, probed end to end): the dev runner boundary
  consumed a value RUN after the inline-value spellings too (`--bundles=x`,
  `--features=x`, the attached shorts `-bx`), but the pinned CLI ends those
  spellings at their own token — `bundle --bundles=nsis msi` and `bundle
  -bnsis msi` both die on "unexpected argument 'msi'" while `-db nsis msi`
  and `--bundles nsis msi` read `msi` as a SECOND value (probed round 10).
  So `dev --features=x build -c <staging>` — which upstream runs as plain
  dev with `-c` streamed to the runner — false-red'd the staging door
  refusal, reintroducing the round-9 false-red class in the `=` spelling
  family. `bundlesFeaturesInlineValues` now returns a three-way spelling
  class (0 = bare flag with a following run, 1 = inline value that ENDS
  there, 2 = group-space form whose run continues), the boundary skips the
  run only for 0/2, and a dangling group takes zero values. The exported
  `TAURI_SPACE_RUN_FLAGS` table names the run-carrying family for the
  differential test's new arity pin.
- `scripts/tauri/build.js` (minor): the six NSIS required-path presence
  checks use `lstat` — a symlinked required path passed the `stat` probe
  while the reads below went outside the staging tree (the same discipline
  the staged-tree walk and the pet gate enforce); the four `--config`
  missing-value refusals share one `configValueMissingError` builder so the
  wording cannot drift; the `bundlesNonePlan` conflict-scan block is
  re-indented (was uniformly over-indented by 2, a round-9 extraction
  artifact); the `tauriDevArgsStart`/`tauriScanLimit` JSDocs now state the
  probed truth for `build` (flags are parsed even after bare runner
  positionals — `build foo -c x` applies the config — so the unbounded scan
  is verdict-consistent) instead of the old "bundle takes no positionals"
  claim that was false for `build`.
- `scripts/validate-pet-assets.mjs` (P2): a manifest element whose `id` is
  missing or non-string crashed the per-id legs on
  `path.join(assetRoot, undefined, …)` with a bare TypeError that discarded
  the accumulated report — the same crash class the non-array and `[null]`
  guards close; only a checked non-empty string joins the id list now. An
  id is also constrained to a plain directory name (no path separators or
  dot segments) and the per-id legs skip such an id, so a crafted
  `../..` never makes them lstat, read or hash anything outside the asset
  tree. `checkedImageDimensions` compares a present VP8X canvas against the
  decoded payload width and height unconditionally and refuses any mismatch.
- `scripts/engine-startup-report.mjs` (minor): `optionalNumber` rejects
  negative values (a hand-edited negative `total_ms` biased the verdict
  toward "no issue" — probed); sidecars are read through a bounded worker pool
  (default concurrency 8) rather than an unbounded `Promise.all`; a sidecar
  larger than the 32 MiB `SIDECAR_READ_CAP` window is read as only its last
  ≤32 MiB with a stderr notice, dropping bytes through the first LF in that
  window so a partial first line (and split UTF-8 bytes) never reach
  `JSON.parse` (the Rust timeline reader in `timing.rs` `read_timeline`
  rejects `> 32 MiB` sidecars with `InvalidData` instead; this diagnostic
  keeps the newest turns for incident triage rather than reading the oldest
  prefix). A symlinked session directory announces its skip instead of
  silently skewing the sample counts.
- `scripts/fork-guard.sh` (P2): a `bash -n` self-check refuses a corrupted
  registration array before any layer runs — a quoting error used to abort
  bash mid-script with exit 0 on the reproduced shape, handing CI a
  zero-check green — and a literal block check verifies that self-check block
  stays top-level and unwrapped (an `if false; then … fi` wrapper cannot leave
  it green). The per-entry guard refuses whitespace-only patterns
  (a non-empty pattern of spaces matches any line containing a space) and
  falls back to the description field when locating a malformed entry's
  line (escaped entries store `\"`-forms the raw-pattern grep cannot find).
  A `line:` prefix on a pattern selects exact whole-line matching via
  `grep -Fxc` requiring exactly 1 matching line; #963's APP rows pin full
  enforcing statements/predicates (including constant values, the
  `subcommand !== "bundle"` and `stat?.isFile()` predicates, and skip actions)
  rather than bare identifiers or message prefixes. Ten APP anchors were added
  in round 10 and the fingerprint floor first moved 354 → 364 there; the
  review-hardening wave raises the floor to the exact current registered
  count of 459 (the fork-guard.sh `-ge` literal is 459 and the policy-test
  constant `REGISTERED_FINGERPRINT_FLOOR` is 459). Guard code keeps `-ge` for
  the runtime floor, while `scripts/tests/test_fork_guard_floor.py` parses the
  actual array through a clean `bash` subprocess and asserts
  `len(rows) == REGISTERED_FINGERPRINT_FLOOR` (461), so adding or deleting
  anchors without syncing all three places turns red. The policy test
  `scripts/tests/test_fork_guard_floor.py` is itemized here as the
  consistency-test ride-along it has been since round-9.
- Test-side (all in this wave): `tests/tauri_bundles_none.test.js`
  normalizes CRLF at read time (a Windows autocrlf checkout could not match
  any newline-structured anchor; same fix the cross-build gate file already
  carries); `tests/tauri_effective_config.test.js` gains the round-10 dev
  spelling rows (inline `=`/attached rows RED against the pre-fix boundary,
  bare/group-space controls, the dangling-group row), the multi-spelling
  interaction row (`bundle -db nsis --bundles msi -c <staging>` must refuse
  with `resolved targets: nsis, msi` — a net against the group-run
  off-by-one mutant, green on the correct code by design), the attached-
  group slot rows (`-dcx build` detection + overlay wiring — same
  net status), the required-path deletion rows (release executable,
  installer hooks), the corrupt-JSON rows, the never-varied
  `overrides.source` row, and the symlinked-required-path row (RED against
  the `stat` probe); `tests/pet_asset_validation_gate.test.mjs` gains the
  missing/non-string id rows (RED against the crash), the traversal-id row,
  the upper-case `STRAY.WEBP` directory row, a real `VP8L` decode leg
  (lossless cover at spec passing + canvas mismatch via the lossless
  payload — the branch previously had no fixture reaching it) and the
  under-declared RIFF row; `tests/engine_startup_report.test.mjs` gains
  the negative-value rows (RED against the finite-only policy) and the
  `rebuilt`-kind row; `tests/tauri_cli_flag_differential.test.js` pins the
  optional-multi ARITY class (help-derived `[<X>...]` set must equal
  `TAURI_SPACE_RUN_FLAGS`, both directions — a bump re-arming a
  single-value flag as a run expires loudly) and the ROOT help (no value
  flags may exist there; the slot model assumes it), and its header now
  states exactly which grammar classes the automated net cannot see
  (required→optional reshapes, group-consumption grammar — the CLI-bump
  runbook owns them); `tests/windows_rust_toolchain_contract.test.js`
  asserts both ordering anchors exist before comparing them (a deleted
  antecedent made `-1 < N` pass vacuously); the vcredist preflight smoke
  registers a loud skip off win32; `tests/codex_acp_windows_contract.test.js`
  exercises the `validateNodeRuntime` no-options default (round-9's
  `spawn = spawnSync` default had zero coverage).

## 2026-12-11 shared-cluster realign (split out of the #941 corpus)

Two production behavior changes the #941 corpus was authored against, split
into this PR so the behavior can be reviewed on its own; the corpus keeps the
fuller reconciled suites and is stacked on this branch. Both changes carry
same-PR behavior pins (`tests/stall_throttle_ring_retention.test.mjs`,
`tests/queued_envelope_block_prefix.test.mjs`, RED-proven against the pre-fix
code) and fingerprint needles in `scripts/fork-guard.sh`.

- `src/shared/render-stage-probe.js`: `sweepStaleThrottled` retained the 10s
  per-session stall-throttle window only while the sid was in
  `currentBySession`; `finalize` deletes the entry there, so the first `begin`
  after a finalize wiped the window and a sustained-stalling session
  re-recorded on every stream cycle — flooding the bounded authority-sync
  diagnostics stream, the exact positive-feedback loop the throttle exists to
  prevent. The window is now retained until the sid leaves the 64-entry ring
  buffer (`ringSessionIds` sweep), matching the bounded-state rationale of the
  round-10 audit; strictly fewer records are emitted.
- `src/shared/bridge-shared-helpers.js`: `provenanceAwarePayloadEnvelope`
  gated the block-aware `<block><mark><body>` path behind
  `bare === requested`, but `stripSceneProvenanceMark` strips the first mark
  anywhere in the string, so `bare === requested` implies zero marks and the
  inner `strippedRest !== rest` requirement was unsatisfiable — the whole
  branch was dead code. A queued payload whose `pinvouPayloadText` starts
  with the canonical mention block and carries a strippable mark mid-payload
  (with a scheduled-task guide prefix ahead of the block in the stored
  payload) took the misanchoring bare path and was refused.
  The mention block is now detected independently of the strip result
  (`hasBlockPrefix`); the branch body is unchanged and still byte-verifies the
  payload body, so every previously-working input keeps its exact behavior.
