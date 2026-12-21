# 代码模式「改动随对话回退」设计方案

> 状态：已落地（PR #397，经两轮评审加固）。
> 范围：**品悟原生车道（工作模式聊天页 + 原生代码会话页，2026-10-08 门放宽）**；ACP 会话（Codex/Claude 外部进程）与定时会话明确不做。
> 关联：`docs/adr/0006-多智能体收缩为会话内主动委派模式.md`（需修订，见 §8）、`docs/code-native-agent-完全体架构设计.md`（qiuYliangM/feat-full-code-mode 分支，本方案移植其 checkpoint 机制）。

## 1. 目标与语义定义

在原生车道会话（工作模式与原生代码会话）中，用户可以把会话回退到任意历史 turn 边界节点，**文件状态与对话状态一起回退**（工作模式可在确认弹窗显式选择仅回退对话、文件不动）：

> 「回退到第 N 轮」= 恢复第 N+1 轮 checkpoint（第 N+1 轮写入之前的工作区状态）+ 对话截断到第 N 轮末尾。

语义细则：

- 粒度为 **turn（一轮用户消息）**，不做 turn 内中间状态、不做单文件 keep/undo。
- 「回退到第一轮之前」（清空全部）= 恢复第 1 轮 checkpoint + 对话截断到 0，UI 文案写明。
- 恢复单位是**执行根**，不是会话（共享执行根的语义见 §6）。
- 原生车道（工作模式 + 原生 code）可反悔（恢复前强制打 PreRestore 快照）；对话侧 v1 不可前进（被截段落存 sidecar 留恢复可能，UI 不承诺 redo）。

## 2. 方案选型结论

### 2.1 不启用底座快照（CodeWhale `crates/tui/src/snapshot/`）

底座已有完整 shadow-git 快照体系（pre/post-turn + per-tool 快照、`restore` 带 pre-restore 反悔、`/undo`/`revert_turn`），但不适用于 pinvou 场景：

- `mod snapshot;` 非 pub（`CodeWhale/crates/tui/src/lib.rs:166`），app 使用必须改 fork；
- 标签用进程内 `turn_counter`（`engine.rs`），重启后 `pre-turn:1` 重复，多进程下锚定失效；
- 存储按工作区哈希隔离（`~/.codewhale/snapshots/`），同工作区多会话交错，保留策略 7 天/50 个/500MB 与会话生命周期脱节；
- pinvou 当前显式关闭：`snapshots_enabled: false`（`pinvou3-app/src-tauri/src/features/assistant/platform/bridge.rs:2572`），两套体系不并存。

复用底座需 4 处 fork 改动（pub/facade、锚定、会话命名空间、保留策略），按项目公约应优先回馈上游，周期不可控。

> 2026-09-02 评审补充：底座其后提供了 `snapshot_with_session` + `[sid=...]` 标签前缀，
> 部分缓解了会话归属问题（上述第 2/3 条的措辞需按此现状理解）；其余不复用理由
> （非 pub、保留策略与会话生命周期脱节）不变。两条资源闸（工作区 >2GB 跳过快照、
> 影子库存储 500MB 压力裁剪）已对齐移植进 app 侧（§12 见规模上限条目）。

### 2.2 移植 feat 分支 app 侧 checkpoint（选定）

以 `qiuYliangM/feat-full-code-mode` 提交 `32b5fdf9e`（`code_sessions/checkpoints.rs`，714 行，含 6 个 Rust 测试 + 前端逻辑测试）为基底移植，**砍掉 ACP 钩子**。机制层（shadow git 操作，约 200 行）刻意照搬底座已验证的安全语义；策略层（按会话存储、turn 锚定、LRU、commands/UI）为 app 新增，是底座没有也不该有的部分。

**去重留痕与后续窗口**：机制层与底座的重复在此留档说明；若上游将来提供稳定锚定 + 会话命名空间的快照 API，机制层可整体替换为调底座，策略层原样保留。评审时需确认上游 roadmap 后再决定机制层是否预留可替换接口。

### 2.3 fork 边界

本方案**零 fork 改动**：checkpoint 在 app 命令层钩子，对话截断复用既有截断链路 + `Op::SyncSession` 重注水，不需要新 engine Op。无需 fork-guard 指纹变更。

## 3. 代码侧（已扩展至工作模式）：checkpoint 机制（移植）

数据布局（账本根下，随会话删除整体清理）：

```text
<ledger>/checkpoints/
  repo/        # 影子 git-dir（--work-tree=执行根，从不触碰用户 .git）
  index.json   # CheckpointIndex { version, entries }，上限 100 LRU
```

核心语义（移植自 feat 分支，均已有测试）：

- 快照 = `add -A` + `write-tree` + orphan `commit-tree` + `refs/checkpoints/<id>` 保持可达；`autocrlf=false` 字节保真；内容与上一条相同则复用 commit（空 turn 无冗余对象）。
  - 读取大工作区可能触及单个 Git 子命令既有的 120 秒超时；超时导致快照失败时，该轮可能没有回退点。
  - （损坏索引账本的读取/隔离语义随对应 App 代码批次另行回流，暂不展开——开源树现行为：解析失败即就地隔离损坏账本文件，无锁。）
