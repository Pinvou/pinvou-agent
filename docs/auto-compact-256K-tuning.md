# Auto Compact 调参记录 (Qwen3.6 + 256K context)

> ⚠️ **方案部分已被 [`docs/context-compaction-设计.md`](./context-compaction-设计.md) 取代**（2026-07-02）：本文的
> B1/B2 fork patch（`_Nk` 名字后缀派生窗口 + `context_input_budget` 按窗口分级）已被
> 上游 v0.8.65 吸收进 `route_budget`/`RouteLimits`，新方案改走探测 `max_model_len` →
> `active_route_limits.context_tokens` 官方口子，零 fork。本文保留作**推导史料**
> （尤其倒置 bug 的发现过程、Codex review 历程、大工具输出 bound 结论仍有效）。
>
> **2026-11 回填注记**：本文已重新回填进文档树留档（[`docs/context-compaction-设计.md`](./context-compaction-设计.md)
> 文首"已从当前文档树移除"的说明已同步修正）。另注：下方「当前实测阈值与修正」节内的加粗句「实际生效以本节为准」
> 记录的写死阈值（`token_threshold=190K`、`auto_floor_tokens=60K` 等）也已过时——现行
> 阈值由 `derive_compaction_threshold` 按模型窗口动态推导
> （`features/assistant/platform/bridge.rs`），推导脉络仍以本文为史。另注：下文提到的回归测试
> `compaction_threshold_stays_below_emergency_budget`（app 侧 `bridge/mod.rs` 测试）已随本仓库
> PR #91「压缩阈值按探测窗口推导」重构移除（⚠️ 注：该 PR 编号系 2026-07-24 历史重建前的旧编号，
> 现仓库编号体系的 #91 已是另一 PR；以引号内标题「压缩阈值按探测窗口推导」为准）——现行 `bridge.rs` 认为其
> 「threshold + 20K margin ≤ budget」不变式混用了两把口径不一致的度量尺（跨尺伪不变式），
> 同一防倒置场景现由 `forkguard_compaction_threshold_below_emergency_all_windows` 测试锁定。

日期：2026-05-19
背景：用户问"我现在 context 是 256K，auto compact 应该如何触发，不需要手动触发"。

## TL;DR

底座 CodeWhale **已经在 turn_loop preflight 内置了 should_compact 触发**（写档时点 turn_loop.rs:90，勿按现树查；现行触发原语为 `compaction::compaction_pressure_reached_with_billed`，见 `core/engine/turn_loop.rs` 与 `compaction.rs`），按 `token_threshold` 直接调 `compact_messages_safe` 走 LLM 摘要。但对 pinvou3 + Qwen 原生配置仍不工作，根因有二：

1. 模型名 `qwen36_35b` 没 `_Nk` 后缀，`context_window_for_model` 返回 `None` → preflight 二级保险 (`recover_context_overflow`) 静默禁用。
2. 即便（B1 修复 `_Nk` 作用域后）加了后缀让底座识别 256K，`context_input_budget` 仍按 `TURN_MAX_OUTPUT_TOKENS = 262K` 算 input budget（⚠️ 写档时点常量；现行 route 级为 `API_MAX_OUTPUT_TOKENS = 65,536` + `route_output_reservation` 按窗口档位计）→ `256K - 262K - 1K = 负数` → 同样返回 `None`，emergency 路径静默禁用。

会话只会一路涨到 vLLM `max_model_len` 撞墙报 400。

## 当前实测阈值与修正（2026-06-03 核对）

