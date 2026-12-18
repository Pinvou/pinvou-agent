# 三态安全模型与会话级守卫询问开关（tri-mode safety）

> 英文镜像：[`safety-modes.en.md`](./safety-modes.en.md)（按 CONTRIBUTING 对新开发者文档的英文要求补充；两文内容一一对应，分歧以中文原文为准）。

> 本文是应用侧安全姿态从 Plan / Yolo 两态细化为 Plan / Auto / Yolo 三态、
> 并为 Yolo 引入会话级 ask-on-guardrail 开关的设计参考（本 PR 的 Stage 4）。
> 底座行为登记为 [Pinvou/CodeWhale#131](https://github.com/Pinvou/CodeWhale/pull/131)：
> (a) `ask_on_guardrail` 宿主武装的交互式守卫提示；(b) `<turn_meta>` 权威转换通告。
> fork 登记与指纹的单一现状清单见 [`fork-modifications.md`](fork-modifications.md)。
>
> 与 Claude Code 6-mode、Codex 沙箱/审批分离、Gemini CLI plan<default<yolo
> 层级、opencode deny-survives-auto 的对齐研究见父仓 PR 正文，本文只记录落进
> 实现的结论。

## 1. 背景与目标

旧两态下工作车道默认 Yolo（`AppMode::Agent` + 自动批准）：模型可全程免卡执行，
底座守卫面（非旁路 holds、repo-law、typed ask 规则、sandbox 升级、execpolicy
拒绝面）在自主姿态下一律 fail-closed 硬拒。缺口有二：没有中间档（主流 harness
的默认档，如 Claude Code `acceptEdits`/`default`，是「普通操作逐项请批、工作
区内写免卡」）；Yolo 下守卫命中只有硬拒一条路，模型无法就一次受保护的敏感操作
向用户要一个当面决定。

三态改造把**审批姿态从 mode 中拆出**（`SerializableMode::approval_params` 映射，
`pinvou3-app/src-tauri/src/core/mode_state.rs`）：Plan 与 Auto 共用
`(false, Suggest)`，Yolo 为 `(true, Bypass)`，逐轮随 `Op::SendMessage` 下发；
同时在底座引入会话级 `ask_on_guardrail` 武装（经 `Op::ChangeMode`），武装后
上述 fail-closed 守卫面改为升起审批请求——前提是宿主已保证有真人可以应答。

## 2. 模式语义

| 模式 | 引擎姿态（逐轮 op 与同步 op 同一映射） | 守卫命中（开关 ON，默认） | 守卫命中（开关 OFF） | 普通可提示工具 |
|---|---|---|---|---|
| Plan | `AppMode::Plan`（底座只读归一：禁 shell、只读 sandbox、只读工具集） | 只读拦截（既有） | 同左 | 拦截；审批事件到达即异常，防御性硬拒（`plan_mode`） |
| Auto | `Agent` + `(false, Suggest)` | 弹卡 | 自主守卫面在引擎门内静默硬拒（开关 OFF = 不武装；该转换只覆盖 tri-mode 自主守卫面，不产生审批事件，因此**没有** `chat:guardrail_denied`——该通告只覆盖宿主审批面的拒绝，见 §4.1） | 逐次审批卡；工作区内文件写走底座 #5185 carve-out 免卡，只读命令走 readonly 分类免卡 |
| Yolo | `Agent` + `(true, Bypass)` | 弹卡 | 硬拒 + 通告（`guardrail_ask_off`；该通告走宿主审批面——未武装的自主守卫拒在引擎门内不产生事件，故此格只在拒绝事件仍到达宿主面时可达，如武装→去武装翻转后仍在途的卡） | 免卡（历史 Yolo 行为） |

注意（评审 P3，开表面化）：开关 OFF 并不把 Auto 变成「无提示」——**既有**
的 Suggest 逐项 Ask 面（普通可提示工具）、仓库法则（repository-law）提示与
sandbox 升级提示在不武装时照常弹出；被开关转换的只有本 PR 新增的自主守卫
面（底线守卫命中从「弹卡等真人」改为「静默硬拒」）。上表「守卫命中（开关
OFF）」列描述的是这一新增面的 OFF 行为，不是 Auto 档的总体提示面。

- Auto 是新工作车道（未绑定 plain 会话）的默认；code 会话与绑定工作区的 plain
  会话默认跟随 `code_permission.last_mode`（从未用过 → Plan）。安全姿态跟随
  工作区绑定，不跟随会话名。
- 模式切换（桌面双车道）：任一档位进入 Yolo 都过同一条一次性确认门
  （`chatYoloGateAllows` / 原生车道 `needsYoloConfirmation`）——Plan 退回走
  `exit_plan_to_yolo`，Auto 直达走 `set_session_mode(yolo)`，不存在静默落空的
  切换路径；进入 Auto/Plan 不过门。草稿态（尚无会话）守卫开关禁用。
- Plan 流程交接（出方案 → accept → 回到进入 Plan 前的 mode）复用底座原生闭环，
  app 不自建 phase 状态机；见第 6 节 `pre_plan_mode`。

## 3. 会话级 ask_on_guardrail 开关

### 3.1 语义与持久化

- **默认开**。新会话的开关从全局偏好 `code_permission.ask_on_guardrail_default`
  （settings.json，默认 true）播种；`_ask_on_guardrail.json` 侧车里的显式覆盖
  优先。尚无 mode 条目的会话翻开关：选择落侧车 + 内存覆盖镜像（不借此钉死
  mode），后续物化（模式写入铸条目）与重启经播种点（`ask_on_guardrail_seed`）
  继承该选择——显式覆盖永不静默丢弃。侧车是 `HashMap<String, bool>` 显式覆盖
  表，与 mode 共用同一 io 互斥、原子写（`features/sessions/mode_state.rs`）。
  落盘失败语义按命令分流：**mode 切换（`set_mode`）只记日志不打断交互**——
  内存切换已生效，落盘只做尽力持久化；**开关翻转（`set_ask_on_guardrail`）
  则先落盘后发布**——侧车 RMW 成功之前不写条目与覆盖镜像，任何读侧都不会
  看到盘上不存在的值（fail-consistent；失败路径没有回滚动作：内存从未离开
  调用前状态）。尽力持久化的失败方向不对称：**降宽切换（Yolo→Plan/Auto）
  落盘失败时，当次进程内芯片与引擎姿态仍为已收窄档，但重启后按持久化的
  更宽档恢复**（升宽切换失败只会保守）——这是交互车道的既定取舍，
  headless 计划路径走 `set_mode_and_persist` 的严格档。中断写入留不下截断
  文件，损坏文件在装载时记录错误日志后按保守默认跳过（不静默）。
  会话删除/驱逐时侧车条目随保留策略一并清除。
- lane 全局默认（settings.json `mode_defaults.work` /
  `code_permission.last_mode`）**永不写入 `"auto"` 字面量**：显式 Auto 选择
  走专用 `*_auto` 伴随旗持久化，旧词表保持 Plan/Yolo——pre-tri-mode 二进制
  的整文件解析因此不受影响（未知变体会击穿整文件并让下一次保存用默认值
  覆盖一切）。lane 默认的视图/解析把伴随旗折回 `Auto`。**降级方向的真话**：
  旧二进制读新文件时丢弃未知旗——code 车道 `last_mode` 保持 None → 旧默认
  Plan（更严方向的陈旧）；work 车道 `work` 保持 None → 未绑定 plain 会话落
  旧默认 **Yolo 全自动（更宽方向）**：一次显式 Auto 全局默认在降级运行的
  窗口内被静默放宽。**该放宽只限旧二进制的运行窗口，不再持久丢失**：显式
  选择（两条车道的 Auto 位与显式 `ask_on_guardrail_default`）额外落在
  `_lane_mode_defaults.json` 侧车——旧二进制从不读、从不重写的文件，因此旧
  二进制的任意一次普通整文档保存（任意无关设置变更，或第二进程的 CLI
  `settings set` / `models` 写）都不再持久丢弃它们；下一次新二进制启动把侧
  车覆盖回 settings 旗之上（`SessionStore::from_paths`，侧车键在场即胜出，
  键缺席保持 settings 旗，手改文件场景行为不变）。两次写入处于同一 settings
  事务：侧车失败令整个事务失败（settings 不落、镜像不发布——与 settings
  半边同一 fail-consistent 契约）；侧车写入后、settings 落盘前的崩溃留下
  有界残窗（侧车持较新选择、settings 持较旧选择——新二进制读较新、旧二进
  制读较旧，直到下一次显式切换）。CLI 的 `settings set mode_defaults.work`
  / `settings set code_permission.last_mode` 走同一持久契约
  （`apply_lane_mode_default`）：事务内同时更新 settings 伴随旗对与侧车键，
  提交失败时回滚侧车，因此 CLI 写入不会被桌面启动时的侧车覆盖层改回旧值。
  **手改文件告警（round-34）**：一方 setter 永不写字面量，但手工编辑（或
  pre-fix 开发版）写入的 `"auto"` 残留会被任一次全文档保存（任意
  `settings set` / GUI 写）在保存时规范化折回伴随旗对（有效选择不变，
  字面量落盘即消除，`hand_edited_auto_literal_folds_into_the_companion_pair_on_save`）。
  唯一例外是 legacy `design` 折回源：它无伴随旗、丢弃会静默丢失显式默认，
  故在用户未显式写入 Work 车道前保持原样——手改文件含 `"design":"auto"` 时，
  仍需手动清除才能让 pre-tri-mode 二进制解析整文件。任一显式 Work 车道写入（桌面
  `set_mode_default` / CLI `settings set mode_defaults.work`，含 `none` 清除）
  会同时清空 `mode_defaults.design` 以退休该折回源，否则 CLI 清除后会留下
  `work=None` 且无伴随旗/侧车标记，下次桌面启动的 legacy 折回会把旧
  Design 值重新写回 work 镜像、复活已报告的清除。
- 写路径统一过存在性门（id 形状 + 会话存在，`ensure_mode_target_session`：
  `set_plan_mode_next`/`exit_plan_to_yolo`/`set_session_mode`/`set_ask_on_guardrail`/
  `discard_plan` 五条命令），防 IPC 直调给任意 id 铸条目/写侧车；`accept_plan`
  不走该门，由 plan 票据族（`claim_pending_plan`/`discard_pending_plan`/
  `restore_pending_plan_claim`——三条命令对缺席条目都在铸条目**之前**先行
  bail，round-32 收口 round-16 的 claim 侧修复）约束到真实挂起方案，同样不铸
  任意条目。

### 3.2 传播与武装

开关与 mode 一起经 `publish_session_mode_change` 发布：会话引擎在位时发
`Op::ChangeMode`（`ask_on_guardrail` 显式携带 `Some(flag)`——该 op 整体替换
姿态；`None` = 不改变，是 wire 层的 serde 缺省缺席语义）+ 规则集热换；引擎不
在位则跳过，lazy spawn 的下一次发送按 store 状态组 op 并在 spawn 期武装
（`engine_pool.rs` 的 `sync_session_safety_posture` /
`arm_spawned_session_safety_posture`，共用同一 `safety_change_mode_op` 纯
映射）。底座侧经 `LiveRuntimeAuthority` 与其他姿态字段同 doctrine 携带；turn
安装重录会话现值，**永不把已发布的武装回滚**（`record_applied_runtime_authority`）。

### 3.3 武装后改变的五个底座守卫面

宿主武装 = 保证有真人可以应答，于是原本在自主姿态下 fail-closed 的面改为审批
（底座 `crates/tui/src/core/engine/turn_loop.rs`，机制登记见底座 PR (a)）：

1. **非旁路 holds**（`rlm`/`rlm_eval`/`start_mcp_server`）：Full Access 下从
   硬拒改为带 `approval_force_prompt` 的审批。必须显式置位——普通 resolver 在
   auto-approve 下会自动放行非旁路工具，落空即静默执行（#3866 反转语义）。
2. **repo-law ask holds**：弹审批而非硬拒。
3. **typed ask-rule Prompt**：被尊重，不再被 auto_approve 静默吞掉（#3790 的
   「mode 是唯一权威」在武装处开例外）。
4. **sandbox 升级**（`sandbox_permissions`）：走 Suggest 路径审批，携带
   justification。
5. **execpolicy 拒绝面**（denied prefixes + typed denies，匹配语义原样）：
   升级为携带匹配证据的审批。

   以上武装豁免只在**可弹卡姿态**（Full Access / auto-approve）生效：Auto-Review
   与 Never 在全部面上无条件保持拒绝——无人能应答的卡不会升起（评审修复
   `04c1f7843` 在 deny face / repo-law / escalation 三处显式排除这两个姿态）；
   武装 escalation 卡携带模型 justification。

### 3.4 不变式（什么不变）

- **未武装逐字节等同**：`ask_on_guardrail=false`（底座层默认未武装；pinvou
  的每次同步显式携带 `Some(旗)`，宿主层「默认」是 §3.1 的全局偏好
  `ask_on_guardrail_default`——两层「默认」指的不是同一个值）时全部守卫面
  与旗标前 doctrine 逐字节一致，既有 fail-closed pin 原样绿。
- **Never 与 Auto-Review 姿态无论武装与否一律拒绝**：deny face、repo-law、
  escalation 的武装豁免都显式排除这两个姿态（评审修复补齐），拒绝只在收据措辞
  上可能有别，从不放行。
- **确定性 allow/deny 永不弹卡**：定时任务无人值守的初始执行在转发器先行短路，
  按任务保存的批准策略确定性 auto-approve/deny（`forwarder.rs` 的
  `scheduled_tool_should_auto_approve` 分支，优先级原样保留）；它不走交互审批
  面，也正因此无人值守引擎的规则档恒为 Full（第 5 节）。无人值守**以外**的
  定时/多智能体会话与普通对话同序。
- **windowless 宿主确定性 decline**：无窗宿主 lane（`pinvou agent run` /
  基准 / 评测 boot lane，`run_windowless_host` / `run_bare_host` 打
  `windowless_host` 进程级标记）没有审批决策消费者，而共享池的 turn 姿态
  （auto-approve）+ 存储武装会把可提示面以交互审批升起——无人能应答的卡把
  任务钉到 deadline。转发器在定时无人值守臂之后新增 windowless 臂：交互审批
  一律确定性 decline（deny，fail-safe；force_prompt hold 同样 decline——它
  请求的正是人，而这里没有人），不登记 pending、不弹审批事件；模型看到拒绝
  可改道，任务得以完成。定时无人值守臂保留在先（任务保存策略的非 force 确定性
  放行不变）。**typed ask（`request_user_input`）同臂收口（round-11 评审）**：
  `Event::UserInputRequired` 在 windowless 宿主上同样确定性取消
  （cancel_user_input，底座收口为工具结果），不登记 pending、不发
  `chat:user_input_required`——否则无人可答的输入卡把 agentic run 钉到整任务
  超时（报 timeout 而非可解释结果）。未来若为 headless 显式接入决策工作流
  （如 runtime 决策 API），该臂需随之收敛为「显式连接的消费者」判定。
- **composer `!` 不武装**：用户手敲的命令输入即批准（#5191），typed deny 仍
  硬拒，execpolicy/sandbox 仍是硬边界；武装只作用于模型来源调用。
- **子代理镜像主线**：继承 auto-approve 的子代理对 delegated typed-ask 也
  拒绝——子代理绝不静默执行武装主线要问的操作；held-call 的守卫 hold 路由臂
  为 fail-safe 前瞻（Bypass 下 plan decision 把 built-in gate hold 收敛为
  Block，今天实际可达的武装子代理面是 typed-ask 拒绝；评审修复如实标注）
  (`crates/tui/src/tools/subagent/mod.rs`)。

## 4. 审批面（interactive approval surface）

### 4.1 事件流与处置定序

底座对可提示工具发 `Event::ApprovalRequired` 后，转发器不再无条件自动批准，
而是经纯函数 `approval_surface_decision`
（`pinvou3-app/src-tauri/src/features/assistant/pending_approvals.rs`）定序，
以 TUI `resolve_approval_request_disposition` 为基础、Plan 防御臂有意更严：

```text
会话拒绝缓存命中（exact approval_key）        → Deny(session_denied)
Plan                                          → Deny(plan_mode)
会话授予缓存命中（grouping_key）且非 force_prompt → ApproveSilently（不发事件）
force_prompt（非旁路 hold）                    → ShowCard
Yolo 且开关关                                  → Deny(guardrail_ask_off)
其余（Yolo 开关开 / Auto）                     → ShowCard
```

- 缓存读路径带会话维度：授予/拒绝是**会话级**记忆，A 会话的授予/拒绝不得
  跨会话放行/连坐 B 会话（有跨会话负测试钉）。
- Plan 防御臂先于授予缓存（与 TUI legacy 顺序的有意分歧）：TUI 的 Plan 流
  从不产生审批事件；宿主侧 turn 中途可能切到 Plan，旧授予若仍静默放行，
  「Plan=只读」就被缓存击穿。硬拒方向 fail-safe 且零成本。
- 硬拒调 `deny_tool_call` 并广播 `chat:guardrail_denied`，`reason` 是稳定英文
  键（`session_denied` / `plan_mode` / `guardrail_ask_off`），前端 i18n 按键
  映射三语文案；payload 不带 input 原文，避免敏感参数进事件流。
- 弹卡先登记挂起再广播 `chat:approval_required`（字段与底座事件一一对应：
  `approval_id`、`tool_name`、`description`、`input`、`intent_summary`、
  `approval_key`、`approval_grouping_key`、`force_prompt`）。force_prompt 的
  hold 永不被缓存放行——只有人当面点过的这张卡能过。

### 4.2 卡片决策与作用域

ApprovalCard 三个决策走 `decide_approval` 命令（`app/commands/interaction.rs`）：

| 决策 | 缓存作用域 | 语义 |
|---|---|---|
| 允许（allow） | 无 | 仅此一次 |
| 本会话允许（allow_for_session） | lossy `approval_grouping_key` | 覆盖后续旗标变体（v0.8.37 语义；round-11 评审措辞精确化：词表命令按旗标变体归族，词表外的 shell 命令按基础词归族——同一基础词的**全部操作数变体**同族，路径承载面按更窄键归族——文件写按完整输入哈希、patch 族按触达路径集合哈希 + 主根——故敏感路径不会被词表外命令的宽族误放行） |
| 拒绝（deny） | exact `approval_key` | 换一个参数要重新请批，不连坐（#1617 语义） |

任何决策都先校验 decision 值（摘除登记不可逆，非法值原样 Err 不留痕迹），再
摘除挂起登记（engine 侧审批 id 随调用消亡，卡不得残留），engine 调用**成功后**
才写缓存——失败的点击不得替用户放行/拒绝后续同族调用。授权/拒绝缓存镜像
TUI 的作用域语义且**按会话隔离**（跨会话不得互相放行/连坐），两类缓存互不串
作用域；`clear_session` 只摘除本会话份额，不误撤销其他会话的授予。

### 4.3 登记簿生命周期

- 全部驻内存：进程重启后 engine lazy spawn，缓存随进程消亡，无需持久化。
  turn 终态 `clear_pending_for_terminal` 兜底清空该会话的**挂起卡**（取消/中断时可能没有
  逐条决策），并对每个被扫清的审批广播 resolved 形状的 `chat:approval_resolved`
  （decision = `unknown`）——桌面前端把未决卡收敛为 unknown 再由同 turn 终态清扫落
  cancelled，Web 端清除等待通告并落 tombstone；子代理审批 id 仍被摘出走确定性拒绝。
  授予/拒绝是**会话级记忆，跨 turn 存活**（「本会话允许」的语义，
  与 TUI 一致：TUI 只在换会话/换工作区时清），随会话删除在会话清理处理器经
  `clear_session` 摘除。前端 turn 终态同步把未决策的审批卡就地落为终态
  （cancelled），不再可点。
- 前端 remount / 切回会话时经 `get_pending_approvals` 重放审批卡（与
  `get_pending_user_inputs` 同一还原思路）；事件侧按 `approval_id` 幂等去重，
  后端同 id 重放原位替换、不重复出卡。
- 多端收敛：模式/开关切换统一广播 `chat:mode_changed`（桌面 emit + 远程转发，
  payload 带 snake_case `mode` 与会话解析后的 `ask_on_guardrail`），前端经
  epoch 保护的统一收敛点写回，在途旧读作废。审批/守卫/模式三类事件都进
  remote_control 的事件转发白名单（`RUST_FORWARDED_EVENTS`）；面向 Web 的
  RPC 命令仍受既有多智能体执行 denylist 管辖——本 PR 在 denylist 登记了
  十条新拒绝命令：四条模式/审批变更命令（`decide_approval`/
  `set_session_mode`/`set_ask_on_guardrail`/`set_plan_mode_next`），外加
  `web_access_codex_acp_prompt`——它不是模式/审批控制，而是外部 ACP
  Agent 的提示/轮次执行入口（`web_access_chat`/`submit_user_input` 的
  ACP 同类项），因同一「多智能体执行面只读」承诺被拒；同族另有五条
  ACP 孪生命令（`web_access_set_codex_acp_mode`/
  `web_access_set_codex_acp_config_option`/
  `web_access_respond_codex_acp_permission`/
  `web_access_respond_codex_acp_elicitation`/
  `web_access_cancel_codex_acp`；round-14/15/19 评审同批扩面）。round-16
  评审勘误：本节原写「五条」漏数了这批 ACP 孪生（方向 fail-safe：代码比
  文档更严）；并在
  `web_session_scope` 与 access-policy 登记了新表面，只读**策略**不变
  （多智能体执行面依旧拒绝写操作）。

## 5. 规则档（SafetyRuleProfile）

execpolicy 硬拒规则集按会话 mode 组装（`features/assistant/safety_deny_rules.rs`）：

| 档 | 服务车道 | 规模 | 组成 |
|---|---|---|---|
| Full | Plan / Auto（及一切无会话信息的调用方默认） | 8,763 条 | never-sensible 底线族 + 敏感族（逐文件凭据销毁、exfil 直传、持久化、sudo 等），与 pre-profile 组成逐字节一致（快照测试钉） |
| Floor | Yolo | 3,555 条 | 只保留 never-sensible 底线族，敏感族缺位 |

- **profile 只选择组装哪些规则族，绝不改写规则串、绝不 Deny→Ask 改标**：每条
  发出的规则保持 typed `Deny`，命中的族在一切审批姿态下照旧短路。武装会话对
  拒绝面的「弹卡还是静默拒」由底座 deny face 的武装映射决定（3.3 第 5 条），
  与 profile 正交。
- **敏感/底线分族按语义不按拼写**（v3.5）：解析 `C:\Users\me\...` 拼写的逐凭据
  **直传**面归敏感族（Full-only），与 `~`/`%userprofile%` 拼写的同族一致——
  此前它随解析宿主家族落在 Floor，使 Yolo 姿态取决于模型恰好写出哪种拼写。
  销毁面与裸根（整目录/整 profile）直传面在一切拼写上保持 Floor（与字面前缀
  族的既定取舍一致，测试钉）。
- Floor 缺敏感族是产品意图：Yolo 档不组装敏感 deny 面，只留「永远不合理」
  的底线（mkfs 全盘、sudoers 写等）。武装不恢复敏感面——武装只把**存在的面**
  （Floor 底线族的 deny 命中、repo-law 等 hold 面，即 §3.3 的五条武装面）
  映射为武装弹卡。Yolo 会话因此确实失去了敏感族的机械门，武装与否同，
  这是有意的取舍而非疏漏。
- **引擎车道**（`SafetyRuleProfile::for_engine_lane`）：无人值守引擎**恒为
  Full**——存储的 Yolo 是交互姿态，无人看卡恰恰是最不能拆机械门的场景；
  交互引擎（含定时会话的交互续段，桌面宿主）按 mode 取档。「无人值守」的
  两种形态都进 Full：scheduled run 引擎，**以及 windowless 宿主**
  （`run_windowless_host` 的 headless/agentic 车道——round-9 P1 修复：此前
  只有 scheduled 标志进档判定，`pinvou agent run` 复用存为 Yolo 的 GUI 会话
  会以 Floor 跑无人值守，凭据销毁/外传/持久化机械门整体缺席且无卡可补；
  spawn config 与热刷新共用同一 lane 判定，两侧都有源码钉）。
- 热换纪律：mode 改变触发 `Op::ChangeMode` + `SetPermissionRuleset` 同一发布
  序列；同档重发重建同一规则集，调用方无需追踪旧档。spawn 期武装在引擎条目
  发布前排队，第一轮即按会话车道运行；超级权限/连接器/技能开关的热刷新也按
  各自会话的档组装。

## 6. 模式状态与持久化

- 会话 mode 存内存 map + `_session_mode_states.json` sidecar（所有会话逐会话
  持久；legacy `_code_mode_states.json` 在新文件缺席时迁移并立即落盘）。每次
  会话内切换只写该会话记录；全局车道默认只由草稿态显式切换写（two-lane
  semantics：`set_mode_default` 写 settings.json 的 `mode_defaults.work` /
  `code_permission.last_mode`，会话内切换不回流全局）。保存失败沿命令返回
  路径以 `Err` 传播（评审 JensenChen28 5780647695）：桥/前端保持权威态并
  显式报错，不得把旧默认当成功收下的同时把芯片画成 target——否则物化出的
  会话按旧档运行而 UI 显示已切换。
- **`pre_plan_mode`（批准方案 ≠ 批准全自动）**：进入 Plan 时记录来时 mode，
  accept_plan 后回到它（fallback Auto）并经同一发布序列热同步；仅驻内存——
  重启后的 Plan 会话经 `resolved_default_mode` 重新解析，不把进程相对值钉进
  sidecar。headless 路径（`set_mode_and_persist`）要求落盘成功，Plan → Yolo
  的重开漂移按失败 run 处理。首次模式写入即 Plan 的未物化会话，铸条目按
  `resolved_default_mode` 解析（而非历史 Yolo 哨兵），accept 回到 chip 显示
  过的默认（Auto）——有行为测试钉。Web 面受理 accept_plan 前校验**将恢复
  的执行模式**（`get_mode_state` 投影 `post_accept_mode`，claim 恢复行的
  镜像）：将回退 Auto 的接受显式拒绝且不开 turn（评审 zhuowp 5780927743
  第三条；从 Auto 进入的 Plan 卡 mode === "plan" 门检放行却以 Auto 执行，
  而审批卡在 Web 面无决策面）。该可执行姿态门同时落在 **Rust Web RPC 服务端**
  （`validate_web_rpc_scope`）：`web_access_chat`/`edit_last_turn` 仅允许当前档
  Plan/Yolo，`accept_plan` 仅允许 `post_accept_mode` 为 Plan/Yolo（缺失/未知值
  一律拒绝，按桌面可变状态的瞬时类返回、重试取新鲜裁决），`web_access_chat`
  命令体另做一次同规则防御性校验；Web 桥面同样对缺失/未知 mode 与
  `post_accept_mode` fail-closed 为可重试的 posture-unknown 拒绝而非先受理再落
  Auto。遗留的原子 `web_access_create_session_and_chat`（创建未绑定默认 Auto
  会话并立即起轮，绕过姿态门）已从 Web access-policy 退休并在命令体显式拒绝；
  首轮必须经 `web_access_create_session` 物化后走受门的 `web_access_chat`。
- **`SerializableMode::Auto` 向后兼容（降级数据保全，评审 P2）**：旧侧车里
  的 `"plan"/"yolo"` 照常反序列化；**共享表永不写 `"auto"` 字面量**——与
  settings.json 车道的 `*_auto` 伴随旗同一纪律：显式 Auto 选择折叠为
  `"plan"` 落 `_session_mode_states.json`，真实选择以 `true` 旗记入
  `_session_auto_modes.json` 伴随表（写入顺序：先共享表、后伴随表；中断
  通常只会留下保守的 `plan`——唯一残窗是已带旗 Auto 的 **Plan 降档**：共享
  表条目本就写 `plan`，整个中断窗口落在伴随旗删除上，崩溃在删除前会留下
  `plan`+旗的孤儿组合，新二进制读回时按旗解析回 Auto——比用户显式选的
  Plan 宽一档但仍低于 Yolo，`sessions/mode_state.rs` 的写入注释登记为已知
  有界残窗）。因此「旧二进制 + 共享 PINVOU3_HOME」的降级不再
  付出整表隔离/从空表重建的代价：
  - **读路径**：pre-tri-mode 二进制整表 strict 反序列化**成功**；Auto 会话
    在其视图里保守降级为 Plan（逐项请批），其余会话的选择原样保留。
  - **写路径**：旧二进制的任何变更照常整表 mutate，不再触发隔离；其他
    会话的持久 mode 不离开活跃 sidecar。
  - **升级回读**：新二进制在 boot 装载与 `durable_mode_entry` 读取时叠加
    伴随旗（`plan`+`true` 旗 = 显式 Auto），旧二进制写过的表不丢 Auto
    选择；伴随旗不脱离映射条目复活——共享表条目缺失时以映射为准。
  行为钉：`session_auto_mode_is_downgrade_parseable_via_companion_flag`
  （旧词表 reader 整表可解析 + 旧二进制改写后 Auto 仍由伴随旗找回）。
- **旧写者兼容边界（显式兼容决策，评审 P2）**：旧二进制不识别伴随旗，
  它对共享表的写入不区分「坍缩 Auto 的被动重写」与「用户显式改选
  Plan」——因此 `plan`+`true` 旗在读回时一律按显式 Auto 升级。受支持的
  互操作边界由此划定：**旧二进制不能把带旗会话改选为 Plan**；需要回落
  Plan 须使用新版二进制（新代码的显式 Plan 写入会同步清除伴随旗）。有意
  不做 mtime 启发式、也不为旧写者扩展持久格式；该取舍经维护者确认后就此
  封存。
- 无持久记录时的默认解析矩阵：

| 会话形态 | 默认 |
|---|---|
| code 会话 / 绑定工作区的 plain 会话 | `code_permission.last_mode`（None → Plan） |
| 未绑定 plain 会话（工作车道） | Auto；显式选择的 work 车道全局默认（plan/yolo/auto）由前端在会话物化时套用为该会话自己的记录 |
| 无人值守定时引擎 / windowless 宿主 | 交互审批面不适用；规则档恒 Full（第 5 节） |

## 7. 模型知情（authority transition）

引擎逐轮记录 `<turn_meta>` 块上报过的姿态（`TurnMetaPosture`：mode、approval、
武装）。宿主在轮间改变 mode/姿态/武装时，下一块渲染且仅渲染一行：

```text
Authority transition (host): agent (Full Access, guardrail prompts armed) -> agent (Ask, guardrail prompts disarmed); reason: host_authority_change
```

轮中任意次 `ChangeMode` 翻转折叠为下一块的一次转换；姿态未变的轮零新增行
（#3947 byte-stable doctrine）。`/preview-request` 读同一引擎计算值，预览与
实线逐字节一致。该行只度量「站姿」变化：provenance 窄化轮（AgentMail、导入
转录等非权威输入）运行的是逐轮降低的姿态，由窄化回执行族（`Authority
narrowing:` / `Authority transition:`）如实上报——它们既不触发 `(host)` 行
（把逐轮窄化误标为宿主翻转），也不污染站姿 baseline（否则下一个权威轮会把
窄化解除渲染成一次无人做过的反向 host 翻转）。窄化判定跟随当轮是否实际产生
窄化事件（`narrowing.is_some()`）：站姿本就没有可降的 auto 权威（如 Ask）时
该轮不产生窄化事件，按权威轮处理——其渲染的数据始终为真；真正的宿主翻转落
在同一窗口时，由下一个权威轮从窄化前的站姿出发渲染。Auto-Review 下的窄化降级
（Auto→Suggest）与 Bypass 降级同样携带结构化窄化事件，不再静默。未改动前，姿态变更只能靠下一轮的常设姿态行被模型「观察到」，
行为突变（突然免批/突然要批）读起来没有解释；这一行让变更自述原因
（`crates/tui/src/core/authority.rs`，机制登记见底座 PR (b)）。

## 8. 测试与登记

- **底座**（CodeWhale#131）：本行为新增 24 条 `forkguard_` pin——提交
  `998ffe27e` 7 条 + 复审加固 6 条 + 评审修复 1 条 + 复审修复二 `5c13fc561`
  4 条（武装发布粘滞、armed composer 硬拒、armed Auto-Review 升级恒拒、
  preview 计划姿态与 live 线体哈希一致）+ 复审修复三 `f972884e5`
  2 条（runtime pump 尊重 force_prompt、NotStarted 不吞 transition）+ 复审修复四
  `b94cc3175` 2 条（sync 重置已上报姿态、isolated 轮不记录不消费）+ 复审修复五
  `1785dae15` 2 条（窄化 provenance 轮不误报 host 行且不污染 standing baseline、
  Auto-Review 窄化降级携带结构化回执），逐条钉住上述五个武装面、
  Auto-Review/Never 恒拒、授予缓存不可静默消费武装 hold、composer 不武装、
  子代理两个镜像面、transition 渲染/折叠/预览一致与武装不可回滚。
  forkguard 行为名总数 255 → 279（候选头口径）；重钉后的维护头
  `11cba403d` 全库普查为 **301**（增量来自随 #123/#124/#129/#133/#134/#135
  合入的既有钉，非 #131 自身）；门禁命令
  `cargo test -p codewhale-tui --lib --locked forkguard_ -- --test-threads=1`
  （复审修复五头 `1785dae15` 实测 264 过 / 0 挂，既有 fail-closed pin 原样绿；
  维护头实测 285 过 / 0 挂；
  协议 crate 71/0 含新增遗留 ChangeMode 载荷 serde 钉）。
  计数口径（round-8 L10-5）：279 是候选头**行为名**普查（`forkguard_*` 独立测试名，
  同名多处出现计一），264 是该头**实测通过的测试用例数**（一个行为名可派生
  多个用例/参数化，且 24 条候选新增钉在该头已含），两数不必相等；301/285 为
  重钉后维护头的同口径普查与实测。
  24 条逐名：
  `forkguard_armed_full_access_forced_hold_resolves_to_prompt`、
  `forkguard_armed_full_access_hold_prompts_instead_of_blocking`、
  `forkguard_armed_repo_law_hold_prompts_instead_of_blocking`、
  `forkguard_armed_full_access_typed_ask_rule_prompts_instead_of_auto_running`、
  `forkguard_armed_sandbox_escalation_prompts_instead_of_failing_closed`、
  `forkguard_armed_deny_face_becomes_guardrail_prompt_unarmed_stays_block`、
  `forkguard_armed_child_refuses_delegated_typed_ask_even_under_auto_approve`、
  `forkguard_turn_authority_install_never_rolls_back_published_arming`、
  `forkguard_authority_transition_between_renders_the_host_change`、
  `forkguard_turn_meta_authority_transition_renders_only_on_change`、
  `forkguard_live_turn_meta_builder_reads_the_pending_transition`、
  `forkguard_preview_manifest_hashes_the_same_authority_transition_line_the_wire_sends`、
  `forkguard_apply_change_mode_status_suffixes_report_the_arming_change`、
  `forkguard_turn_start_detector_records_the_posture_and_renders_the_transition_once`
  （评审修复新增，逐字节咬住 detector 的记录与一次性消费；deny-face 钉扩展
  Auto-Review 恒拒面）、
  `forkguard_pending_arming_survives_arming_free_authority_publishes`、
  `forkguard_armed_composer_shell_keeps_the_hard_deny_face`、
  `forkguard_armed_auto_review_escalation_stays_fail_closed`、
  `forkguard_preview_transition_uses_the_planned_posture_not_the_stale_session`
  （复审修复二新增，四条均突变验证转红）、
  `forkguard_pump_never_auto_approves_a_force_prompt_hold`、
  `forkguard_a_not_started_turn_neither_consumes_nor_records_the_transition`
  （复审修复三新增，两条均突变验证转红），
  `forkguard_sync_session_clears_the_recorded_turn_meta_posture`、
  `forkguard_an_isolated_turn_neither_consumes_nor_records_the_transition`
  （复审修复四新增，两条均突变验证转红；本波第三项修复扩展 pump 钉的载荷断言、
  不新增钉名），
  `forkguard_a_provenance_narrowed_turn_neither_emits_the_host_line_nor_pollutes_the_baseline`、
  `forkguard_an_auto_review_turn_narrowed_by_provenance_still_records_its_narrowing`
  （复审修复五新增，两条均突变验证转红）。
- **应用侧**：`forkguard_approval_surface_record_dedupes_by_approval_id` /
  `forkguard_approval_surface_remove_returns_entry_and_cleans_empty_session` /
  `forkguard_approval_surface_grant_and_denial_scoping` /
  `forkguard_approval_surface_clear_session_wipes_memory` /
  `forkguard_approval_surface_decision_truth_table`（处置真值表逐行钉），`forkguard_ruleset_profile_
  full_is_the_pinned_composition` / `_floor_keeps_floor_drops_sensitive` /
  `_sudo_toggle_interplay_unchanged` / `_floor_engine_behavior` /
  `_engine_lane_forces_full_for_unattended_runs` / `_floor_count_is_pinned`
  （Full 8,763 沿用既有 `rule_snapshot_is_stable` 快照——round-13 的
  resolved-home 尾斜杠 exfil 面补 7 条后由 8,729 重钉，round-15 评审 C 的
  Windows 尾反斜杠 tilde 拼写面补 6 条后定于 8,742，round-19 评审的花括号
  拼写面 `${home}\` 补 3 条后定于 8,745，round-20 评审的整机 home 词元
  `${env:userprofile}`/`%homedrive%%homepath%`/`%homepath%` 裸与尾反斜杠
  双拼写补 18 条后定于 8,763，Floor 3,528 同批由
  3,521 重钉、round-15 定于 3,534、round-19 定于 3,537、round-20 定于
  3,555；车道矩阵另有专测），加 sessions/commands 域的开关持久化与
  默认播种回归；前端 lane 覆盖三态芯片、开关与 ApprovalCard。
- **登记**：fork-guard 的 `EXPECTED_HEAD`/`EXPECTED_COMMITS` 与指纹表
  （`scripts/fork-guard.sh`）、`docs/fork-modifications.md` T2 增补随本 PR
  Stage-4 提交落地；CodeWhale#131 已以 squash `e2a0e14fd` 合入公开维护分支，
  gitlink 与 `EXPECTED_HEAD` 随 main 重钉（消费时为 `11cba403d`，其后 main 经
  #152/#156 跟进至 `8e8d52fdb`；本 PR 重基后随行该头，再经消费批 #157
  （session-reader 只读分类）进至 `687358f7e`。round-16 评审勘误：链条其后继续
  `687358f7e → cc2adf8ef`（2026-11-24，21 提交）`→ 44142616a`（2026-11-28，
  +7），现值以 `docs/fork-modifications.md` §0 公开维护头行为准；历史口径见
  `docs/fork-modifications.md` 的 2026-10-31 消费基线节、2026-11-12 跟进节与
  2026-11-24 基线跟进节）。

## 9. 已知边界

- **辅助对话（aux）的模式初始化与 Web 准入**：aux 车道没有自己的模式控制
  （面板从不激活会话，父会话的模式芯片到不了它），其模式记录在创建与复用
  两个入口按父会话当期有效档初始化（Auto 以安全档 Plan 替代——Web 准入门
  拒绝的姿态；显式 Plan/Yolo 原样继承，Yolo aux 经门放行——aux 车道本身
  强制零工具）。pre-tri-mode 时代物化的 aux 记录在首次复用时补初始化，且
  只对「确认缺席」的记录生效：瞬时读故障、解析损坏、隔离态一律跳过（unknown
  is never absent in a write path），下次打开面板自愈；已有持久档（含从
  已切换父会话继承的 Yolo 钉）是既有选择，复用永不重解析。补初始化走
  `set_mode` 的尽力持久化档，落盘失败由下一次复用重试闭合（评审
  JensenChen28 5801173510 + 5802339766）。
- **旧写者不能把带旗会话改选为 Plan**：`plan`+伴随旗的读回一律按显式
  Auto 升级（旧格式无法区分「坍缩 Auto」与旧版显式 Plan，见第 6 节的
  兼容决策）；这是有意封存的互操作边界，不是缺陷。
- **Web 端显式不支持审批卡**：四类事件已进 Relay 转发白名单
  （`src/platform/web/access-policy.json`：approval_required /
  approval_resolved / guardrail_denied / mode_changed）。Web bridge 不渲染
  审批卡：`decide_approval` 在 access-policy 是前向兼容登记，Web 桥面没有
  导出、今天没有调用者（round-13 评审更正：`set_session_mode` 与
  `get_pending_approvals` 自 round-9 起已有 Web 调用方——会话物化的车道
  默认落点与 bootstrap 补读在途审批；`set_ask_on_guardrail` 仍是前向兼容
  登记）——桌面双车道（原生 + 代码）才是审批决策的产品面。**审批请求在
  Web 端不是静默的**：`chat:approval_required` 显式落
  一条三语系统通告（unsupported-capability 信号），`chat:guardrail_denied`
  照稳定键映射三语文案，`chat:mode_changed` 走权威收敛点让芯片跟随；一个
  等待审批的 turn 在 Web 端表现为「看得见原因的等待」（桌面决策或 Web 用户
  停止生成），不是无反馈转圈。**收敛与终态清扫**：`chat:approval_resolved`
  （allow/allow_for_session/deny/unknown）清除匹配的等待通告并记录按会话隔离的
  tombstone（在会话工作集之外记录，LRU 回收缓冲不会丢抑制；与桌面共用一个有界
  tracker：512 硬上界同时约束 tombstone 与在途 pin 集合，在途重放快照窗口内落下的
  tombstone 优先于未钉条目保留，关窗释放 pin 并 trim，会话删除按 sid 清扫），
  晚到的 `get_pending_approvals` 快照与 live `chat:approval_required` 重放都按
  tombstone 过滤；后端 turn 终态清扫与 `chat:done` 前端终态清扫也会移除残留等待
  通告并 tombstone 其 id，避免已结束 turn 的等待通告复活或悬挂。完整 Web 审批
  工作流仍是后续项。
- **审批面跨进程重启不保真**：挂起卡与授予/拒绝缓存是进程内存；重启后 turn
  重新请批（engine 侧审批 id 本就随进程消亡）。这是有意取舍，不是持久化缺陷。
- **Web 端一次性 Yolo 确认只覆盖显式芯片切换**（round-16 评审补登记；
  round-32 勘误定界）：逐次重弹确认覆盖的是**显式芯片进入 Yolo** 的路径——
  Web 桥面的 code-permission 偏好存取是显式 stub（`getCodePermissionPrefs`/
  `confirmCodeYolo` 返回 null），`needsYoloConfirmation` 对显式切换恒真
  （fail-closed 方向），确认持久化只在桌面命令路径存在。但**持久化的车道全局
  默认**（`mode_defaults.work` / code 车道 `last_mode` = yolo，经
  `set_mode_default`、CLI 或手改 settings.json 写入）在会话物化时直接套用、
  **不经确认对话框**——桌面与 Web 一致，物化路径的 Yolo 落地不重弹该门。
- **`ask_on_guardrail_default` 无产品 UI**（round-16 评审补登记）：全局
  「守卫命中时询问」默认只能经 settings.json 手改或 IPC 设置（getter/setter
  命令与播种/镜像机制完整并有钉）；前端没有任何入口读写该偏好。
- **aux 会话的 ask 开关自父会话播种（round-24 L16-2 补登记）**：aux 无自有
  模式控制，其「守卫命中时询问」开关在创建与复用两入口按父会话**当期有效武装
  状态**播种（`seed_aux_ask_from_parent`），而非 §3.1 的全局
  `ask_on_guardrail_default`；侧车覆盖只作用于尚无 mode 条目的会话。
- **共享模式表读失败按空表处理（方向不变，round-24 L06-F3 补登记）**：
  `load_session_mode_states` 对已存在但不可读的表文件按空表继续（现大声记
  日志；五个引导装载臂的静默跳过已全部补齐日志）。空表意味着显式选择缺席——
  各会话经伴随旗/`last_mode`/默认解析，持久化为 Plan 的会话可能回读为 Yolo
  的 `last_mode`。常规损坏由写路径隔离，此窗仅覆盖「文件存在但不可读」。
- **规则匹配器成本（上游边界，round-24 L09 量化）**：deny 规则匹配为逐规则
  线性扫描（底座 `codewhale-execpolicy` 的 `check()` 每次调用重新解析前缀并
  逐条比对）——Full 档实测 `exec_shell` 单调用 32ms（简单）/145ms（链式）；
  Floor 4.5/19ms（三态 Floor 相对 Full 约 7× 收益）。成本随敏感拼写线性
  增长；修复属底座边界（上游先行），本 PR 不引入回归。
- **多智能体引导期的默认解析曾先于 code 判定注册（已闭合，round-24 勘误）**：
  `_multi_agent.json` 的引导装载曾在 store 构造期用 `resolved_default_mode`
  铸条目，而 code-session predicate 在 Tauri setup 后段才注册——从未切换过
  mode 的多智能体 code 会话重启后可能显示 Auto（而非 Plan）。该缺口已由
  `implicit_startup_default` 闭合（`reconcile_code_default_modes`：
  store.rs/mode_state.rs，predicate 注册时统一重解析引导期条目，行为钉见
  features/sessions/tests.rs）——本台账早期版本的「永不重播种/属后续项」
  表述描述的是修复前状态，特此更正。
- **辅助会话的父历史抓取曾因 Plan 钉不可用（消费端分类缺口，已随底座
  消耗闭合）**：aux 的 `mcp_session-reader_read_session`（scoped 父历史
  读取）曾被消费引擎的 MCP 适配器归类为非只读（child 的
  `is_mcp_read_helper` 白名单不认识 fork 的 session-reader 工具），钉死
  的 Plan 姿态在执行/审批前就拒绝它——aux 面宣称的父历史抓取曾确定性
  拉空。分类在消费端；host 规则集是 deny-only、开不出 allow 豁免，钉
  本身不可移（web 拒 Auto、Yolo-on-web 更差），持久修复只能落在 child
  侧：fork 的第一方只读 session-reader 读面已进入 child 的 read-helper
  白名单（消费分类统一：CodeWhale `cc2adf8ef`，随 gitlink `44142616a`
  交付；早期文本归因于 PR #157/`687358f7e`——那次消耗只扩了静态
  白名单面、未达消费准备路径，归因有误已更正，见 §8 登记行），
  钉死的 Plan 姿态恢复放行 scoped 读；精确名匹配下其余 MCP
  工具分类不变，通用门禁未放宽（store 侧 `pin_aux_mode_from_parent`
  源注同步改述）。
- **Yolo Floor 的质量边界（「分族按语义」主张的三处已知偏差，方向均保守）**：
  Floor = never-sensible 底线族（3,555 条），Sensitive 面只在 Full 出现。
  缺敏感族与武装正交，武装与否一律缺席（见第 5 节）：武装只转换存在的面，
  Floor 从未有过敏感面可转。
  三处如实标注：(a) sudo 命令词块是 Sensitive 面——Yolo 静默放行
  未枚举的 `sudo` 特权变更（武装与否同；Auto/Plan 对同操作 typed-Deny；
  枚举了危险载荷
  的仍被 Floor 的 rm 族覆盖）；(b) 逐凭据直传面（`curl -T ~/.ssh/id_rsa …`）
  在 Yolo 下缺席而非弹卡——只有批量外传根（整目录/整用户主目录）留在 Floor；
  (c) Windows `win_native_rules` 家族（Floor 内 2,796 条）含逐凭据销毁
  拼写（`del …\.ssh\id_rsa`），其 POSIX 语义孪生 `rm * ~/.ssh/id_rsa` 被
  shed——同一行为 Windows 静默拒、POSIX 静默过（Windows 更严，无安全
  损失，但 Yolo 的拒绝面按 OS 不对称）。三处都是刻意取舍且有钉；把 (a)
  移入 Floor 或对 (b)/(c) 做语义拆族是产品决策，待拍板后随计数钉
  （3,555/8,763）一起翻。(d) round-16 评审补登记：persistence/injection
  词汇按整族 shed（`reg add …\currentversion\run`、`sc create`、
  `schtasks /create` 等零日常 FP 的持久化拼写，与 `crontab -e` 等高 FP
  拼写同族进 Sensitive）——Yolo（武装与否同）静默放行注册表 Run 键等持久化
  写；逐凭据销毁清单携带的非凭据敏感绝对路径（`rm /etc/shadow`、
  `/etc/sudoers*`）同样按族 shed。与 (a)-(c) 同一粒度问题、同一保守
  方向，拆族同为产品决策。
- **定时/无人值守引擎的模式热同步残余**：显式 `set_session_mode`/
  `set_ask_on_guardrail` 对正在跑定时任务的引擎发出的 `ChangeMode` 热同步
  没有像 `SetDisallowedTools` 广播那样的无人值守屏蔽（round-16 评审）：
  在途定时轮次的常驻审批姿态可在两次 profiled send 之间被放宽。缓解仍在：
  规则集恒 Full（`for_engine_lane`），产生的任何 ApprovalRequired 仍由
  forwarder 的无人值守臂确定性应答（绝不弹卡），下一次 scheduled send
  重新按 profile 推导姿态。残余仅限窗口内的常驻姿态，方向永不滑向弹卡。
- **`decide_approval` 的姿态残余**（round-32 补登记）：`decide_approval` 信任
  已升起的卡，决策时不复核会话当期姿态——切到 Plan 之前升起的卡仍可被放行
  （引擎侧 Plan 只读归一是兜底；方向上至多多一次静默授予）。已在命令处登记。
- **多智能体 Web 承诺的作用域**（round-32 补登记）：多智能体执行 denylist
  覆盖的是执行与姿态面；上下文变更命令（`equip_persona`/`update_persona`/
  `create_persona`/`session_mount_collection`/`session_add_mounted_collection`/
  `save_session_persona_events`）对多智能体会话上的已配对客户端仍可 Web
  写入，不在该承诺的作用域内（与 aux carve-out 同类，是有意登记的取舍）。