- 恢复 = `read-tree` + `checkout-index -f -a` + `clean -fd`（不用 `-x`，不误删 node_modules 等 ignored 目录）；**恢复前强制打 PreRestore 快照，失败则中止回滚**。
- 影子 exclude 列表（.git/node_modules/target/dist 等）+ checkpoint 目录自身排除（临时会话两根相同时防自递归）。
- 安全闸：session_id validate、checkpoint_id 字符集校验、写操作 work-tree 恒为执行根。
- diff 预览：changes 清单 + unified patch（512KB 截断）。

**移植时的修正**：

1. **turn 计数口径**（必须改）：feat 分支用 `messages.iter().filter(|m| m.role == "user").count() + 1`，会把 tool_result（同样以 `role="user"` 落盘）计入，导致 turn 号错位。现行统一口径是底座 era 列表（`user_turn_prompt_indices`）再剔除步数预算通知（`user_turn_prompt_cut_indices`，r10-M3：ExternalUser provenance 的 soft landing / exhaustion 通知不是对话边界）。**与底座 `EditLastTurn` 的同源自此不再完全成立**（r52-M7 口径披露）：底座编辑选择器仍把通知选为 Editable 目标，本仓库时间线已隐藏通知，通知后点击编辑/重发的切点可能落在不可见通知上（重复轮 + 时间线失步）；根治（cut-aware 编辑选择器）属 CodeWhale 上游修改，已列入上游跟进清单；`8d4d2a991`「编辑重发三层同口径」的表述按此更正。
2. **模块落位**：feat 分支依赖 `code_sessions` 模块拆分，本方案不引入该重构；移植到现有 `codex_acp` 相邻位置或新建 `features/code_checkpoints/`，按架构守卫边界落位。
3. **快照钩子**：保留原生车道两条缝——`chat_with_reservation`（`app/commands/chat.rs`）与 `accept_plan()`（`app/commands/interaction.rs`，车道门同口径），删除 ACP `codex_acp_prompt` 钩子。

## 4. 对话侧：截断到任意 turn + engine 重注水（新增）

feat 分支没有的部分，本方案新增：

1. **磁盘截断**：`SessionStore` 新增「截断到第 N 轮」方法，复用 `8d4d2a991` 的同口径定位逻辑（`is_user_turn_prompt` rposition）；被截段落写入 sidecar `_rewound_turns.json`（留恢复可能，UI 不暴露 redo）；放行 `looks_like_truncating_overwrite` 守卫（`sessions/transcript.rs:26`）的显式回退路径。
2. **engine 内存态**：不新增 fork Op。回退后**回收该会话 engine 实例**，下次发送时走既有 `Op::SyncSession` 用截断后的 messages 重新注水（注水链路 `features/assistant/engine.rs:1866` 的 `sync_session` 现成）。回退只发生在空闲态，无在途状态可丢。
3. **前端**：每个 turn 边界渲染回退入口（移植 `CheckpointChip.jsx` + `checkpoints.js` 的 `checkpointMapByTurn` 对齐与兜底规则），点击后懒加载 diff 预览（`checkpoint_diff`）+ 二次确认；确认后串行执行：恢复代码 → 截断对话 → 刷新时间线。

**回退命令（新 Tauri command，如 `rewind_to_turn`）编排**：

```text
1. 忙碌门：本会话 reserve_turn + 执行根互斥 flag（§6 防线二加固版）；同执行根其他会话忙碌 → 拒绝
2. 定位 checkpoint：turn N+1 的 Turn 快照；不存在（LRU 淘汰/快照失败）→ 降级为「仅回退对话」，文案明示
3. feature 层 restore_checkpoint（内部强制 PreRestore）
4. SessionStore 截断到第 N 轮 + sidecar 备份
5. 作废旧分支快照：index 中 turn > N 的 Turn 条目移除并删 ref（清理性质，失败只 warn；
   被截分支的代码状态已由步骤 3 的 PreRestore 兜底）。conversation_only 降级同样作废——
   对话已截断，turn 复用冲突与是否恢复代码无关。独立的 restore_checkpoint IPC 命令
   已移除（无前端调用方，且「只恢复代码不动对话」恰是本特性要消除的分叉形态）。
   作废失败或进程在「截断落盘后、作废前」崩溃时残留的旧分支快照由**预检和解**兜底：
   每次回退预检按 `_rewound_turns.json` 的记录（备份先于截断落盘，记录存在即截断已
   生效）重放作废——`turn > kept_turns` 且创建于该次回退之前的 Turn 快照必属被弃分支
   （新分支同号快照创建于回退后，不受波及；秒级时间戳下同秒条目无法区分归属，按被弃
   处理——误删只令后续回退降级，漏删会重新引入 first-wins 劫持），作废最终一致、自愈
   （2026-09-02 评审 finding 修复，`invalidate_stale_turn_checkpoints` + 回归测试锚定）
6. 回收 engine 实例
7. 返回 { restoredCheckpoint, rewoundTurns, degraded, hadCompaction } 供前端刷新与提示
```