> 本节是对照**写档时点代码**(当时 submodule HEAD = `9c8e4826`,晚于本文初版 `7e5288e3`;gitlink 随对齐批次持续前移（本文订正时点为 `687358f7efde`，2026-11-28 批次对齐后为 `44142616aa`，2026-12-08 对齐后为 `cf38ab2c8`，2026-12-10 对齐后为 `75b08f7e4`，2026-12-11 对齐后为 `8f6cdac70f`，2026-12-15 对齐后为 `d931822621`，2026-12-17 对齐后为 `a4ece58d9e`，2026-12-24 对齐后为 `feda321208`，2026-12-31 对齐后为 `a58c68ee59`）,本节行号属 `9c8e4826` 时代——`7e5288e3` 为 2026-07-24 重建前哈希,本地对象库不可解析、公开仓 Pinvou/CodeWhale 可解,下文其余 `7e5288e3` 引用同此)逐行核对后的更新。下方「全套修复」「Codex review 历程」是设计/推导记录,保留不动;**实际生效以本节为准**。（⚠️ 双底座口径（r20 订正）：下表 230,400/24,576 系 fork 底座 env/route 接线后的口径——公开对照树 `9c8e4826` 的引擎不读 `DEEPSEEK_MAX_OUTPUT_TOKENS`、`effective_max_output_tokens` 硬帽 min(窗口/2, 65,536)，同场景 E=189,440（即上文核对段之值）；fork 接入完成前（:201 B2 自述「没有 wire 给 engine」）亦同。「以本节为准」仅对 env 接线后的 fork 底座成立。）

### 修正历程（2026-06 核对 → 重调）

初版文档(2026-05-19)假设 `DEEPSEEK_MAX_OUTPUT_TOKENS=16384`、emergency budget ~239K、`token_threshold=200K`。核对当前代码发现 output 已漂到 65,536 → budget 落到 **189,440**,而 200K > 189,440 → **触发顺序倒置 bug**(见下)。本轮做了两件事:① 修倒置;② 重估 output 预留 64K→24K。

**关键 bug:两条触发顺序倒置 → nice 路径死掉**

turn_loop 一个 turn 内:先判 `should_compact`(写档 era `9c8e4826` 约 :90-91),后判 emergency 预检(约 :192-193;文中旧行号 :116/:201 为更早快照,勿按现树查),但度量/阈值不同:
- **should_compact**(nice LLM 摘要):可摘要**子集** > `token_threshold − pinned` ⟹ **总量 > ~token_threshold + 近4条**。
- **emergency**(强制 `recover_context_overflow`):**全量** input > `context_input_budget`。

只要 `token_threshold ≥ context_input_budget`,emergency(全量度量 ≥ 子集)就必然先越线 → should_compact 永远轮不到 → 每个长会话都走 emergency 强制路径("Emergency context compaction",重试 2 次救不回硬报 `context_overflow`)。

**修复①:`token_threshold` 200K → 190K**;锚定不变式 `token_threshold + 20K margin ≤ context_input_budget`,由回归测试 `compaction_threshold_stays_below_emergency_budget`(按 `max_output_tokens()` 动态算 budget)锁住。

**修复②：本地 vLLM 的 `max_output_tokens` 由 64K → 24K**（⚠️ 写档时点口径——现行 route 级声明按窗口档位计算、机器写入的 24576 已被归一化让位，见 Round 4 节的写档时点口径注；`route_limits_for_model` 与 L1 harness 一致；正式 App 不再通过全局 env 限制云端模型）。
- 依据:系统 prompt(写档时点 `bundle/instructions.md` §4，现树已拆分为 `instructions-{shared,work,work-bound,code}.md` 四件；≤8KB/≤16KB 分块规则文本本身未随任何可核树留存——四件与 `e34024e62` 的 instructions.md 均无此条文)**强制大产物分块写**——write_file skeleton ≤8KB → append_file chunks **≤16KB/次**;Pinvou 审查 skill 把单写 >20KB 判 `CRITICAL`（⚠️ 2026-11-19 r22 注：该 skill 条款同样未随任何可核树留存——全库与公开 API 搜索均不可解，仅同源口径转述）。thinking 关 → 单次回复 ≈ ≤16KB chunk ≈ **3-5K tokens**。
- 对本地 vLLM，64K 是 ~4x 设计上限的过度预留。24K 覆盖 ≤16KB 设计 + 弱模型偶尔超写到 ~24KB 的 margin，同时把**输入预算 189K(74%)→ 230,400(90%)**，自动压缩更晚触发、保留更多历史。云端 route 不复用该本地预算。

### 完整阈值表（fork 底座 env/route 接线口径的本地 vLLM，output=24K；非 9c8e4826 公开树口径，见上注）