> **turn 序号是消息序列的相对位置，不是稳定锚**。回退后重新创作会复用 turn 编号，
> 若不作废旧分支快照，「同 turn 取先创建者」的对齐规则（Rust `entries.find` / 前端
> first-wins）会把后续回退锚到被遗弃分支的旧快照（2026-08-21 设计审阅发现的 P0，
> 已由步骤 5 修复并有回归测试）。截断之外的序号漂移来源见 §12。

## 5. 边界与降级（诚实语义）

| 场景 | 行为 |
|---|---|
| 系统无 git 二进制 | 快照失败 warn 不阻断 turn；该会话无回退入口（ADR-0006 修订后合法的降级） |
| 工作区快照失败（磁盘满等） | 同上，该轮无入口，如实记日志 |
| 目标 turn 的 checkpoint 已被 LRU（上限 100）淘汰 | 入口按 checkpoint 可用性渲染；老节点仅允许「仅回退对话」，文案明示文件不回退 |
| 会话运行中 | 忙碌门拒绝回退 |
| 临时会话（两根相同） | exclude 自递归规则已覆盖（移植自带测试） |
| 空目录创建 | git 只跟踪文件内容，空目录不进快照、不出现在 diff 预览（固有语义，非 bug）；目录内一旦有文件即正常覆盖，回退时 `clean -fd` 连空目录一并清除，恢复语义完整。不做占位文件 hack（污染用户项目） |
| shell 后台任务跨 turn 写入 | turn 边界快照只覆盖快照时刻的工作区；exec_shell 后台任务在 turn 结束后的迟到写入不归属任何 turn，回退可能带上它们（best-effort，不承诺） |
| 无快照的原生 turn 来源（整类披露，r42 minor 2） | 计数型原生 turn 但不经过两处 `create_turn_checkpoint` 调用点的入口：messaging relay 的 spool watcher idle 臂与 scheduled-delivery wake（同经 `deliver_messaging_turn`），以及 headless `run_agentic_task` 驱动既有工作模式会话（`ensure_existing_chat_session` → `send_user_message`）。该类边界永久为「仅回退对话」（conversation-only），序号保持全量口径不失真；行为已验证诚实，本行是披露补全（快照化需同一车道闸，v2 评估） |
| 撤销回退（undo）后的入口可见性 | undo 还原代码+对话但不重建 Turn 快照（快照已被回退作废且 undo 不逆转，见 §8 第 3 条）。r42 M4 起 undo 成功即登记「仅对话」哨兵 Turn 条目（commit 为空 = 无代码快照），账本计数立即对齐恢复后的全量口径：调和门即刻恢复渲染（仍有效的更老边界可见），中间轮按「仅回退对话」降级——§8 第 3 条承诺的稳态在 undo 完成即刻成立，不再等待下一次发送。哨兵不可 diff/restore（条目面过滤、恢复计划定位不到即降级），随下一次 rewind 的 turn>keep 作废自然清理（r39 minor 9 的成因披露对应修复前的历史行为） |
| 执行根含目录联接（Windows junction）或超长路径 | junction：git-for-windows 把联接当普通目录递归——快照把根外内容吸进影子库（unbound 布局下 agent 可经 git 读面检视根外文件）、恢复穿联接写根外（rc=0 静默）。快照/恢复/预览三层检测 fail-closed 拒绝并列出联接清单（平台枚举下沉 `features/code_checkpoints/platform/` 适配层）；node_modules 等排除目录内的联接（pnpm 联接农场）不进 index、不误伤。超长路径：`core.longpaths=true` 命令钉——默认 false 时 >260 字符路径让 `add -A` rc=0 + 空 index 静默（快照被掏空而登记照常）、回退时 `clean -fd` 确定性失败（r42 M6）。**POSIX 同型披露（r44 minor 12）**：非 Windows 上预存在的目录符号链接同样会让 `checkout-index` 穿出执行根（main 上预存在形状，非本 PR 引入）；junction 探针暂为 Windows 专属，POSIX 侧的非 Windows 探针/披露口径列为 follow-up |
| reloadFailed 弹窗的取消后果 | 重载失败的分支会失效活动会话缓存（r8 M1 语义），取消重试时没有就地恢复路径（活动会话无重载触发），画面保持空白直到下次会话切换——空白优于陈旧的取舍已披露，但「取消 = 空屏等待切换」的后果此前未言明（r42 minor 5 披露；就地恢复属 v2） |
| 懒加载弹窗分块加载失败 | `RewindDialogs.jsx` 动态导入被拒时落在 `ViewErrorBoundary variant="panel"`，仅有「刷新页面」出口：`cancelRewind` 不可达、`rewindTarget` 复位不了、React.lazy 缓存拒绝——再点任意 chip 仍弹同一面板直到会话切换（r42 minor 6 披露；边界槽位的 cancel affordance/resetKey 属 v2） |
| ChatView 归属检查的渲染滞后 | `ownsSession` 读取 render-lagged 的 `activeSessionIdRef`：会话切换的 await 窗口内发起的回退续写可能覆盖用户在途切换（下一次点击自愈；r39 minor 9 披露，v2 随归属检查重构收敛） |
| LRU 预算共享 | PreRestore 条目与 Turn 快照共享 index 上限 100：频繁回退会加速淘汰可用 Turn 快照，老节点更早退化为「仅回退对话」。v1 接受，不分开计价 |