| 阈值/常量 | 值 | 作用 | 层级 |
|---|---|---|---|
| auto_floor_tokens | 60,000 | should_compact 下限,低于不压缩 | ① 下限 |
| **token_threshold** | **190,000 (~74%)** | should_compact 放行 LLM 摘要主线 | ② nice 主路径,总量 ~195K 触发 |
| context_input_budget | **230,400 (90%)** | emergency 强制压缩硬天花板 = 256K−24,576−1,024 | ③ 安全网 |
| emergency 时 token_threshold / auto_floor | min(190K, budget−1) / **0** | 强制压缩(绕地板) | ③ |
| **effective_max_output** | **24,576 (24K)** | 本地 vLLM route 显式输出上限及预留（写档时点，现行见 Round 4 节注）；云端由底座/provider/route 能力计算 | — |
| CONTEXT_HEADROOM | 1,024 | 余量 | — |
| MAX_CONTEXT_RECOVERY_ATTEMPTS | 2 | emergency 救不回才报 overflow | ③ |
| KEEP_RECENT / MIN_SUMMARIZE | 4 / 6 | 保留近 N 条 / 最少摘要条数 | — |
| capacity controller | enabled=false | 主动风险护栏,故意关 | — |
| cycle 子系统 | enabled=false | checkpoint-restart,故意关(saturating_sub bug) | — |
| 上游默认 token_threshold / floor | 800K / 500K | 被 bridge 覆写,256K 上永远撞不到 | — |

本地 256K vLLM 稳态（总量 token，从小到大）：`60K 下限 < ~195K should_compact(nice) < 230,400 emergency(网) < 256K 墙`。

> 本地 vLLM 单次回复 ≈ ≤16KB chunk ≈ 3-5K tokens ≪ 24K 输出预留，设计上不会截断；云端不受该 24K 本地 route 上限约束。

## 全套修复

> ⚠️ **本节数值为初版(2026-05-19)记录,部分已被上文「当前实测阈值与修正」覆盖**:
> `token_threshold` 200K→**190K**、`DEEPSEEK_MAX_OUTPUT_TOKENS` 16384→**24576(24K)**、
> emergency budget→**230,400**、commit 7e5288e3→当前 HEAD `9c8e4826`。
> 下文保留作**设计/推导过程记录**,实际生效以上文表格为准。

bridge 2 处 + fork 2 处 + 前端 1 处 + L1 harness + 回归测试：

### A. pinvou3-app/src-tauri/src/bridge/mod.rs

- **compaction**：`token_threshold = 200_000`（256K × ~78%）、`auto_floor_tokens = 60_000`（默认 500K 地板撞不到，必须降到 should_compact 能放行的水位）。turn_loop:90 的 preflight `should_compact` 直接吃这俩参数。
  - ⚠️ `auto_floor_tokens` 只是 should_compact 的"低于则拒绝"下限，**不是"超过启动 prune"的上限**（codex round 3 finding 2）。`prune_tool_results` 是 `compact_messages_safe` 内部的第一步，必须 should_compact 先返回 true（≥200K）才会跑。60K–200K 区间什么都不做。
- **capacity controller**：保持上游 default = off（**不**打开）。
  - 第一版误开 capacity 是被 codex round 1 误导 + 没看到 turn_loop:90 的 preflight。round 2 codex 抓出 capacity 的 `low_risk_max` / `medium_risk_max` 是 **p_fail 风险阈值**而非 `context_used_ratio`，且 `p_fail` 公式里 context 只占 15% 权重（35% action + 30% tool + 20% ref + 15% context），打开后会让"复杂工具轮"在 context 远低于 200K 时触发 `VerifyAndReplan` / `VerifyWithToolReplay` 改写会话——这不是 auto compact 想要的。
  - turn_loop:90 的 preflight should_compact 已经是干净的 context-pressure 触发，根本不需要 capacity。
- **cycle 子系统**：覆写 `enabled = false`。
  - 上游默认 true，但 `cycle_manager.rs:184` 算 `trigger_floor = window saturating_sub reserved_response_headroom_tokens` 用的 reserved 是 `TURN_MAX_OUTPUT_TOKENS + 1024 = 263_168`，对 256K 窗口减出 0；接着 `threshold.min(0) = 0`（per-model override 也救不回来，因为是 `min`），`active_input_tokens >= 0` 永远成立 → **每轮 turn 结束都做 briefing + 归档 + 重置 messages**（codex round 3 finding 1）。
  - pinvou3 用 compaction 路径管 context，cycle 是另一套（checkpoint-restart），关掉避免双系统冲突 + 上游 saturating_sub bug。理论上 fork B4（让 cycle 也按窗口分级算 reserved）能根治，但 cycle 对 pinvou3 是冗余子系统，关掉够用。
- **LOCAL_VLLM_MODEL**：改 `qwen36_35b_256k`（后缀让 fork B1 派生 256K 窗口）。
- 加回归测试 `default_model_window_recognized_by_engine` 锁住"默认模型必须被底座识别窗口"。

### B1. CodeWhale fork（已 commit 7e5288e3）

`context_window_for_model`（models.rs:221，`7e5288e3`/`9c8e4826` 同值；2026-11-18 订正）把 `_Nk` hint 检查从 deepseek 分支内部**移到所有 vendor 分支前面**。让任意 vendor 模型名都能通过 `_Nk` 后缀声明窗口。hint 用 kilo × 1000 算，256k → 256_000，与实际 262_144 差 6K（2%），在压缩计算精度内可接受。

### B2. CodeWhale fork（同上 commit）

`context_input_budget`（engine/context.rs:388 @`7e5288e3`；`9c8e4826` 为 :377——2026-11-18 订正）的"reserved output"项按窗口分级：

- `window ≥ 500K`（V4-class）：仍用 `TURN_MAX_OUTPUT_TOKENS` —— 保持上游 V4 interleaved thinking 的保守预算契约（被底座 engine 测试锁定——写档时点实存名 `effective_max_output_tokens_caps_api_request_for_large_window_models`（:928）/ `internal_context_budget_tiers_reserved_output_by_window`（:947）；2026-11 核验注：原引名系写档前文本所引的 `internal_context_budget_unaffected_by_api_request_cap`——该名实存而非混写（`d4185ede5` 2026-05-06 引入、`9c8e48260`（即写档时点快照提交）随测试退役移除，故现树与写档时点快照树 0 命中）；句中两名为同一 500K 分支契约在写档时点快照的实存名（`engine/tests.rs:928`/`:947` 可复核））
- `window < 500K`（自托管/小窗口）：使用 route-effective 输出上限；本地 vLLM route 显式携带 24K，未显式声明的云端 route 落到底座普通请求上限，并继续受 provider/catalog/route 能力收窄。App 不再默认注入 `DEEPSEEK_MAX_OUTPUT_TOKENS`。

副作用：`context_input_budget` 签名简化为 `fn(model: &str) -> Option<usize>`，三处调用点（turn_loop / capacity_flow / engine）同步删第二参数；`recover_context_overflow` 删 `requested_output_tokens` 参数。

### C. 前端 token-bar 隐藏

`pinvou3-app/src/index.html` 给 `.token-bar` 加 `hidden`，`pinvou3-app/src/styles/chat.css` 加 `display: none` 双保险。auto compact 不需要用户看 context 压力指示。

### D. L1 harness 默认模型同步

`pinvou3-app/src-tauri/tests/l1_dialog_harness.rs:445`（写作期行号，现树 :520——2026-11-20 r23 订正：r22 的「约 :538」系误改——:538 是 `fn set_var_if_unset` 定义行，r20 原锚 :520 精确）默认 `DEEPSEEK_MODEL=qwen36_35b_256k`，与 bridge / run-dev 一致。

### E. ops（用户做一次）

vLLM 启动加 `--served-model-name qwen36_35b_256k`。OpenAI-compat API 协议要求 `model` 字段匹配 served name，不改的话启动后立刻报 `model_not_found`（显式失败，不会再有静默退化）。

## 触发线全景（本地 256K vLLM，output=24K）

```
0K ─────── 60K ──────────────── ~195K ───── 230,400 ──── 256K
            │                     │            │           │
            │                     │            │           └─ vLLM max_model_len 硬墙
            │                     │            └─ emergency 兜底
            │                     │               (recover_context_overflow,全量 input
            │                     │                > context_input_budget=230,400 强制 compact)
            │                     └─ turn_loop preflight should_compact (写档时点 nice 主路径;现行触发原语见文首 TL;DR)
            │                        触发 compact_messages_safe (内部先 prune_tool_result
            │                        再决定 LLM 摘要)。总量 ~195K 触发
            └─ auto_floor=60K:低于此不压缩(护极短会话 / prefix cache)
```