## 6. 共享执行根：三道防线

> v1 实现状态（2026-08-20）：防线二（跨会话忙碌门，含对方会话标题的错误文案）已在
> `rewind_to_turn` 落地；防线三退化为「diff 预览如实展示全部将撤销变更 + 忙碌冲突错误
> 原样上屏」（前端暂无同根会话数据源，条件警示文案未做）；防线一（绑定感知提示）未做，
> 后续迭代补。
>
> 2026-09-02 评审后加固：防线二从「check-then-act 查询」升级为进程级互斥——
> `EnginePool` 按 canonical 执行根维护回退 flag，回退/回滚/撤销置位后复查在途 peer，
> 同根会话的新 turn 预约（`reserve_turn`）与定时轮（`run_scheduled_turn`）在同一把
> flag 锁内检查后被拒，竞态关闭；枚举源换成含 sched- 定时会话的全量列表，plain/code/
> scheduled 同根在途都拦截。**已知盲区**：ACP 会话的 turn 不经 EnginePool（外部 agent
> 进程），其同根在途写文件无法被感知，v1 如实接受（绑定同一目录跑 ACP agent 属
> 高风险用法，产品侧另行引导）。

回退的恢复单位是执行根；多会话绑定同一项目目录时，回退会撤销该根上的全部变更（含其他会话和用户手动改动）。v1 不做按会话归因（shell 改动无法可靠归因），不做 worktree 隔离（改变产品形态，v2 独立评估），只做知情与防竞态：

1. **绑定感知**：绑定项目目录时检测是否已被其他活跃会话绑定，提示「此目录正被会话 X 使用，改动与回退会互相影响」，不禁止。
2. **跨会话忙碌门**：回退前按执行根查询所有会话的 turn 预约状态，任一在跑即拒绝（EnginePool 预约机制扩展为按根查询）。
3. **如实预览 + 确认文案**：diff 预览展示将撤销的全部变更；同根存在其他会话时确认弹窗追加明确文案。

**ACP 单向围栏的残余窗口（r7 M2）**：执行根互斥 flag 只覆盖原生与 scheduled
车道的预约侧；ACP prompt 的 admit 不经 EnginePool、不读该 flag——正门
（reject_if_peer_busy，经 agents store 的项目绑定解析 ACP peer）只能拦「检查
时已在途」的 ACP 写入，rewind 在 apply 前另有最后一刻复检（同谓词），残余
check-then-act 窗口为「复检返回 → apply 启动」（毫秒级）；apply 本体（秒级）
期间新放入的 ACP 写入仍可能被 clean -fd 波及。彻底解法是把 rewind flag 暴露
给 ACP admission（v2 评估）。

## 7. UI 与文案

- 回退入口覆盖原生车道两页（2026-10-08 门放宽）：代码会话页与工作模式聊天页
  （ChatView）共用 `features/conversation` 的时间线入口（RewindChip）、确认/
  撤销弹窗与编排 hook（`useRewindController`，快照/回退按车道判定而非产品模式
  轴）；ACP 会话与定时相关会话维持无入口。
- 入口按 turn 边界渲染；无 checkpoint 的 turn 渲染「仅对话回退」变体或不渲染。
- 确认弹窗三要素：将撤销的变更摘要（added/modified/deleted 计数 + 删除性披露）、对话将截断到的位置；错误（忙碌/混合态等后端文案）如实上屏。
- 工作模式弹窗额外呈现「回退范围」选择项（默认勾选「同时回退工作区文件」=
  双层回退并展示变更预览——用户手动改动与 agent 改动交织，回退代价必须在
  决策点可见可选；取消勾选 = `conversation_only=true` 仅截断对话、文件不动，
  撤销路径对称）。两车道共享弹窗壳：r4 评审起确认键在预览未决（加载中/失败）
  时禁用、预览下方与撤销弹窗各有一条披露说明（删除性/反悔窗口失效条件），
  code 车道同样生效（其「改动随对话回退」契约不变，双层仍是默认）。
- i18n：全部文案走 `pinvou3-app/src/shared/i18n.js`，中英日三语；回退键组两
  车道共用同一份文案，以「文件/工作区」中性表述（不再以「代码」限定回退对象）。

## 8. 需要同步的文档与决策

- **修订 ADR-0006**：将「不恢复每轮快照、不强制 git 依赖」修订为「原生车道会话可选 checkpoint（2026-10-08 起含工作模式）；git 不可用时诚实降级，不阻断对话」。
- `docs/fork-modifications.md`：无需变更（零 fork 改动），但在本设计文档留档「未复用底座 snapshot 的理由」（§2.1）。

## 9. 测试计划