稳态（按总量 token）：

- **0–60K**：完全不动（auto_floor 下限,护 prefix cache）
- **~195K**：`should_compact` 放行（写档时点判据；现行触发原语见文首 TL;DR）→ `compact_messages_safe`(nice 主路径)
  - 内部先 `prune_tool_results`（机械去重旧工具结果），剪完回到阈值下就直接返回，**省一次 LLM**
  - 否则做 LLM 摘要：末尾 4 条 + 工作集相关 pin 保留 + 旧消息总结成 system block
- **230,400**：emergency 兜底（绕 floor 强制压缩，最多重试 2 次，救不回报 `context_overflow`）
- **256K**：vLLM 硬拒（理论上 emergency 已救回）

> 关键不变式:`token_threshold(190K) + 20K margin ≤ context_input_budget(230,400)`,由回归测试
> `compaction_threshold_stays_below_emergency_budget` 按 `max_output_tokens()` 动态算 budget 锁住——
> 改 output 预留(影响 budget)或 token_threshold 导致倒置都会被它挡下。
> （⚠️ 快照口径：上述测试已随文首注退役——跨尺伪不变式；现行守卫为 `forkguard_compaction_threshold_below_emergency_all_windows`。）
> 本地 vLLM output=24K 的依据见上文「修复②」（系统 prompt 强制 ≤16KB 分块写，单次回复 ≈ 3-5K tokens）；云端不套用该值。

## 大工具输出的上下文 bound（A1 调研结论:不需额外配置，2026-06-03）

担心"单个大工具输出(几十 K 的 grep/read)一步污染上下文、跳过 nice 压缩直奔 emergency"。调研结论:**底座已防住,无需配 large_output_router / workshop**。

**底座每-工具-结果截断(始终生效):** `turn_loop.rs`（写档 era HEAD `9c8e4826` 约 :1847/:1880，文中旧行号 :1970/:2004 勿按现树查）对**每个**工具结果调 `compact_tool_result_for_context`,产出的压缩版(`output_for_context`)才进 `session.messages` 喂模型;全文只给前端显示(`tool_call.set_result`)。
- 档位由窗口决定(`context.rs` 判定约 :248-252):`window ≥ 500K` 用大限(180K 字符),否则小限。**pinvou3 256K < 500K → 硬压到 `TOOL_RESULT_CONTEXT_HARD_LIMIT_CHARS = 12,000` 字符/结果**(head/tail snippet + 元数据摘要)。(⚠️ 时代口径:档位数字为 `9c8e4826` 时点;现行 per-result 内联预算改为窗口 3%×4 字符、上限 `TOOL_OUTPUT_INLINE_MAX_CHARS = 100_000`(route_budget.rs `route_inline_char_budget`),256K 约 31K 字符/条;「大工具输出会被截断」的结论本身仍有效。)
- 即单次工具输出进上下文 ≤ **~3-4K tokens**,**跳不过 nice(~195K)→ emergency(230,400)的 ~35K 缺口**。