- Rust：移植 feat 分支 6 个 checkpoint 测试（往返/LRU/反悔/越界/嵌套两根/忽略表）；新增 turn 计数同口径测试（tool_result 不计入）、截断+sidecar 备份测试、跨会话忙碌门测试。
- 前端：移植 `codex_checkpoints_logic.test.mjs`；新增回退编排逻辑测试（降级路径、确认文案条件）。
- 集成：原生车道会话（工作模式与代码会话）多轮写入 → 回退中间节点 → 验证工作区字节级一致 + 对话截断位置正确 + PreRestore 可反悔；回退后重发消息验证 engine 重注水正常。
- 门禁：`architecture-guard.py`、npm 测试链、`cargo check` 零新增警告。

## 10. 实施步骤与工作量

| 步骤 | 内容 | 估计 |
|---|---|---|
| 1 | 移植 checkpoint 机制 + turn 口径修正 + 模块落位 | 2~3 天 |
| 2 | 对话截断到任意 turn + sidecar + 守卫放行 + engine 回收重注水 | 2~3 天 |
| 3 | `rewind_to_turn` 编排 + 跨会话忙碌门 + 绑定感知提示 | 1~2 天 |
| 4 | UI（Chip 移植 + 确认弹窗 + 三语文案） | 1~2 天 |
| 5 | 测试链 + ADR-0006 修订 | 1~2 天 |

总计约一到两周。风险集中在截断口径（有 `8d4d2a991` 经验直接套用）和守卫放行两处。

## 11. 明确不做（v1）

- ACP 会话回退（外部 agent 文件改动无记录）。
- 定时会话的快照与回退（2026-10-08 门放宽时维持排除：sched- 轮次不走
  chat/accept_plan 快照缝，命令族按 `SessionKind::ScheduledRun` 拒绝；与 fork
  拒绝口径一致）。
- 辅助会话（aux-）的快照与回退（与定时会话同款维持排除：chat/accept_plan
  快照缝按 `is_aux_session_id` 跳过；无快照即无回退入口）。
- turn 内/单文件粒度回退、逐 edit keep/undo。
- 对话 redo（sidecar 仅留数据）。
- 按会话归因回退、worktree 会话隔离（v2 独立评估）。
- 启用底座 journal 分支（物理截断 + sidecar 已满足 v1 语义）。
- **编辑重发与回退的整合**（2026-08-21 审阅补充；2026-10-12 更新适用范围）：语义上「编辑第 N 轮重发」= 回退到第 N-1 轮 + 发送，但 `Op::EditLastTurn` 只截对话、不动文件，会制造本功能要消灭的「对话没了文件还在」。在 turn 锚定的漂移问题（§12）有解之前不做整合；v1 期间编辑重发入口（工作模式聊天页已暴露 `edit_last_turn`（代码会话的编辑走 ACP 协议，不经此命令））如需与回退整合，必须同样走 checkpoint 恢复，否则维持现状并引导到「回退后重发」。

## 12. 已知限制（2026-08-21 设计审阅留痕；同日后两项已落地）

- **SECRET_EXCLUDES 交叉引用**（r47 补登记）：影子快照/恢复路径的秘密排除集以
  `SECRET_EXCLUDES` 常量为准（`pinjou3-app/src-tauri/src/features/code_checkpoints/mod.rs:139`），
  由 create/restore 两侧的 icase purge 腿与 clean `-e` 腿共同消费；本设计 §5/§12
  提及的「秘密排除」行为一律以该常量及其注释为单一事实来源，修订排除集时须
  同步评估 clean `-e` 顺序与影子腿的字符类形式（r19 M5/M1 前提）。

- **compaction 摘要残留**：`merge_compaction_summary` 把压缩摘要合进 system_prompt 并持久化；回退只截 messages，system_prompt 不动——经历过压缩的会话回退后，模型上下文可能带着描述「被截掉的未来」的摘要。v1 落地最低限度方案：`rewind_to_turn` 返回 `hadCompaction`（按底座 marker 字面量检测），前端回退后如实提示「该会话经历过对话压缩，回退后上下文可能仍含早期摘要」；system_prompt 同步修正后续迭代评估。
- **compaction 导致 turn 计数漂移**：`count_user_turns` 按当前消息序列计数，compaction 替换序列后 user prompt 数量变化，checkpoint 的 turn 号（压缩前计数）与新序列错位，chip 对齐可能失准。turn 序号漂移有三个来源（截断/压缩/编辑），本设计只处理了截断（§4 步骤 5）。彻底解法是持久化稳定 turn 锚（动存储格式），v2 评估。（2026-10-12 r5 评审缓解：压缩载体消息在两车道重载投影中被过滤，不再渲染为幻影用户轮；list_checkpoints 响应携带后端 count_user_turns，前端时间线计数与之不一致时不渲染回退入口——把「错点回退却报成功」降级为诚实拒绝，durable 重载后两侧计数重新对齐（比对在发送在途时容忍恰差 1 的在途轮次，busy→false 边沿收紧为精确比对——避免每轮发送期间入口整体消失）。注意对齐的只是计数——checkpoint 身份仍是压缩前登记的，压缩前打的 Turn 快照不被作废，计数通过后仍可能恢复出压缩前时代的快照（身份级错位）；彻底解法仍是持久化稳定 turn 锚，v2 评估。）
- **代码反悔缺 UI 入口**：已落地（2026-08-21）。`rewind_undo_state`（可反悔 ⟺ sidecar 有备份 + 回退后未发新轮次/尾部未被编辑 + 绑定的回滚点仍在）+ `undo_last_rewind`（恢复代码到该次回退绑定的 PreRestore + 对话从 sidecar 还原 + engine 重建；restore 自身会再打 PreRestore，反悔可再反悔）+ 时间线「撤销回退」chip（发过新轮次自动消失）。
- **他会话基线漂移**：共享执行根的其他会话在回退后继续创作时，其下一次快照会以被回退后的工作区为基线，其 checkpoint 序列语义已悄悄改变。无解，与 §6 的「恢复单位是执行根」声明一致。
- **undo 目标绑定（2026-09-01 复审修复）**：早期实现以「最新 PreRestore」为反悔目标，多次回退/反悔重试后会错配到无关快照（降级回退的 undo 甚至会误动代码）。现为精确绑定：`_rewound_turns.json` 记录本次回退强制的 PreRestore id（降级记 None，undo 只还原对话），并要求当前 transcript revision 精确匹配截断时记录（turn 数相等只是弱代理，尾部被编辑即拒绝）。绑定快照被 LRU 淘汰则整体不可反悔，如实不渲染入口。
- **敏感文件不进快照**：影子 exclude 列表含 `.env`/`.env.local`/`.env.*.local`、`*.pem`/`*.key`/私钥本体等模式（非 git 执行根没有 .gitignore 兜底，原文快照进影子 objects 并随 diff 进入 UI 链路不可接受）。模式收窄到秘密实际居住的约定：`.env.example`/`id_rsa.pub` 等常被有意提交的示例/公钥照常进快照；`.env.production` 类约定文件仍会进快照。代价是命中的文件不随回退恢复，属可接受取舍。存量影子仓库由 `ensure_repo` 的 marker 门控一次性迁移（`git rm --cached -f`，任意深度）覆盖；legacy 快照 tree 里的原文条目在 restore 时（read-tree 后）再次清除、在 diff 预览中按同模式过滤（清单与 patch 都不上屏）；历史 commit objects 里的原文随 LRU 淘汰与 gc 回收。
- **临时会话账本暴露在执行根内**：两根相同时 `checkpoints/` 位于 agent 可见的工作目录内，agent 的 shell 可看到甚至误删它（exclude 只保证不进快照/不被 clean）。用户会无感知地失去回退能力；把账本根挪到执行根外属后续迭代，v1 记录为已知风险。
- **checkpoint_diff 与回退的跨进程写围栏（r42 M5）**：`checkpoint_diff` 的 `add -A` 是影子 index 的第二个写者且不站在任何闸内（进程内回退标志是 check-then-act 探针；CLI 是另一进程）——其 index 写落入 `apply_restore` 的多子进程窗口会让 checkout-index 物化回退前工作区（回退谎报成功、文件未恢复；unbound 布局下账本路径被重新暂存、活账本被覆写）。现 apply/diff 在 feature 层互斥于一个按 canonical 执行根寻址的跨进程围栏文件（系统临时目录；后到方如实拒绝稍后重试，崩溃残留 30 分钟自愈偷走（阈值 1800s，r45 M6 修正——600s 盖不住 apply 最坏串行和；.stale-* 留证无清扫器属已知，列 follow-up））。同机跨用户的同根并发不共享该围栏（与既有跨进程披露口径一致）。
- **v1→v2 索引迁移的升级窗口（r42 P2-5 披露）**：存量代码车道会话（v1 索引，旧 turn 计数口径）升级后全部 Turn 条目保守退役（r13-M1），其回退入口在下一轮发送登记新 Turn 快照前整体不可见，旧边界永久降级为「仅回退对话」——包括从未包含步数预算通知、本不受口径收窄影响的会话。迁移日志如实留痕；按新口径重算存量条目 turn 号属 v2。
- **存量 sidecar 的 kept_turns 陈旧化（r45 minor 9 披露）**：turn 计数口径收窄后，升级前备份记录里的 `kept_turns`（旧口径数）相对新口径计数系统性偏大，undo 的条件②（当前轮数 == kept_turns）对这类记录恒不满足——旧回退的反悔入口静默不可用（不报错、不损坏状态）。索引侧有 r13-M1 迁移，sidecar 无对应迁移；按新口径换算存量记录 kept_turns 属 v2。
- **undo 后对同一节点再回退退化为仅对话**：回退会作废 `turn > keep` 的全部 Turn 快照（含恢复目标 turn N+1），undo 只还原代码+对话、不重建 Turn 快照；此后再次回退到第 N 轮找不到目标快照，只能仅回退对话。同理会话的「任意轮回退」在 undo 后对中间轮（N+1 至回退前顶点）也降级——这些轮的 Turn 快照已被作废且 undo 不逆转，重新创作新轮次前只剩回滚点（PreRestore）可达的状态。方向保守正确（胜过锚到被遗弃分支），重新创作新轮次后快照自然重建。r42 M4 修复：undo 成功即登记「仅对话」哨兵 Turn 条目（commit 为空），账本计数立即对齐恢复后全量口径——调和门即刻恢复渲染，中间轮按本 bullet 的既定语义降级为仅对话，不再存在「全部入口暂时消失直到下一次发送」的窗口（r42 minor 8 描述的即修复前历史行为，见 §5 undo 行）。
- **规模上限与每轮成本模型（对齐底座资源闸，2026-09-02 评审 M4 后补齐；2026-10-12 r5 评审补记实测）**：执行根体积超 2GB 跳过快照（该会话如实没有回退入口，估算跳过 exclude 目录、条目数封顶 20 万）；影子仓库存储超 500MB 时裁到一半条目并 gc 收敛（LRU 裁条目不裁字节，大文件项目单靠条目数守不住）。**实测每轮成本**（r5 评审，快硬件）：10 万文件工作区热态每条消息增加约 0.3–0.6s（全树遍历 + `add -A` + `write-tree` 等串行 git 调用，均在持有 turn 预约的发送路径内联执行），大变更后 5–6s，单次 git 调用各有 120s 硬超时（kill-tree），但整体无 deadline/取消/进度反馈，且纯文件系统 IO（预算遍历、exclude 写入、index 保存）无任何超时（已知限制，后续迭代评估大根的体积预估与进度/取消通道）。**成本口径收窄（r43 P2-9）**：上述口径限非 Windows、发送间隔 ≤ 120s（预算 TTL 命中）的短转录场景；Windows 另有一次未走 TTL 缓存的 junction 探针走查（r42 M6，每次快照全量），发送间隔 > 120s 时预算走读全量重跑（大会话单次 0.5–2s 级）；turn 计数另付一次全量转录读盘解析——索引派生计数（r19-M8 风格）列为 follow-up。**内容性超额断路（r5 评审 M5）**：打包体积（`count-objects -v` 的 `size-pack`）本身 ≥ 500MB 时，超额是工作区内容大且不可压缩所致、gc 无法收敛——此前该形状每轮触发「裁半 + 全量 gc」（591MB 实测单次 10s+）且条目数 1↔2 振荡；现跳过裁剪与 gc（条目仍受 100 上限约束；此模式下影子库体积随会话内容变化量增长、不设字节回收，如实记日志；近预算带的「总字节超而打包字节未超」形状仍走 gc 路径——残余已知）。**跨会话聚合无全局预算（r24 M6 披露）**：每个会话的影子仓库对同一项目独立建库（无跨会话内容去重），仓库随会话删除才回收，单仓库用量不在任何面板呈现——N 个长期会话绑定同一活跃 1GB 项目 ≈ N–1.5N GB 级 `~/.pinvou3` 占用（本条预算标定于仅代码会话持有仓库的年代，工作模式把持有面放大到全部原生会话，标定失效）。账本级全局预算 + 跨会话 LRU 列为 v2 议题，本期仅披露。**运行时 sidecar 的影子排除（r8 M2）**：非绑定会话（账本根=执行根）下，
`pending_rewind.json` 与 `budget-disabled` 位于工作树内，被加入影子仓库的
info/exclude——`clean -fd` 不会删除恢复中断时正在协调重试的暂记，
`checkout-index` 也不会从旧快照复活陈旧副本（`.pinvou3/` 同款，r9 minor 7：
含完整消息文本的会话侧数据不进 git 对象库）。绑定会话不适用（文件在工作树
外，模式为 no-op）。