**`large_output_router`(#548——重建前内部仓库编号，非本仓 #548；/ workshop)是冗余且不完整,不要开:**
- synthesis 子 agent **没实现**:`registry.rs`（`7e5288e3` :155-163；`9c8e4826` 注文起 :156）注释 "For now we produce a structured header + truncated preview **without a live API call** … A follow-up can wire in the Flash client"；合成 prompt builder 未实现——2026-11-18 订正：原注「`#[allow(dead_code)] // 未来 Flash 合成用`」系写档误注，任何可核树均无此文（实文为英文注释），所谓"配 synthesis 模型"无对象可配。
- 它实际只做"截断到 **1,200 字符** + 存 workshop 变量 `last_tool_result`",比底座的 12K head/tail snippet **更激进、丢更多上下文**。`EngineConfig.workshop` 默认 `None`,保持关闭即可。(⚠️ 时代口径:「1,200 字符」为 `7e5288e3`/`9c8e4826` 时点值;现行 `large_output_router.rs` 以 `DEFAULT_LARGE_OUTPUT_THRESHOLD_TOKENS = 32,768` token(≈98K 字符)作为内联/合成门槛,workshop 变量仅存原始输出作诊断、`promote_to_context` 未实装;唯一残留为 classic 输出回滚开关后的 `tools/registry.rs:191` 1,200 字符字面量(现行默认路径不可达)——「冗余且不完整,不要开」与 `EngineConfig.workshop` 默认 `None` 的结论均仍成立。2026-11-20 订正)

**残留极端情况:** 一个 turn 里十几个大工具**并行**调用,collective 仍可能凑够 ~35K 跳过 nice —— 此时 emergency 接住(走强制路径,不崩),概率极低,不值得为它加冗余 workshop。

> 结论:tool-output 这条线**保持现状**(靠底座 12K/结果截断 + truncate.rs spill + `retrieve_tool_result` 按需取回)。task A1 据此关闭。

## fork PR roadmap

B1 + B2 都是上游友好的改动，可独立 PR：

| Patch | 文件 | 行数级 | PR 卖点 |
|---|---|---|---|
| B1 | models.rs:221 | ~5 行 | 让 `_Nk` hint 适用于任何 vendor，自托管 / 第三方部署友好 |
| B2 | engine/context.rs:388 @`7e5288e3`（`9c8e4826` :377）+ 调用方 | ~25 行 | 修 < 500K 窗口模型 input budget 为负 → None 的静默禁用 bug，含双路径回归测试 |

按 `docs/fork-policy.md` 的上游回流约束处理。fork 总 patch 量 ~30 行，已 commit 在 CodeWhale submodule（`pinvou3-patches` branch tip = `7e5288e3`），父仓库 gitlink 已 stage。（2026-11 注：`pinvou3-patches` 为内部仓分支、`fork` remote 指内部 fork，均不在本仓库；`7e5288e3` 为重建前哈希，本地不可解析、公开仓可解，见文首注。）

## Codex adversarial review 反馈历程

**Round 1（先关 capacity / 后开 capacity 的来回过程）**

我最初担心 200K token_threshold 没生效，因为只看到 capacity_flow 里的 `apply_targeted_context_refresh` 调 should_compact，没看到 turn_loop:90 那条更直接的路径。于是错误地打开 capacity controller 想"激活"200K 阈值。codex round 1 也没指出这个误判，反而抓了"默认模型没带 _256k 后缀"作为高优 finding。

**Round 2（codex 抓出 capacity 危险 + 我自己发现 turn_loop:90）**

codex 抓出 capacity 的 ratio 阈值是 p_fail 不是 context_used_ratio，且 enable 后 VerifyWithToolReplay / VerifyAndReplan 会改写会话。verify 时翻 turn_loop.rs 才发现 :90 早就有 should_compact 触发。回到最简设计：capacity off，靠 turn_loop:90 内置 preflight。

**Round 3（codex 抓出 cycle 每轮触发 + docs prune 假承诺）**

codex 抓 cycle_manager.rs:184 在 256K 窗口下 `trigger_floor=0`（saturating_sub reserved 263K 后归零），每轮 turn 后都 briefing/归档/重置 messages —— B1 让 qwen36_35b_256k 派生窗口反而踩了这个二次坑。同时抓出"60K-200K 本地 prune 区间"是 docs 虚构的；prune_tool_results 是 compact_messages_safe 内部的，60K 是 floor 不是启动线。

修复：bridge 关 `cycle.enabled = false`（与 capacity 同理：上游默认 on 但对 pinvou3 + 小窗口模型有 bug），docs 校准触发线。

教训：每次扩展底座识别（B1 让派生路径生效）都要同时审 cycle / capacity / compaction 三个相互独立的"context 管理子系统"是否都按窗口分级算预算。底座是为 V4 1M context 设计的，把它接到 256K 窗口必然踩边缘条件。

**Round 4（历史方案：生产路径 wire max_output_tokens，现已被 route 级预算取代）**

codex 抓 `build_dt_config` 没 export `DEEPSEEK_MAX_OUTPUT_TOKENS`。`effective_max_output_tokens` 只读这个 env，clean env 启动时（用户直接双击 Tauri app，不走 `run-dev.sh`）返回 fallback：
- `min(window/2, API_MAX_OUTPUT_TOKENS) = min(128K, 64K) = 64K`

→ B2 算 `context_input_budget = 256K - 64K - 1K = 191K`（写档时按 64K=64,000 十进制粗算；严格按 `API_MAX_OUTPUT_TOKENS = 65,536` 应为 189,440，与上文初版文档核对段（2026-05-19 假设勘误处）的 189,440 同口径（非 B1 段；B1 段仅记 `256_000` 十进制窗口口径）。而非文档承诺的 ~239K），preflight emergency 提前约 48K 触发，长 turn 可能因输出预算太满而被强制压缩或 provider 400。`PINVOU3_MAX_OUTPUT_TOKENS` 和 `prefs.advanced.max_output_tokens` 的接入点（`Pinvou3Bridge::max_output_tokens()`）建好了但**没有 wire 给 engine**。

当时的修复是在 `boot()` 中补写全局 `DEEPSEEK_MAX_OUTPUT_TOKENS`。PR #210（本仓库，2026-08-13 合入「fix(chat): 放开云端模型输出上限，落底座 64K 兜底」；lib.rs 守卫注释「PR #210 移除全局注入」自证）后该方案已撤销：全局变量会同时限制云端模型；现在本地 vLLM 由 `RouteLimits.output_tokens=24576` 显式约束（⚠️ 写档时点口径：现行 LocalVllm 上机器写入的 24576 已作为遗留哨兵被 `normalize_route_limits` 归一化为 None、让位给窗口档位——`prefs/mod.rs` 测试明言 "a legacy machine-written local 24K is normalized to unset and takes the window tiers"；24576 现仅为进程级 `max_output_tokens()` 请求预算默认，不钳 route 声明，现行档位见 Windows 手册 §10 注），云端未声明输出上限时落到底座/provider/route 能力，boot 与 release 默认环境均不再注入该变量。L1 harness 仍可为本地测试显式设置 24K。

同时 round 4 把 bridge 自己的 compaction 注释里 "60K-200K 区间纯本地去重" 也删了（round 3 只改了 docs，bridge 注释漏改）。

教训：用户控制的 prefs/method（`max_output_tokens()`）必须真接到 engine 跑的路径上；不接就是死代码。Tauri app 生产路径和 dev 脚本路径要在测试里覆盖到。

**Round 5（codex 抓出 boot 测试隔离）**

codex 抓 `boot_wires_deepseek_max_output_tokens_env` 测试直接调 `Pinvou3Bridge::boot()`，会 ensure ~/.pinvou3 + 解包 bundle + 写 settings.json，没拿 `paths::tests::ENV_LOCK`、没 set 临时 PINVOU3_HOME，跟既有测试隔离约定相冲突。修复：抽出 `wire_max_output_tokens_env()` helper，boot 调它，测试改用 `fixture_bridge().wire_max_output_tokens_env()` 不走 boot，无 disk 副作用。

**Round 6（codex 抓出 submodule push 部署断点）**

codex 抓父仓库 staged gitlink 指向 `7e5288e3`，但 `pinvou3-patches` 分支领先 `fork/pinvou3-patches` 7 commit —— 包含 7e5288e3 在内的所有 [pinvou3-fork] 改动都未 push。如果先 commit/push 父仓库，干净 clone / 部署机做 `git submodule update` 会失败。

修复：`git -C CodeWhale push fork pinvou3-patches`（fast-forward，7 个 commit 全是 fork 工作流 patches，最新一个是 B1+B2 7e5288e3）。push 完成后远端可达，父仓库可以 commit gitlink。

## 验证

（以下为重建前内部仓运行记录，现树不可复跑）

- `cargo check -p pinvou3-tauri` ✅
- `cargo test -p pinvou3-tauri --lib` **51/51** ✅（含 round 4 新增 `wire_max_output_tokens_env_sets_default_then_respects_existing`）
- `cargo test -p deepseek-tui --lib context_budget` 3/3 ✅（V4 路径不变 + 256K 路径）
- `cargo test -p deepseek-tui --lib context_window` 4/4 ✅（B1 兼容性）
- CodeWhale `pinvou3-patches` 已 push 到 fork remote（HEAD = 7e5288e3）✅

未做：实际 256K 会话端到端验证。需用户：
1. vLLM 重启时带 `--served-model-name qwen36_35b_256k`
2. 重启 pinvou3 跑长对话
3. 观察 ≥200K 时是否自动出现 "Auto-compacting context..." status，以及末尾保留 + summary 拼回的 session_updated