**超预算/不可读根的粘性判定（r7 M4）**：首次「不在预算内」（超限/条目超上限/读取错误）即在账本根落 `budget-disabled` 标记，此后每轮短路不再重复全树遍历（此前超限形状每条消息白付一次 20 万条目级 walk + 逐目录 canonicalize，且只有 info 日志），首次升级为 warn；标记随账本根存续，删除会话即重置。**字节硬上限（r8 M3；r10 措辞修正）**：断路模式（跳过裁剪/gc）下字节回收被跳过，仓库字节量（total 与 packed 取大——断路后 gc 不再打包、增量以 loose 对象累积而 size-pack 冻结，r9 M3）达 2× 预算（1GB）即拒绝新的 Turn 快照登记（该轮入口如实降级为仅对话回退；回退路径的 PreRestore 豁免——可反悔兜底不可缺席），影子库不再只增不减。
- **回退备份 sidecar 的字节预算（r11 评审 M5/M6 后补齐）**：条数上限（每会话 100）不约束单条大小——`removed_messages` 是被截 transcript 尾部的整体，一条巨尾就能把 sidecar 顶到数百 MiB，而 retention 清理在存量达到/超过保留上限时每次都会整文件反序列化一遍（purge 路径；未超限的保存按空删除集提前返回、不产生该成本——r12 评审将「每次普通保存」的表述收敛为真实触发条件），解析成本被乘进每条消息保存并在 `REWIND_BACKUP_LOCK`+`scheduled_mutation` 内串行。两个补齐的界限：单条记录序列化超 8 MiB 时在动任何磁盘状态之前如实拒绝回退（与「备份写失败中止截断」同一失败类，编排命令原样处理；更大的裁剪请删除/分叉会话）；sidecar 全文件超 32 MiB 时在 truncate 追加点按「最老记录先淘汰」收紧（刚写入的记录受保护——备份是被截对话唯一留存，单条上限保证它必然装得下预算）。反悔消费按复合身份（`rewound_at`+`kept_turns`+`truncated_revision`，r12 评审收紧：粗时钟/NTP 步进下 `rewound_at` 字符串可能碰撞，只比时间戳会误删跨进程写方同刻写入的另一条记录）精确匹配队列尾部，两段式持锁间隙内跨进程写方追加的记录不会被误删；restore 的消费段在 transcript 持久化成功之后运行，其任何失败（含取锁/重读）都只留孤儿记录并记日志、不改变函数的成功语义（r12 评审：此前该段 `?` 外抛会把已恢复谎报为可重试失败）；purge 对进程内锁竞争降级为跳过（孤儿记录为其文档化的最坏情形），配合 truncate/restore 把锁收窄到 map 读写自身（绝不跨 transcript 持久化持有——持久化触发的 retention 清理会重入同一把非重入锁，r11 评审在该形状下实证了进程级自死锁）。
- **悬停入口的触屏可达性**：回退入口平时是淡色细线、hover 显形（桌面鼠标语义）；纯触屏无 hover，需首 tap 触发 `:hover` 再点按。鉴于 rewind 命令桌面专属（web 策略锚定测试锁定），v1 不为触屏加交互复杂度。
- **Web 车道不支持**：rewind 直接改写本地文件，`rewind_to_turn`/`undo_last_rewind`/`rewind_undo_state`/`list_checkpoints`/`checkpoint_diff` 均未加入 web access-policy 的 allowed_commands，前端经 `canInvoke` 能力检查提前收口（不发必被拒的请求）。放行需单独评估（桌面执行语义），由 `codex_checkpoints_logic.test.mjs` 的策略断言锚定。
- **秘密排除恒大小写不敏感，core.ignorecase 仅承载 git 原生语义**：为堵住大写秘密文件逃过 exclude 后被 restore 误删的链路（评审 B1），敏感模式自身写成大小写不敏感形式——info/exclude 用 `icase_gitignore_pattern` 展开的字符类（`[xX]`）、purge pathspec 恒带 `:(icase)`、预览过滤恒按 ASCII 折叠匹配——三层在任何文件系统上命中相同的大小写变体集合，不依赖影子仓库的 core.ignorecase。core.ignorecase 仍按 `fs_is_case_insensitive` 探测设置（每次 ensure 幂等校正），但只承载 git 原生大小写语义：不无条件强制 true，大小写敏感文件系统上强制不敏感会引发 git alias 冲突（`Makefile`/`makefile` 共存时 `add -A` 整体 fatal、别名新文件静默跳过、仅大小写改名记成空树，评审 M1）；探测后这些都不触发。alias 冲突发生时快照失败以 error 级日志显式上报（不再静默 warn）。残余取舍：大小写不敏感系统上仅大小写不同的改名对快照不可见、不随回退恢复。
- **未绑定会话的附件暂存目录进入快照（2026-10-08 门放宽放大既有形状）**：两根相同（未绑定/临时会话）时，附件引用与图片暂存放 `attachments/` 于账本根=执行根内，逐轮 `add -A` 会把它们作为 blob 纳入快照并计入 500MB 预算（大附件可加速 LRU 淘汰 Turn 快照）。该形状在临时 code 会话上先于本功能存在并被接受（附件经 ingest 体积/数量上限约束）；为不改变 code 车道快照内容语义（R2），工作模式沿用同一策略、如实记录为已知成本，不新增 `attachments/` 全局排除（该排除会顺带改变绑定项目内同名目录的回退语义）。
- **嵌套 git 仓库/submodule 在回退语义之外**：快照以 gitlink 记录嵌套仓库（内容不跟踪），restore 不 materialize 它，`clean -fd` 也不删除含 `.git` 的目录——agent 在嵌套仓库内的编辑不会被回退，turn 中 clone 出的仓库在回退后存活。changes 清单对 gitlink 条目如实标注（三语「嵌套仓库（不回退）」）。
- **影子 git 的环境隔离（2026-09-02 评审后加固）**：影子仓库的全部 git 子进程剥离宿主 `GIT_*` 变量（`GIT_INDEX_FILE`/`GIT_OBJECT_DIRECTORY`/`GIT_DIR` 等会把内部操作重定向到无关仓库）并钉死系统/全局 gitconfig（用户全局 `core.fsmonitor=true` 会对执行根拉起守护进程）；`fs_is_case_insensitive` 的探针文件（`.Pinvou-Icase-Probe-*`）入 exclude，并发同根会话的 `add -A` 不会把它卷进快照；体积估算遇不可读目录时如实记路径级日志（调用方的「超预算」文案不再掩盖权限类失败）。
