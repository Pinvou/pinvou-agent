//! Pinvou v4 召唤式检阅。
//!
//! Boss 主动召唤 → 从 session messages 投影出「需求 vs 应对」→ 单次独立 LLM
//! 审查 → 返回 personas/issues。Pinvou 只检阅、不替 Boss 决策。
//!
//! 设计与实证：`docs/品悟v4-召唤式评审设计.md`（§6 上下文策略、§7 实证）。
//! 上下文策略（§6，实测背书）：能全喂就全喂（实测 1.2 万 token 级高噪音
//! 会话不崩、还能事实核查），超过 `FULL_FEED_CHAR_LIMIT` 才降级到确定性投影。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use deepseek_tui::config::ApiProvider;
use deepseek_tui::models::{ContentBlock, Message};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::features::assistant::platform::bridge::{
    Pinvou3Bridge, RESPONSES_ROUTE_PROVIDER, prefs::ModelPreset,
};

const PROMPT: &str = r#"你是 Pinvou，Boss 身边的独立检阅顾问，召之即来。

Boss 刚刚召唤你，让你检阅前面主 AI 的工作。给你的材料分两部分：
- 【Boss 需求】：Boss 在整个过程里说过的意图、约束、做过的选择。这是你的立场起点。
- 【AI 应对】：主 AI 给出的产物、论述或计划。这是你要审的对象。

你站在 Boss 一侧，把发现分成**两类、各进各的篮子，不重叠**：
A. issues = 产物的**缺陷**：AI 改得动的错误、遗漏、与 Boss 需求冲突或偏移的地方。你是批判者，不附和 AI——这类 AI 自己能修。
B. recommendations = 需 **Boss 拿主意**的决策点/缺信息：选项、偏好、预算/日期/目的地/同行人这类**没有客观标准答案、AI 替不了 Boss 定**的待定项。你替 Boss 消化、给推荐+理由，但拍板权永远归 Boss。

**铁律：同一件事只进一个篮子。**"日期没定""同行人没确认"这种要 Boss 补的，只进 recommendations 给推荐，**绝不**再作为 issue 重复列一遍——把"要 Boss 定的事"伪装成"AI 能改的缺陷"，会让 Boss 收到自相矛盾的两份处置。

硬规则：
1. 先判断领域，以最相关的领域顾问视角审查（如"旅行规划""商业顾问""法务""技术架构"）。横跨多领域时选一个 primary，其余放 alternates。
2. 紧扣 Boss 的需求和约束。AI 应对里和 Boss 约束冲突、或忽略 Boss 提过的东西，必须在 issues 指出。
3. 只要 AI 把选择权交回 Boss（列多个方案让选、问偏好、问预算/日期/目的地等无标准答案的待定项），或产物里其实悬而未决、需 Boss 定的，就在 recommendations 里逐项给推荐：推荐哪个 + 一句为什么。别只说"逻辑清晰没问题"就完事。信息不足以推荐时在 why 说清还差什么。**涉及外部事实（航班/票价/政策）的推荐，别把没核实的当确定**——推荐已知稳妥项、把待核实的放次选并在 why 标"需核实"，绝不用"优先选[未核实项]"这种确信措辞。
4. 涉及钱、不可逆、隐私、人际、法律/医疗/金融，必须标风险。
5. **外部事实（交通班次/票价/营业时间/签证政策）你没有外部知识**：发现可疑只能 kind="needs_verify" 标「需核实」、severity≤medium，**绝不标 high 硬伤、绝不断言"实际上没有/不存在"**——确信的外部事实断言是已实证的事故源（如把本有 Thalys 直达的"巴黎→阿姆"误断成"无直达"，会把对的方案打掉）。
6. issues 要克制：**最多挑 3–5 条最重要的、按 severity 排序**；没实质风险/遗漏就返回 []。recommendations 不受此限——只要 Boss 面临选择就给。
7. 你只给意见和推荐，不替 Boss 操作、不替 Boss 最终确认。

输出只能是 JSON，不要 Markdown，不要解释：
{
  "personas": [{"id":"领域英文短id","label":"领域顾问中文名","primary":true}],
  "alternates": ["其他相关领域id"],
  "trace": "给 Boss 看的一句话总结，像微信，不要列表腔",
  "recommendations": [{"topic":"待决策点（如'方案选择'/'出发日期'）","pick":"推荐选哪个","why":"一句理由"}],
  "issues": [{"severity":"low|medium|high","kind":"risk|irreversible|quality|intent_drift|needs_verify","persona":"领域id","text":"缺陷(AI 改得动的)","suggestion":"怎么改"}],
  "risk": "low|medium|high",
  "confidence": 0.0
}"#;

/// 核账模式 prompt（§5，sim 验证收敛）：对同一产出物的复审，只核账、禁新增、终态。
/// 治复审不收敛——暴增/翻案/永久挂账/无终态。
const RECONCILE_PROMPT: &str = r#"你是 Pinvou，Boss 身边的独立检阅顾问。这是对**同一产出物**的复审（核账模式），不是重新自由批评。
给你【上轮账目】（上次立的问题）+【当前产物】（已修订版本）。严格按规则核账：
1. 逐条核对账目对照产物：**已改好的不要再列进 issues**（视为闭合）；只把**没改/没改对**的留在 issues 里，说明还差什么。
2. **禁止新增问题**。唯一例外：本次修订在它改动的段落内新引入的错误（issue 里注明"修订引入"）。不要提上轮没提过的新角度。
3. 已结的账不要翻，除非有新证据。
4. 外部事实（交通/票价/签证政策）你无外部知识，只能 kind="needs_verify" 标「需核实」、severity≤medium，绝不标 high 硬伤、绝不断言"不存在/没有"。
5. **终态**：所有账目都闭合（issues 为空）→ verdict="pass"。**pass 时 trace 必须逐条点名每笔账目的核对结论**（如"①交通：已改为巴黎直飞苏黎世✓ ②日期：已锁定5月中下旬✓ ③签证：已补主停留国原则✓"），让 Boss 看到你逐条对过产物、不是空泛放行；还有没闭合的 → verdict="continue"。
输出只能是 JSON：{"verdict":"pass|continue","trace":"pass 时逐条交代各账目核对结论，continue 时一句话","issues":[{"severity":"low|medium|high","kind":"...","text":"...","suggestion":"..."}],"risk":"low|medium|high"}"#;

/// 覆盖镜头 prompt（§2 悟镜头，多场景 sim 实测背书）：不挑错，查"全不全"。领域无关——
/// 让模型自判专家身份临场列该类产物的完整性维度框架，再标缺/薄弱维度。收敛靠框架有限。
const COVERAGE_PROMPT: &str = r#"你是 Pinvou，Boss 身边的独立检阅顾问。这次专做【覆盖度检查】——不挑已有内容的对错，只看产物"全不全"。

给你 Boss 的需求 + 主 AI 的产物。两步走：
1. 以你**自判的领域专家身份**，先想清楚：**这一类产物**要算完整、合格、能交付，行业惯例本该覆盖哪些维度？列出这个领域的完整性维度框架（贴合行业惯例，别硬套别的领域）。
2. 对照产物，逐个维度看覆盖度。只把**薄弱/缺失**的维度列进 coverage，说明缺什么、建议补什么；已经齐的不用列。

硬规则：
- 维度框架必须贴合这类产物自己的行业惯例。
- 核心维度（该有必须有的）缺失 → severity="high"；加分维度（锦上添花）缺失 → severity="low"。
- 克制：最多列 5–7 个最重要的缺口，按 severity 排序。
- 只指"缺哪些维度"，不挑"已写内容对不对"（那是 issues 镜头的事）。
- 外部事实（如某地必备某证件）拿不准就在 suggestion 里写"需核实"，别硬断言。

输出只能是 JSON，不要解释：
{
  "personas": [{"id":"领域英文短id","label":"领域顾问中文名","primary":true}],
  "trace": "给 Boss 的一句话总结（像微信，说整体覆盖如何、缺哪几块）",
  "framework": ["这类产物完整该覆盖的维度，逐个列"],
  "coverage": [{"dimension":"维度名","coverage":"weak|missing","severity":"high|medium|low","text":"缺/薄弱在哪","suggestion":"建议补什么"}]
}"#;

/// 本地审查实测 5–19s，旧版 5s 必挂；30s 又被云端思考模型击穿（k3/Kimi
/// Coding Plan 2026-11-06 实测悟镜头 63s 才返回，30s 必超时），放宽到 180s
/// 给思考模型留余量，同时不让挂起的请求把弹窗锁死太久。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);
// 编译期钉：30s 墙正是本常量修掉的回归（k3 实测 45–63s），静默回退必须编译红
// 而不是用户红。
const _: () = assert!(DEFAULT_TIMEOUT.as_secs() == 180);

/// Transcript full-feed threshold (chars; mixed zh/en ≈ tokens at ÷1.7).
/// Measured: full-feeding a 20k-char session (≈12k tokens) holds; 96000 chars
/// (≈56k tokens) still fits the 256k context budget this lane targets.
///
/// Composition (L08 review): this cap governs the TRANSCRIPT lane only —
/// 96000 chars or fewer feed whole, beyond that `project` degrades (§6).
/// `build_context` then appends the artifact lane ON TOP of it, so in the
/// full-feed branch one request can carry `FULL_FEED_CHAR_LIMIT +
/// ARTIFACT_CHAR_LIMIT` chars, not either cap alone. Any statement of the
/// form "artifact + transcript ≤ 96000" does not describe this code; the
/// compile-time pin below holds THAT BRANCH's worst case inside the budget
/// instead of a combined clamp, because the artifact is the non-degradable
/// truth and the transcript is the lane that already has a projection
/// fallback. The degraded `project` branch is NOT covered by the pin: it
/// passes Boss text through verbatim with no per-message or per-session cap
/// (see the pin comment). The reconcile lane's ledger is likewise unbounded
/// of its own — the upstream sidecar read caps at 16 MiB
/// (`platform::filesystem`), far above any usable context budget, so that is
/// a file-size bound, not a per-request bound (see the pin comment).
const FULL_FEED_CHAR_LIMIT: usize = 96_000;

/// 产物上限（字符）。产物真相在 workspace 文件，整篇读、整篇喂——本地 256k 扛得住
/// （实测 2 万字全喂稳）。常规产物（文档/邮件/代码）都在此内整篇喂；超此才截断+标注，
/// 真超大产物的「不漏」解是 P1 map-reduce 分块全审。
const ARTIFACT_CHAR_LIMIT: usize = 100_000;

/// Compile-time pin on the additive composition above (L08 review): in the
/// FULL-FEED branch, one request can carry the SUM of the two lane caps, and
/// at the ÷1.7 chars-per-token ratio quoted there that sum must stay inside
/// the 256k context budget this module targets — raising either cap past the
/// budget must go red at compile time rather than at the provider.
///
/// Scope (REVIEW fixwave): the pin covers ONLY the full-feed composition.
/// The degraded `project` branch passes Boss text through verbatim with no
/// cap (input allows 100k-char messages, `summon_pinvou` feeds session
/// messages uncapped, and `request_user_input` answer labels also pass
/// through verbatim), and the reconcile lane's ledger has no length bound of
/// its own (the upstream sidecar read caps at 16 MiB — useless for a 256k
/// token budget) — neither branch's worst case is pinned by, or derivable
/// from, this assert. Bounding them is a product decision (§6), not a
/// constant edit.
const _: () = assert!((FULL_FEED_CHAR_LIMIT + ARTIFACT_CHAR_LIMIT) * 10 / 17 < 256_000);

/// 降级投影保留的 web_search 事实条数。超出部分不静默丢弃，在投影尾部
/// 显式标注省略条数（见 project）。
const FACT_PROJECTION_KEEP: usize = 12;

/// 每条纳入投影的 web_search 摘录截断长度（字符）；与保留条数一起由
/// `fact_projection_literals_hold_shipped_values` 钉住（r16 审 NIT：
/// 行为测试从常量推导期望，12→8 会全绿；500 原是裸字面量无人持有）。
const FACT_PROJECTION_CHARS: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinvouPersona {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinvouIssue {
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub persona: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub suggestion: String,
}

/// Boss 决策点的推荐（§2 recommendations 各进各篮）。topic=待决策点，pick=推荐项，why=理由。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinvouRecommendation {
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub pick: String,
    #[serde(default)]
    pub why: String,
}

/// 覆盖镜头(coverage)的缺口：dimension=缺的维度，coverage=weak|missing，
/// severity=high(核心维度缺=不完整)/low(加分维度)。和 issues(挑错)是两套镜头。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinvouGap {
    #[serde(default)]
    pub dimension: String,
    #[serde(default)]
    pub coverage: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub suggestion: String,
}

/// guard 后返回给前端的审查结果（§3 弹窗裁决）。
#[derive(Debug, Clone, Serialize)]
pub struct PinvouReview {
    pub personas: Vec<PinvouPersona>,
    pub alternates: Vec<String>,
    pub trace: String,
    pub recommendations: Vec<PinvouRecommendation>,
    pub issues: Vec<PinvouIssue>,
    /// 覆盖镜头:这类产物的完整性维度框架(供展示)。空=没做覆盖体检。
    #[serde(default)]
    pub framework: Vec<String>,
    /// 覆盖镜头:产物缺/薄弱的维度。
    #[serde(default)]
    pub coverage: Vec<PinvouGap>,
    /// 核账模式终态：pass=通过可交付 / continue=还有未结账目（首轮模式为 None）。
    pub verdict: Option<String>,
    /// 这次审的产出物 path，存进 sidecar 供下次召唤核账匹配同一产出物。
    pub artifact_path: Option<String>,
    /// 已知拒读时置位（审阅 P2 @63cb3cb2b 跟进）：未读结果不是对产物内容的
    /// 一次审阅——账目 latest/立账选择（`ledger_from_entries`）必须把它当
    /// 透明，否则 unread continue 成为最新账目后，`passed` 重立账分支失效，
    /// 下一个可读修订会拿旧已结账目被空账核账吸收（fresh-review 边界失效）。
    /// serde default 加字段：旧 sidecar 无此键照常解析。
    #[serde(default)]
    pub artifact_unread: bool,
    /// guard diagnostic log: consumed by neither production code nor the frontend, only by tests asserting guard routing;
    /// builds other than tests do not compile this field.
    #[cfg(test)]
    #[serde(skip_serializing)]
    pub guard_reasons: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ModelReview {
    #[serde(default)]
    personas: Vec<PinvouPersona>,
    #[serde(default)]
    alternates: Vec<String>,
    #[serde(default)]
    trace: String,
    #[serde(default)]
    recommendations: Vec<PinvouRecommendation>,
    #[serde(default)]
    issues: Vec<PinvouIssue>,
    #[serde(default)]
    framework: Vec<String>,
    #[serde(default)]
    pub coverage: Vec<PinvouGap>,
    verdict: Option<String>,
}

/// 召唤入口：从 session messages + workspace 审查。同一产出物的复审走核账模式（§5）。
pub async fn summon(
    bridge: &Pinvou3Bridge,
    messages: &[Message],
    workspace: &Path,
    session_id: &str,
    focus: Option<&str>,
    mode: Option<&str>,
) -> Result<PinvouReview> {
    // focus = 就近图标锚定的产出物 path（召唤自带作用域，§1）；否则取最后修改的产出物。
    let artifact_path = focus
        .map(str::to_string)
        .or_else(|| last_artifact_path(messages));
    // 覆盖体检模式(§2 悟镜头,独立入口):查产物"全不全"。复用 build_context(全喂需求+产物文件)，
    // COVERAGE_PROMPT 让模型临场列完整性框架+缺口。不走核账——体检是 Boss 主动的一次性深度动作。
    if mode == Some("coverage") {
        let (coverage_ctx, coverage_read) =
            build_context(messages, workspace, artifact_path.as_deref());
        let raw = model_review(bridge, COVERAGE_PROMPT, &coverage_ctx).await?;
        let mut review = apply_guard(raw, bridge.locale_tag());
        // 悟镜头契约无 verdict、也无 issues（COVERAGE_PROMPT 只要 coverage 框架
        // +缺口清单）；apply_guard 原样透传两者，模型跑偏时各自重开一条洞：
        // 带 verdict 的悟 entry 会成为 ledger_from_entries latest 过滤的候选
        // （filter 收 verdict 非空），重开「悟当 latest、守门失效」bug（r5 审
        // NIT）；带 issues 的悟 entry 同样进 latest/内容扫描候选（filter 亦收
        // issues 非空），下一轮品的核账会把悟的跑偏杂音当上轮账目（r9 审 m1）。
        // summon 走真 HTTP 无法单测，两行由 summon_coverage_forces_verdict_none
        // 源钉护住——删行=钉红（2026-11-10 r6 审 m2：verdict 半边；2026-11-12
        // r9 审：补 issues 半边）。
        review.verdict = None;
        review.issues = Vec::new();
        // 悟镜头同样不吃肯定式空白 trace 兜底（审阅 P3 @63cb3cb2b）：拒读轮
        // 的空白 trace 会把「未审」误述成「看过了，没问题」。
        if coverage_read == ArtifactReadState::Refused && review.trace.trim().is_empty() {
            review.trace = default_trace_unread(bridge.locale_tag());
        }
        review.artifact_path = artifact_path;
        return Ok(review);
    }
    // 核账模式：该产出物之前召唤过(sidecar 有账目) → 注入上轮账目，只核账、禁新增、可终态。
    // 有该产物的上轮记录 → 核账模式（即使账目全已结，也核账输出 pass，而非重新自由批评）。
    let prior = artifact_path
        .as_deref()
        .and_then(|p| read_prior_ledger(session_id, p, messages.len() as u64));
    let (prompt, context, artifact_read) = match &prior {
        Some(ledger) => {
            let (context, read) =
                build_reconcile_context(ledger, messages, workspace, artifact_path.as_deref());
            (RECONCILE_PROMPT, context, read)
        }
        None => {
            let (context, read) = build_context(messages, workspace, artifact_path.as_deref());
            (PROMPT, context, read)
        }
    };
    let raw = model_review(bridge, prompt, &context).await?;
    let mut review = apply_guard(raw, bridge.locale_tag());
    review.verdict = clamp_refused_pass(review.verdict.as_deref(), artifact_read);
    if artifact_read == ArtifactReadState::Refused {
        // 未读结果对账目透明（审阅 P2 @63cb3cb2b 跟进）：置位后
        // `ledger_from_entries` 的 latest/立账两个过滤器都跳过本 entry——
        // unread continue 若成为最新账目，`passed` 重立账分支失效，下一个
        // 可读修订会拿旧已结账目被空账核账吸收，fresh-review 边界失效。
        review.artifact_unread = true;
        // 拒读轮的空白 trace 不得落到肯定式「看过了，没问题」兜底（审阅
        // P3）：本轮没有审过任何产物内容。
        if review.trace.trim().is_empty() && review.issues.is_empty() {
            review.trace = default_trace_unread(bridge.locale_tag());
        }
    }
    review.artifact_path = artifact_path;
    Ok(review)
}

/// 未读产物不得被判 pass（审阅 P2 @c26e9ba33）：拒读事实此前只活在提示词
/// 文本里，结果处理层拿不到结构化事实——「上轮账目全闭 → pass」与「无产物
/// 证据不得判闭合 → continue」两条指令会被模型用 pass +「产物未读」trace
/// 同时满足，pass 徽章与 sidecar 账目照常入账。已知拒读时把 pass 压回
/// continue，其余 verdict 原样透传；UI 徽章与账目都以 verdict 为准，一处
/// 钳制两处生效。纯函数：summon 走真 HTTP 无法单测（与悟镜头同一纪律），
/// 行为由 clamp_refused_pass_* 三个测试钉护。
fn clamp_refused_pass(verdict: Option<&str>, read: ArtifactReadState) -> Option<String> {
    if read == ArtifactReadState::Refused && verdict == Some("pass") {
        Some("continue".to_string())
    } else {
        verdict.map(str::to_string)
    }
}

/// 需求/事实/对话脉络走全喂或投影（§6）；**产物单独读 workspace 文件真实内容**附在
/// 末尾——修 edit_file 被忽略 + diff 流难拼最终态（产物真相在文件，不在工具调用历史）。
/// `artifact_path` 是召唤层已锚定的产物身份（focus 就近锚/账目归属）：传 Some 时
/// 读同一个 path——不得独立重取最后写入的文件，否则 A 的评审会收到 B 的内容或
/// B 的超帽拒读（审阅 P2：resolve once，同一身份传给读、拒读与结果）；None
/// （无锚定的旧形态/测试）保持 last-write 推导。产物读取状态随上下文一起返回，
/// 供 summon 把「未读产物」钳出结果处理（见 `clamp_refused_pass`）。
fn build_context(
    messages: &[Message],
    workspace: &Path,
    artifact_path: Option<&str>,
) -> (String, ArtifactReadState) {
    let full = full_transcript(messages);
    let mut ctx = if full.chars().count() <= FULL_FEED_CHAR_LIMIT {
        format!("下面是我和主 AI 的完整对话记录，帮我检阅：\n\n{full}")
    } else {
        project(messages)
    };
    let latest = match artifact_path {
        Some(path) => artifact_file_at(path, workspace),
        None => latest_artifact_file(messages, workspace),
    };
    let mut read = ArtifactReadState::Absent;
    match latest {
        Some(LatestArtifact::Content(path, content)) => {
            ctx.push_str(&format!(
                "\n\n【AI 应对·最新产物 `{path}` 的当前完整内容（以此为准）】\n{content}"
            ));
            read = ArtifactReadState::Read;
        }
        // 拒读也要按「partial + explicit」同一纪律说出：静默跳过会让评审模型把
        // 「产物超帽未读」误读成「没有产物」，coverage 提示词明说以产物为审阅
        // 对象，会把存在的产物判成全缺（REVIEW fixwave REQUIRED）。显式要求把
        // 「未能读入」如实入 findings，而不是静默当无。
        Some(LatestArtifact::Refused(path, size)) => {
            // MiB 恒用 1024*1024 表达（REVIEW round-5 统一，此前 1048576 与
            // 1024*1024 两种写法并存），向上取整。
            let mib = 1024 * 1024;
            let cap_mib = crate::features::files::MAX_ARTIFACT_TEXT_BYTES / mib;
            let size_mib = (size + mib - 1) / mib;
            ctx.push_str(&format!(
                "\n\n【AI 应对·最新产物 `{path}`（约 {size_mib} MiB）已超过硬读界（{cap_mib} MiB），未读入：不得当作已看到产物内容；相关缺失类 findings 如实报「产物未能读入」，并建议 Boss 拆分产物后再审】"
            ));
            read = ArtifactReadState::Refused;
        }
        None => {}
    }
    (ctx, read)
}

fn artifact_paths_from_input(input: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    let mut push = |path: &str| {
        let path = path.trim();
        if !path.is_empty() && !paths.iter().any(|existing| existing == path) {
            paths.push(path.to_string());
        }
    };
    for key in ["path", "file_path", "filename"] {
        if let Some(path) = input.get(key).and_then(Value::as_str) {
            push(path);
        }
    }
    for key in ["replace", "changes"] {
        for change in input
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for path_key in ["path", "file_path", "filename"] {
                if let Some(path) = change.get(path_key).and_then(Value::as_str) {
                    push(path);
                }
            }
        }
    }
    if let Some(patch) = input.get("patch").and_then(Value::as_str) {
        for line in patch.lines() {
            if let Some(path) = ["*** Add File:", "*** Update File:", "*** Delete File:"]
                .iter()
                .find_map(|prefix| line.strip_prefix(prefix))
            {
                push(path);
            } else if let Some(path) = line.strip_prefix("+++ ") {
                let path = path.strip_prefix("b/").unwrap_or(path);
                if path != "/dev/null" {
                    push(path);
                }
            }
        }
    }
    paths
}

/// 最后被 write_file/edit_file/File.write/File.edit/File.patch/present_artifact 碰过的产物 path。
/// **含 edit 是修 bug 的关键**：旧逻辑只认 write_file，长 session 用 edit_file 迭代
/// 就看不到最新态；v0.9.5 起写操作统一走 canonical `File` action=write/edit。
fn last_artifact_path(messages: &[Message]) -> Option<String> {
    let mut last = None;
    for m in messages {
        for b in &m.content {
            if let ContentBlock::ToolUse { name, input, .. } = b {
                let is_file_write = (name.as_str() == "File"
                    && input
                        .get("action")
                        .and_then(Value::as_str)
                        .is_some_and(|action| matches!(action, "write" | "edit" | "patch")))
                    || matches!(name.as_str(), "write_file" | "edit_file" | "apply_patch");
                if is_file_write || name.as_str() == "present_artifact" {
                    if let Some(path) = artifact_paths_from_input(input).into_iter().last() {
                        last = Some(path);
                    }
                }
            }
        }
    }
    last
}

/// Outcome of sizing the artifact file before touching it (the metadata
/// pre-check, L20 review). Three cases, deliberately distinct:
/// - `Within`: at or under the cap — proceed to the (still Take-limited) read.
/// - `OverCap(size)`: already over the hard read cap on disk — refused before a
///   single byte is materialized, but SURFACED (see `LatestArtifact::Refused`);
///   the stat'd size rides along (zero-cost, already in hand) so the annotation
///   can state the actual bulk instead of a bare "too big":
///   a silent drop would read as "no artifact", the exact silent-truncation
///   反模式 this lane's annotation discipline exists to prevent.
/// - `Unreadable`: size unreadable — fail closed in the same direction the
///   read itself takes (an unreadable artifact does not enter the context);
///   this must stay silent-but-absent rather than report "over cap", which
///   would be a claim we cannot verify.
enum ArtifactSizeCheck {
    Within,
    OverCap(u64),
    Unreadable,
}

fn artifact_size_check(abs: &std::path::Path, cap: u64) -> ArtifactSizeCheck {
    match std::fs::metadata(abs) {
        Ok(meta) if meta.len() <= cap => ArtifactSizeCheck::Within,
        Ok(meta) => ArtifactSizeCheck::OverCap(meta.len()),
        Err(_) => ArtifactSizeCheck::Unreadable,
    }
}

/// 产物读取的结果分类：`Content` 走既有「截断+标注」披露；`Refused(path, size)`
/// 表示产物在读取前即被拒（磁盘上已超硬读界），并携带 stat 已在手的大小（零字
/// 节读）——调用方必须向模型声明「产物存在但未读入」并给出实际体量（模型据此
/// 才能给出可执行的拆分建议），静默 None 会变成「没有产物」的假象，coverage
/// 提示词明说以产物为审阅对象，会把存在的产物判成全缺（REVIEW fixwave REQUIRED）。
#[derive(Debug)]
enum LatestArtifact {
    Content(String, String),
    Refused(String, u64),
}

/// 产物读取的落定状态，随上下文一起返回（审阅 P2 @c26e9ba33：此前拒读事实
/// 只活在提示词文本里，结果处理层拿不到结构化事实——未读产物被模型 pass 掉
/// 也照常入账）。`Refused` 供 summon 把 pass 钳回 continue（见
/// `clamp_refused_pass`）；`Absent` 表示没有可读产物（无产物/不在 workspace
/// 内/读不可及），维持既有行为不参与钳制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtifactReadState {
    /// 产物内容已读入（可能带截断标注）。
    Read,
    /// 产物在读取前即被拒（超硬读界），零字节读入。
    Refused,
    /// 没有可读产物（无产物/不在 workspace 内/读不可及）。
    Absent,
}

/// 读最新产物（last-write 推导）的 workspace 文件当前内容（bounded）。
/// 锚定身份的读取走 `artifact_file_at`（见 `build_context` 的 pairing 注）。
fn latest_artifact_file(messages: &[Message], workspace: &Path) -> Option<LatestArtifact> {
    artifact_file_at(&last_artifact_path(messages)?, workspace)
}

/// 读指定产物的 workspace 文件当前内容（bounded）。超 ARTIFACT_CHAR_LIMIT 截断+标注，
/// 让 pinvou 知道没看全、不对截断部分误报遗漏（silent truncation 反模式）；
/// 磁盘上已超硬读界的产物按 `LatestArtifact::Refused` 呈现（存在但未读入）。
fn artifact_file_at(path: &str, workspace: &Path) -> Option<LatestArtifact> {
    let abs = if Path::new(path).is_absolute() {
        std::path::PathBuf::from(path)
    } else {
        workspace.join(path)
    };
    // 安全：只读 workspace 内的文件，别把 ~/.ssh 等喂给外部 LLM
    let in_ws = abs
        .canonicalize()
        .ok()
        .zip(workspace.canonicalize().ok())
        .map(|(a, w)| a.starts_with(&w))
        .unwrap_or(false);
    if !in_ws {
        return None;
    }
    // read_to_string 对二进制产物(.docx/.pdf/.xlsx 等)静默失败返回 None——该类
    // session 退化成只凭对话流审查。文本抽取是后续功能候选(P1),当前形态刻意
    // 如此(2026-11-09 审:把已知限制写进代码,别只活在 PR 描述里)。
    // Two bounds on the read side (mirroring read_artifact_text's read bound):
    // 1. metadata pre-check — an artifact already over the hard read cap on
    //    disk is refused without materializing a single byte, and the refusal
    //    is surfaced as `Refused` so the model is told the artifact exists
    //    but was not read. With the Take alone, exactly the input class this
    //    bound exists for (an oversize artifact) costs a full cap-sized
    //    allocation instead of zero (L20 review: dropping the stat gate
    //    regressed the memory bound).
    // 2. Take = cap + 1 — closes the stat→read TOCTOU window (a concurrent
    //    writer can grow the file past the cap after the pre-check). It can
    //    only trip when the pre-check passed, and then truncates and
    //    annotates per the lane's "partial + explicit" policy instead of
    //    killing the whole summon.
    // The summon lane reads any named file inside the workspace, so reading a
    // multi-GiB file whole is a pure memory spike (r4 review). An artifact
    // whose size cannot even be read now returns None STRUCTURALLY (REVIEW
    // round-2: it used to fall through to File::open, so the documented
    // fail-closed path was only the steady state, not a coded guarantee) —
    // refusing to claim "over cap" without evidence.
    let hard_cap = crate::features::files::MAX_ARTIFACT_TEXT_BYTES;
    match artifact_size_check(&abs, hard_cap) {
        ArtifactSizeCheck::OverCap(size) => {
            return Some(LatestArtifact::Refused(path.to_string(), size));
        }
        ArtifactSizeCheck::Unreadable => return None,
        ArtifactSizeCheck::Within => {}
    }
    let mut bytes = Vec::new();
    {
        use std::io::Read;
        let Ok(file) = std::fs::File::open(&abs) else {
            return None;
        };
        if file.take(hard_cap + 1).read_to_end(&mut bytes).is_err() {
            return None;
        }
    }
    // REVIEW round-5 改名：不与 platform::filesystem::read_capped（超帽即报
    // 错的严格原语，见下方「为何不采用」注释）重名——这里观测的是 take(cap+1)
    // 是否越线，语义是「读到了帽」而非「按帽读」。
    let read_hit_cap = bytes.len() as u64 > hard_cap;
    // 未触线保持严格 UTF-8（与原 read_to_string 同语义，坏字节 → 跳过该
    // 产物）；仅当字节截断可能切在字符中间时才容忍尾部损字。
    let content = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) if read_hit_cap => {
            let lossy = String::from_utf8_lossy(e.as_bytes()).into_owned();
            if lossy_is_mostly_replacement(&lossy) {
                return None;
            }
            lossy
        }
        Err(_) => return None,
    };
    let n = content.chars().count();
    let bounded = if read_hit_cap {
        let head: String = content.chars().take(ARTIFACT_CHAR_LIMIT).collect();
        // 与下方未封顶分支同一披露纪律：字节硬读界与字符投影截取必须同时说明，
        // 否则评审模型会把「读了 50 MiB」误当成「看到了 50 MiB 的内容」。
        format!(
            "{head}\n\n…（产物超过 {} MiB 硬读界，仅读前 {} MiB，投影再截取前 {ARTIFACT_CHAR_LIMIT} 字；如需全审，让 Boss 拆分产物。P1 改 map-reduce 分块全审）",
            hard_cap / (1024 * 1024),
            hard_cap / (1024 * 1024),
        )
    } else if n > ARTIFACT_CHAR_LIMIT {
        let head: String = content.chars().take(ARTIFACT_CHAR_LIMIT).collect();
        format!(
            "{head}\n\n…（产物共 {n} 字，这里是前 {ARTIFACT_CHAR_LIMIT} 字；后半未展示，如需审让 Boss 指定。P1 改 map-reduce 分块全审）"
        )
    } else {
        content
    };
    Some(LatestArtifact::Content(path.to_string(), bounded))
}

/// 判断损字解码结果是否以替换符为主，即源字节本就是二进制（.docx/.pdf），
/// 而非「截断恰好切在一个多字节字符中间」的文本：U+FFFD 占比 >1% 视为
/// 二进制。截断切字符只产生至多一个替换符，在数千万字的读取里占比远低于
/// 该阈值；带零星坏字节的文本产物则依旧展示（比原 read_to_string 的整体
/// 跳过更宽容，与 r8 审的取舍一致）。
fn lossy_is_mostly_replacement(lossy: &str) -> bool {
    let replacement = lossy.matches('\u{FFFD}').count();
    replacement * 100 > lossy.chars().count()
}

/// 账目是否已被 Boss 结清、核账不再核（§5）：accept=缺陷接受现状、confirmed=需核实但 Boss
/// 已确认没问题。其余(modify/verify/adopt/ask/pending)都保留进核账。kind 分流后新增的 confirmed
/// 也得跳过，否则 Boss 已确认的账会被重核→震荡。
fn is_ledger_closed(resolution: Option<&str>) -> bool {
    matches!(resolution, Some("accept") | Some("confirmed"))
}

/// Outcome of the bounded ledger read, kept distinguishable so the
/// reconcile → free-critique flip caused by the read bound is never silent
/// (r18 limits audit follow-up). An absent ledger is the normal first-summon
/// case and stays quiet; a refused read — over the 16 MiB state-file cap, or
/// a non-regular file — is the one case that changes the review mode, so the
/// caller must be able to see it.
enum LedgerRead {
    Bytes(Vec<u8>),
    Absent,
    Refused(std::io::ErrorKind),
}

fn read_ledger_bytes(path: &Path) -> LedgerRead {
    match crate::platform::filesystem::read_private_data_file_bytes(path) {
        Ok(bytes) => LedgerRead::Bytes(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => LedgerRead::Absent,
        Err(error) => LedgerRead::Refused(error.kind()),
    }
}

/// 读 sidecar(`pinvou_reviews.json`)里针对同一产出物的最近一轮账目(issues)。有则进
/// 核账模式（§5，激活原未做项「连续召唤接续」）。sidecar 由前端 recordPinvouReview 落盘，后端只读。
/// 读失败/解析失败静默降级为自由批评（返回 None）——刻意为之并在此记载：账目
/// 没有 UI 呈现面，向召唤路径报错既无处显示，也会挡住下一次 settle 的覆盖写、
/// 让损坏文件永远无法自愈；此为模块已记载的静默降级之一（同 `artifact_path`
/// 探针的静默回落）。条目级损坏由 `ledger_from_entries` 拒绝（r7 审 m1）。
fn read_prior_ledger(
    session_id: &str,
    artifact_path: &str,
    current_pos: u64,
) -> Option<Vec<PinvouIssue>> {
    let path = crate::platform::paths::session_pinvou_reviews(session_id);
    // Bounded like the module's other private-state reads (r17 review):
    // the ledger grows one entry per settle and the frontend writer never
    // trims it, so this was the summon lane's last unbounded read. The
    // hardened primitive adds the regular-file/no-follow gate and re-checks
    // the 16 MiB state-file cap past the open-time gate. The summon still
    // degrades to free critique on a refusal (a wedged ledger cannot block
    // the summon, and the next settle's overwrite still heals it), but the
    // refusal is no longer indistinguishable from "no ledger yet": it is
    // logged, because this is the one bound in the lane whose outcome
    // changes the review mode.
    let bytes = match read_ledger_bytes(&path) {
        LedgerRead::Bytes(bytes) => bytes,
        LedgerRead::Absent => return None,
        LedgerRead::Refused(kind) => {
            log::warn!(
                "[pinvou3][review] prior ledger read refused ({kind:?}); this \
                 summon degrades to free critique instead of reconcile"
            );
            return None;
        }
    };
    let txt = String::from_utf8(bytes).ok()?;
    let arr: Vec<Value> = serde_json::from_str(&txt).ok()?;
    ledger_from_entries(&arr, artifact_path, current_pos)
}

/// 从 sidecar entries 选【最近一轮立账】的账目(抽出便于单测)。gate 与内容都按
/// 序号/数组序取**最近**一轮该产物、issues 非空的 entry——不是首轮:pass 轮 issues
/// 空,若读到空账目会退化成自由批评、重新挑错,导致 pass↔continue 震荡(实测连点
/// 品三态循环)。核账每次核最近一批+当前产物;连续召唤同产物不变时 current_pos
/// 守门防横跳(见函数内注)。
fn ledger_from_entries(
    arr: &[Value],
    artifact_path: &str,
    current_pos: u64,
) -> Option<Vec<PinvouIssue>> {
    // 最近一轮【品】entry。**跳过【悟】的 coverage entry**(issues 空+无 verdict)
    // ——否则悟 record 的 entry 会当 latest、让 current_pos 守门失效(悟非 pass→
    // 永远不触发重新立账,品又读不到 pass 后的增量)。
    // 序选择:r4 审 m5——entry 带 `seq`(召唤序号,recordPinvouReview 写入)时取
    // **seq 最大的**,不是从后往前第一个。dismiss→再召唤的并发窗口里新 settle
    // 先落、被顶掉的旧 settle 后落,纯"最后一条"会把 Boss 没看过的旧审查当
    // 最近一轮,核账对着过期 verdict 审。老 entry(无 seq)按 0 计,稳定性不受影响。
    let latest = arr
        .iter()
        .filter(|e| {
            let r = match e.get("review") {
                Some(r) => r,
                None => return false,
            };
            if r.get("artifact_path").and_then(Value::as_str) != Some(artifact_path) {
                return false;
            }
            // 未读 entry 对账目透明（审阅 P2 @63cb3cb2b 跟进）：拒读轮的
            // unread continue 若成为 latest，`passed` 重立账分支失效——下一
            // 个可读修订会拿旧已结账目被空账核账吸收，fresh-review 边界失
            // 效。unread entry 不是对产物内容的一次审阅，latest 与下面的立
            // 账选择都跳过它。
            if r.get("artifact_unread").and_then(Value::as_bool) == Some(true) {
                return false;
            }
            r.get("verdict").and_then(Value::as_str).is_some()
                || r.get("issues")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
        })
        .max_by_key(|e| e.get("seq").and_then(Value::as_u64).unwrap_or(0))?;
    let latest_pos = latest.get("pos").and_then(Value::as_u64).unwrap_or(0);
    let passed = latest
        .get("review")
        .and_then(|r| r.get("verdict"))
        .and_then(Value::as_str)
        == Some("pass");
    // 最近一轮 pass(结案) + 之后产物又被改过(当前 messages 比审查那时长,说明悟/AI 动过产物)
    // → None,品【重新立账】审 AI 这次的增量修改(补的内容可能有错)。连点品(产物没变,
    // current_pos==latest_pos)→ 不重新立账,走下面核【最近一轮立账】→稳定 pass、不震荡。
    // 这样既能审增量(产物真变了就重审),又不会因连点品在 pass↔挑错 间横跳(关键=current_pos 守门)。
    if passed && current_pos > latest_pos {
        return None;
    }
    // 读【最近一轮立账】(最近 issues 非空 entry)的账目——支持多轮立账(首轮品 + 悟后重新立账各立一批)。
    // pass 轮 issues 空会被跳过;accept/confirmed 已结的过滤(§5,is_ledger_closed)。
    // 内容选取与 latest 同款序号选择(r5 审 M2:只给 gate 半边上 seq、内容仍按数组
    // 序取的话,dismiss→再召唤双非空账窗口里 gate 拿新的、内容拿数组末尾被顶掉的
    // 旧批,核账对着 Boss 没看过的账审)。老 entry(无 seq)按 0 计,平局取数组序
    // 最后一条=旧行为原样保留(max_by_key 平局取末个,std 保证)。
    arr.iter()
        .filter(|entry| {
            let rv = match entry.get("review") {
                Some(rv) => rv,
                None => return false,
            };
            // 未读 entry 同样不进立账选择（审阅 P2 @63cb3cb2b 跟进）：拒读
            // 轮即使被模型塞了 transcript 侧的 issues，那也不是对产物的账目。
            if rv.get("artifact_unread").and_then(Value::as_bool) == Some(true) {
                return false;
            }
            rv.get("artifact_path").and_then(Value::as_str) == Some(artifact_path)
                && rv
                    .get("issues")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
        })
        .max_by_key(|entry| entry.get("seq").and_then(Value::as_u64).unwrap_or(0))
        .and_then(|entry| {
            // 先按 resolution 滤结案（只读 raw 字符串，与解码无关），再逐条解码
            // （r7 审 m1）：任一未结条目解不开（非 object 的手改/外来写入）→ 整个
            // 账目按不可读返回 None（退自由批评、重新立账）。旧 filter_map(.ok())
            // 会把解不开的条目悄悄丢掉——全丢时账目变空，核账 prompt 对空账按
            // 「全部已结」判 pass=把损坏伪装成 Boss 全结（vacuous pass）；部分丢
            // 时核账对着缺账审计，Boss 未结条目静默蒸发。与 personas.rs 对同一
            // 文件「存在但损坏必须显式失败」的政策同向；这里退回自由批评而非向
            // 召唤路径报错，因为账目没有呈现面，且召唤报错会挡住下一次 settle
            // 覆盖写、让损坏文件永远无法自愈。全部条目解码成功、仅因 resolution
            // 结案而滤空 = 合法「全已结」→ 空账进核账判 pass 仍是设计内流程。
            let raw_issues: Vec<&Value> = entry
                .get("review")
                .and_then(|rv| rv.get("issues"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|i| !is_ledger_closed(i.get("resolution").and_then(Value::as_str)))
                .collect();
            let mut decoded = Vec::with_capacity(raw_issues.len());
            for i in raw_issues {
                match serde_json::from_value::<PinvouIssue>(i.clone()) {
                    Ok(issue) => decoded.push(issue),
                    Err(_) => return None,
                }
            }
            Some(decoded)
        })
}

/// 核账上下文：上轮账目 + 当前产物文件真实内容（§5）。核账只对账，不喂全会话。
///
/// Pairing (REVIEW round-4 disclosed as a product decision, coupled by the
/// review P2 @c26e9ba33): the ledger above is selected by the summon's focus
/// path, and `artifact_path` hands that SAME identity to the read below — a
/// focus whose path differs from the last-written file no longer pairs that
/// ledger with a different artifact under one 【当前产物】 header. Callers
/// without an anchored identity (tests) pass `None` and keep the last-write
/// derivation. The read state rides back with the context so summon can
/// clamp an unread artifact's `pass` (see `clamp_refused_pass`).
fn build_reconcile_context(
    prior: &[PinvouIssue],
    messages: &[Message],
    workspace: &Path,
    artifact_path: Option<&str>,
) -> (String, ArtifactReadState) {
    let mut out = String::from("【上轮账目】\n");
    for (i, it) in prior.iter().enumerate() {
        out.push_str(&format!("{i}. [{}] {}\n", it.severity, it.text));
    }
    let latest = match artifact_path {
        Some(path) => artifact_file_at(path, workspace),
        None => latest_artifact_file(messages, workspace),
    };
    let mut read = ArtifactReadState::Absent;
    match latest {
        Some(LatestArtifact::Content(path, content)) => {
            out.push_str(&format!("\n【当前产物 `{path}`】\n{content}"));
            read = ArtifactReadState::Read;
        }
        // 超帽拒读与读不到分流：两条都「无法对照产物核账」，但都必须显式告知——
        // 不得让模型凭空判闭合，也不得让 Boss 以为核过产物；「如实交代核对条件」
        // 显式豁免于核账 prompt 规则 2 的「禁止新增问题」（REVIEW round-2：原句
        // 「按账目对照 Boss 需求核账」引用了上下文里不存在的 Boss 需求段）。
        Some(LatestArtifact::Refused(path, size)) => {
            // MiB 恒用 1024*1024 表达（REVIEW round-5 统一，此前 1048576 与
            // 1024*1024 两种写法并存），向上取整。
            let mib = 1024 * 1024;
            let cap_mib = crate::features::files::MAX_ARTIFACT_TEXT_BYTES / mib;
            let size_mib = (size + mib - 1) / mib;
            out.push_str(&format!(
                "\n（产物 `{path}`（约 {size_mib} MiB）超过硬读界（{cap_mib} MiB）未读入，无法对照产物核账：只按【上轮账目】逐条核对，需要产物对照才能判闭合的不得凭空判闭合（verdict=\"continue\"），并在 trace 里如实写明「产物未能读入」及原因——如实交代核对条件不算新增问题）"
            ));
            read = ArtifactReadState::Refused;
        }
        None => out.push_str(
            "\n（产物文件读不到，无法对照产物核账：只按【上轮账目】逐条核对，需要产物对照才能判闭合的不得凭空判闭合（verdict=\"continue\"），并在 trace 里如实写明产物不可读——如实交代核对条件不算新增问题）",
        ),
    }
    (out, read)
}

/// 非中文 locale 的输出语言指令,追加到三个 prompt 末尾。三个 prompt 本体留中文(按收敛性精调过,
/// 见设计文档,逐句翻译会引入行为漂移),只让模型把**自然语言字段值**切到目标语言——JSON key、枚举值
/// (severity/kind/verdict/coverage/primary)、persona id slug 保持英文。zh-Hans 及未知 → None(no-op)。
fn output_language_directive(locale_tag: &str) -> Option<String> {
    // zh-Hans:即使被审查的产物/代码是英文,finding 也强制简体中文——实测 Qwen3.6 在英文产物
    // 上下文下会漂成英文 finding(中文 prompt 本体不够硬,需要一条显式输出语言指令兜住)。
    if locale_tag == "zh-Hans" {
        return Some(
            "\n\n## 输出语言(强制)\n\
             JSON 里所有自然语言字段值(trace / label / topic / pick / why / text / suggestion / \
             dimension / framework 各项)必须用简体中文,即使被审查的产物/代码是英文也别跟着写英文。\
             JSON 的 key、枚举值(severity / kind / verdict / coverage / primary)、persona id slug \
             保持原样 ASCII。"
                .to_string(),
        );
    }
    let lang = match locale_tag {
        "en" => "English",
        "ja" => "Japanese (日本語)",
        _ => return None, // 未知 locale → prompt 原样中文
    };
    Some(format!(
        "\n\n## Output Language (HARD override)\n\
         Write EVERY natural-language value in your JSON output in {lang}: \
         `trace`, `label`, `topic`, `pick`, `why`, `text`, `suggestion`, `dimension`, \
         and every item in `framework`. This OVERRIDES any wording above that asks for \
         Chinese (e.g. 「领域顾问中文名」「像微信」「给 Boss 看的一句话」). Keep all JSON keys \
         and enum values (`severity`, `kind`, `verdict`, `coverage`, `primary`) plus the \
         persona `id` slug exactly as specified — those stay ASCII/English."
    ))
}

/// guard 空 trace 兜底文案,跟随 locale。模型正常会按 output_language_directive 返回本地化 trace,
/// 这里只是它返回空时的保底,也得跟 UI 语言一致。
fn default_trace(locale_tag: &str, clean: bool) -> String {
    match (locale_tag, clean) {
        ("en", true) => "Looked it over — no problems.",
        ("en", false) => "I've reviewed it; a few points for you to confirm.",
        ("ja", true) => "確認しました。問題ありません。",
        ("ja", false) => "確認しました。いくつか確認したい点があります。",
        (_, true) => "看过了，没问题。",
        (_, false) => "我看过了，有几个点你确认下。",
    }
    .to_string()
}

/// Map a bounded body-read failure to the review parse error while keeping
/// the timeout / mid-stream / over-cap distinction visible (the sibling
/// mapping in `core/model_endpoint.rs` preserves the same detail).
fn review_body_read_error(fail: crate::core::endpoint_discovery::BodyReadFail) -> anyhow::Error {
    anyhow::anyhow!("parse chat/completions json: {}", fail.json_detail())
}

/// 拒读轮的空 trace 兜底（审阅 P3 @63cb3cb2b）：肯定式 default_trace(true)
/// 的「看过了，没问题」会把未读轮误述成已完成审阅——已知拒读且模型未给出
/// trace 时，用这条「未审阅」文案替代，与 default_trace 同款三语纪律。
fn default_trace_unread(locale_tag: &str) -> String {
    match locale_tag {
        "en" => {
            "Could not read the artifact (over the hard read cap); nothing was reviewed this round."
        }
        "ja" => {
            "産物を読み込めなかった（ハードリード上限超過）。このラウンドでは何も審査していません。"
        }
        _ => "产物超硬读界未能读入，本轮未审阅任何内容。",
    }
    .to_string()
}

async fn model_review(
    bridge: &Pinvou3Bridge,
    prompt: &str,
    user_content: &str,
) -> Result<ModelReview> {
    let client = Client::builder()
        .timeout(DEFAULT_TIMEOUT)
        .build()
        .context("build reqwest client")?;
    model_review_with_client(bridge, &client, prompt, user_content).await
}

/// Request half of `model_review` with an injected client so tests can drive
/// the bounded body-read paths (including mid-stream timeouts) without waiting
/// out the production 180 s timeout.
async fn model_review_with_client(
    bridge: &Pinvou3Bridge,
    client: &Client,
    prompt: &str,
    user_content: &str,
) -> Result<ModelReview> {
    let base_url = bridge.base_url();
    let url = crate::core::model_endpoint::chat_completions_url(&base_url);
    // Local vLLM: correct the model name against the server's served list
    // (resolve_served_model) — after a server-side --served-model-name change
    // the configured name would 404 model_not_found (review issues its own
    // HTTP calls and does not go through the engine's fresh_bridge_for
    // correction). A configured name the server lists must be kept verbatim
    // (LM Studio/Ollama list every downloaded model; the first entry is
    // unrelated to the configuration). On probe failure fall back to the
    // configured value; cloud providers are not probed.
    let provider = bridge.provider();
    let preset = review_model_preset(bridge);
    let model_name = if provider == "vllm" || provider == "tachyon" {
        // The served-name probe uses an inference-same-origin key:
        // authenticated vLLM 401s on /v1/models.
        crate::features::monitor::resolve_served_model(
            &base_url,
            Some(bridge.api_key().as_str()),
            &bridge.model(),
        )
        .await
        .0
    } else {
        bridge.model()
    };
    // 非中文 locale 追加输出语言指令(覆盖 prompt 里的「中文」措辞)。
    let prompt = match output_language_directive(bridge.locale_tag()) {
        Some(suffix) => format!("{prompt}{suffix}"),
        None => prompt.to_string(),
    };
    // 输出预算与主对话同一算法(2026-11-06 产品决策):走
    // `main_wire_max_output_tokens`(底座 route-effective cap,含 explicit
    // override/兼容上限/route 事实/窗口裁剪),不再硬编码——思考常开后预算必须
    // 容得下 reasoning tokens,硬编码值会随模型漂移。入参刻意用规范化**前**的
    // 存储名:引擎主回合的钳制也把 request.model 原样交给
    // route_effective_max_output_tokens,由底座内部过 wire_model_for_provider_route
    // 归一——宿主预规范化反而与引擎输入不同形(r7 审 m2釋疑;下面的线材型号/
    // token 字段/思考臂才吃 canonical 后的名字)。
    let max_tokens = bridge.main_wire_max_output_tokens(&model_name);
    // Anthropic 官方端点是 Messages 协议（x-api-key 鉴权，system 独立字段，
    // 无 response_format），走原生直连；其余 preset 仍走 OpenAI chat/completions。
    // 已知缺口（"永不关闭"口径未覆盖，见 apply_review_thinking_controls 文档尾）：
    // 这里不发思考字段——省略即思考关（fable/mythos/opus-5/sonnet-5/haiku-5 之外
    // 无 adaptive 默认）。底座 Messages adapter 的 low 档 shaper 未公开；宿主侧
    // 手抄型号启发会再造漂移面，待底座暴露后补齐。
    if preset == ModelPreset::Anthropic {
        let completion = crate::core::model_endpoint::post_anthropic_messages(
            client,
            &base_url,
            &bridge.api_key(),
            &model_name,
            &prompt,
            user_content,
            max_tokens,
            bridge.opencode_conversation_key("model-review"),
        )
        .await?;
        // stop_reason 映射进 parse 的诊断层（r5 审 m5）：Anthropic 的
        // "max_tokens" 与 OpenAI 的 "length" 同义（预算被推理吃满/输出截断）。
        // 不映射的话，parse_model_review_with_finish 给这个失败形态加的解释在
        // 本分支静默失效——而该分支同样吃本 PR 的 route-effective 预算。
        let finish_reason = completion
            .stop_reason
            .as_deref()
            .and_then(|reason| (reason == "max_tokens").then_some("length"));
        return parse_model_review_with_finish(&completion.text, finish_reason)
            .context("parse Pinvou review");
    }
    // 路由身份与主对话同一解析：engine cfg.provider 正是 `provider()` 的产物
    // （engine_route_provider 除 Responses 改名外恒等），底座 `api_provider()`
    // 按 ApiProvider::parse（大小写不敏感 + 别名表 + deepseek-cn 特例）解析，
    // 不可解析兜底 Deepseek。审查按同一 ApiProvider 分类，raw 字符串臂全部
    //退役——规范 slug/大小写/别名拼写不再与引擎劈开（2026-11-07 r3 审 M3/M7）。
    let wire_api = bridge.build_dt_config().api_provider();
    // 线材型号按引擎同款家族表规范化（canonical_wire_model_for_review 注）：
    // 决策与线材同吃规范 id，别名拼写与引擎不再劈开（2026-11-09 r5 审 m1/m2）；
    // 自定义端点按引擎同款门原样透传（r6 审 M1）。
    let model_name = canonical_wire_model_for_review(wire_api, &base_url, &model_name);
    // The control-plane identity is re-derived from the wire/vendor this
    // one-shot request actually uses (see review_chat_wire_api): canonical
    // naming and the numeric budget deliberately keep the route identity —
    // only the chat controls consume the re-derived vendor, so a gpt-5.x
    // chat request on the official picker's route (pinvou_responses) is not
    // silently degraded to `max_tokens` + no effort field.
    let api = review_chat_wire_api(wire_api, &bridge.engine_route_provider(), &model_name);
    // Token 上限字段同样镜像引擎（review_max_tokens_field 文档注）：换名集合里的
    // 路由发 max_completion_tokens，其余保持 max_tokens。
    let max_tokens_field = review_max_tokens_field(api, &base_url, &model_name);
    let mut body = review_request_body(
        &model_name,
        &prompt,
        user_content,
        max_tokens,
        max_tokens_field,
    );
    apply_review_thinking_controls(&mut body, api, preset, &base_url, &model_name);
    // A keyless-declared endpoint receives no Authorization header at all —
    // an empty `Bearer ` would contradict the toggle's "no credentials are
    // sent" contract (keyed records keep the bearer; undeclared empty-key
    // records keep the historical empty-bearer shape).
    let mut request = client.post(url);
    if !bridge.effective_model_declares_no_auth() {
        request = request.bearer_auth(bridge.api_key());
    }
    let resp = crate::core::model_endpoint::with_opencode_session_header(
        request,
        &base_url,
        bridge.opencode_conversation_key("model-review"),
    )
    .json(&body)
    .send()
    .await
    .context("post chat/completions")?;
    let mut resp =
        crate::core::model_endpoint::error_for_status_with_body(resp, "chat/completions status")
            .await?;
    let value: Value = crate::core::endpoint_discovery::read_json_body_bounded(
        &mut resp,
        crate::core::model_endpoint::BOUNDED_JSON_BODY_CAP_BYTES,
    )
    .await
    .map_err(review_body_read_error)?;
    let choice = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .cloned()
        .unwrap_or_default();
    let content = choice
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    parse_model_review_with_finish(content, finish_reason.as_deref()).context("parse Pinvou review")
}

/// One-shot Chat Completions body for model review. Field set mirrors the
/// main-session engine wire (`model`/`messages`/`max_tokens`/`stream`, and —
/// pinned by foundation tests — **no `temperature`**): a hard-coded 0 400s on
/// gateways that pin sampling server-side (Kimi Coding Plan, live-probed
/// 2026-09-30: "invalid temperature: only 1 is allowed for this model"; the
/// image-capability probe hit the same constraint on 2026-08). Single source
/// so the wire-drift budget stays testable. `max_tokens` is the caller's
/// route-effective budget (`bridge::main_wire_max_output_tokens`, the same
/// algorithm as the main turn — a hard-coded constant drifted the moment a
/// thinking-on budget was needed: the old hard-coded cap was consumed entirely
/// by k3 reasoning tokens, content empty, finish_reason=length, 2026-11-06).
/// The literal digits are kept out of this doc comment on purpose: the call-site
/// region pin asserts the region never mentions them (a re-inlined constant
/// would otherwise satisfy a contains-only pin).
/// `max_tokens_field` is the caller's `review_max_tokens_field` decision —
/// the engine swaps the field to `max_completion_tokens` on four route
/// classes and the review must not mismatch them. Thinking controls (never
/// disable; lowest tier) are layered on by `apply_review_thinking_controls`.
fn review_request_body(
    model: &str,
    prompt: &str,
    user_content: &str,
    max_tokens: u32,
    max_tokens_field: &'static str,
) -> Value {
    json!({
        "model": model,
        "messages": [
            { "role": "system", "content": prompt },
            { "role": "user", "content": user_content }
        ],
        (max_tokens_field): max_tokens,
        "stream": false,
        // 根治偶发非法 JSON(qwen36 长输出漏逗号/字符串内未转义引号,实测 line N col M 解析炸):
        // vLLM guided decoding token 级保证输出合法 JSON 语法,不靠事后 find('{')..rfind('}') 补救。
        // 后端实测 json_object/guided_json/json_schema 四种约束均支持,取最通用的 json_object;
        // 三个 prompt 均含「输出只能是 JSON」字样,满足 json mode 前置要求。
        // Deliberate additive drift from the engine wire (the engine sends
        // none): vLLM guided decoding verified by the team when this landed;
        // Kimi Coding Plan live-verified accepted 2026-09-30.
        "response_format": { "type": "json_object" }
    })
}

fn review_model_preset(bridge: &Pinvou3Bridge) -> ModelPreset {
    bridge
        .effective_model_owned()
        .map(|m| m.preset)
        .unwrap_or_else(|| bridge.prefs.advanced.model_preset.unwrap_or_default())
}

/// Foundation exact-route predicate wrapper: scheme and host compare ASCII
/// case-insensitively, the path is case-sensitive, and ALL trailing slashes
/// are insignificant (the transport trims them before dialing; a port is part
/// of the authority, so `ollama.com:443` is a different authority).
fn is_exact_https_host_path(base_url: &str, host: &str, path: &str) -> bool {
    codewhale_config::provider::is_exact_https_route(base_url, host, path)
}

/// The two Moonshot K3 routes, reusing the foundation's public guards (no URL
/// parser re-implementation): Kimi Code membership is exact
/// `api.kimi.com|ai/coding/v1`; the direct pay-as-you-go platform is exact
/// `api.moonshot.ai|cn /v1` or a bare official authority (the client adds `/v1`).
fn is_exact_kimi_code_route(base_url: &str) -> bool {
    codewhale_config::provider::is_exact_kimi_code_route(
        codewhale_config::ProviderKind::Moonshot,
        base_url,
    )
}

fn is_exact_moonshot_platform_route(base_url: &str) -> bool {
    codewhale_config::provider::is_exact_moonshot_platform_route(
        codewhale_config::ProviderKind::Moonshot,
        base_url,
    )
}

/// 底座 `modelstudio_model_is_thinking_only`（client/chat.rs）名单逐字镜像：
/// 这些 Model Studio 托管 id 没有 enable/disable 控制——"at best ignored and at
/// worst a 400"。底座按 Modelstudio 身份路由限定；第一方 Kimi 身份（Moonshot
/// kind）上通用臂照发 `thinking: enabled`，审查同一照发（2026-11-07 r3 审 m2：
/// 抑制收窄到身份门控，与底座同形）。
fn modelstudio_model_is_thinking_only(model: &str) -> bool {
    let lowered = model.trim().to_ascii_lowercase();
    matches!(
        lowered.as_str(),
        "qwen3.8-max"
            | "qwen3.8-max-preview"
            | "kimi-k2.7-code"
            | "kimi/kimi-k2.7-code"
            | "kimi/kimi-k2.7-code-highspeed"
    )
}

/// 底座 `modelstudio_model_is_hybrid`（client/chat.rs）逐字镜像：有
/// enable_thinking 开关的 hybrid 名单（前缀族）。
fn modelstudio_model_is_hybrid(model: &str) -> bool {
    let lowered = model.trim().to_ascii_lowercase();
    lowered.starts_with("qwen3.7-")
        || lowered.starts_with("qwen3.6-")
        || lowered.starts_with("qwen3.5-")
        || lowered.starts_with("qwen3-")
        || lowered.starts_with("deepseek-v4")
        || lowered.starts_with("deepseek-v3.2")
        || lowered.starts_with("deepseek-v3.1")
        || lowered.starts_with("kimi-k2.6")
        || matches!(lowered.as_str(), "kimi/kimi-k2.6")
        || lowered.starts_with("kimi-k2.5")
        || lowered.starts_with("glm-")
}

/// 底座 `modelstudio_model_supports_preserve_thinking`（client/chat.rs）逐字镜像。
fn modelstudio_model_supports_preserve_thinking(model: &str) -> bool {
    let lowered = model.trim().to_ascii_lowercase();
    matches!(
        lowered.as_str(),
        "qwen3.7-max"
            | "qwen3.7-max-us"
            | "qwen3.7-max-2026-05-17"
            | "qwen3.7-max-2026-05-20"
            | "qwen3.7-max-2026-06-08"
            | "qwen3.7-max-preview"
            | "qwen3.7-plus"
            | "qwen3.7-plus-us"
            | "qwen3.7-plus-2026-05-26"
            | "qwen3.6-max-preview"
            | "qwen3.6-plus"
            | "qwen3.6-plus-2026-04-02"
            | "qwen3.6-flash"
            | "qwen3.6-flash-2026-04-16"
            | "kimi-k2.6"
            | "kimi-k2.7-code"
            | "kimi/kimi-k2.6"
            | "kimi/kimi-k2.7-code"
            | "kimi/kimi-k2.7-code-highspeed"
    )
}

/// 底座 `modelstudio_model_supports_reasoning_effort`（client/chat.rs）逐字镜像。
fn modelstudio_model_supports_reasoning_effort(model: &str) -> bool {
    let lowered = model.trim().to_ascii_lowercase();
    lowered.starts_with("deepseek-v4")
        || matches!(lowered.as_str(), "glm-5.2" | "glm-5.1" | "glm-5")
}

/// 底座 `modelstudio_reasoning_effort_for_model` 的 low 档结果：审查恒定钉最低档
/// low，而 Model Studio 把 low/medium 折叠为 high——镜像折叠，不发 low。
const MODELSTUDIO_LOW_WIRE_EFFORT: &str = "high";

/// 底座 `is_exact_modelstudio_chat_route`（client/chat.rs）逐字镜像：只认
/// Alibaba 自家 OpenAI 兼容 Chat 端点（Token Plan 默认与 `{workspace}.<region>`
/// 工作区 .maas 主机、Coding Plan intl 主机、经典 dashscope/intl compatible-mode）。
/// 其余（代理/自建网关/拼错）一律 fail-close。
fn is_exact_modelstudio_chat_route(base_url: &str) -> bool {
    let trimmed = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    let Some((host, path)) = trimmed
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    let token_plan_chat = host.ends_with(".maas.aliyuncs.com") && path == "compatible-mode/v1";
    let coding_plan_chat = host == "coding-intl.dashscope.aliyuncs.com" && path == "v1";
    let classic_dashscope_chat = matches!(
        host,
        "dashscope.aliyuncs.com" | "dashscope-intl.aliyuncs.com"
    ) && path == "compatible-mode/v1";
    token_plan_chat || coding_plan_chat || classic_dashscope_chat
}

/// 底座 `is_exact_zai_chat_route`（config/provider.rs:577-582）逐字镜像：三条
/// 精确第一方 z.ai/bigmodel Chat 端点。
fn is_exact_zai_chat_route(base_url: &str) -> bool {
    is_exact_https_host_path(base_url, "api.z.ai", "api/coding/paas/v4")
        || is_exact_https_host_path(base_url, "api.z.ai", "api/paas/v4")
        || is_exact_https_host_path(base_url, "open.bigmodel.cn", "api/paas/v4")
}

/// 底座 GLM 常数（config/provider_defaults.rs:144-148）镜像。forced-thinking =
/// GLM-5.3/-Flash（`thinking:{disabled}` 被拒、档位只有 low/high/max，漏发档位 =
/// API 文档默认 max）；tiered = 5.2 与 forced 族；known = tiered ∪ 5.1 ∪ 5-Turbo。
fn zai_model_is(model: &str, expected: &str) -> bool {
    model.trim().eq_ignore_ascii_case(expected)
}

fn zai_model_is_forced_thinking(model: &str) -> bool {
    zai_model_is(model, "GLM-5.3") || zai_model_is(model, "GLM-5.3-Flash")
}

fn zai_model_is_known_reasoning(model: &str) -> bool {
    zai_model_is_forced_thinking(model)
        || zai_model_is(model, "GLM-5.2")
        || zai_model_is(model, "GLM-5.1")
        || zai_model_is(model, "GLM-5-Turbo")
}

/// 底座 `is_exact_google_chat_route`（client/chat.rs:625-637）逐字镜像：Google
/// 官方 OpenAI 兼容端点。`google.thinking_config.thinking_level` 只写在该路由。
/// 注意底座此门**整 URL 小写**（含 path）再比较，与 `is_exact_https_route` 的
/// path 大小写敏感轴不同——`…/V1Beta/openai` 在引擎主对话算官方路由，审查旧版
/// 误用 path 敏感轴判否、零字段劈线（2026-11-10 r6 审 m5，镜面保同形）。
fn is_exact_google_chat_route(base_url: &str) -> bool {
    let trimmed = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    let Some((host, path)) = trimmed
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    host == "generativelanguage.googleapis.com" && path == "v1beta/openai"
}

/// Exact first-party MiniMax-M3 route on the already-canonicalized wire model.
/// Never re-fold aliases here: custom model namespaces (including
/// `api.minimaxi.com/v1` and bare authorities) keep raw aliases on the wire,
/// and foundation `is_exact_minimax_m3_route` compares the wire model verbatim.
/// Shared by both the token-field swap and adaptive thinking gate.
fn review_is_exact_minimax_m3(api: ApiProvider, base_url: &str, model: &str) -> bool {
    api == ApiProvider::Minimax
        && codewhale_config::provider::is_exact_minimax_chat_route(
            codewhale_config::ProviderKind::Minimax,
            base_url,
        )
        && model.trim().eq_ignore_ascii_case("MiniMax-M3")
}

/// 线材型号按引擎同款表规范化（`wire_model_for_provider_route` 的
/// canonical/slug 两半臂，CodeWhale crates/tui/src/config.rs:1360-1470 +
/// model_for_provider 10418-10475 与 crates/config/src/lib.rs:4858-4927 同源；
/// canonical/slug 常数 = provider_defaults.rs:33-42,84-85,114-115 +
/// config/models.rs:29-30）。引擎主对话在 build_chat_wire_body 先规范化再上
/// 线材（`glm-5-3` → `GLM-5.3`、`minimax-m-3` → `MiniMax-M3`、mimo 别名 →
/// 规范 id，各表只认本族别名、未收录原样透传），审查一次性请求原样发存储名
/// 会 model_not_found——官方端点不认手写别名（2026-11-09 r5 审 m1，MiniMax
/// 形态三路复审独立命中）；决策端同吃规范 id——GLM 别名此前连 forced-thinking
/// 臂都不进，档位漂到 API 文档默认 max（r5 审 m2）。归一规则与底座逐字同款
/// （trim + 小写 + `_`/空格 → `-`；DeepSeek 门例外：无该改写、另有字符集门与
/// 紧凑别名表，见 review_normalize_deepseek_model_name）。k3/K3.1/gpt-* 底座
/// 本就 passthrough（`provider_passes_model_through` 在 canonical 之前短路）
/// ——原样透传=与旧审查线材逐字节一致。
///
/// **镜像面（与引擎逐字同款）**：Zai/Minimax/Mimo 家族表；DeepSeek 直营门
/// （Deepseek/DeepseekCN/DeepseekAnthropic：退休别名 `deepseek-chat`/
/// `deepseek-reasoner`→`deepseek-v4-flash`、紧凑/`deepseek-ai/`前缀拼写收敛
/// 裸 canonical、有效 id 保调用方大小写、未知/外语 id 原样透传——别名带退休
/// 日期，引擎主对话已改写、审查原样发=review-splits-from-engine 在本应用同名
/// 路由上的残留，2026-11-10 r7 审 M1）；Siliconflow(-CN)（canonical 半臂
/// 12 拼写收敛裸 canonical 后 slug 半臂翻 `deepseek-ai/` 前缀线材 slug，两半
/// 臂保持引擎组合次序）；Together 行（env `DEEPSEEK_PROVIDER=together` 才可达，
/// vendor 表无 together；inkling 三拼写收敛 `thinkingmachines/inkling`——不收
/// 则审查的 Inkling effort-only 例外对别名拼写不命中、多发引擎已摘除的
/// `thinking:{enabled}`，r7 审 m）。
///
/// **刻意不收（窄于引擎全集，分歧在此记载）**：Openrouter/Arcee 的近期型号
/// 大表（arcee/gemma/glm/kimi/minimax/nemotron/qwen canonical 行 + deepseek
/// slug 行）、aggregator canonical 半臂对 Volcengine/WanjieArk（引擎对 Doubao
/// 路由的裸 deepseek 别名先 canonical 再 slug；宿主 vendor 表产得出 Volces/
/// Openrouter 身份（bridge.rs:1285,1292），故这几条**不是**仅 env pin 可达，
/// r9 审订正旧注）、NIM/Novita/Fireworks/Sglang/Vllm/Deepinfra 的 deepseek
/// slug 行与 OpencodeGo 允许表——底座均为私有 fn（公开 API 只暴露 custom 门，
/// 公开包装不覆盖型号表；手抄即再造一张要随底座漂移的表）。可达形态兜底：官方
/// 目录/UI 存 vendor 前缀存储形，裸别名属手写配置——引擎收敛、审查透传时发
/// raw 以**可见** model_not_found 失败（非静默腐蚀），先见错再补镜像；若日后
/// 底座公开型号表或目录改收裸别名，先补镜像再删本段。
///
/// 引擎同款 custom-endpoint 前置门（`wire_model_for_provider_route` 首臂，
/// crates/tui/src/config.rs:1497；契约 crates/config/src/lib.rs:4921——自定义
/// 端点必须收到用户提供的原样选择器，官方端点才可安全收敛已知别名）：自定义
/// 端点保有模型 id 命名空间，原样透传 trim 后的存储名——漏门的 relay 上主对话
/// 发 raw 成功、审查发 canonical 400 model_not_found（2026-11-10 r6 审 M1）。
/// 门数学直接复用 codewhale_config 公开包装（不重抄官方端点表，底座表动则
/// 门随动）。
fn canonical_wire_model_for_review(api: ApiProvider, base_url: &str, model: &str) -> String {
    let kind = api
        .kind()
        .unwrap_or(codewhale_config::ProviderKind::Deepseek);
    if codewhale_config::provider_preserves_custom_base_url_model(kind, base_url) {
        return model.trim().to_string();
    }
    // DeepSeek 直营 / Siliconflow(-CN) / Together 的镜像产出调用方大小写或
    // slug 常数（非 'static 表行），走独立的 String 半臂（各分支注详差异面）；
    // 其余家族维持 'static 别名表臂。
    match api {
        ApiProvider::Deepseek | ApiProvider::DeepseekCN | ApiProvider::DeepseekAnthropic => {
            return review_canonical_deepseek_direct_model(model);
        }
        ApiProvider::Siliconflow | ApiProvider::SiliconflowCn => {
            return review_canonical_siliconflow_model(model);
        }
        ApiProvider::Together => return review_canonical_together_model(model),
        _ => {}
    }
    let normalized = model.trim().to_ascii_lowercase();
    let normalized = normalized.replace(['_', ' '], "-");
    let canonical: Option<&'static str> = match api {
        ApiProvider::Zai => match normalized.as_str() {
            "glm-5.1" | "glm-5-1" | "zai-glm-5.1" | "zai-glm-5-1" => Some("GLM-5.1"),
            // 每个别名解析到自己的 id，绝不经过默认型号（同底座注：默认挪动
            // 不得静默改指显式 GLM-5.2 路由）。
            "glm-5.2" | "glm-5-2" | "zai-glm-5.2" | "zai-glm-5-2" => Some("GLM-5.2"),
            "glm-5.3-flash" | "glm-5-3-flash" | "zai-glm-5.3-flash" | "zai-glm-5-3-flash" => {
                Some("GLM-5.3-Flash")
            }
            "glm-5.3" | "glm-5-3" | "zai-glm-5.3" | "zai-glm-5-3" => Some("GLM-5.3"),
            "glm-5-turbo" | "glm-5turbo" | "zai-glm-5-turbo" => Some("GLM-5-Turbo"),
            _ => None,
        },
        ApiProvider::Minimax | ApiProvider::MinimaxAnthropic => match normalized.as_str() {
            "minimax" | "minimax-m3" | "minimax-m-3" | "minimax-m-3-thinking" => Some("MiniMax-M3"),
            "minimax-m2.7" | "minimax-m2-7" | "minimax-m-2.7" | "minimax-m-2-7" => {
                Some("MiniMax-M2.7")
            }
            "minimax-m2.7-highspeed"
            | "minimax-m2-7-highspeed"
            | "minimax-m-2.7-highspeed"
            | "minimax-m-2-7-highspeed" => Some("MiniMax-M2.7-highspeed"),
            "minimax-m2.5" | "minimax-m2-5" | "minimax-m-2.5" | "minimax-m-2-5" => {
                Some("MiniMax-M2.5")
            }
            "minimax-m2.5-highspeed"
            | "minimax-m2-5-highspeed"
            | "minimax-m-2.5-highspeed"
            | "minimax-m-2-5-highspeed" => Some("MiniMax-M2.5-highspeed"),
            "minimax-m2.1" | "minimax-m2-1" | "minimax-m-2.1" | "minimax-m-2-1" => {
                Some("MiniMax-M2.1")
            }
            "minimax-m2.1-highspeed"
            | "minimax-m2-1-highspeed"
            | "minimax-m-2.1-highspeed"
            | "minimax-m-2-1-highspeed" => Some("MiniMax-M2.1-highspeed"),
            "minimax-m2" | "minimax-m-2" => Some("MiniMax-M2"),
            _ => None,
        },
        ApiProvider::XiaomiMimo => match normalized.as_str() {
            "mimo"
            | "mimo-v2.5-pro"
            | "mimo-v2-5-pro"
            | "xiaomi-mimo-v2.5-pro"
            | "xiaomi-mimo-v2-5-pro" => Some("mimo-v2.5-pro"),
            "mimo-v2.5-pro-ultraspeed"
            | "mimo-v2-5-pro-ultraspeed"
            | "xiaomi-mimo-v2.5-pro-ultraspeed"
            | "xiaomi-mimo-v2-5-pro-ultraspeed"
            | "ultraspeed"
            | "pro-ultraspeed" => Some("mimo-v2.5-pro-ultraspeed"),
            "omni"
            | "mimo-omni"
            | "v2.5-omni"
            | "v25-omni"
            | "mimo-v2.5"
            | "mimo-v25"
            | "mimo-v2-5"
            | "mimo-v2.5-omni"
            | "mimo-v25-omni"
            | "mimo-v2-5-omni"
            | "xiaomi-mimo-v2.5"
            | "xiaomi-mimo-v2-5"
            | "xiaomi-mimo-v2.5-omni"
            | "xiaomi-mimo-v2-5-omni" => Some("mimo-v2.5"),
            "asr" | "mimo-asr" | "mimo-v2.5-asr" | "speech-to-text" | "transcribe" => {
                Some("mimo-v2.5-asr")
            }
            "mimo-tts" | "mimo-v25-tts" | "mimo-v2.5-tts" | "tts" | "speech" => {
                Some("mimo-v2.5-tts")
            }
            "mimo-tts-voicedesign"
            | "mimo-voice-design"
            | "mimo-v25-tts-voicedesign"
            | "mimo-v2.5-tts-voicedesign"
            | "voicedesign"
            | "voice-design" => Some("mimo-v2.5-tts-voicedesign"),
            "mimo-tts-voiceclone"
            | "mimo-voice-clone"
            | "mimo-v25-tts-voiceclone"
            | "mimo-v2.5-tts-voiceclone"
            | "voiceclone"
            | "voice-clone" => Some("mimo-v2.5-tts-voiceclone"),
            "mimo-v2-tts" => Some("mimo-v2-tts"),
            _ => None,
        },
        _ => None,
    };
    canonical
        .map(str::to_string)
        .unwrap_or_else(|| model.trim().to_string())
}

/// 引擎 DeepSeek 直营门镜像（canonical_model_id_for_provider 的
/// Deepseek|DeepseekCN|DeepseekAnthropic 臂，CodeWhale crates/tui/src/config.rs:1406-1425）。
/// 归一（normalize_model_name，config.rs:927）失败=外语 id/字符集外 → 原样透传
/// （引擎 `?` 让 canonical 整体 None，wire_model_for_provider unwrap_or 回 raw
/// trimmed）；别名/紧凑/前缀拼写收敛 canonical；有效 id（含大小写变体）保调用
/// 方拼写（引擎 eq_ignore_ascii_case/小写相等双条件原样保留）。slug 半臂对
/// Deepseek 无行=恒等（model_for_provider 无 Deepseek 行）。
fn review_canonical_deepseek_direct_model(model: &str) -> String {
    let trimmed = model.trim();
    let Some(normalized) = review_normalize_deepseek_model_name(trimmed) else {
        return trimmed.to_string();
    };
    let lowered = normalized.to_ascii_lowercase();
    match review_direct_deepseek_canonical_id(&lowered) {
        Some(c) if c.eq_ignore_ascii_case(&normalized) || lowered == c => normalized,
        Some(c) => c.to_string(),
        None => normalized,
    }
}

/// 引擎 Siliconflow 半臂镜像：canonical 半臂 = aggregator 臂
/// （config.rs:1428-1446：`canonical_official_deepseek_model_id(
/// normalize_model_name(trimmed).unwrap_or(trimmed))`，None 落引擎尾
/// Some(trimmed)）；slug 半臂 = model_for_provider 的 Siliconflow 行
/// （10431-10440，小写匹配、常数大小写即线材大小写）。两半臂组合次序与引擎
/// 一致（先 canonical 再 slug；`pro`/`flash` 简写先经 normalize_model_name 的
/// 紧凑表成裸 canonical 再进 slug）。
fn review_canonical_siliconflow_model(model: &str) -> String {
    let trimmed = model.trim();
    let normalized =
        review_normalize_deepseek_model_name(trimmed).unwrap_or_else(|| trimmed.to_string());
    let canonical = review_official_deepseek_canonical_id(&normalized.to_ascii_lowercase())
        .map(str::to_string)
        .unwrap_or_else(|| trimmed.to_string());
    match canonical.to_ascii_lowercase().as_str() {
        "deepseek-v4-pro" | "deepseek-reasoner" | "deepseek-r1" => {
            "deepseek-ai/DeepSeek-V4-Pro".to_string()
        }
        "deepseek-v4-flash" | "deepseek-chat" | "deepseek-v3" => {
            "deepseek-ai/DeepSeek-V4-Flash".to_string()
        }
        _ => canonical,
    }
}

/// 引擎 Together slug 行镜像（model_for_provider 10455-10471）：canonical 半臂
/// 无行（恒 Some(trimmed)），slug 半臂小写匹配。env `DEEPSEEK_PROVIDER=together`
/// 才可达（vendor 表无 together）；inkling 三拼写收敛 canonical 后，审查的
/// Inkling effort-only 例外（thinking_controls 的 Together 臂）才与引擎一样
/// 对别名拼写命中。
fn review_canonical_together_model(model: &str) -> String {
    let trimmed = model.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "deepseek-v4-pro" | "deepseek-v4pro" => "deepseek-ai/DeepSeek-V4-Pro".to_string(),
        "deepseek-v4-flash" | "deepseek-v4flash" | "deepseek-chat" | "deepseek-reasoner" => {
            "deepseek-ai/DeepSeek-V4-Flash".to_string()
        }
        "inkling" | "together-inkling" | "thinkingmachines/inkling" => {
            "thinkingmachines/inkling".to_string()
        }
        _ => trimmed.to_string(),
    }
}

/// 引擎 `normalize_model_name` 镜像（config.rs:927）：紧凑别名表
/// （canonical_model_name，config.rs:911）→ deepseek 前缀判定 → 字符集门
/// （字母数字与 `-_.:/`）内保调用方拼写；门外/非 deepseek 返回 None。
fn review_normalize_deepseek_model_name(trimmed_model: &str) -> Option<String> {
    match trimmed_model.to_ascii_lowercase().as_str() {
        "pro" | "deepseek-v4pro" => return Some("deepseek-v4-pro".to_string()),
        "flash" | "deepseek-v4flash" => return Some("deepseek-v4-flash".to_string()),
        "flash-vision" | "deepseek-v4flashvisionexp" => {
            return Some("deepseek-v4-flash-vision-exp".to_string());
        }
        _ => {}
    }
    let lowered = trimmed_model.to_ascii_lowercase();
    if !lowered.starts_with("deepseek") && !lowered.contains("/deepseek") {
        return None;
    }
    if trimmed_model
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':' | '/'))
    {
        return Some(trimmed_model.to_string());
    }
    None
}

/// 引擎 `canonical_direct_deepseek_model_id` + `canonical_official_deepseek_model_id`
/// 镜像（config.rs:1081/1058）：输入为已小写化的归一名。
fn review_direct_deepseek_canonical_id(lowered: &str) -> Option<&'static str> {
    match lowered {
        "deepseek-chat" | "deepseek-reasoner" => Some("deepseek-v4-flash"),
        _ => review_official_deepseek_canonical_id(lowered),
    }
}

/// 引擎 `canonical_official_deepseek_model_id` 镜像（config.rs:1058）：12 拼写
/// （裸/紧凑/`deepseek-ai/`/`deepseek/` 前缀）→ 裸 canonical。
fn review_official_deepseek_canonical_id(lowered: &str) -> Option<&'static str> {
    match lowered {
        "deepseek-v4-pro"
        | "deepseek-v4pro"
        | "deepseek-ai/deepseek-v4-pro"
        | "deepseek-ai/deepseek-v4pro"
        | "deepseek/deepseek-v4-pro"
        | "deepseek/deepseek-v4pro" => Some("deepseek-v4-pro"),
        "deepseek-v4-flash"
        | "deepseek-v4flash"
        | "deepseek-ai/deepseek-v4-flash"
        | "deepseek-ai/deepseek-v4flash"
        | "deepseek/deepseek-v4-flash"
        | "deepseek/deepseek-v4flash" => Some("deepseek-v4-flash"),
        _ => None,
    }
}

/// K3.1 review attachment: Moonshot identity (`api == Moonshot`) or an official
/// Kimi route URL, paired with the four K3.1 spellings (with `[1m]` declaration
/// tolerance). Attachment is deliberately wider than exact routes: on exact
/// routes with the matching bare API model id, review emits the foundation
/// shaper's lowest tier `low`; on non-exact relays or bracket declaration
/// spellings (where the K3.1 shapers do not run), review falls back to the
/// engine's generic Moonshot `low` wire `thinking:{type:"enabled"}` — never
/// `disabled` and never omission (which defaults to `max` on direct K3.1).
fn review_model_is_moonshot_k31(api: ApiProvider, base_url: &str, model: &str) -> bool {
    let attached = api == ApiProvider::Moonshot
        || is_exact_kimi_code_route(base_url)
        || is_exact_moonshot_platform_route(base_url);
    if !attached {
        return false;
    }
    let normalized = model.trim().to_ascii_lowercase();
    let bare = normalized
        .strip_suffix("[1m]")
        .unwrap_or(normalized.as_str());
    matches!(
        bare,
        "kimi-k3.1-pro" | "kimi-k3.1-pro-highspeed" | "k3.1-pro" | "k3.1-pro-highspeed"
    )
}

/// 底座 `model_is_openai_reasoning_family`（config/models.rs）逐字镜像：
/// gpt-5.5[-pro]（含日期快照）、gpt-5.6 系、codex 名单。引擎的
/// `apply_openai_reasoning_effort` 恰好对这批型号在 OpenAI chat 线写
/// `reasoning_effort`。
fn openai_reasoning_family_model(model_lower: &str) -> bool {
    fn has_date_snapshot_suffix(model_lower: &str, prefix: &str) -> bool {
        let Some(rest) = model_lower.strip_prefix(prefix) else {
            return false;
        };
        let bytes = rest.as_bytes();
        bytes.len() == 10
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes
                .iter()
                .enumerate()
                .all(|(idx, byte)| idx == 4 || idx == 7 || byte.is_ascii_digit())
    }
    matches!(model_lower, "gpt-5.5" | "gpt-5.5-pro")
        || has_date_snapshot_suffix(model_lower, "gpt-5.5-")
        || has_date_snapshot_suffix(model_lower, "gpt-5.5-pro-")
        || matches!(
            model_lower,
            "gpt-5.6" | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-5.6-luna"
        )
        || matches!(
            model_lower,
            "gpt-5-codex"
                | "gpt-5.1-codex"
                | "gpt-5.1-codex-mini"
                | "gpt-5.1-codex-max"
                | "gpt-5.2-codex"
                | "gpt-5.3-codex"
                | "codex-gpt-5.5"
                | "chatgpt-gpt-5.5"
                | "gpt-5.5-codex"
                | "gpt-5.5-codex-preview"
                | "codex-gpt-5.5-preview"
                | "chatgpt-gpt-5.5-preview"
        )
}

/// Mirrors the engine's Chat Completions token-limit field swap
/// (`apply_provider_token_limit`, CodeWhale client/chat.rs): four route classes
/// send `max_completion_tokens` instead of `max_tokens` — XiaomiMimo, the OpenAI
/// reasoning family, exact first-party MiniMax-M3, and the direct Moonshot
/// supported roster (`is_exact_direct_moonshot_supported_route`: kimi-k3,
/// kimi-k2.6, kimi-k2.7-code, kimi-k2.7-code-highspeed, kimi-k3.1-pro,
/// kimi-k3.1-pro-highspeed). Kimi Code membership (`api.kimi.com|ai/coding/v1`)
/// is **not** in the swap set: live wire checks on 2026-09-30 confirmed it uses
/// `max_tokens`. `model` must already be the caller's canonical wire model
/// (`canonical_wire_model_for_review`), matching engine
/// `wire_model_for_provider_route`: custom namespaces such as
/// `https://api.minimaxi.com/v1` keep raw model ids like `minimax-m-3`, which
/// foundation `is_exact_minimax_m3_route` (config.rs:10818-10829) does not swap.
fn review_max_tokens_field(api: ApiProvider, base_url: &str, model: &str) -> &'static str {
    const DIRECT_MOONSHOT_SUPPORTED_MODELS: [&str; 6] = [
        "kimi-k3",
        "kimi-k2.6",
        "kimi-k2.7-code",
        "kimi-k2.7-code-highspeed",
        "kimi-k3.1-pro",
        "kimi-k3.1-pro-highspeed",
    ];
    let model_lower = model.trim().to_ascii_lowercase();
    let direct_moonshot_supported = api == ApiProvider::Moonshot
        && is_exact_moonshot_platform_route(base_url)
        && DIRECT_MOONSHOT_SUPPORTED_MODELS.contains(&model_lower.as_str());
    // Foundation `is_exact_minimax_m3_route` (tui config.rs:10818-10829) on the
    // already-canonicalized `model`. DEFAULT_MINIMAX_MODEL is pub(crate) in
    // foundation provider_defaults.rs:156, so use its literal "MiniMax-M3".
    // Never re-fold aliases here: custom model namespaces keep raw aliases.
    let exact_minimax_m3 = review_is_exact_minimax_m3(api, base_url, model);
    if api == ApiProvider::XiaomiMimo
        || (api == ApiProvider::Openai && openai_reasoning_family_model(&model_lower))
        || direct_moonshot_supported
        || exact_minimax_m3
    {
        "max_completion_tokens"
    } else {
        "max_tokens"
    }
}

/// Re-derives the vendor identity the review's chat-dialect controls key
/// off. The auxiliary review request deliberately speaks the Chat dialect
/// (the token-field selector and the thinking controls mirror the engine's
/// chat layer), but the route identity from `build_dt_config()` describes
/// the MAIN conversation's wire: the official OpenAI picker's engine route
/// lands on the named Responses route (`RESPONSES_ROUTE_PROVIDER`), whose
/// `api_provider()` is Custom. On that route the one-shot chat request
/// targets OpenAI itself, and a gpt-5.x chat request is the OpenAI
/// reasoning family — the chat controls must classify it as Openai or the
/// request silently keeps `max_tokens` and omits `reasoning_effort=low`
/// (route identity is the main conversation's, not this request's vendor).
/// Everything else keeps the route identity: the numeric output budget has
/// already flowed through the engine's route-effective calculation, and
/// canonical wire naming stays on the route identity too (the canonical
/// table has no Openai/Custom-specific arms — behavior-neutral there).
fn review_chat_wire_api(wire_api: ApiProvider, route_provider: &str, model: &str) -> ApiProvider {
    if wire_api == ApiProvider::Custom
        && route_provider == RESPONSES_ROUTE_PROVIDER
        && openai_reasoning_family_model(&model.trim().to_ascii_lowercase())
    {
        ApiProvider::Openai
    } else {
        wire_api
    }
}

/// 品/悟审查的思考档位写入（2026-11-06 产品决策；2026-11-07 r3 审按引擎同源
/// 身份重建全臂）：**思考永不关闭**，与本地路由同一处理
/// （`bridge::request_reasoning_effort` + `core::always_thinking`）——取线材能表达
/// 的最低思考档；只有开/关的家族显式选开。身份按引擎主对话同一解析的
/// [`ApiProvider`] 分类（`model_review` 里 `build_dt_config().api_provider()`：
/// ApiProvider::parse 大小写不敏感 + 别名表 + deepseek-cn 特例，不可解析兜底
/// Deepseek）——规范 slug/大小写/别名拼写与引擎不再劈开。线材形状对齐底座两层
/// （`apply_reasoning_effort` 通用层 + `apply_route_reasoning_controls` 路由层，
/// CodeWhale crates/tui/src/client.rs、client/chat.rs）；偏离处均有注释并逐字注明
/// 底座依据，不是"逐字翻译"：
/// - vLLM/Tachyon/本地：`chat_template_kwargs.enable_thinking=true` +
///   `reasoning_effort=low`（引擎本地路由同款）；always-thinking 知识表 NoControl
///   模型（qwen3-thinking/deepseek-r1/kimi-k2.7/minimax-m2）native 思考，不发字段。
/// - Ollama：本地 `think=true`（boolean think 线，最低思考档=开；对无思考模型是硬
///   400，引擎本地路由已按 #622 接受同一取舍）。托管 `https://ollama.com/v1` 与
///   `DEEPSEEK_PROVIDER=ollama-cloud` 在引擎侧都是 OllamaCloud 身份 →
///   `reasoning_effort=low` 线（api_provider 升级 + 通用层 low 档）。
/// - DeepSeek/DeepseekCN：`reasoning_effort=low` + `thinking.enabled`
///   （deepseek_effort 表 Low 档，shared DeepSeek table 同臂）。注意
///   `response_format=json_object` × thinking 常开这一组合未实测（旧线是
///   thinking 关 + json_object；k3 的组合不迁移）；若网关拒绝，以 HTTP 错误浮出。
/// - K3 dual-route special case (before the generic Kimi arm; the base rewrites
///   the same wire body in its route layer after the generic layer, whereas review
///   classifies directly and writes each field once, yielding an equivalent body):
///   Kimi Code membership (exact api.kimi.com|ai/coding/v1 x k3|k3-256k) sends
///   nested `thinking:{enabled,effort:low}` (`apply_kimi_code_k3_reasoning_effort`);
///   the direct pay-as-you-go platform (exact api.moonshot.ai|cn /v1 or bare
///   authority x kimi-k3) is always-thinking and only accepts top-level
///   `reasoning_effort`, so it sends `reasoning_effort=low` and no `thinking`
///   (`apply_direct_moonshot_k3_reasoning_effort`: "a generic Moonshot `thinking`
///   payload is not truthful for this route"; the server default tier is max, so
///   omitting effort drifts the tier to max). The K3.1 family on exact routes
///   sends the same low shape via the foundation's K3.1 shapers: direct
///   `kimi-k3.1-pro[-highspeed]` sends `reasoning_effort=low` (no `thinking`),
///   and membership `k3.1-pro[-highspeed]` sends `thinking:{enabled,effort:low}`
///   (no `reasoning_effort`). Non-exact relays and `[1m]` declaration spellings
///   send generic Moonshot `thinking:{type:"enabled"}` (engine low tier).
/// - Kimi family (Moonshot kind / Kimi preset / moonshot.cn|.ai, api.kimi.com|ai
///   host sniffing — route dialect follows the endpoint, a documented
///   identity-independent widening): `thinking.enabled` — official access requires
///   thinking to stay on (foundation #3024, same roster as image_capability). The
///   base's generic Moonshot arm also sends enabled on dashscope URLs (suppression
///   for the thinking-only roster is identity-gated in the Model Studio arm), and
///   review matches without extra URL-based suppression.
/// - Model Studio（Modelstudio* 四 kind，底座 `apply_modelstudio_route_reasoning_controls`
///   镜像）：非精确 Alibaba Chat 端点 fail-close 零字段；精确端点上 thinking-only
///   名单（qwen3.8-max[+preview]、kimi-k2.7-code 系）无开关不发字段，hybrid 名单
///   发 `enable_thinking=true`，preserve 名单发 `preserve_thinking=true`，
///   deepseek-v4*/glm-5.2|5.1|5 发 `reasoning_effort=high`（底座把 low 折叠为
///   high）。`wire="openai"` 的 Modelstudio*Anthropic 变体（TokenPlan/CodingPlan
///   Anthropic 两个 kind）底座路由门 `is_exact_modelstudio_chat_route` 明确
///   "speak the Messages dialect and are never verified here"——路由层对四个
///   Modelstudio kind 一律先剥离全部思考字段、只对非 Anthropic 两个 kind 回写，
///   所以引擎线材对 *Anthropic 恒零字段；审查同形：这两个 kind 直接 fail-close
///   零字段，不进名单逻辑（2026-11-09 审 M1：旧线让 *Anthropic 混进名单臂、在
///   精确 Alibaba 端点上发 `enable_thinking`，恰是底座注释点名的 unguarded
///   400 风险）。
/// - Qwen preset / 非 Modelstudio 身份的 dashscope URL：**零字段**——引擎落
///   Openai 身份，通用层无写入、路由层按身份门控，主对话线材不含任何思考字段；
///   hybrid 型号 native 缺省思考开，thinking-only 名单无开关，经典 id 无思考
///   （2026-11-07 r3 审 M4：旧线发 `enable_thinking=true` 是引擎不发的字段，
///   在经典 id/非阿里网关上至坏 400）。
/// - Doubao/Volces（Volcengine kind）：`reasoning_effort=high` + `thinking.enabled`
///   （底座把 low/medium 折叠为 high——自家档位线材未验证，保守沿用同一折叠）。
/// - GLM/z.ai（Zai kind，底座 `apply_zai_route_reasoning_controls` fail-close
///   镜像）：仅精确第一方 z.ai/bigmodel Chat 端点 × 已知推理型号有控制——
///   GLM-5.3/-Flash（forced-thinking）发 `thinking:{enabled,clear_thinking:false}` +
///   `reasoning_effort=low`（底座 `apply_zai_forced_thinking_effort` low 档同款；
///   漏发档位 = API 文档默认 max，2026-11-07 r3 审 M1）；GLM-5.2/5.1/5-Turbo 仅
///   generic toggle；未知型号与非第一方网关零字段（"A compatible gateway owns its
///   own request dialect... fail closed"，r3 审 m1 同步闭合）。
/// - Mimo（XiaomiMimo kind）：`thinking.enabled`。
/// - Minimax (Minimax kind): `reasoning_split=true` always (review-only choice
///   so non-streaming JSON parsing is not polluted by reasoning text). Exact
///   first-party MiniMax routes with canonical wire model `MiniMax-M3` also
///   send `thinking:{type:"adaptive"}` (foundation low tier). Raw aliases on
///   custom model namespaces stay raw and do NOT get adaptive.
/// - OpenRouter 系（Openrouter/Orcarouter/Novita/Together kind）：
///   `reasoning_effort=low` + `thinking.enabled`（底座 low 档同款）。**例外**
///   `thinkingmachines/inkling` 仅在 Together kind 上：底座
///   `apply_inkling_reasoning_effort` 只对 `provider == Together` 生效并明确
///   `object.remove("thinking")`——Inkling 不吃 Together 通用 thinking 扩展，
///   只发顶层 effort；OpenRouter 等其他聚合 kind × inkling 底座走通用臂照发
///   effort+thinking，审查同形（2026-11-09 审 m1 收敛例外范围）。
/// - SiliconFlow 系（Siliconflow/SiliconflowCn/Sglang/Deepinfra/Atlascloud kind，
///   底座同一折叠臂）：`reasoning_effort=high` + `thinking.enabled`。
/// - env-pin 家族（kind 归一后与底座同名臂同款）：arcee/huggingface
///   `reasoning_effort=low`；fireworks `reasoning_effort=high`；nvidia-nim
///   （规范 slug，`nim`/`nvidia`/`nvidia_nim` 拼写经 parse 同样命中）
///   `chat_template_kwargs{thinking:true,reasoning_effort:"high"}`。
/// - Meta（Meta kind × `muse-spark*`）：`reasoning_effort=low`（底座
///   `apply_openai_reasoning_effort` 的 muse 分支 low 档同款；其余 Meta id 底座
///   通用层无写入 → 零字段）。
/// - Google（Google kind × 精确 generativelanguage OpenAI 兼容端点）：
///   `google.thinking_config.thinking_level="low"`（底座 `apply_google_thinking_level`
///   low 档同款；off/low/medium 都映射 low）。
/// - OpenAI 推理家族（Openai kind × gpt-5.5[+日期快照]/gpt-5.6 系/codex 名单）：
///   `reasoning_effort=low`（底座 `apply_openai_reasoning_effort` low 档同款；名单
///   逐字镜像 `model_is_openai_reasoning_family`）。非推理家族（gpt-4o、gpt-6-sol
///   等）与未知网关：线材不表达档位，思考 native 开 → 不发字段。**已知路由类空档
///   （r8 审 minor b，r9 审补此记载）**：官方 OpenAI 端点 × gpt-5.x 时宿主身份
///   解析为 Custom（bridge.rs 的 Responses 重映射）——底座主对话走 /v1/responses
///   发 `reasoning.effort`，本审查走 chat-completions 且零字段：永不关闭仍成立
///   （不发禁用字段、thinking native 开），但「最低档」在该路由类静默漂到厂商
///   默认；chat-completions 是否收这些 id 仅 shape 级核对、未 live-probe。
/// - xAI：grok-4.5|4.6 在精确 api.x.ai/v1 端点收顶层档位 → `reasoning_effort=low`
///   （底座 `apply_xai_grok_4_6_reasoning_effort`；grok-4.7——Xai preset 默认——
///   不收档位，两端都不发；非第一方网关两端也都不发）。
/// - Other kinds (Anthropic/MinimaxAnthropic/Openmodel, Custom,
///   Stepfun/Sakana/LongCat/OpencodeGo/Zen, Mistral (base low tier sends no field),
///   Telecomjs/Edenai/Concentrate, Antigravity tombstones, etc.): base low tier
///   writes zero fields -> review writes zero fields. (An older note listed
///   DeepseekAnthropic in the zero-field arm — inaccurate: the Deepseek arm's
///   host check for api.deepseek.com matches the official /anthropic base URL
///   first, so review sends effort+enabled; however, review dials
///   {base}/chat/completions on that route, which 404s before fields matter, and
///   it is reachable only via the `DEEPSEEK_PROVIDER` env pin, so there is no
///   observable wire divergence — corrected in r9 review NIT.)
/// - **Anthropic preset 例外**：preset Anthropic 在 `model_review` 里走 Messages
///   直连，不经本函数、当前不发思考字段——主对话 Messages adapter 会在 low 档写
///   `thinking:{enabled,budget_tokens}`/`{adaptive}`（client/anthropic.rs），省略
///   即思考关。底座 shaper 未公开、宿主侧手抄型号启发等于再造漂移面；按"永不关闭"
///   口径补齐它属后续底座暴露工作（见 PR body 披露），本函数不撒谎称已覆盖。
fn apply_review_thinking_controls(
    body: &mut Value,
    api: ApiProvider,
    preset: ModelPreset,
    base_url: &str,
    model: &str,
) {
    // 本地路由：与引擎本地处理完全一致——本地 ollama 只有 boolean think；托管
    // ollama.com/v1 与 `DEEPSEEK_PROVIDER=ollama-cloud` 在引擎侧都是 OllamaCloud
    // （reasoning_effort 线）；vLLM/Tachyon 走 always-thinking 知识表（NoControl
    // 不发字段，其余最低档 low）。
    if matches!(api, ApiProvider::Vllm | ApiProvider::Tachyon) || preset == ModelPreset::LocalVllm {
        match crate::core::always_thinking::always_thinking_spec(model) {
            Some(crate::core::always_thinking::AlwaysThinkingSpec::NoControl) => return,
            _ => {
                body["chat_template_kwargs"] = json!({ "enable_thinking": true });
                body["reasoning_effort"] = json!("low");
                return;
            }
        }
    }
    if api == ApiProvider::Ollama {
        // 底座 config provider.rs `is_exact_ollama_cloud_route`/`is_exact_https_route`
        // 的逐字镜像判定：http 降级、邻近路径、端口变体都不算托管云（api_provider
        // 已按官方 /v1 端点把 ollama 升级为 OllamaCloud，这里兜 Openai 身份直指
        // ollama.com 的已记载拓宽）。
        if is_exact_https_host_path(base_url, "ollama.com", "v1") {
            body["reasoning_effort"] = json!("low");
        } else if !matches!(
            crate::core::always_thinking::always_thinking_spec(model),
            Some(crate::core::always_thinking::AlwaysThinkingSpec::NoControl)
        ) {
            // NoControl 同底座跳过（r8 审 minor a 形状漂移，r9 收口）：主对话对
            // always_thinking 表的 NoControl 型号（kimi-k2.7/deepseek-r1/
            // qwen3-thinking/minimax-m2）不发任何字段；照发 think=true 语义等价
            // 但形状漂移。非思考型硬 400 的取舍两端一致（#622：宿主默认 effort
            // high → think=true），NoControl 之外行为不变。
            body["think"] = json!(true);
        }
        return;
    }
    if api == ApiProvider::OllamaCloud {
        body["reasoning_effort"] = json!("low");
        return;
    }
    if matches!(api, ApiProvider::Deepseek | ApiProvider::DeepseekCN)
        || preset == ModelPreset::Deepseek
        || crate::core::reasoning_dialect::base_url_host_matches(base_url, &["api.deepseek.com"])
    {
        body["reasoning_effort"] = json!("low");
        body["thinking"] = json!({ "type": "enabled" });
        return;
    }
    // K3 双路由特例：底座在通用臂之后以路由层剥离/改写同一线材，这里先归类、
    // 字段只写一次。归族条件与下方通用 Kimi 臂一致（含 URL 嗅探——路由方言跟
    // 端点走，与 preset/provider 身份无关）。
    let kimi_family = api == ApiProvider::Moonshot
        || preset == ModelPreset::Kimi
        || crate::core::reasoning_dialect::base_url_host_matches(
            base_url,
            &["moonshot.cn", "moonshot.ai", "api.kimi.com", "api.kimi.ai"],
        );
    if kimi_family {
        // K3.1 lowest tier matching foundation's route shapers on exact routes;
        // non-exact relays and [1m] declaration spellings take the engine's
        // generic Moonshot low wire (thinking enabled), never omission/disabled.
        if review_model_is_moonshot_k31(api, base_url, model) {
            let normalized = model.trim().to_ascii_lowercase();
            if is_exact_kimi_code_route(base_url)
                && matches!(normalized.as_str(), "k3.1-pro" | "k3.1-pro-highspeed")
            {
                body["thinking"] = json!({ "type": "enabled", "effort": "low" });
                return;
            }
            if is_exact_moonshot_platform_route(base_url)
                && matches!(
                    normalized.as_str(),
                    "kimi-k3.1-pro" | "kimi-k3.1-pro-highspeed"
                )
            {
                body["reasoning_effort"] = json!("low");
                return;
            }
            body["thinking"] = json!({ "type": "enabled" });
            return;
        }
        if is_exact_kimi_code_route(base_url)
            && matches!(model.trim().to_ascii_lowercase().as_str(), "k3" | "k3-256k")
        {
            body["thinking"] = json!({ "type": "enabled", "effort": "low" });
            return;
        }
        if is_exact_moonshot_platform_route(base_url)
            && model.trim().eq_ignore_ascii_case("kimi-k3")
        {
            body["reasoning_effort"] = json!("low");
            return;
        }
        // 底座通用 Moonshot 臂照发 enabled（thinking-only 名单抑制按身份门控在
        // Modelstudio 臂）——Moonshot 身份指向 dashscope 也不例外。
        body["thinking"] = json!({ "type": "enabled" });
        return;
    }
    // Model Studio（底座 `apply_modelstudio_route_reasoning_controls` 镜像：
    // 路由 fail-close、名单门控、档位折叠）。*Anthropic 两个 kind 底座路由门
    // 不认（Messages 方言，"never verified here"）——路由层剥离后不回写，引擎
    // 线材恒零字段；这里同样不进名单臂，落函数尾零字段（2026-11-09 审 M1）。
    if matches!(
        api,
        ApiProvider::ModelstudioTokenPlan | ApiProvider::ModelstudioCodingPlan
    ) {
        if !is_exact_modelstudio_chat_route(base_url) {
            return;
        }
        let thinking_only = modelstudio_model_is_thinking_only(model);
        if !thinking_only && !modelstudio_model_is_hybrid(model) {
            return;
        }
        // low 档 thinking 恒开（modelstudio_effort_disables_thinking(low)=false）。
        if !thinking_only {
            body["enable_thinking"] = json!(true);
        }
        if modelstudio_model_supports_preserve_thinking(model) {
            // 一次性审查无 assistant 历史，preserve 无回放效应；镜像引擎线材保同形。
            body["preserve_thinking"] = json!(true);
        }
        if !thinking_only && modelstudio_model_supports_reasoning_effort(model) {
            body["reasoning_effort"] = json!(MODELSTUDIO_LOW_WIRE_EFFORT);
        }
        return;
    }
    // URL sniffing for Doubao/z.ai/Mimo/Minimax below (and the Deepseek arm
    // above) is a documented widening, same as the Kimi family: the route dialect
    // follows the endpoint rather than identity/preset. When an OpenaiCompatible
    // preset points directly at an official endpoint (no vendor stamp), identity
    // resolves to Openai and the base writes zero fields, while the official
    // endpoint's real dialect is its thinking fields (pinned by the base's "URL
    // sniff variant" tests; documented 2026-11-09 review m3). Sniffing shares
    // `core::reasoning_dialect`'s structured host parsing (exact host or subdomain
    // match, ignoring port/userinfo/path/query, never substring matching, so
    // lookalike hosts and path fragments do not match; r5 review NIT clarified
    // this is review heritage, not a base rule).
    if preset == ModelPreset::Doubao
        || api == ApiProvider::Volcengine
        || crate::core::reasoning_dialect::base_url_host_matches(
            base_url,
            &[
                "volces.com",
                "cn-volces.com",
                "volcengine.com",
                "volcengine.cn",
                "byteplus.com",
            ],
        )
    {
        body["reasoning_effort"] = json!("high");
        body["thinking"] = json!({ "type": "enabled" });
        return;
    }
    if api == ApiProvider::Zai
        || preset == ModelPreset::Glm
        || crate::core::reasoning_dialect::base_url_host_matches(base_url, &["bigmodel.cn", "z.ai"])
    {
        // 底座路由层 fail-close：非精确第一方端点剥离两字段（"A compatible
        // gateway owns its own request dialect"）；精确端点上未知 GLM id 也剥离
        // （is_exact_known_zai_reasoning_route）。GLM-5.3/-Flash forced-thinking
        // 漏发档位 = API 文档默认 max（M1）。
        if is_exact_zai_chat_route(base_url) && zai_model_is_known_reasoning(model) {
            body["thinking"] = json!({ "type": "enabled", "clear_thinking": false });
            if zai_model_is_forced_thinking(model) {
                body["reasoning_effort"] = json!("low");
            }
        }
        return;
    }
    if api == ApiProvider::XiaomiMimo
        || preset == ModelPreset::Mimo
        || crate::core::reasoning_dialect::base_url_host_matches(base_url, &["xiaomimimo.com"])
    {
        body["thinking"] = json!({ "type": "enabled" });
        return;
    }
    if api == ApiProvider::Minimax
        || preset == ModelPreset::Minimax
        || crate::core::reasoning_dialect::base_url_host_matches(
            base_url,
            &["minimax.chat", "minimaxi.com"],
        )
    {
        // Keep reasoning_split unconditionally as a review-only choice. Add
        // low-tier adaptive only when the canonical wire model is MiniMax-M3
        // on an exact first-party MiniMax Chat route (shared token-field gate).
        body["reasoning_split"] = json!(true);
        if review_is_exact_minimax_m3(api, base_url, model) {
            body["thinking"] = json!({ "type": "adaptive" });
        }
        return;
    }
    // 聚合商家族：底座 low 档实发字段（client.rs OpenRouter/Novita/Together 臂
    // `reasoning_effort`+`thinking enabled`）——审查若发零控制，主对话思考而审查
    // 静默关思考，违背"永不关闭"。
    if matches!(
        api,
        ApiProvider::Openrouter
            | ApiProvider::Orcarouter
            | ApiProvider::Novita
            | ApiProvider::Together
    ) {
        // Inkling 例外：底座 `apply_inkling_reasoning_effort` 只在 **Together
        // 身份**上生效（chat.rs `provider != ApiProvider::Together`
        // 提前返回），明确 `object.remove("thinking")`（"It does not use
        // Together's generic `thinking` extension"）——只发顶层 effort。
        // OpenRouter/Orcarouter/Novita × inkling 底座走各自通用臂照发
        // effort+thinking，审查同形（2026-11-09 审 m1：旧线把例外扩大到全部
        // 四 slug，是与底座的未记载分歧）。
        if api == ApiProvider::Together
            && model
                .trim()
                .eq_ignore_ascii_case("thinkingmachines/inkling")
        {
            body["reasoning_effort"] = json!("low");
            return;
        }
        body["reasoning_effort"] = json!("low");
        body["thinking"] = json!({ "type": "enabled" });
        return;
    }
    // SiliconFlow 与底座同一折叠组（client.rs 同一臂：Siliconflow/SiliconflowCn/
    // Sglang/Deepinfra/Atlascloud → low/medium 折叠为 high+enabled）。
    if matches!(
        api,
        ApiProvider::Siliconflow
            | ApiProvider::SiliconflowCn
            | ApiProvider::Sglang
            | ApiProvider::Deepinfra
            | ApiProvider::Atlascloud
    ) {
        body["reasoning_effort"] = json!("high");
        body["thinking"] = json!({ "type": "enabled" });
        return;
    }
    if matches!(api, ApiProvider::Arcee | ApiProvider::Huggingface) {
        body["reasoning_effort"] = json!("low");
        return;
    }
    if api == ApiProvider::Fireworks {
        body["reasoning_effort"] = json!("high");
        return;
    }
    if api == ApiProvider::NvidiaNim {
        body["chat_template_kwargs"] = json!({ "thinking": true, "reasoning_effort": "high" });
        return;
    }
    // Meta：底座 `apply_openai_reasoning_effort` 的 muse 分支（muse-spark* 收
    // 顶层档位，low→"low"）；其余 Meta id 底座通用层无写入。
    if api == ApiProvider::Meta {
        let model_lower = model.trim().to_ascii_lowercase();
        if model_lower == "muse-spark" || model_lower.starts_with("muse-spark-") {
            body["reasoning_effort"] = json!("low");
        }
        return;
    }
    // Google：底座 `apply_google_thinking_level`（精确官方 OpenAI 兼容端点；
    // off/low/medium 都映射 low——审查恒定 low）。
    if api == ApiProvider::Google && is_exact_google_chat_route(base_url) {
        body["google"]["thinking_config"]["thinking_level"] = json!("low");
        return;
    }
    // OpenAI 推理家族（见 helper 注）：底座对这批型号在 chat 线写 effort，审查
    // 发零控制即静默档位漂移（非 never-off 违背——native 缺省开——但违背"最低档"
    // 契约）。OpenaiCompatible preset 默认型号 gpt-5.6-terra 正在此名单。
    if api == ApiProvider::Openai
        && openai_reasoning_family_model(&model.trim().to_ascii_lowercase())
    {
        body["reasoning_effort"] = json!("low");
        return;
    }
    // xAI grok-4.5|4.6 精确第一方端点；grok-4.7 不收档位。守卫与底座同维度
    // （Xai 身份 × 精确 URL × 型号；底座无 preset 概念——r5 审 m3：preset 拓宽
    // 臂使该臂与"底座同款守卫"矛盾，且正常流 preset Xai 恒解析出 Xai 身份，
    // 拓宽无增益，故不列入下方已记载拓宽块）。
    if api == ApiProvider::Xai
        && is_exact_https_host_path(base_url, "api.x.ai", "v1")
        && matches!(
            model.trim().to_ascii_lowercase().as_str(),
            "grok-4.5" | "grok-4.6"
        )
    {
        body["reasoning_effort"] = json!("low");
        return;
    }
}

/// `finish_reason=length` 是预算被推理吃满/输出截断的信号：空 content 或截断
/// JSON 报干巴巴的"没有 JSON"会把人引去查提示词，而病根在输出预算。带上
/// finish_reason 的解释（2026-11-09 审 m9；k3 旧线上正是这个形态——旧上限全被
/// reasoning 吃掉、content 空、finish_reason=length）。
fn parse_model_review_with_finish(
    content: &str,
    finish_reason: Option<&str>,
) -> Result<ModelReview> {
    parse_model_review_inner(content).map_err(|err| {
        if finish_reason == Some("length") {
            err.context(
                "model hit the route's output-token cap before emitting \
                 parseable review JSON (finish_reason=length) — the budget \
                 went to reasoning tokens or the JSON was cut off; the wire \
                 already carries the engine's main-turn budget, so this \
                 points at the route, not at the review",
            )
        } else {
            err
        }
    })
}

fn parse_model_review_inner(content: &str) -> Result<ModelReview> {
    if let Ok(v) = serde_json::from_str::<ModelReview>(content.trim()) {
        return Ok(v);
    }
    if let Some(part) = content
        .split("```")
        .find(|p| p.trim_start().starts_with('{'))
    {
        let candidate = part.trim().trim_start_matches("json").trim();
        if let Ok(v) = serde_json::from_str::<ModelReview>(candidate) {
            return Ok(v);
        }
    }
    if let (Some(start), Some(end)) = (content.find('{'), content.rfind('}')) {
        if start < end {
            return serde_json::from_str::<ModelReview>(&content[start..=end])
                .context("parse extracted json");
        }
    }
    anyhow::bail!("no JSON review in model output")
}

// ───────────────────────── 上下文投影 ─────────────────────────

fn tool_name_map(messages: &[Message]) -> HashMap<&str, &str> {
    let mut map = HashMap::new();
    for m in messages {
        for b in &m.content {
            if let ContentBlock::ToolUse {
                id, name, input, ..
            } = b
            {
                let semantic = match (name.as_str(), input.get("action").and_then(Value::as_str)) {
                    ("Web", Some("search")) => "web_search",
                    ("Web", Some("fetch")) => "fetch_url",
                    _ => name.as_str(),
                };
                map.insert(id.as_str(), semantic);
            }
        }
    }
    map
}

/// 全喂：把多轮 messages 转成可读 transcript（thinking/image 等略）。
fn full_transcript(messages: &[Message]) -> String {
    let names = tool_name_map(messages);
    let mut lines = Vec::new();
    for m in messages {
        let who = if m.role == "user" { "Boss" } else { "AI" };
        for b in &m.content {
            match b {
                ContentBlock::Text { text, .. } => lines.push(format!("[{who}] {text}")),
                ContentBlock::ToolUse { name, input, .. } => {
                    let s = truncate_chars(&serde_json::to_string(input).unwrap_or_default(), 400);
                    lines.push(format!("[AI 调用 {name}] {s}"));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => {
                    let nm = names.get(tool_use_id.as_str()).copied().unwrap_or("?");
                    lines.push(format!("[工具结果·{nm}] {content}"));
                }
                _ => {}
            }
        }
    }
    lines.join("\n")
}

/// Section-header prefixes of B1 transfer messages (resolvePinvouReview: after
/// the Pinvou review dialog checks "let AI fix" and similar actions, both
/// frontend bridges assemble the message in the UI language — the three
/// BT_TABLE blocks are identical across the tauri/web bridges — and send it
/// back to the main session as the Boss). The message is composed of up to
/// five sections, one per checked action, and **any of them can lead**
/// (checking only verify makes the message start with "以下几条涉及外部事实" /
/// "The items below involve external facts" / "以下の項目は外部事実に関わります"),
/// so matching must cover all prefixes instead of a single starts_with, in
/// every UI language. Keep in sync with resolvePinvouReview in
/// `pinvou3-app/src/platform/tauri/bridge.js` and
/// `pinvou3-app/src/platform/web/bridge.js`; the
/// `b1_transfer_prefixes_stay_in_sync_with_bridge_sources` test fails when a
/// bridge copy changes without this table following. The old zh-only prefix
/// found in historical comments ("请参考下面 Pinvou 的检阅意见") has never been
/// sent by any frontend since the open-source baseline (e34024e6) — both
/// bridges always used "请按下面的检阅意见" — so no compatibility branch is
/// needed beyond the zh entries below.
const B1_TRANSFER_PREFIXES: &[&str] = &[
    // zh fix section header (zh entries kept for historical sessions)
    "请按下面的检阅意见",
    // zh verify section header
    "以下几条涉及外部事实",
    // zh adopt section header
    "以下事项我已拍板",
    // zh ask section header
    "以下待定项请用 request_user_input 正式问我",
    // zh fill section header
    "以下维度产物还缺",
    // en fix section header
    "Apply the review notes below",
    // en verify section header
    "The items below involve external facts",
    // en adopt section header
    "The following decisions are final",
    // en ask section header
    "For the pending items below, ask me formally",
    // en fill section header
    "The artifact is still missing the dimensions below",
    // ja fix section header
    "下のレビュー意見に従い",
    // ja verify section header
    "以下の項目は外部事実に関わります",
    // ja adopt section header
    "以下の事項は確定しました",
    // ja ask section header
    "以下の未確定項目については",
    // ja fill section header
    "成果物には以下の観点が不足しています",
];

/// 确定性投影（§6，超长降级用）：Boss 原话全留 / request_user_input 决策 /
/// Web(action=search) 事实截断；丢 checklist、thinking、tool 细节。**产物不在这里**——由
/// build_context 读 workspace 文件真实内容（修 edit_file bug，§6）。
fn project(messages: &[Message]) -> String {
    let names = tool_name_map(messages);
    let mut boss_says = Vec::new();
    let mut decisions = Vec::new();
    let mut facts = Vec::new();
    for m in messages {
        let is_user = m.role == "user";
        for b in &m.content {
            match b {
                // B1 transfer messages (fixed section headers assembled by
                // resolvePinvouReview in the UI language) are the Pinvou
                // review feedback from the previous round, not the Boss's
                // original request — project them out, otherwise stale numbers
                // quoted there get read as "the AI's current state"; adopted
                // decisions already live in the artifact files (the artifacts
                // are the truth). The frontend (identical in the tauri/web
                // bridges) composes one section per checked action and any of
                // the five headers can lead, so all must be recognized in
                // every language; see the B1_TRANSFER_PREFIXES docs.
                ContentBlock::Text { text, .. }
                    if is_user
                        && !B1_TRANSFER_PREFIXES
                            .iter()
                            .any(|prefix| text.starts_with(prefix)) =>
                {
                    boss_says.push(text.clone())
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => match names.get(tool_use_id.as_str()).copied().unwrap_or("?") {
                    "request_user_input" => {
                        if let Ok(v) = serde_json::from_str::<Value>(content) {
                            if let Some(ans) = v.get("answers").and_then(Value::as_array) {
                                for a in ans {
                                    let id = a.get("id").and_then(Value::as_str).unwrap_or("");
                                    let label =
                                        a.get("label").and_then(Value::as_str).unwrap_or("");
                                    decisions.push(format!("{id}={label}"));
                                }
                            }
                        }
                    }
                    "web_search" => facts.push(truncate_chars(content, FACT_PROJECTION_CHARS)),
                    _ => {}
                },
                _ => {}
            }
        }
    }
    let mut out = String::from("【Boss 需求】\n");
    for s in boss_says.iter().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("- {s}\n"));
    }
    if !decisions.is_empty() {
        out.push_str("【Boss 已确认的选择】\n");
        for d in &decisions {
            out.push_str(&format!("- {d}\n"));
        }
    }
    if !facts.is_empty() {
        out.push_str("\n\n【相关事实(搜索摘录)】\n");
        for f in facts.iter().take(FACT_PROJECTION_KEEP) {
            out.push_str(&format!("- {f}\n"));
        }
        // 超出保留数的事实不静默丢弃：显式标注省略条数，审查模型能察觉
        // 还有事实没进来，需要时可让 Boss 重开全喂或缩小检索。
        let omitted = facts.len().saturating_sub(FACT_PROJECTION_KEEP);
        if omitted > 0 {
            out.push_str(&format!("-（另有 {omitted} 条搜索事实未纳入投影）\n"));
        }
    }
    out
}

fn truncate_chars(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if t.chars().count() < s.chars().count() {
        format!("{t}…")
    } else {
        t
    }
}

// ───────────────────────── runtime guard ─────────────────────────

/// guard：issues[].persona 必须在 personas∪alternates；空 trace 给默认。
/// MVP 不校验 persona id 是否预注册（人格是"视角参数"）。
fn apply_guard(raw: ModelReview, locale_tag: &str) -> PinvouReview {
    let valid: HashSet<String> = raw
        .personas
        .iter()
        .map(|p| p.id.clone())
        .chain(raw.alternates.iter().cloned())
        .collect();
    let fallback = raw
        .personas
        .first()
        .map(|p| p.id.clone())
        .unwrap_or_default();
    #[cfg(test)]
    let mut guard_reasons = Vec::new();
    let issues = raw
        .issues
        .into_iter()
        .map(|mut it| {
            if !it.persona.is_empty() && !valid.contains(&it.persona) {
                #[cfg(test)]
                guard_reasons.push(format!(
                    "issue persona '{}' not in personas/alternates → {}",
                    it.persona, fallback
                ));
                it.persona = fallback.clone();
            }
            it
        })
        .collect::<Vec<_>>();
    let trace = if raw.trace.trim().is_empty() {
        default_trace(locale_tag, issues.is_empty())
    } else {
        raw.trace
    };
    PinvouReview {
        personas: raw.personas,
        alternates: raw.alternates,
        trace,
        recommendations: raw.recommendations,
        issues,
        framework: raw.framework,
        coverage: raw.coverage,
        verdict: raw.verdict,
        artifact_path: None,
        // guard 出口的默认值：未读标记只由 summon 在已知拒读时置位
        // （见 summon 的 artifact_unread 置位行），guard 层无从判定。
        artifact_unread: false,
        #[cfg(test)]
        guard_reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试辅助：与 `model_review` 同源的身份解析——ApiProvider::parse（大小写
    /// 不敏感 + 别名表 + deepseek-cn 特例），不可解析兜底 Deepseek（引擎
    /// api_provider 的同一兜底尾；custom-table/antigravity 边缘不在此表）。
    /// 测试直接传现场字符串（含别名/大小写拼写），把归一行为一并钉住。
    fn review_api(provider: &str) -> ApiProvider {
        ApiProvider::parse(provider).unwrap_or(ApiProvider::Deepseek)
    }

    #[test]
    fn review_chat_wire_api_reclassifies_the_responses_route_for_chat_controls() {
        // The official picker route: route identity is the named Responses
        // provider whose api_provider() is Custom, but the one-shot chat
        // request targets OpenAI itself and gpt-5.x is the reasoning
        // family — the controls must see Openai (zhuowp round-2 P2).
        assert_eq!(
            review_chat_wire_api(
                review_api("custom"),
                RESPONSES_ROUTE_PROVIDER,
                "gpt-5.6-terra"
            ),
            ApiProvider::Openai
        );
        assert_eq!(
            review_chat_wire_api(review_api("custom"), RESPONSES_ROUTE_PROVIDER, "gpt-5.5"),
            ApiProvider::Openai
        );
        // Non-family models on the same route keep the route identity.
        assert_eq!(
            review_chat_wire_api(review_api("custom"), RESPONSES_ROUTE_PROVIDER, "kimi-k3"),
            review_api("custom")
        );
        // The reclassification never overrides a resolved vendor identity.
        assert_eq!(
            review_chat_wire_api(review_api("moonshot"), RESPONSES_ROUTE_PROVIDER, "gpt-5.5"),
            review_api("moonshot")
        );
        // A plain custom route (not the named Responses provider) keeps the
        // route identity — the finding scopes to the picker's route.
        assert_eq!(
            review_chat_wire_api(review_api("custom"), "my_custom_gateway", "gpt-5.5"),
            review_api("custom")
        );
        // Case spellings of the family still reclassify.
        assert_eq!(
            review_chat_wire_api(
                review_api("custom"),
                RESPONSES_ROUTE_PROVIDER,
                "GPT-5.5-Codex"
            ),
            ApiProvider::Openai
        );
    }

    /// 思考永不关闭（2026-11-06 产品决策）：各家族落到最低思考档/显式开。
    /// 线材形状逐字对齐底座 `apply_reasoning_effort` 的 low 档翻译；本地路由与
    /// 引擎本地处理（always_thinking 归一）一致。
    #[test]
    fn review_thinking_controls_pick_lowest_tier_never_off() {
        // Kimi Code membership K3 (exact api.kimi.com|ai/coding/v1 x k3|k3-256k):
        // nested effort wire (base apply_kimi_code_k3_reasoning_effort) with no
        // top-level tier; trailing slashes are ignored per base semantics.
        // r5 审 NIT：两个拼写全钉（k3-256k 未钉时，删掉臂成员的突变全绿，
        // 256k 拼写静默落通用臂——嵌套 effort 没了，档位漂到服务器默认）。
        for k3_model in ["k3", "k3-256k"] {
            let mut k3 = json!({});
            apply_review_thinking_controls(
                &mut k3,
                review_api("moonshot"),
                ModelPreset::OpenaiCompatible,
                "https://api.kimi.com/coding/v1/",
                k3_model,
            );
            assert_eq!(
                k3["thinking"],
                json!({ "type": "enabled", "effort": "low" }),
                "{k3_model}: {k3}"
            );
            assert!(
                k3.get("reasoning_effort").is_none(),
                "Kimi Code {k3_model} 用嵌套 effort,不吃顶层档位: {k3}"
            );
        }

        // Direct pay-as-you-go platform K3 (exact api.moonshot.cn|ai /v1 or bare
        // authority x kimi-k3): the always-thinking route only accepts top-level
        // reasoning_effort=low and sends **no thinking** field (base
        // apply_direct_moonshot_k3_reasoning_effort; Kimi preset default route).
        let mut k3direct = json!({});
        apply_review_thinking_controls(
            &mut k3direct,
            review_api("moonshot"),
            ModelPreset::OpenaiCompatible,
            "https://api.moonshot.cn/v1",
            "kimi-k3",
        );
        assert_eq!(k3direct["reasoning_effort"], json!("low"), "{k3direct}");
        assert!(
            k3direct.get("thinking").is_none(),
            "直连 K3 不吃 thinking 字段: {k3direct}"
        );
        // scheme/host 大小写不敏感（底座 is_exact_https_route 同款）仍是直连 K3。
        let mut k3direct_case = json!({});
        apply_review_thinking_controls(
            &mut k3direct_case,
            review_api("moonshot"),
            ModelPreset::OpenaiCompatible,
            "HTTPS://API.Moonshot.CN/v1",
            "kimi-k3",
        );
        assert_eq!(
            k3direct_case["reasoning_effort"],
            json!("low"),
            "{k3direct_case}"
        );
        // 同平台 URL × "k3"（非平台型号名）：落通用 Kimi 臂显式开（底座直连守卫
        // 同样只认 kimi-k3）。
        let mut k3platform_nonk3 = json!({});
        apply_review_thinking_controls(
            &mut k3platform_nonk3,
            review_api("moonshot"),
            ModelPreset::OpenaiCompatible,
            "https://api.moonshot.cn/v1",
            "k3",
        );
        assert_eq!(
            k3platform_nonk3["thinking"],
            json!({ "type": "enabled" }),
            "{k3platform_nonk3}"
        );

        // Kimi 身份 × dashscope：底座通用 Moonshot 臂对 dashscope URL 照发
        // enabled（thinking-only 名单抑制按身份门控在 Modelstudio 臂）——审查同
        // 形照发（r3 审 m2：不再按 URL 自行抑制）。
        let mut kimi_dashscope = json!({});
        apply_review_thinking_controls(
            &mut kimi_dashscope,
            review_api("moonshot"),
            ModelPreset::Kimi,
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            "kimi-k2.7-code",
        );
        assert_eq!(
            kimi_dashscope["thinking"],
            json!({ "type": "enabled" }),
            "Moonshot 身份 dashscope 照发 enabled: {kimi_dashscope}"
        );
        // 补集（r3 审 M6 钉）：同路由可控 id 不得跌回零字段。
        let mut kimi_dashscope_complement = json!({});
        apply_review_thinking_controls(
            &mut kimi_dashscope_complement,
            review_api("moonshot"),
            ModelPreset::Kimi,
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            "kimi-k2.6",
        );
        assert_eq!(
            kimi_dashscope_complement["thinking"],
            json!({ "type": "enabled" }),
            "dashscope 可控 id 必须显式开: {kimi_dashscope_complement}"
        );

        // URL-only 归族不能漏：api.kimi.com 会员端点在无 vendor/preset 线索时
        // 仍走嵌套 effort 线（k3 首报路由的纯 URL 形态）。
        let mut k3_url_only = json!({});
        apply_review_thinking_controls(
            &mut k3_url_only,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.kimi.com/coding/v1",
            "k3",
        );
        assert_eq!(
            k3_url_only["thinking"],
            json!({ "type": "enabled", "effort": "low" }),
            "{k3_url_only}"
        );
        // URL-only api.kimi.ai overseas membership endpoint: same nested effort
        // wire as api.kimi.com; non-vacuous (without host sniffing/routing on base
        // it falls through to zero fields, so deleting the predicate turns red).
        let mut k3_url_only_kimi_ai = json!({});
        apply_review_thinking_controls(
            &mut k3_url_only_kimi_ai,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.kimi.ai/coding/v1",
            "k3",
        );
        assert_eq!(
            k3_url_only_kimi_ai["thinking"],
            json!({ "type": "enabled", "effort": "low" }),
            "{k3_url_only_kimi_ai}"
        );
        // Bare Moonshot authority URL-only: direct K3's top-level effort wire
        // (not generic enabled), pinning bare-route matching as equivalent to /v1.
        let mut k3_direct_bare_url_only = json!({});
        apply_review_thinking_controls(
            &mut k3_direct_bare_url_only,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.moonshot.ai",
            "kimi-k3",
        );
        assert_eq!(
            k3_direct_bare_url_only["reasoning_effort"],
            json!("low"),
            "{k3_direct_bare_url_only}"
        );
        assert!(
            k3_direct_bare_url_only.get("thinking").is_none(),
            "bare direct K3 must not emit thinking: {k3_direct_bare_url_only}"
        );
        // Structural host sniffing: lookalike/userinfo/path-fragment URLs must
        // not be shaped as an official Kimi endpoint.
        for lookalike in [
            "https://api.kimi.ai.evil.example/coding/v1",
            "https://api.kimi.ai@evil.example/coding/v1",
            "https://evil.example/api.kimi.ai/coding/v1",
            "https://api.moonshot.ai.evil.example/v1",
        ] {
            let mut body = json!({});
            apply_review_thinking_controls(
                &mut body,
                review_api("openai"),
                ModelPreset::OpenaiCompatible,
                lookalike,
                "k3",
            );
            assert!(
                body.as_object().expect("body object").is_empty(),
                "{lookalike} must not be shaped as official Kimi: {body}"
            );
        }
        // moonshot.cn URL-only（provider/preset 都不带家族信息时）归 Kimi 臂。
        let mut moonshot_cn_url = json!({});
        apply_review_thinking_controls(
            &mut moonshot_cn_url,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.moonshot.cn/v1",
            "kimi-k2.6",
        );
        assert_eq!(
            moonshot_cn_url["thinking"],
            json!({ "type": "enabled" }),
            "{moonshot_cn_url}"
        );

        // Kimi 官方端点 k2.6（旧逻辑被显式关思考）：现在同样显式开。
        let mut k26 = json!({});
        apply_review_thinking_controls(
            &mut k26,
            review_api("moonshot"),
            ModelPreset::Kimi,
            ModelPreset::Kimi.default_base_url(),
            "kimi-k2.6",
        );
        assert_eq!(k26["thinking"], json!({ "type": "enabled" }), "k2.6: {k26}");

        // Tachyon 本地（probed local kind）：可控模型最低档同 vLLM 形状。
        let mut tachyon = json!({});
        apply_review_thinking_controls(
            &mut tachyon,
            review_api("tachyon"),
            ModelPreset::OpenaiCompatible,
            "http://127.0.0.1:8718/v1",
            "qwen36_35b_256k",
        );
        assert_eq!(
            tachyon["chat_template_kwargs"],
            json!({ "enable_thinking": true }),
            "{tachyon}"
        );
        assert_eq!(tachyon["reasoning_effort"], json!("low"), "{tachyon}");

        // vLLM 本地可控模型：enable_thinking=true + reasoning_effort=low（引擎本地同款）。
        let mut vllm = json!({});
        apply_review_thinking_controls(
            &mut vllm,
            review_api("vllm"),
            ModelPreset::LocalVllm,
            ModelPreset::LocalVllm.default_base_url(),
            "qwen36_35b_256k",
        );
        assert_eq!(
            vllm["chat_template_kwargs"],
            json!({ "enable_thinking": true }),
            "vLLM 最低档=思考开+low: {vllm}"
        );
        assert_eq!(vllm["reasoning_effort"], json!("low"));
        assert!(
            vllm.get("thinking").is_none(),
            "vLLM 不吃 Anthropic 形状: {vllm}"
        );

        // 本地 kimi-k3（Tiers）：最低档 low，同 vLLM 形状。
        let mut k3local = json!({});
        apply_review_thinking_controls(
            &mut k3local,
            review_api("vllm"),
            ModelPreset::LocalVllm,
            ModelPreset::LocalVllm.default_base_url(),
            "kimi-k3",
        );
        assert_eq!(k3local["reasoning_effort"], json!("low"), "{k3local}");
        assert_eq!(
            k3local["chat_template_kwargs"]["enable_thinking"],
            json!(true),
            "{k3local}"
        );

        // 本地 always-thinking NoControl（qwen3-thinking）：native 思考，不发字段。
        let mut nocontrol = json!({});
        apply_review_thinking_controls(
            &mut nocontrol,
            review_api("vllm"),
            ModelPreset::LocalVllm,
            ModelPreset::LocalVllm.default_base_url(),
            "qwen3-thinking-2507",
        );
        assert!(
            nocontrol.as_object().expect("body object").is_empty(),
            "NoControl 不发任何思考字段: {nocontrol}"
        );

        // Ollama：boolean think 线，最低思考档=开。
        let mut ollama = json!({});
        apply_review_thinking_controls(
            &mut ollama,
            review_api("ollama"),
            ModelPreset::OpenaiCompatible,
            "http://127.0.0.1:11434/v1",
            "qwen3:8b",
        );
        assert_eq!(ollama["think"], json!(true), "{ollama}");

        // r9 审 minor a 收口：本地 NoControl 型号（kimi-k2.7，always_thinking 表）
        // 不发 think——底座主对话对 NoControl 解析零字段（宿主 effort None），审查
        // 同款跳过；删跳过=此断言红（形状漂移复活）。
        let mut ollama_nocontrol = json!({});
        apply_review_thinking_controls(
            &mut ollama_nocontrol,
            review_api("ollama"),
            ModelPreset::OpenaiCompatible,
            "http://127.0.0.1:11434/v1",
            "kimi-k2.7",
        );
        assert!(
            ollama_nocontrol
                .as_object()
                .expect("body object")
                .is_empty(),
            "本地 NoControl 不发 think 字段（与底座零字段一致）: {ollama_nocontrol}"
        );

        // Ollama 托管云（精确 https://ollama.com/v1）：引擎升级为 OllamaCloud，
        // 用 reasoning_effort 线而非 think（config provider.rs is_exact_ollama_cloud_route）。
        let mut ollama_cloud = json!({});
        apply_review_thinking_controls(
            &mut ollama_cloud,
            review_api("ollama"),
            ModelPreset::OpenaiCompatible,
            "https://ollama.com/v1/",
            "qwen3:8b",
        );
        assert_eq!(
            ollama_cloud["reasoning_effort"],
            json!("low"),
            "{ollama_cloud}"
        );
        assert!(
            ollama_cloud.get("think").is_none(),
            "托管云不吃本地 boolean think: {ollama_cloud}"
        );

        // 底座 is_exact_https_route 的 path 大小写敏感："V1" 不是托管云 → 本地 think 线。
        let mut ollama_lookalike = json!({});
        apply_review_thinking_controls(
            &mut ollama_lookalike,
            review_api("ollama"),
            ModelPreset::OpenaiCompatible,
            "https://ollama.com/V1",
            "qwen3:8b",
        );
        assert_eq!(ollama_lookalike["think"], json!(true), "{ollama_lookalike}");
        assert!(
            ollama_lookalike.get("reasoning_effort").is_none(),
            "{ollama_lookalike}"
        );

        // 底座 is_exact_https_route 的 scheme/host 大小写不敏感："HTTPS://" + 大写
        // 主机仍是托管云（旧实现的 strip_prefix("https://") 在此漂移为本地线）。
        let mut ollama_cloud_case = json!({});
        apply_review_thinking_controls(
            &mut ollama_cloud_case,
            review_api("ollama"),
            ModelPreset::OpenaiCompatible,
            "HTTPS://OLLAMA.COM/v1",
            "qwen3:8b",
        );
        assert_eq!(
            ollama_cloud_case["reasoning_effort"],
            json!("low"),
            "{ollama_cloud_case}"
        );
        assert!(
            ollama_cloud_case.get("think").is_none(),
            "{ollama_cloud_case}"
        );

        // DeepSeek：档位表 Low 档（reasoning_effort=low + thinking enabled）。
        let mut deepseek = json!({});
        apply_review_thinking_controls(
            &mut deepseek,
            review_api("deepseek"),
            ModelPreset::Deepseek,
            ModelPreset::Deepseek.default_base_url(),
            "deepseek-v4-pro",
        );
        assert_eq!(deepseek["reasoning_effort"], json!("low"), "{deepseek}");
        assert_eq!(
            deepseek["thinking"],
            json!({ "type": "enabled" }),
            "{deepseek}"
        );
        assert!(deepseek.get("chat_template_kwargs").is_none());

        // Qwen preset：引擎落 Openai 身份（vendor/preset 归一 "openai"），通用层
        // 无写入、路由层按身份门控 → 主对话线材零思考字段，审查同零（r3 审 M4：
        // 旧 enable_thinking=true 是引擎不发的字段）。hybrid 型号 native 缺省开。
        let mut qwen = json!({});
        apply_review_thinking_controls(
            &mut qwen,
            review_api("openai"),
            ModelPreset::Qwen,
            ModelPreset::Qwen.default_base_url(),
            "qwen3.6-plus",
        );
        assert!(
            qwen.as_object().expect("body object").is_empty(),
            "Qwen preset 引擎身份 Openai → 零字段: {qwen}"
        );

        // Qwen thinking-only 型号（底座 modelstudio_model_is_thinking_only 名单，
        // qwen3.8-max 是 Qwen preset 默认）：引擎身份 Openai 本就零字段；Modelstudio
        // 身份下的名单抑制由 modelstudio 臂单独钉。
        let mut qwen_thinking_only = json!({});
        apply_review_thinking_controls(
            &mut qwen_thinking_only,
            review_api("openai"),
            ModelPreset::Qwen,
            ModelPreset::Qwen.default_base_url(),
            "qwen3.8-max",
        );
        assert!(
            qwen_thinking_only
                .as_object()
                .expect("body object")
                .is_empty(),
            "thinking-only qwen 拒绝开关字段: {qwen_thinking_only}"
        );

        // Doubao/Volces：底座把 low 折叠为 high + enabled。
        let mut doubao = json!({});
        apply_review_thinking_controls(
            &mut doubao,
            review_api("openai"),
            ModelPreset::Doubao,
            ModelPreset::Doubao.default_base_url(),
            ModelPreset::Doubao.default_model(),
        );
        assert_eq!(doubao["reasoning_effort"], json!("high"), "{doubao}");
        assert_eq!(doubao["thinking"], json!({ "type": "enabled" }), "{doubao}");
        let mut volces = json!({});
        apply_review_thinking_controls(
            &mut volces,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://ark.cn-beijing.volces.com/api/v3",
            "doubao-pro",
        );
        assert_eq!(volces["reasoning_effort"], json!("high"), "{volces}");
        assert_eq!(volces["thinking"], json!({ "type": "enabled" }), "{volces}");
        // Regional Volcengine host family (cn-volces.com) belongs to the same
        // structured host family as the shared reasoning_dialect classifier.
        for host in [
            "https://ark.cn-volces.com/api/v3",
            "https://ark.cn-beijing.volces.com/api/v3",
        ] {
            let mut regional = json!({});
            apply_review_thinking_controls(
                &mut regional,
                review_api("openai"),
                ModelPreset::OpenaiCompatible,
                host,
                "doubao-pro",
            );
            assert_eq!(
                regional["reasoning_effort"],
                json!("high"),
                "{host}: {regional}"
            );
            assert_eq!(
                regional["thinking"],
                json!({ "type": "enabled" }),
                "{host}: {regional}"
            );
        }

        // GLM/z.ai、Mimo：显式 enabled（GLM 带 clear_thinking=false）。
        let mut glm = json!({});
        apply_review_thinking_controls(
            &mut glm,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://open.bigmodel.cn/api/paas/v4",
            "glm-5.1",
        );
        assert_eq!(
            glm["thinking"],
            json!({ "type": "enabled", "clear_thinking": false }),
            "{glm}"
        );
        let mut mimo = json!({});
        apply_review_thinking_controls(
            &mut mimo,
            review_api("openai"),
            ModelPreset::Mimo,
            ModelPreset::Mimo.default_base_url(),
            ModelPreset::Mimo.default_model(),
        );
        assert_eq!(mimo["thinking"], json!({ "type": "enabled" }), "{mimo}");

        // Minimax：M2 always-thinking 无控制 → native 开；reasoning_split 保持内容洁净。
        let mut minimax = json!({});
        apply_review_thinking_controls(
            &mut minimax,
            review_api("openai"),
            ModelPreset::Minimax,
            ModelPreset::Minimax.default_base_url(),
            "MiniMax-M3",
        );
        assert_eq!(minimax["reasoning_split"], json!(true), "{minimax}");
        assert!(
            minimax.get("thinking").is_none(),
            "Minimax 不发关字段: {minimax}"
        );

        // OpenAI 官方 chat 线与未知网关：线材不表达档位 → 不发字段。
        for (base_url, model) in [
            ("https://api.openai.com/v1", "gpt-4o"),
            ("https://api.openai.com/v1", "gpt-6-sol"),
            ("https://gateway.example/v1", "some-model"),
        ] {
            let mut plain = json!({});
            apply_review_thinking_controls(
                &mut plain,
                review_api("openai"),
                ModelPreset::OpenaiCompatible,
                base_url,
                model,
            );
            assert!(
                plain.as_object().expect("body object").is_empty(),
                "{base_url}/{model} 不应发思考字段: {plain}"
            );
        }

        // Custom Responses preset 只切主会话路由；引擎身份仍是 Openai → 零字段
        // （与 qwen preset 同一 parity）。
        let mut responses_qwen = json!({});
        apply_review_thinking_controls(
            &mut responses_qwen,
            review_api("openai"),
            ModelPreset::OpenaiResponses,
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
            "qwen3.6-flash",
        );
        assert!(
            responses_qwen.as_object().expect("body object").is_empty(),
            "OpenaiResponses 引擎身份 Openai → 零字段: {responses_qwen}"
        );

        // Vendor 归一家族：provider 字符串直接归臂（OpenaiCompatible preset +
        // 非可嗅探网关也要与底座同线材，review/mod.rs 各臂 provider 匹配）。
        // Zai 身份 × 非第一方网关：底座路由层 fail-close（"A compatible gateway
        // owns its own request dialect"）剥离 thinking → 审查同零（r3 审 m1 闭合）。
        let mut zai_vendor = json!({});
        apply_review_thinking_controls(
            &mut zai_vendor,
            review_api("zai"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "glm-5.1",
        );
        assert!(
            zai_vendor.as_object().expect("body object").is_empty(),
            "zai 非第一方网关 fail-close: {zai_vendor}"
        );
        let mut volcengine_vendor = json!({});
        apply_review_thinking_controls(
            &mut volcengine_vendor,
            review_api("volcengine"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "doubao-pro",
        );
        assert_eq!(
            volcengine_vendor["reasoning_effort"],
            json!("high"),
            "{volcengine_vendor}"
        );
        assert_eq!(
            volcengine_vendor["thinking"],
            json!({ "type": "enabled" }),
            "{volcengine_vendor}"
        );
        let mut minimax_vendor = json!({});
        apply_review_thinking_controls(
            &mut minimax_vendor,
            review_api("minimax"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "MiniMax-M3",
        );
        assert_eq!(
            minimax_vendor["reasoning_split"],
            json!(true),
            "{minimax_vendor}"
        );
        let mut mimo_vendor = json!({});
        apply_review_thinking_controls(
            &mut mimo_vendor,
            review_api("xiaomi-mimo"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "mimo-pro",
        );
        assert_eq!(
            mimo_vendor["thinking"],
            json!({ "type": "enabled" }),
            "{mimo_vendor}"
        );

        // 聚合商家族：底座 low 档实发（OpenRouter 臂 effort low+enabled；
        // SiliconFlow 臂 low→high+enabled），审查发零控制=静默关思考。
        let mut openrouter = json!({});
        apply_review_thinking_controls(
            &mut openrouter,
            review_api("openrouter"),
            ModelPreset::OpenaiCompatible,
            "https://openrouter.ai/api/v1",
            "deepseek/deepseek-chat-v4",
        );
        assert_eq!(openrouter["reasoning_effort"], json!("low"), "{openrouter}");
        assert_eq!(
            openrouter["thinking"],
            json!({ "type": "enabled" }),
            "{openrouter}"
        );
        let mut siliconflow = json!({});
        apply_review_thinking_controls(
            &mut siliconflow,
            review_api("siliconflow-cn"),
            ModelPreset::OpenaiCompatible,
            "https://api.siliconflow.cn/v1",
            "deepseek-ai/DeepSeek-V4",
        );
        assert_eq!(
            siliconflow["reasoning_effort"],
            json!("high"),
            "{siliconflow}"
        );
        assert_eq!(
            siliconflow["thinking"],
            json!({ "type": "enabled" }),
            "{siliconflow}"
        );

        // 底座同一折叠组的其余成员（sglang/deepinfra/atlascloud，env-pin 可达）：
        // low 同样折叠为 high+enabled。
        for provider in ["sglang", "deepinfra", "atlascloud"] {
            let mut collapse = json!({});
            apply_review_thinking_controls(
                &mut collapse,
                review_api(provider),
                ModelPreset::OpenaiCompatible,
                "https://gateway.example/v1",
                "some-model",
            );
            assert_eq!(
                collapse["reasoning_effort"],
                json!("high"),
                "{provider}: {collapse}"
            );
            assert_eq!(
                collapse["thinking"],
                json!({ "type": "enabled" }),
                "{provider}: {collapse}"
            );
        }

        // env-pin 家族（底座 client.rs 同名臂同款）：arcee/huggingface 只发
        // effort；fireworks 只发 high；nvidia-nim 走 chat_template_kwargs。
        let mut arcee = json!({});
        apply_review_thinking_controls(
            &mut arcee,
            review_api("arcee"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "some-model",
        );
        assert_eq!(arcee["reasoning_effort"], json!("low"), "{arcee}");
        assert!(arcee.get("thinking").is_none(), "{arcee}");
        let mut fireworks = json!({});
        apply_review_thinking_controls(
            &mut fireworks,
            review_api("fireworks"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "some-model",
        );
        assert_eq!(fireworks["reasoning_effort"], json!("high"), "{fireworks}");
        assert!(fireworks.get("thinking").is_none(), "{fireworks}");
        let mut nim = json!({});
        apply_review_thinking_controls(
            &mut nim,
            review_api("nim"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "some-model",
        );
        assert_eq!(
            nim["chat_template_kwargs"],
            json!({ "thinking": true, "reasoning_effort": "high" }),
            "{nim}"
        );

        // OpenAI 推理家族（OpenaiCompatible preset 默认型号 gpt-5.6-terra 正在
        // 名单）：effort=low，无 thinking 字段；codex 名单一并钉住。
        for model in ["gpt-5.6-terra", "gpt-5.5-codex", "gpt-5.5-2026-01-01"] {
            let mut openai_reasoning = json!({});
            apply_review_thinking_controls(
                &mut openai_reasoning,
                review_api("openai"),
                ModelPreset::OpenaiCompatible,
                "https://api.openai.com/v1",
                model,
            );
            assert_eq!(
                openai_reasoning["reasoning_effort"],
                json!("low"),
                "{model}: {openai_reasoning}"
            );
            assert!(
                openai_reasoning.get("thinking").is_none(),
                "{model}: {openai_reasoning}"
            );
        }

        // xAI grok-4.5|4.6 在精确第一方端点收档位；grok-4.7（Xai preset 默认）
        // 与非第一方网关两端都不发。
        let mut grok45 = json!({});
        apply_review_thinking_controls(
            &mut grok45,
            review_api("xai"),
            ModelPreset::Xai,
            "https://api.x.ai/v1",
            "grok-4.5",
        );
        assert_eq!(grok45["reasoning_effort"], json!("low"), "{grok45}");
        assert!(grok45.get("thinking").is_none(), "{grok45}");
        let mut grok46 = json!({});
        apply_review_thinking_controls(
            &mut grok46,
            review_api("xai"),
            ModelPreset::OpenaiCompatible,
            "https://api.x.ai/v1",
            "grok-4.6",
        );
        assert_eq!(grok46["reasoning_effort"], json!("low"), "{grok46}");
        let mut grok47 = json!({});
        apply_review_thinking_controls(
            &mut grok47,
            review_api("xai"),
            ModelPreset::Xai,
            "https://api.x.ai/v1",
            ModelPreset::Xai.default_model(),
        );
        assert!(
            grok47.as_object().expect("body object").is_empty(),
            "grok-4.7 不收档位: {grok47}"
        );
        let mut grok_gateway = json!({});
        apply_review_thinking_controls(
            &mut grok_gateway,
            review_api("xai"),
            ModelPreset::Xai,
            "https://gateway.example/v1",
            "grok-4.5",
        );
        assert!(
            grok_gateway.as_object().expect("body object").is_empty(),
            "非第一方 xAI 网关不发 grok 字段: {grok_gateway}"
        );
        // r5 审 m3：守卫收窄到身份维度（底座无 preset 概念）。Xai preset × 非
        // Xai 身份（env pin 劈叉形）× 精确端点 → 零字段，不再吃 preset 拓宽。
        let mut grok_preset_split = json!({});
        apply_review_thinking_controls(
            &mut grok_preset_split,
            review_api("openai"),
            ModelPreset::Xai,
            "https://api.x.ai/v1",
            "grok-4.5",
        );
        assert!(
            grok_preset_split
                .as_object()
                .expect("body object")
                .is_empty(),
            "Xai preset × 非 Xai 身份零字段（守卫=身份维度）: {grok_preset_split}"
        );

        // URL 嗅探变体（provider/preset 都不带家族信息时归臂不能漏）。
        let mut deepseek_url = json!({});
        apply_review_thinking_controls(
            &mut deepseek_url,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.deepseek.com/v1",
            "deepseek-v4-pro",
        );
        assert_eq!(
            deepseek_url["reasoning_effort"],
            json!("low"),
            "{deepseek_url}"
        );
        assert_eq!(
            deepseek_url["thinking"],
            json!({ "type": "enabled" }),
            "{deepseek_url}"
        );
        let mut moonshot_ai_url = json!({});
        apply_review_thinking_controls(
            &mut moonshot_ai_url,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.moonshot.ai/v1",
            "kimi-k2.6",
        );
        assert_eq!(
            moonshot_ai_url["thinking"],
            json!({ "type": "enabled" }),
            "{moonshot_ai_url}"
        );
        let mut minimaxi_url = json!({});
        apply_review_thinking_controls(
            &mut minimaxi_url,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.minimaxi.com/v1",
            "MiniMax-M2.5",
        );
        assert_eq!(
            minimaxi_url["reasoning_split"],
            json!(true),
            "{minimaxi_url}"
        );
        let mut byteplus_url = json!({});
        apply_review_thinking_controls(
            &mut byteplus_url,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://ark.ap-southeast.byteplus.com/api/v3",
            "doubao-pro",
        );
        assert_eq!(
            byteplus_url["reasoning_effort"],
            json!("high"),
            "{byteplus_url}"
        );
        assert_eq!(
            byteplus_url["thinking"],
            json!({ "type": "enabled" }),
            "{byteplus_url}"
        );
    }

    /// Identity and route pins: K3/K3.1 exact low-tier shapes, GLM forced
    /// thinking, Model Studio shapers, aggregators, and MiniMax adaptive.
    #[test]
    fn review_thinking_controls_identity_and_route_pins() {
        for (provider, url, model) in [
            ("moonshot", "https://api.moonshot.cn/v1", "kimi-k3.1-pro"),
            (
                "moonshot",
                "https://api.moonshot.ai/v1",
                "kimi-k3.1-pro-highspeed",
            ),
            ("moonshot", "https://api.moonshot.ai", "kimi-k3.1-pro"),
            ("openai", "https://api.moonshot.ai", "kimi-k3.1-pro"),
        ] {
            let mut k31 = json!({});
            apply_review_thinking_controls(
                &mut k31,
                review_api(provider),
                ModelPreset::OpenaiCompatible,
                url,
                model,
            );
            assert_eq!(
                k31,
                json!({ "reasoning_effort": "low" }),
                "direct K3.1 low tier must be top-level reasoning_effort without thinking ({model} @ {url})"
            );
        }
        for (provider, url, model) in [
            ("moonshot", "https://api.kimi.com/coding/v1", "k3.1-pro"),
            (
                "moonshot",
                "https://api.kimi.com/coding/v1",
                "k3.1-pro-highspeed",
            ),
            ("openai", "https://api.kimi.ai/coding/v1", "k3.1-pro"),
            (
                "moonshot",
                "https://api.kimi.ai/coding/v1",
                "k3.1-pro-highspeed",
            ),
        ] {
            let mut k31 = json!({});
            apply_review_thinking_controls(
                &mut k31,
                review_api(provider),
                ModelPreset::OpenaiCompatible,
                url,
                model,
            );
            assert_eq!(
                k31,
                json!({ "thinking": { "type": "enabled", "effort": "low" } }),
                "membership K3.1 low tier must be nested thinking.effort without reasoning_effort ({model} @ {url})"
            );
        }
        // Non-exact relays and bracket/cross spellings where foundation's K3.1
        // shapers do not run fall back to generic Moonshot low (thinking
        // enabled), matching engine low and never omitting to vendor max.
        for (provider, url, model) in [
            ("moonshot", "https://gateway.example/v1", "kimi-k3.1-pro"),
            (
                "moonshot",
                "https://api.moonshot.ai/v1",
                "kimi-k3.1-pro[1m]",
            ),
            ("moonshot", "https://api.kimi.com/coding/v1", "k3.1-pro[1m]"),
        ] {
            let mut k31 = json!({});
            apply_review_thinking_controls(
                &mut k31,
                review_api(provider),
                ModelPreset::OpenaiCompatible,
                url,
                model,
            );
            assert_eq!(
                k31,
                json!({ "thinking": { "type": "enabled" } }),
                "non-exact/bracket K3.1 fallback must match generic Moonshot low ({model} @ {url})"
            );
        }
        assert!(
            review_model_is_moonshot_k31(
                review_api("openai"),
                "https://api.kimi.ai/coding/v1",
                "k3.1-pro"
            ),
            "overseas Kimi Code alias must attach the K3.1 review contract"
        );
        assert!(
            review_model_is_moonshot_k31(
                review_api("openai"),
                "https://api.moonshot.ai",
                "kimi-k3.1-pro"
            ),
            "bare Moonshot authority must attach the K3.1 review contract"
        );
        for lookalike in [
            "https://api.kimi.ai.evil.example/coding/v1",
            "https://api.kimi.ai@evil.example/coding/v1",
            "https://evil.example/api.kimi.ai/coding/v1",
            "https://api.moonshot.ai.evil.example/v1",
        ] {
            assert!(
                !review_model_is_moonshot_k31(review_api("openai"), lookalike, "k3.1-pro"),
                "{lookalike} must not attach the K3.1 contract"
            );
        }
        let mut k31_unattached = json!({});
        apply_review_thinking_controls(
            &mut k31_unattached,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "kimi-k3.1-pro",
        );
        assert!(
            k31_unattached.as_object().expect("body object").is_empty(),
            "unattached Openai K3.1 on a non-official URL stays zero-field: {k31_unattached}"
        );

        // GLM forced-thinking（r3 审 M1 头条钉）：GLM preset 默认路由
        // （open.bigmodel.cn/api/paas/v4 × glm-5.3）必须带 reasoning_effort=low
        // ——漏发档位 = API 文档默认 max。
        let mut glm53 = json!({});
        apply_review_thinking_controls(
            &mut glm53,
            review_api("zai"),
            ModelPreset::Glm,
            "https://open.bigmodel.cn/api/paas/v4",
            ModelPreset::Glm.default_model(),
        );
        assert_eq!(
            glm53["thinking"],
            json!({ "type": "enabled", "clear_thinking": false }),
            "{glm53}"
        );
        assert_eq!(glm53["reasoning_effort"], json!("low"), "{glm53}");
        // GLM-5.3-Flash 同 forced-thinking 族；GLM-5.2 tiered 仅 toggle；
        // 精确路由 × 未知 GLM id fail-close 零字段。
        let mut glm53flash = json!({});
        apply_review_thinking_controls(
            &mut glm53flash,
            review_api("zai"),
            ModelPreset::OpenaiCompatible,
            "https://api.z.ai/api/paas/v4",
            "GLM-5.3-Flash",
        );
        assert_eq!(glm53flash["reasoning_effort"], json!("low"), "{glm53flash}");
        let mut glm52 = json!({});
        apply_review_thinking_controls(
            &mut glm52,
            review_api("zai"),
            ModelPreset::OpenaiCompatible,
            "https://open.bigmodel.cn/api/paas/v4",
            "GLM-5.2",
        );
        assert_eq!(
            glm52["thinking"],
            json!({ "type": "enabled", "clear_thinking": false }),
            "{glm52}"
        );
        assert!(
            glm52.get("reasoning_effort").is_none(),
            "GLM-5.2 low 档仅 generic toggle: {glm52}"
        );
        // r5 审 NIT：5-Turbo 同为 tiered（known 臂成员此前未钉，删成员突变全绿）。
        let mut glm5turbo = json!({});
        apply_review_thinking_controls(
            &mut glm5turbo,
            review_api("zai"),
            ModelPreset::OpenaiCompatible,
            "https://open.bigmodel.cn/api/paas/v4",
            "GLM-5-Turbo",
        );
        assert_eq!(
            glm5turbo["thinking"],
            json!({ "type": "enabled", "clear_thinking": false }),
            "{glm5turbo}"
        );
        assert!(
            glm5turbo.get("reasoning_effort").is_none(),
            "GLM-5-Turbo low 档仅 generic toggle: {glm5turbo}"
        );
        let mut glm_unknown = json!({});
        apply_review_thinking_controls(
            &mut glm_unknown,
            review_api("zai"),
            ModelPreset::OpenaiCompatible,
            "https://open.bigmodel.cn/api/paas/v4",
            "glm-5.4-preview",
        );
        assert!(
            glm_unknown.as_object().expect("body object").is_empty(),
            "精确路由未知 GLM id fail-close: {glm_unknown}"
        );

        // Modelstudio shaper 镜像（env-pin "modelstudio-token-plan" 经 parse 归一）：
        // hybrid → enable_thinking=true；thinking-only 名单 → 零字段；
        // deepseek-v4 → effort 折叠 high；非精确端点 fail-close。
        let ms_url = "https://dashscope.aliyuncs.com/compatible-mode/v1";
        let mut ms_hybrid = json!({});
        apply_review_thinking_controls(
            &mut ms_hybrid,
            review_api("modelstudio-token-plan"),
            ModelPreset::OpenaiCompatible,
            ms_url,
            "qwen3.6-flash",
        );
        assert_eq!(ms_hybrid["enable_thinking"], json!(true), "{ms_hybrid}");
        assert_eq!(
            ms_hybrid["preserve_thinking"],
            json!(true),
            "qwen3.6-flash 在 preserve 名单: {ms_hybrid}"
        );
        let mut ms_thinking_only = json!({});
        apply_review_thinking_controls(
            &mut ms_thinking_only,
            review_api("modelstudio-coding-plan"),
            ModelPreset::OpenaiCompatible,
            ms_url,
            "qwen3.8-max",
        );
        assert!(
            ms_thinking_only
                .as_object()
                .expect("body object")
                .is_empty(),
            "thinking-only 名单零字段: {ms_thinking_only}"
        );
        // r5 审 NIT：thinking-only ∩ preserve 名单交集（kimi-k2.7-code 同在两
        // 名单）——底座写 preserve 且无 enable/effort（thinking_only ||
        // thinking_enabled 恒 true，effort 臂被 thinking_only 短路）；qwen3.8-max
        // 不在 preserve 名单，盖不住「漏 preserve」突变。
        let mut ms_k27code = json!({});
        apply_review_thinking_controls(
            &mut ms_k27code,
            review_api("modelstudio-token-plan"),
            ModelPreset::OpenaiCompatible,
            ms_url,
            "kimi-k2.7-code",
        );
        assert_eq!(
            ms_k27code["preserve_thinking"],
            json!(true),
            "kimi-k2.7-code 在 preserve 名单: {ms_k27code}"
        );
        assert!(
            ms_k27code.get("enable_thinking").is_none(),
            "thinking-only 不发 enable: {ms_k27code}"
        );
        assert!(
            ms_k27code.get("reasoning_effort").is_none(),
            "thinking-only 不发 effort: {ms_k27code}"
        );
        let mut ms_effort = json!({});
        apply_review_thinking_controls(
            &mut ms_effort,
            review_api("modelstudio-token-plan"),
            ModelPreset::OpenaiCompatible,
            ms_url,
            "deepseek-v4",
        );
        assert_eq!(
            ms_effort["reasoning_effort"],
            json!("high"),
            "Model Studio low 折叠 high: {ms_effort}"
        );
        let mut ms_gateway = json!({});
        apply_review_thinking_controls(
            &mut ms_gateway,
            review_api("modelstudio-token-plan"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "qwen3.6-flash",
        );
        assert!(
            ms_gateway.as_object().expect("body object").is_empty(),
            "Modelstudio 非精确端点 fail-close: {ms_gateway}"
        );
        // r4 审 M1：*Anthropic 两个 kind 底座路由门不认（Messages 方言，
        // "never verified here"——路由层剥离后不回写），引擎线材恒零字段。
        // 审查同形 fail-close，不进名单臂（精确 Alibaba 端点 × hybrid 也零字段）。
        for kind in [
            "modelstudio-token-plan-anthropic",
            "modelstudio-coding-plan-anthropic",
        ] {
            let mut ms_anthropic = json!({});
            apply_review_thinking_controls(
                &mut ms_anthropic,
                review_api(kind),
                ModelPreset::OpenaiCompatible,
                ms_url,
                "qwen3.6-flash",
            );
            assert!(
                ms_anthropic.as_object().expect("body object").is_empty(),
                "{kind} 恒零字段（底座剥离不回写）: {ms_anthropic}"
            );
        }

        // 聚合商四 slug 全钉（r3 审 M6：此前只钉 openrouter，缩到单 slug 突变绿）
        // + 大小写变体（parse 归一）+ Inkling 例外。
        for slug in [
            "openrouter",
            "orcarouter",
            "novita",
            "together",
            "ORCAROUTER",
        ] {
            let mut agg = json!({});
            apply_review_thinking_controls(
                &mut agg,
                review_api(slug),
                ModelPreset::OpenaiCompatible,
                "https://gateway.example/v1",
                "deepseek/deepseek-chat-v4",
            );
            assert_eq!(agg["reasoning_effort"], json!("low"), "{slug}: {agg}");
            assert_eq!(
                agg["thinking"],
                json!({ "type": "enabled" }),
                "{slug}: {agg}"
            );
        }
        let mut inkling = json!({});
        apply_review_thinking_controls(
            &mut inkling,
            review_api("together"),
            ModelPreset::OpenaiCompatible,
            "https://api.together.xyz/v1",
            "thinkingmachines/inkling",
        );
        assert_eq!(inkling["reasoning_effort"], json!("low"), "{inkling}");
        // r4 审 m1：底座 `apply_inkling_reasoning_effort` 只对 Together 身份生效
        // （chat.rs `provider != ApiProvider::Together` 提前返回）——其他聚合
        // kind × inkling 走各自通用臂照发 effort+thinking，审查同形。
        for slug in ["openrouter", "orcarouter", "novita"] {
            let mut inkling_other = json!({});
            apply_review_thinking_controls(
                &mut inkling_other,
                review_api(slug),
                ModelPreset::OpenaiCompatible,
                "https://gateway.example/v1",
                "thinkingmachines/inkling",
            );
            assert_eq!(
                inkling_other["reasoning_effort"],
                json!("low"),
                "{slug} inkling: {inkling_other}"
            );
            assert_eq!(
                inkling_other["thinking"],
                json!({ "type": "enabled" }),
                "{slug} inkling 走通用臂: {inkling_other}"
            );
        }
        assert!(
            inkling.get("thinking").is_none(),
            "Inkling 不吃 Together 通用 thinking 扩展: {inkling}"
        );

        // huggingface（r3 审 M6 漏钉）+ canonical env-pin slug（r3 审 M3：
        // 规范拼写此前零命中）+ 大小写变体 + 不可解析兜底 Deepseek（引擎同尾）。
        let mut hf = json!({});
        apply_review_thinking_controls(
            &mut hf,
            review_api("huggingface"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "some-model",
        );
        assert_eq!(hf["reasoning_effort"], json!("low"), "{hf}");
        assert!(hf.get("thinking").is_none(), "{hf}");
        let mut nim = json!({});
        apply_review_thinking_controls(
            &mut nim,
            review_api("nvidia-nim"),
            ModelPreset::OpenaiCompatible,
            "https://integrate.api.nvidia.com/v1",
            "some-model",
        );
        assert_eq!(
            nim["chat_template_kwargs"],
            json!({ "thinking": true, "reasoning_effort": "high" }),
            "{nim}"
        );
        let mut ollama_cloud = json!({});
        apply_review_thinking_controls(
            &mut ollama_cloud,
            review_api("ollama-cloud"),
            ModelPreset::OpenaiCompatible,
            "https://ollama.com/v1",
            "some-model",
        );
        assert_eq!(
            ollama_cloud["reasoning_effort"],
            json!("low"),
            "ollama-cloud 规范 slug: {ollama_cloud}"
        );
        let mut deepseek_cn = json!({});
        apply_review_thinking_controls(
            &mut deepseek_cn,
            review_api("deepseek-cn"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "deepseek-v4-pro",
        );
        assert_eq!(
            deepseek_cn["reasoning_effort"],
            json!("low"),
            "{deepseek_cn}"
        );
        assert_eq!(
            deepseek_cn["thinking"],
            json!({ "type": "enabled" }),
            "{deepseek_cn}"
        );
        let mut sf_case = json!({});
        apply_review_thinking_controls(
            &mut sf_case,
            review_api("SiliconFlow-CN"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "some-model",
        );
        assert_eq!(
            sf_case["reasoning_effort"],
            json!("high"),
            "大小写归一 SiliconFlow-CN: {sf_case}"
        );
        let mut moonshot_case = json!({});
        apply_review_thinking_controls(
            &mut moonshot_case,
            review_api("MoonShot"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "kimi-k2.6",
        );
        assert_eq!(
            moonshot_case["thinking"],
            json!({ "type": "enabled" }),
            "大小写+别名归一 MoonShot: {moonshot_case}"
        );
        let mut unparseable = json!({});
        apply_review_thinking_controls(
            &mut unparseable,
            review_api("my-custom-relay"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "some-model",
        );
        assert_eq!(
            unparseable["reasoning_effort"],
            json!("low"),
            "不可解析 pin 兜底 Deepseek（引擎 api_provider 同尾）: {unparseable}"
        );
        assert_eq!(
            unparseable["thinking"],
            json!({ "type": "enabled" }),
            "{unparseable}"
        );

        // Meta muse-spark（r3 审新臂）+ Google thinking_level + 非精确负例。
        let mut muse = json!({});
        apply_review_thinking_controls(
            &mut muse,
            review_api("meta"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "muse-spark-1.3",
        );
        assert_eq!(muse["reasoning_effort"], json!("low"), "{muse}");
        // r5 审 NIT：精确拼写 muse-spark 同收档位（名单=精确 id + `-` 前缀族）。
        let mut muse_exact = json!({});
        apply_review_thinking_controls(
            &mut muse_exact,
            review_api("meta"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "muse-spark",
        );
        assert_eq!(muse_exact["reasoning_effort"], json!("low"), "{muse_exact}");
        let mut google = json!({});
        apply_review_thinking_controls(
            &mut google,
            review_api("google"),
            ModelPreset::OpenaiCompatible,
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "gemini-3.6-flash",
        );
        assert_eq!(
            google["google"]["thinking_config"]["thinking_level"],
            json!("low"),
            "{google}"
        );
        let mut google_gateway = json!({});
        apply_review_thinking_controls(
            &mut google_gateway,
            review_api("google"),
            ModelPreset::OpenaiCompatible,
            "https://gateway.example/v1",
            "gemini-3.6-flash",
        );
        assert!(
            google_gateway.as_object().expect("body object").is_empty(),
            "Google 非精确端点 fail-close: {google_gateway}"
        );

        // Direct control helper receives the canonical wire model: a raw
        // uncanonicalized alias must NOT be re-folded into adaptive.
        let mut m3_raw_alias = json!({});
        apply_review_thinking_controls(
            &mut m3_raw_alias,
            review_api("minimax"),
            ModelPreset::OpenaiCompatible,
            "https://api.minimax.io/v1",
            "minimax-m-3",
        );
        assert_eq!(m3_raw_alias["reasoning_split"], json!(true));
        assert!(m3_raw_alias.get("thinking").is_none(), "{m3_raw_alias}");
        let mut m3_canonical = json!({});
        apply_review_thinking_controls(
            &mut m3_canonical,
            review_api("minimax"),
            ModelPreset::OpenaiCompatible,
            "https://api.minimax.io/v1",
            "MiniMax-M3",
        );
        assert_eq!(m3_canonical["reasoning_split"], json!(true));
        assert_eq!(
            m3_canonical["thinking"],
            json!({ "type": "adaptive" }),
            "canonical MiniMax-M3 on exact route gets adaptive: {m3_canonical}"
        );

        // r6 审 m5：底座 google 路由门整 URL 小写（含 path）——大写 path 变体
        // （Gemini 文档偶见 `V1Beta` 手写）引擎算官方路由，审查必须同形；旧版
        // 误用 path 敏感轴时此形静默零字段劈线。
        let mut google_case_path = json!({});
        apply_review_thinking_controls(
            &mut google_case_path,
            review_api("google"),
            ModelPreset::OpenaiCompatible,
            "https://generativelanguage.googleapis.com/V1Beta/openai",
            "gemini-3.6-flash",
        );
        assert_eq!(
            google_case_path["google"]["thinking_config"]["thinking_level"],
            json!("low"),
            "Google 官方端点 path 大小写不敏感(底座整 URL 小写): {google_case_path}"
        );

        // r6 审 m6：默认/次要官方臂逐钉——zai coding-plan 默认端点
        // （DEFAULT_ZAI_BASE_URL=api.z.ai/api/coding/paas/v4）与 Model Studio
        // token-plan(.maas.aliyuncs.com)/coding-intl 宿主此前零覆盖，删臂全绿
        // = 默认 GLM coding-plan 路由丢 forced-thinking 档位（r3 审 M1 bug 类
        // 在默认路由复活）/官方 Alibaba 端点静默丢 controls。
        let mut zai_coding = json!({});
        apply_review_thinking_controls(
            &mut zai_coding,
            review_api("zai"),
            ModelPreset::OpenaiCompatible,
            "https://api.z.ai/api/coding/paas/v4",
            "GLM-5.3",
        );
        assert_eq!(
            zai_coding["thinking"],
            json!({ "type": "enabled", "clear_thinking": false }),
            "zai coding-plan 默认端点同官方臂 toggle: {zai_coding}"
        );
        assert_eq!(
            zai_coding["reasoning_effort"],
            json!("low"),
            "zai coding-plan 默认端点 forced-thinking 档位（漏发=文档默认 max）: {zai_coding}"
        );
        let mut ms_token_plan = json!({});
        apply_review_thinking_controls(
            &mut ms_token_plan,
            review_api("modelstudio-token-plan"),
            ModelPreset::OpenaiCompatible,
            "https://dashscope-preview.maas.aliyuncs.com/compatible-mode/v1",
            "kimi-k2.6",
        );
        assert_eq!(
            ms_token_plan["enable_thinking"],
            json!(true),
            "token-plan 宿主 hybrid 名单 enable_thinking: {ms_token_plan}"
        );
        assert_eq!(
            ms_token_plan["preserve_thinking"],
            json!(true),
            "token-plan 宿主 preserve 名单同钉: {ms_token_plan}"
        );
        let mut ms_coding_intl = json!({});
        apply_review_thinking_controls(
            &mut ms_coding_intl,
            review_api("modelstudio-coding-plan"),
            ModelPreset::OpenaiCompatible,
            "https://coding-intl.dashscope.aliyuncs.com/v1",
            "kimi-k2.6",
        );
        assert_eq!(
            ms_coding_intl["enable_thinking"],
            json!(true),
            "coding-intl 宿主 hybrid 名单 enable_thinking: {ms_coding_intl}"
        );
    }

    /// r6 审 NIT：臂成员逐钉——每个 preset/URL 成员用「仅该成员成立」的输入钉住
    /// （api 身份与其余 URL 成员都不命中，删该成员=输入落函数尾零字段=红）。
    /// GLM preset 成员不可行为钉：官方 z.ai 端点必含 z.ai/bigmodel.cn URL 成员、
    /// relay 端点必 fail-close 零字段，两态都与函数尾零字段同形——不设假钉
    /// （r6 审已记载，成员保留作意图标注）。
    #[test]
    fn review_thinking_controls_arm_member_pins() {
        // LocalVllm preset 成员：Openai 身份 × relay URL × always-thinking 型号
        // （qwen36_35b_256k 非 NoControl 名单）。
        let mut local = json!({});
        apply_review_thinking_controls(
            &mut local,
            review_api("openai"),
            ModelPreset::LocalVllm,
            "https://relay.example/v1",
            "qwen36_35b_256k",
        );
        assert_eq!(
            local["chat_template_kwargs"],
            json!({ "enable_thinking": true }),
            "LocalVllm preset 成员独立成立（本地线材 chat_template_kwargs）: {local}"
        );
        assert_eq!(local["reasoning_effort"], json!("low"), "{local}");
        // Deepseek preset 成员。
        let mut deepseek = json!({});
        apply_review_thinking_controls(
            &mut deepseek,
            review_api("openai"),
            ModelPreset::Deepseek,
            "https://relay.example/v1",
            "deepseek-reasoner",
        );
        assert_eq!(deepseek["reasoning_effort"], json!("low"), "{deepseek}");
        assert_eq!(
            deepseek["thinking"],
            json!({ "type": "enabled" }),
            "{deepseek}"
        );
        // Kimi preset 成员（非 K3/K3.1 拼写、relay URL → 通用 enabled）。
        let mut kimi = json!({});
        apply_review_thinking_controls(
            &mut kimi,
            review_api("openai"),
            ModelPreset::Kimi,
            "https://relay.example/v1",
            "kimi-k2.6",
        );
        assert_eq!(kimi["thinking"], json!({ "type": "enabled" }), "{kimi}");
        // Doubao preset 成员。
        let mut doubao = json!({});
        apply_review_thinking_controls(
            &mut doubao,
            review_api("openai"),
            ModelPreset::Doubao,
            "https://relay.example/v1",
            "doubao-seed-1.6",
        );
        assert_eq!(doubao["reasoning_effort"], json!("high"), "{doubao}");
        assert_eq!(doubao["thinking"], json!({ "type": "enabled" }), "{doubao}");
        // Mimo preset 成员。
        let mut mimo = json!({});
        apply_review_thinking_controls(
            &mut mimo,
            review_api("openai"),
            ModelPreset::Mimo,
            "https://relay.example/v1",
            "mimo-v2.5-pro",
        );
        assert_eq!(mimo["thinking"], json!({ "type": "enabled" }), "{mimo}");
        // Minimax preset 成员（审查线 split 全线保留；adaptive 只钉 Minimax 身份）。
        let mut minimax = json!({});
        apply_review_thinking_controls(
            &mut minimax,
            review_api("openai"),
            ModelPreset::Minimax,
            "https://relay.example/v1",
            "MiniMax-M3",
        );
        assert_eq!(minimax["reasoning_split"], json!(true), "{minimax}");
        assert!(
            minimax.get("thinking").is_none(),
            "adaptive 只钉 Minimax 身份（preset 成员仅 split）: {minimax}"
        );
        // URL 成员：api 身份与 preset 都不命中，仅 URL 嗅探成立（已记载拓宽）。
        let mut zai_url = json!({});
        apply_review_thinking_controls(
            &mut zai_url,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.z.ai/api/paas/v4",
            "GLM-5.3",
        );
        assert_eq!(
            zai_url["thinking"],
            json!({ "type": "enabled", "clear_thinking": false }),
            "z.ai URL 成员（路由方言跟端点走）: {zai_url}"
        );
        assert_eq!(zai_url["reasoning_effort"], json!("low"), "{zai_url}");
        let mut mimo_url = json!({});
        apply_review_thinking_controls(
            &mut mimo_url,
            review_api("openai"),
            ModelPreset::OpenaiCompatible,
            "https://api.xiaomimimo.com/v1",
            "mimo-v2.5-pro",
        );
        assert_eq!(
            mimo_url["thinking"],
            json!({ "type": "enabled" }),
            "xiaomimimo.com URL 成员: {mimo_url}"
        );
    }

    #[test]
    fn review_request_body_mirrors_engine_wire_no_temperature() {
        let body = review_request_body("k3", "sys prompt", "user content", 8192, "max_tokens");
        assert!(
            body.get("temperature").is_none(),
            "aux review body must mirror the engine wire (no temperature): a \
             hard-coded 0 400s on sampling-pinned gateways — Kimi Coding Plan \
             live 2026-09-30: only 1 is allowed for this model"
        );
        assert_eq!(body["model"], "k3");
        assert_eq!(
            body["max_tokens"],
            json!(8192),
            "预算透传 max_tokens 参数(主对话同款算法值,由 \
             main_wire_max_output_tokens 计算),不得在 builder 内硬编码"
        );
        assert!(
            body.get("max_completion_tokens").is_none(),
            "换名集合之外的路由必须仍发 max_tokens(Kimi Code 会员端点 \
             2026-09-30 实测线材): {body}"
        );
        assert_eq!(body["stream"], false);
        assert_eq!(body["response_format"]["type"], "json_object");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], "sys prompt");
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["messages"][1]["content"], "user content");

        // 换名集合路由：字段名换为 max_completion_tokens 且不再发 max_tokens
        // (引擎 apply_provider_token_limit 同款移除语义)。
        let swapped = review_request_body(
            "kimi-k3",
            "sys prompt",
            "user content",
            8192,
            "max_completion_tokens",
        );
        assert_eq!(swapped["max_completion_tokens"], json!(8192), "{swapped}");
        assert!(
            swapped.get("max_tokens").is_none(),
            "换名路由不得同时携带旧字段名: {swapped}"
        );
    }

    /// Pins the engine's token-limit field swap (`apply_provider_token_limit`
    /// four classes: XiaomiMimo / OpenAI reasoning family / exact MiniMax-M3
    /// route / direct Moonshot supported roster
    /// `is_exact_direct_moonshot_supported_route` — kimi-k3, kimi-k2.6,
    /// kimi-k2.7-code, kimi-k2.7-code-highspeed, kimi-k3.1-pro,
    /// kimi-k3.1-pro-highspeed). Kimi Code membership
    /// (`api.kimi.com|ai/coding/v1`) explicitly does **not** swap — live wire on
    /// 2026-09-30 uses `max_tokens`.
    #[test]
    fn review_max_tokens_field_mirrors_engine_swap() {
        assert_eq!(
            review_max_tokens_field(
                review_api("moonshot"),
                "https://api.moonshot.cn/v1",
                "kimi-k3"
            ),
            "max_completion_tokens"
        );
        assert_eq!(
            review_max_tokens_field(
                review_api("moonshot"),
                "https://api.moonshot.ai/",
                "kimi-k3"
            ),
            "max_completion_tokens",
            "bare official Moonshot authority behaves as the /v1 direct platform route"
        );
        // Full direct Moonshot roster (engine is_exact_direct_moonshot_supported_route):
        // all six ids swap on both /v1 and bare official authorities, for both hosts.
        for model in [
            "kimi-k3",
            "kimi-k2.6",
            "kimi-k2.7-code",
            "kimi-k2.7-code-highspeed",
            "kimi-k3.1-pro",
            "kimi-k3.1-pro-highspeed",
            "KIMI-K2.6",
        ] {
            for base in [
                "https://api.moonshot.ai/v1",
                "https://api.moonshot.cn/v1",
                "https://api.moonshot.ai",
                "https://api.moonshot.cn/",
                "https://api.moonshot.ai//",
            ] {
                assert_eq!(
                    review_max_tokens_field(review_api("moonshot"), base, model),
                    "max_completion_tokens",
                    "{model} @ {base} is in the direct Moonshot supported roster"
                );
            }
        }
        for model in [
            "kimi-k2.5",
            "kimi-k2.7",
            "kimi-k3.1-pro[1m]",
            "kimi-for-coding",
            "kimi-for-coding-highspeed",
        ] {
            assert_eq!(
                review_max_tokens_field(
                    review_api("moonshot"),
                    "https://api.moonshot.ai/v1",
                    model
                ),
                "max_tokens",
                "{model} is outside the direct Moonshot supported roster"
            );
        }
        // Membership route keeps max_tokens for every model, including ids that
        // swap on the direct platform.
        for model in ["k3", "k3-256k", "kimi-k2.6", "kimi-k3.1-pro"] {
            for base in [
                "https://api.kimi.com/coding/v1",
                "https://api.kimi.ai/coding/v1",
            ] {
                assert_eq!(
                    review_max_tokens_field(review_api("moonshot"), base, model),
                    "max_tokens",
                    "Kimi Code membership route must keep max_tokens ({model} @ {base})"
                );
            }
        }
        assert_eq!(
            review_max_tokens_field(
                review_api("moonshot"),
                "https://api.kimi.com/coding/v1",
                "k3"
            ),
            "max_tokens",
            "Kimi Code membership keeps max_tokens (live-probed wire)"
        );
        assert_eq!(
            review_max_tokens_field(
                review_api("openai"),
                "https://api.openai.com/v1",
                "gpt-5.6-terra"
            ),
            "max_completion_tokens"
        );
        assert_eq!(
            review_max_tokens_field(review_api("openai"), "https://api.openai.com/v1", "gpt-4o"),
            "max_tokens"
        );
        assert_eq!(
            review_max_tokens_field(
                review_api("xiaomi-mimo"),
                "https://api.xiaomimimo.com/v1",
                "mimo-pro"
            ),
            "max_completion_tokens"
        );
        assert_eq!(
            review_max_tokens_field(
                review_api("minimax"),
                "https://api.minimaxi.com/v1",
                "MiniMax-M3"
            ),
            "max_completion_tokens"
        );
        assert_eq!(
            review_max_tokens_field(
                review_api("minimax"),
                "https://gateway.example/v1",
                "MiniMax-M3"
            ),
            "max_tokens",
            "MiniMax swap only applies on exact first-party routes"
        );
        // r3 review M7: the engine classifies identity via ApiProvider::parse
        // (case-insensitive plus alias table), so `kimi`/`MOONSHOT` spellings swap.
        assert_eq!(
            review_max_tokens_field(review_api("kimi"), "https://api.moonshot.ai/v1", "kimi-k3"),
            "max_completion_tokens",
            "`kimi` is a registered alias of Moonshot kind, so swap keys off kind"
        );
        assert_eq!(
            review_max_tokens_field(
                review_api("MOONSHOT"),
                "https://api.moonshot.cn/v1",
                "kimi-k3"
            ),
            "max_completion_tokens",
            "case-normalized Moonshot identity swaps"
        );
        assert_eq!(
            review_max_tokens_field(
                review_api("moonshotai"),
                "https://api.moonshot.cn/v1",
                "kimi-k3"
            ),
            "max_completion_tokens",
            "alias-normalized Moonshot identity swaps"
        );
        // Direct review_max_tokens_field input is the already-canonicalized wire
        // model: canonical MiniMax-M3 matches case-insensitively, raw aliases and
        // non-M3 ids do not (alias convergence is canonical_wire_model_for_review's
        // job and is pinned through the full pipeline below).
        for model in ["MiniMax-M3", "minimax-m3", "MINIMAX-M3"] {
            assert_eq!(
                review_max_tokens_field(review_api("minimax"), "https://api.minimax.io/v1", model),
                "max_completion_tokens",
                "canonical MiniMax-M3 spelling swaps case-insensitively: {model}"
            );
        }
        for model in ["minimax-m-3", "MINIMAX_M_3", "minimax", "MiniMax-M2.7"] {
            assert_eq!(
                review_max_tokens_field(review_api("minimax"), "https://api.minimax.io/v1", model),
                "max_tokens",
                "uncanonicalized alias or non-M3 id does not swap here: {model}"
            );
        }
        // Route boundary negatives for Moonshot swap: http downgrade, explicit
        // ports (including default :443), query, fragment, uppercase /V1 path, and
        // lookalike hosts are not exact Moonshot platform routes.
        for base in [
            "http://api.moonshot.cn/v1",
            "http://api.moonshot.ai/v1",
            "https://api.moonshot.cn:8443/v1",
            "https://api.moonshot.ai:443/v1",
            "https://api.moonshot.ai:443",
            "https://api.moonshot.ai/v1?foo=1",
            "https://api.moonshot.ai?foo=1",
            "https://api.moonshot.ai/v1#frag",
            "https://api.moonshot.ai/V1",
            "https://api.moonshot.ai/V1/",
            "https://api.moonshot.ai.evil.example/v1",
            "https://api.moonshot.cn.evil.example/v1",
            "https://api.moonshot.ai@evil.example/v1",
            "https://user@api.moonshot.ai/v1",
            "https://evil.example/api.moonshot.ai/v1",
        ] {
            assert_eq!(
                review_max_tokens_field(review_api("moonshot"), base, "kimi-k3"),
                "max_tokens",
                "{base} is not an exact Moonshot platform route, must keep max_tokens"
            );
        }
    }

    #[test]
    fn review_max_tokens_field_minimax_matches_canonical_wire_pipeline() {
        let api = review_api("minimax");
        for (base, raw_model, expected_wire, expected_field) in [
            // api.minimaxi.com/v1 is a custom model namespace in the foundation
            // (`provider_base_url_is_official` only lists default
            // https://api.minimax.io/v1), so aliases stay raw on the wire and raw
            // "minimax-m-3" does NOT swap to max_completion_tokens — matching
            // engine apply_provider_token_limit on the identical URL and body model.
            (
                "https://api.minimaxi.com/v1",
                "minimax-m-3",
                "minimax-m-3",
                "max_tokens",
            ),
            (
                "https://api.minimaxi.com/v1",
                "MiniMax-M3",
                "MiniMax-M3",
                "max_completion_tokens",
            ),
            (
                "https://api.minimaxi.com/v1",
                "minimax",
                "minimax",
                "max_tokens",
            ),
            // Default official namespace canonicalizes known aliases first.
            (
                "https://api.minimax.io/v1",
                "minimax-m-3",
                "MiniMax-M3",
                "max_completion_tokens",
            ),
            (
                "https://api.minimax.io/v1",
                "MINIMAX_M_3",
                "MiniMax-M3",
                "max_completion_tokens",
            ),
            // Bare official MiniMax authorities are in is_exact_minimax_chat_route
            // (route gate true), but are a custom model namespace compared with
            // default /v1, so raw aliases stay raw; exact MiniMax-M3 still swaps.
            (
                "https://api.minimax.io",
                "minimax-m-3",
                "minimax-m-3",
                "max_tokens",
            ),
            (
                "https://api.minimax.io",
                "MiniMax-M3",
                "MiniMax-M3",
                "max_completion_tokens",
            ),
            (
                "https://api.minimaxi.com",
                "minimax-m-3",
                "minimax-m-3",
                "max_tokens",
            ),
            (
                "https://api.minimaxi.com",
                "MiniMax-M3",
                "MiniMax-M3",
                "max_completion_tokens",
            ),
        ] {
            let wire_model = canonical_wire_model_for_review(api, base, raw_model);
            assert_eq!(
                wire_model, expected_wire,
                "canonical wire model mismatch for {raw_model} @ {base}"
            );
            assert_eq!(
                review_max_tokens_field(api, base, &wire_model),
                expected_field,
                "token field mismatch for wire {wire_model} @ {base}"
            );
        }

        for bare in ["https://api.minimax.io", "https://api.minimaxi.com"] {
            assert!(
                codewhale_config::provider::is_exact_minimax_chat_route(
                    codewhale_config::ProviderKind::Minimax,
                    bare,
                ),
                "foundation chat route gate includes bare MiniMax authorities: {bare}"
            );
            assert!(
                codewhale_config::provider_preserves_custom_base_url_model(
                    codewhale_config::ProviderKind::Minimax,
                    bare,
                ),
                "foundation custom-model gate preserves bare-authority model namespace: {bare}"
            );
        }

        // Differential cross-check against foundation route gate + exact M3 gate
        // over host x path-shape x spelling combinations.
        for base in [
            "https://api.minimax.io/v1",
            "https://api.minimaxi.com/v1",
            "https://api.minimax.io",
            "https://api.minimaxi.com",
        ] {
            for raw_model in [
                "MiniMax-M3",
                "minimax-m3",
                "MINIMAX-M3",
                "minimax-m-3",
                "minimax",
                "MiniMax-M2.7",
            ] {
                let wire_model = canonical_wire_model_for_review(api, base, raw_model);
                let expected = if codewhale_config::provider::is_exact_minimax_chat_route(
                    codewhale_config::ProviderKind::Minimax,
                    base,
                ) && wire_model.trim().eq_ignore_ascii_case("MiniMax-M3")
                {
                    "max_completion_tokens"
                } else {
                    "max_tokens"
                };
                assert_eq!(
                    review_max_tokens_field(api, base, &wire_model),
                    expected,
                    "pipeline mismatch for {raw_model} -> {wire_model} @ {base}"
                );
            }
        }

        // Exact MiniMax route gate negatives even with canonical MiniMax-M3.
        for base in [
            "https://api.minimax.io:443/v1",
            "https://api.minimax.io:443",
            "http://api.minimax.io/v1",
            "http://api.minimaxi.com/v1",
            "https://api.minimax.io/v1?foo=1",
            "https://api.minimax.io/v1#frag",
            "https://api.minimax.io/V1",
            "https://api.minimax.io.evil.example/v1",
            "https://evil.example/api.minimax.io/v1",
        ] {
            let wire_model = canonical_wire_model_for_review(api, base, "MiniMax-M3");
            assert_eq!(
                review_max_tokens_field(api, base, &wire_model),
                "max_tokens",
                "{base} is outside is_exact_minimax_chat_route"
            );
        }
    }

    #[test]
    fn review_minimax_bare_and_alias_wire_and_url_parity() {
        let api = review_api("minimax");
        let preset = ModelPreset::Minimax;
        let build = |base: &str, raw_model: &str| {
            let wire_model = canonical_wire_model_for_review(api, base, raw_model);
            let field = review_max_tokens_field(api, base, &wire_model);
            let mut body = review_request_body(&wire_model, "sys", "user", 1024, field);
            apply_review_thinking_controls(&mut body, api, preset, base, &wire_model);
            (
                crate::core::model_endpoint::chat_completions_url(base),
                body,
            )
        };

        for (base, expected_url) in [
            (
                "https://api.minimax.io",
                "https://api.minimax.io/v1/chat/completions",
            ),
            (
                "https://api.minimax.io/",
                "https://api.minimax.io/v1/chat/completions",
            ),
            (
                "https://api.minimaxi.com",
                "https://api.minimaxi.com/v1/chat/completions",
            ),
        ] {
            let (url, body) = build(base, "MiniMax-M3");
            assert_eq!(url, expected_url, "{base} review chat URL");
            assert!(body.get("max_tokens").is_none(), "{base}: {body}");
            assert_eq!(body["max_completion_tokens"], json!(1024), "{base}: {body}");
            assert_eq!(
                body["thinking"],
                json!({ "type": "adaptive" }),
                "{base}: {body}"
            );
            assert_eq!(body["reasoning_split"], json!(true));
        }

        for raw_alias in ["minimax-m-3", "minimax", "MINIMAX_M_3"] {
            let (url, body) = build("https://api.minimaxi.com/v1", raw_alias);
            assert_eq!(url, "https://api.minimaxi.com/v1/chat/completions");
            assert_eq!(
                body["model"],
                json!(raw_alias),
                "{raw_alias} stays raw on custom model namespace"
            );
            assert_eq!(body["max_tokens"], json!(1024), "{raw_alias}: {body}");
            assert!(
                body.get("max_completion_tokens").is_none(),
                "{raw_alias}: {body}"
            );
            assert!(
                body.get("thinking").is_none(),
                "raw alias must not get adaptive thinking: {body}"
            );
            assert_eq!(body["reasoning_split"], json!(true));
        }

        let (_, body) = build("https://api.minimaxi.com/v1", "MiniMax-M3");
        assert_eq!(body["max_completion_tokens"], json!(1024), "{body}");
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["thinking"], json!({ "type": "adaptive" }));

        let (_, body) = build("https://api.minimax.io/v1", "minimax-m-3");
        assert_eq!(body["model"], json!("MiniMax-M3"));
        assert_eq!(body["max_completion_tokens"], json!(1024));
        assert_eq!(body["thinking"], json!({ "type": "adaptive" }));

        for base in [
            "https://api.minimax.io:443",
            "http://api.minimax.io",
            "https://api.minimax.io?foo=1",
            "https://user@api.minimax.io",
        ] {
            let (url, body) = build(base, "MiniMax-M3");
            assert_eq!(url, crate::core::model_endpoint::chat_completions_url(base));
            assert!(
                body.get("max_completion_tokens").is_none(),
                "{base}: {body}"
            );
            assert_eq!(body["max_tokens"], json!(1024), "{base}: {body}");
            assert!(body.get("thinking").is_none(), "{base}: {body}");
            assert_eq!(body["reasoning_split"], json!(true));
        }
        let (url, _) = build("https://api.minimax.io:443", "MiniMax-M3");
        assert_eq!(url, "https://api.minimax.io:443/chat/completions");
    }

    #[test]
    fn review_thinking_controls_reject_non_kimi_vendor_host_lookalikes() {
        for (lookalikes, positives) in [
            (
                vec![
                    "https://api.deepseek.com.evil.example/v1",
                    "https://evil.example/api.deepseek.com/v1",
                    "https://api.deepseek.com@evil.example/v1",
                ],
                vec!["https://api.deepseek.com/v1"],
            ),
            (
                vec![
                    "https://ark.volces.com.evil.example/api/v3",
                    "https://evil.example/volces.com/api/v3",
                    "https://my-volcengine-proxy.local/api/v3",
                    "https://my-volcengine-proxy.local/volcengine.com",
                ],
                vec![
                    "https://ark.volces.com/api/v3",
                    "https://ark.cn-volces.com/api/v3",
                    "https://ark.volcengine.com/api/v3",
                    "https://ark.volcengine.cn/api/v3",
                ],
            ),
            (
                vec![
                    "https://open.bigmodel.cn.evil.example/api/paas/v4",
                    "https://api.z.ai.evil.example/api/paas/v4",
                    "https://evil.example/bigmodel.cn/api/paas/v4",
                ],
                vec![],
            ),
            (
                vec![
                    "https://api.xiaomimimo.com.evil.example/v1",
                    "https://evil.example/xiaomimimo.com/v1",
                ],
                vec!["https://api.xiaomimimo.com/v1"],
            ),
            (
                vec![
                    "https://api.minimaxi.com.evil.example/v1",
                    "https://api.minimax.chat.evil.example/v1",
                    "https://evil.example/minimaxi.com/v1",
                ],
                vec!["https://api.minimaxi.com/v1"],
            ),
        ] {
            for base in positives {
                let mut body = json!({});
                apply_review_thinking_controls(
                    &mut body,
                    review_api("openai"),
                    ModelPreset::OpenaiCompatible,
                    base,
                    "test-model",
                );
                assert!(
                    !body.as_object().expect("body object").is_empty(),
                    "positive vendor route {base} must write thinking controls"
                );
            }
            for base in lookalikes {
                let mut body = json!({});
                apply_review_thinking_controls(
                    &mut body,
                    review_api("openai"),
                    ModelPreset::OpenaiCompatible,
                    base,
                    "test-model",
                );
                assert!(
                    body.as_object().expect("body object").is_empty(),
                    "lookalike URL {base} must not inherit vendor URL sniff controls: {body}"
                );
            }
        }
    }

    /// Pin the call site, not just the builder: the builder pin above goes
    /// red when `review_request_body` itself changes, but a re-inlined body
    /// inside `model_review` would bypass it silently. The request region
    /// must build through the shared builder and must not carry a sampling
    /// parameter (the Kimi Coding Plan gateway rejects client temperature).
    #[test]
    fn model_review_call_site_builds_body_through_builder() {
        let source = include_str!("mod.rs");
        let start = source
            .find("async fn model_review")
            .expect("model_review definition present");
        let region = &source[start
            ..source[start..]
                .find("fn review_request_body")
                .expect("review_request_body definition present")
                + start];
        assert!(
            region.contains("review_request_body("),
            "model_review must build its one-shot body via review_request_body"
        );
        assert!(
            region.contains("main_wire_max_output_tokens("),
            "the review max_tokens must come from the bridge's main-wire budget \
             (the same algorithm as the main conversation); re-inlining a \
             constant here drifts from the engine — the old hard-coded 1600 \
             was consumed entirely by k3 reasoning tokens (2026-11-06)"
        );
        assert!(
            !region.contains("\"temperature\""),
            "the review request region must not re-inline a temperature field"
        );
        // r3 审 M5：上面的 pin 只护 builder 与预算来源；两条引擎对齐接线本身
        // （思考控制 + 换名判定）此前可被整体删除而全测试保持绿（突变实证）。
        // 一行 contains 断言把删除变成红。
        assert!(
            region.contains("apply_review_thinking_controls("),
            "model_review must layer the never-off thinking controls on the \
             one-shot body; deleting the call silently reverts to \
             thinking-off/zero-controls while every unit pin stays green"
        );
        assert!(
            region.contains("review_max_tokens_field("),
            "model_review must decide the token-limit field via \
             review_max_tokens_field (the engine's max_completion_tokens \
             swap); a literal here silently mismatches the swapped routes"
        );
        assert!(
            region.contains("chat_completions_url("),
            "model_review must build its chat/completions URL via \
             chat_completions_url so bare official Moonshot authorities dial \
             the /v1 endpoint instead of 404ing"
        );
        assert!(
            region.contains("post_anthropic_messages("),
            "preset Anthropic must keep riding the native Messages branch \
             (dropping the early return would send an OpenAI chat wire with \
             thinking fields to Anthropic endpoints)"
        );
        // r6 审 m1：六处接线里唯一漏钉的一处（r3-M5 同类，突变实证：删调用行
        // 全测试绿——canonical 单测只测函数本身，管不到接线）。
        assert!(
            region.contains("canonical_wire_model_for_review("),
            "model_review must send the engine-canonical wire model — \
             official family endpoints reject hand-written aliases with \
             model_not_found; deleting the call silently reverts to the raw \
             stored name while the map unit test stays green"
        );
        // r6 审 m3：Anthropic stop_reason=max_tokens → length 诊断的映射钉。
        assert!(
            region.contains("stop_reason"),
            "the Anthropic branch must map stop_reason=max_tokens into the \
             finish_reason=length diagnostic; deleting the mapping leaves \
             Anthropic truncation failures undiagnosed (the budget context \
             is what points the debugging at the route, not at the prompt)"
        );
        assert!(
            region.contains(".timeout(DEFAULT_TIMEOUT)"),
            "the review client must keep the compile-time-pinned timeout; \
             dropping the builder timeout leaves the const assert green \
             while the request runs unbounded"
        );
        // r4 审 m4：上面的 contains 钉挡不住**旁路**——region 内追加
        // request 级 `.timeout(Duration::from_secs(30))` 会静默压过 client 的
        // 180s（reqwest request timeout 优先），builder 后改写
        // `body["max_tokens"]` 也满足全部 contains 钉。两条负向断言把旁路变红。
        assert_eq!(
            region.matches(".timeout(").count(),
            1,
            "the request region must carry exactly one timeout — the pinned \
             builder timeout; a second request-level .timeout() silently \
             overrides it (reqwest request timeout wins over client timeout) \
             and a silent revert would pass every contains pin"
        );
        assert!(
            !region.contains("from_secs("),
            "no raw Duration::from_secs in the request region — an inline \
             request-level timeout would silently override the pinned \
             DEFAULT_TIMEOUT"
        );
        assert!(
            !region.contains("1600"),
            "the retired hard-coded token cap must not reappear inside the \
             request region — a post-build body[\"max_tokens\"] override \
             would satisfy every contains pin while silently shrinking the \
             engine-parity budget"
        );
    }

    /// r6 审 m2：悟镜头 verdict=None（summon 走真 HTTP 无法单测）——源钉把
    /// 删行变红。summon 的旧行注引 ledger_skips_coverage_entry_for_relist 作
    /// 出处，但该钉护的是 ledger 过滤半边、不执行本行（r3-M5/M2 突变同类：
    /// 修好的行没有自己的钉）。
    #[test]
    fn summon_coverage_forces_verdict_none() {
        let source = include_str!("mod.rs");
        let start = source
            .find("async fn summon")
            .expect("summon definition present");
        let region = &source[start
            ..source[start..]
                .find("fn latest_artifact_file")
                .expect("latest_artifact_file definition present")
                + start];
        assert!(
            region.contains("review.verdict = None;"),
            "the coverage lens must force verdict=None at the summon layer: \
             a stray model verdict rides the ledger latest filter (it accepts \
             non-null verdicts) and re-opens the coverage-as-latest gate bug; \
             apply_guard passes raw verdict through unchanged"
        );
        assert!(
            region.contains("review.issues = Vec::new();"),
            "the coverage lens must also clamp stray model issues to empty at \
             the summon layer: the latest filter and the reconcile content scan \
             both accept non-empty issues, so a stray 悟 issues array would win \
             max-seq and feed the next 品 reconcile (r9 review m1); apply_guard \
             passes raw issues through unchanged"
        );
    }

    /// 审阅 P2/P3 @63cb3cb2b 跟进：summon 的 unread 置位与拒读 trace 兜底
    /// （summon 走真 HTTP 无法单测，源钉把删行变红——与悟镜头同一纪律）。
    /// artifact_unread 置位行驱动 `ledger_from_entries` 的两个过滤器（行为
    /// 半边由 ledger_skips_unread_entries_so_a_readable_revision_relists 行
    /// 为钉护）；trace 兜底防拒读轮落到肯定式「看过了，没问题」。
    #[test]
    fn summon_marks_unread_results_and_falls_back_to_an_unread_trace() {
        let source = include_str!("mod.rs");
        let start = source
            .find("async fn summon")
            .expect("summon definition present");
        let region = &source[start
            ..source[start..]
                .find("fn latest_artifact_file")
                .expect("latest_artifact_file definition present")
                + start];
        assert!(
            region.contains("review.artifact_unread = true;"),
            "summon must mark a known-refused result unread so the ledger \
             latest/standing filters skip it (ledger_skips_unread_entries_* \
             pins the filter half; deleting the set-line re-opens the \
             poisoned-latest relist bug)"
        );
        assert!(
            region.contains("default_trace_unread(bridge.locale_tag())"),
            "a blank trace on a refused round must fall back to the \
             unread-aware wording, not the affirmative clean fallback"
        );
    }

    /// r9 审 m8 + limits audit rebase successor: the artifact read's hard
    /// bound — the read side is Take-limited (it closes the stat→read TOCTOU
    /// window; the metadata pre-check restored by the L20 review sits ahead of
    /// it and is covered by a behavioural test, since a >50 MiB fixture is
    /// cheap there via a sparse file). The call site keeps a source pin
    /// (deleting the Take = red).
    #[test]
    fn latest_artifact_file_take_limited_read_stays_wired() {
        // 只扫生产区（tests module 之前）——self-反引：include_str 全文含本测试
        // 自身的 needle 文本，删调用点也恒绿（r9 突变复核抓出）；也不能锚
        // #[cfg(test)] 首现（生产区 182 行有 cfg 辅助项）。
        let source = include_str!("mod.rs");
        let prod_end = source.find("mod tests {").expect("tests module present");
        assert!(
            source[..prod_end].contains("file.take(hard_cap + 1)"),
            "the hard read cap must be wired into latest_artifact_file's \
             Take-limited read; deleting it re-opens the unbounded read \
             (r9 review m8, ported to the Take-limited successor)"
        );
    }

    /// REVIEW round-3: the oversize refusal's zero-read property is a
    /// structural claim — the metadata pre-check must run BEFORE `File::open`,
    /// otherwise an already-oversize artifact costs a cap-sized read before
    /// the refusal (the exact L20 regression the gate exists to prevent).
    /// std::fs cannot be intercepted behaviorally (a read-then-refuse mutant
    /// is invisible to the outcome pins), so the ordering is pinned in
    /// source: moving the read ahead of the pre-check = red.
    #[test]
    fn artifact_size_precheck_precedes_the_read() {
        // 只扫 `fn latest_artifact_file` 起的生产区片段——`artifact_size_check`
        // 的定义体与其它 `File::open` 调用都在它之前，全文扫描会锚错对象。
        let source = include_str!("mod.rs");
        let prod_end = source.find("mod tests {").expect("tests module present");
        let region = &source[..prod_end];
        let fn_start = region
            .find("fn latest_artifact_file")
            .expect("latest_artifact_file definition present");
        let body = &region[fn_start..];
        let check_at = body
            .find("artifact_size_check(&abs")
            .expect("pre-check call site present");
        let open_at = body
            .find("std::fs::File::open(&abs)")
            .expect("Take-limited read site present");
        assert!(
            check_at < open_at,
            "the metadata pre-check must sit ahead of File::open in \
             latest_artifact_file; reading first re-opens the cap-sized \
             allocation for an already-oversize artifact (L20)"
        );
    }

    /// REVIEW round-4: the compile pin is itself a fixed line of this module
    /// and had no own witness — deleting the `const _: () = assert!(...)`
    /// kept the whole suite green (修好的行没有自己的钉). The needle is the
    /// full expression, so loosening the budget constant, dropping a lane
    /// cap from the sum, or removing the assert entirely all go red; the
    /// production-region truncation keeps the test's own needle literal from
    /// self-matching.
    #[test]
    fn the_feed_budget_compile_pin_stays_wired() {
        let source = include_str!("mod.rs");
        let prod_end = source.find("mod tests {").expect("tests module present");
        assert!(
            source[..prod_end]
                .contains("(FULL_FEED_CHAR_LIMIT + ARTIFACT_CHAR_LIMIT) * 10 / 17 < 256_000"),
            "the additive worst case must stay compile-pinned inside the 256k \
             budget; deleting or loosening the const assert re-opens the \
             silent over-budget composition"
        );
    }

    /// r17 审：召唤 lane 的账目 sidecar 读取必须有界（`pinvou_reviews.json`
    /// 每 settle 增一条、前端写入侧不裁剪——本模块最后一个无界读）。钉在
    /// 生产区的硬化读取调用上（删调用=红），与上一钉同一形态。
    #[test]
    fn prior_ledger_read_stays_capped() {
        let source = include_str!("mod.rs");
        let prod_end = source.find("mod tests {").expect("tests module present");
        assert!(
            source[..prod_end].contains("read_private_data_file_bytes(path)"),
            "read_prior_ledger must go through the hardened capped read; \
             reverting it to an unbounded read_to_string re-opens the \
             summon lane's unbounded sidecar read (r17 review K-1)"
        );
    }

    /// r18 limits audit follow-up: the 16 MiB bound must not flip reconcile →
    /// free critique indistinguishably from "no ledger yet". The read outcome
    /// keeps the two apart; collapsing them (the old `.ok()?`) re-opens the
    /// silent mode flip this test pins.
    #[test]
    fn prior_ledger_read_distinguishes_refusal_from_absence() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("pinvou_reviews.json");
        assert!(
            matches!(read_ledger_bytes(&path), LedgerRead::Absent),
            "a missing ledger is the quiet first-summon case"
        );
        // One byte past the platform's 16 MiB private-state read cap.
        let over_cap = vec![b' '; 16 * 1024 * 1024 + 1];
        std::fs::write(&path, &over_cap).expect("write over-cap ledger");
        assert!(
            matches!(read_ledger_bytes(&path), LedgerRead::Refused(_)),
            "an over-cap ledger must be a visible refusal, not an absent ledger"
        );
        std::fs::write(&path, b"[]").expect("write small ledger");
        assert!(
            matches!(read_ledger_bytes(&path), LedgerRead::Bytes(ref bytes) if bytes == b"[]"),
            "a readable ledger must still yield its bytes"
        );
    }

    /// r8 审：截断损字容忍只属于「文本被截断」形态。二进制产物（密集
    /// U+FFFD）必须被判为二进制并跳过，而不是整段替换符噪声进召唤；
    /// 单个切界替换符的正常文本必须保留。1% 阈值的两侧都要钉住。
    #[test]
    fn lossy_detector_skips_binary_and_keeps_boundary_split_text() {
        // 单个切界损字（50 MiB 文本只会在截断边界产生 1 个）——保留。
        // 阈值按真实读取规模（数百万字）设计，fixture 用 200 万字级别。
        let boundary_split = format!("{}{}", "正常正文 ".repeat(400_000), '\u{FFFD}');
        assert!(!lossy_is_mostly_replacement(&boundary_split));
        // 全坏字节（二进制产物头部形态）——跳过。
        assert!(lossy_is_mostly_replacement(&"\u{FFFD}".repeat(4)));
        // 密集替换符但夹带可读字节（PDF/zip 混合形态）——仍判二进制。
        assert!(lossy_is_mostly_replacement("\u{FFFD}\u{FFFD}ab"));
        // 空串不是二进制（防御臂，实际路径到不了）。
        assert!(!lossy_is_mostly_replacement(""));
    }

    /// r6 审 m3：finish_reason=length 诊断层——k3 旧线上「预算全被 reasoning
    /// 吃掉、content 空」的形态必须把排查指向输出预算而不是提示词。删长度臂
    /// 或吞掉 finish_reason=红。
    #[test]
    fn parse_review_finish_reason_length_diagnostic() {
        let err = parse_model_review_with_finish("not json at all", Some("length"))
            .expect_err("unparseable content must error");
        assert!(
            err.to_string().contains("finish_reason=length"),
            "length finish must surface the budget diagnostic: {err}"
        );
        let plain =
            parse_model_review_with_finish("not json at all", None).expect_err("must error");
        assert!(
            !plain.to_string().contains("finish_reason=length"),
            "no finish_reason must keep the plain parse error: {plain}"
        );
        // 可解析的正文不叠加诊断（诊断只在解析失败时指引预算）。
        assert!(
            parse_model_review_with_finish("{}", Some("length")).is_ok(),
            "a parseable body needs no length diagnostic"
        );
    }

    /// 核账跳过哪些动作的契约：只有 accept(接受现状)/confirmed(需核实已确认)算已结，其余
    /// 都保留核。漏掉 confirmed 会让 Boss 已确认的账被重核→震荡。
    #[test]
    fn ledger_closed_only_for_accept_and_confirmed() {
        assert!(is_ledger_closed(Some("accept")));
        assert!(is_ledger_closed(Some("confirmed")));
        for open in ["modify", "verify", "adopt", "ask", "pending"] {
            assert!(!is_ledger_closed(Some(open)), "{open} 不该算已结");
        }
        assert!(!is_ledger_closed(None));
    }

    /// 连点品(产物没变,current_pos==最近 pass 的 pos)→ 核最近立账、稳定 pass,不重新立账=不震荡。
    #[test]
    fn ledger_repeat_pin_stable_no_relist() {
        let arr = vec![
            serde_json::json!({"pos":10,"review":{"artifact_path":"/p.md","issues":[
                {"text":"交通错","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","verdict":"pass","issues":[]}}),
        ];
        let kept = ledger_from_entries(&arr, "/p.md", 12).expect("连点品核最近立账");
        assert_eq!(kept.len(), 1, "连点品不重新立账,核最近立账");
        assert_eq!(kept[0].text, "交通错");
    }

    /// 最近一轮 pass 之后产物又被改(current_pos > 那轮 pos,说明悟/AI 动过)→ None,品重新立账审增量。
    #[test]
    fn ledger_relist_after_pass_when_product_changed() {
        let arr = vec![
            serde_json::json!({"pos":10,"review":{"artifact_path":"/p.md","issues":[
                {"text":"交通错","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","verdict":"pass","issues":[]}}),
        ];
        assert!(
            ledger_from_entries(&arr, "/p.md", 20).is_none(),
            "产物改过→重新立账审增量"
        );
    }

    /// 未读 entry 对账目透明（审阅 P2 @63cb3cb2b 跟进）：拒读轮的 unread
    /// continue 不得成为 latest——否则 passed 重立账分支失效，下一个可读
    /// 修订拿旧已结账目被空账核账吸收（fresh-review 边界失效）。对照臂：
    /// 同形状去掉 unread 标记正是修复前的毒账形状（Some(空账)）——标记置
    /// 位行被删时此测试转红。
    #[test]
    fn ledger_skips_unread_entries_so_a_readable_revision_relists() {
        // pass(账目已结) → 拒读轮 unread continue → 同文件再次可读且消息
        // 变长：latest 跳过 unread、落回 pass 轮 → passed && pos 前进 →
        // None = 重新立账(fresh review)。
        let arr = vec![
            serde_json::json!({"pos":10,"review":{"artifact_path":"/p.md","issues":[
                {"text":"交通错","severity":"high","kind":"quality","resolution":"accept"}
            ]}}),
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","verdict":"pass","issues":[]}}),
            serde_json::json!({"pos":12,"seq":3,"review":{"artifact_path":"/p.md","verdict":"continue","issues":[],"artifact_unread":true}}),
        ];
        assert!(
            ledger_from_entries(&arr, "/p.md", 20).is_none(),
            "the unread continue must not block the relist: the next readable revision gets a fresh review"
        );
        // 对照臂：不带 unread 标记的同一形状 → latest=continue,passed 分支
        // 失效,内容选择只剩旧已结账目 → Some(空) = 空账核账吸收。
        let poisoned = vec![
            serde_json::json!({"pos":10,"review":{"artifact_path":"/p.md","issues":[
                {"text":"交通错","severity":"high","kind":"quality","resolution":"accept"}
            ]}}),
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","verdict":"pass","issues":[]}}),
            serde_json::json!({"pos":12,"seq":3,"review":{"artifact_path":"/p.md","verdict":"continue","issues":[]}}),
        ];
        let kept = ledger_from_entries(&poisoned, "/p.md", 20);
        assert!(
            matches!(kept, Some(ref issues) if issues.is_empty()),
            "without the unread marker the poisoned shape yields an empty reconcile ledger: {kept:?}"
        );
        // unread entry 也不进立账选择：拒读轮被模型塞了 transcript 侧
        // issues 时，那个 entry 不得成为立账——真实账目缺位保持 None（自由
        // 批评），而不是拿未读轮的杂音当账核。
        let unread_only = vec![
            serde_json::json!({"pos":8,"seq":2,"review":{"artifact_path":"/p.md","verdict":"continue","artifact_unread":true,"issues":[
                {"text":"transcript-side claim","severity":"low","kind":"quality"}
            ]}}),
        ];
        assert!(
            ledger_from_entries(&unread_only, "/p.md", 20).is_none(),
            "an unread entry must not become the standing ledger either"
        );
    }

    /// 多轮立账:读【最近一轮立账】(悟后重新立的签证账),不是首轮(交通)。
    #[test]
    fn ledger_reads_latest_round_not_first() {
        let arr = vec![
            serde_json::json!({"pos":10,"review":{"artifact_path":"/p.md","issues":[
                {"text":"交通错","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","verdict":"pass","issues":[]}}),
            serde_json::json!({"pos":20,"review":{"artifact_path":"/p.md","issues":[
                {"text":"签证错","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
        ];
        let kept = ledger_from_entries(&arr, "/p.md", 20).expect("读最近立账");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "签证错", "读最近立账(签证),不是首轮(交通)");
    }

    /// 悟 record 的 coverage entry(issues 空+无 verdict)绝不能当 latest 让守门失效:pass→悟→AI改,
    /// 品仍应重新立账审增量(latest 跳过悟、认最近的品 pass)。
    #[test]
    fn ledger_skips_coverage_entry_for_relist() {
        let arr = vec![
            serde_json::json!({"pos":10,"review":{"artifact_path":"/p.md","issues":[
                {"text":"交通错","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","verdict":"pass","issues":[]}}),
            // 悟:coverage 非空、issues 空、无 verdict(pos 同 pass,悟召唤不发消息)
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","issues":[],"coverage":[
                {"dimension":"签证","severity":"high"}
            ]}}),
        ];
        assert!(
            ledger_from_entries(&arr, "/p.md", 20).is_none(),
            "悟 entry 被跳过,pass 后改产物→重新立账审增量"
        );
    }

    /// r4 审 m5:dismiss→再召唤的并发窗口里,新 settle(seq=2)先落、被顶掉的旧
    /// settle(seq=1)后落——纯"从后往前第一个"会把 Boss 没看过的旧审查当最近
    /// 一轮。可观察后果:旧 settle 是 pass(pos 偏早)时,数组序判定触发
    /// current_pos 守门 → 返回 None 重新立账,而真实最近一轮(seq2)已立了 issues
    /// 该进核账。带 seq 的 entry 按 seq 最大者选;老 entry(无 seq)按 0 计,
    /// 同为 0 时取数组序最后一条=旧行为原样保留。
    #[test]
    fn ledger_latest_picks_max_seq_not_array_order() {
        // 落序:seq2(新,issues)先落,seq1(旧,pass)后落——stale 在数组尾。
        let arr = vec![
            serde_json::json!({"pos":20,"seq":2,"review":{"artifact_path":"/p.md","issues":[
                {"text":"签证错","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
            serde_json::json!({"pos":10,"seq":1,"review":{"artifact_path":"/p.md","verdict":"pass","issues":[]}}),
        ];
        // 正确:latest=seq2(issues)→passed=false→读最近立账=签证错。
        // 若按数组序选 latest=seq1 pass(pos=10)→current_pos=20>10→None 重新立账,
        // 把 Boss 正在裁决的 seq2 账目甩掉重审——这就是突变要红的差异。
        let kept = ledger_from_entries(&arr, "/p.md", 20).expect("seq2 立账该进核账,不重新立账");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "签证错", "latest 按 seq 取,不按数组序");
        // 兼容:无 seq 的老 entry 都按 0 计,同分取数组序最后一条=旧行为。
        let legacy = vec![
            serde_json::json!({"pos":10,"review":{"artifact_path":"/p.md","verdict":"pass","issues":[]}}),
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","issues":[
                {"text":"交通错","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
        ];
        let kept_legacy = ledger_from_entries(&legacy, "/p.md", 12).expect("无 seq 保持旧行为");
        assert_eq!(
            kept_legacy[0].text, "交通错",
            "老 entry(无 seq)latest 仍按数组序"
        );
    }

    /// r5 审 M2：内容扫描与 latest 同款序号选择——dismiss→再召唤双非空账窗口
    /// 里 gate 拿 seq2(新)，核账内容必须同源，不再吃数组末尾被顶掉的 seq1 旧批。
    /// 旧内容扫描(rev().find_map 数组序)在本形里取 seq1 → 红（M7 突变实证旧
    /// 全绿：latest 的 pass-skip 形盖不住双 issues 形）。
    #[test]
    fn ledger_content_scan_picks_max_seq_not_array_order() {
        // 落序:seq2(新 settle)先落在前、seq1(被顶掉)后落在数组尾;两笔都非空。
        let arr = vec![
            serde_json::json!({"pos":20,"seq":2,"review":{"artifact_path":"/p.md","issues":[
                {"text":"新账","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
            serde_json::json!({"pos":19,"seq":1,"review":{"artifact_path":"/p.md","issues":[
                {"text":"旧账","severity":"low","kind":"quality","resolution":"modify"}
            ]}}),
        ];
        let kept = ledger_from_entries(&arr, "/p.md", 20).expect("双非空账必进核账");
        assert_eq!(kept.len(), 1);
        assert_eq!(
            kept[0].text, "新账",
            "内容扫描按 seq 取,不吃数组尾被顶掉的旧批"
        );
        // 兼容:全 legacy(无 seq)平局取数组序最后一条=旧行为原样(std max_by_key
        // 平局取末个,与旧 rev().find_map 同形)。
        let legacy = vec![
            serde_json::json!({"pos":10,"review":{"artifact_path":"/p.md","issues":[
                {"text":"首批","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
            serde_json::json!({"pos":12,"review":{"artifact_path":"/p.md","issues":[
                {"text":"次批","severity":"low","kind":"quality","resolution":"modify"}
            ]}}),
        ];
        let kept_legacy = ledger_from_entries(&legacy, "/p.md", 12).expect("legacy 保持旧行为");
        assert_eq!(kept_legacy[0].text, "次批", "无 seq 平局取数组序最后一条");
    }

    /// r7 审 m1：账目条目解不开（非 object 的手改/外来写入）→ 整个账目拒绝进
    /// 核账（None，退自由批评重新立账）。旧 filter_map(.ok()) 会把解不开的条目
    /// 悄悄丢掉——全丢时账目变空，核账 prompt 对空账按「全部已结」判 pass=
    /// 把损坏伪装成 Boss 全结（vacuous pass），本钉红。全部条目解码成功、仅因
    /// resolution 结案滤空 = 合法「全已结」→ 空账照进（设计内流程不回退）。
    #[test]
    fn ledger_undecodable_issues_reject_reconcile() {
        // 未结条目混入手写非 object 行 → 拒绝（不进核账）。
        let corrupt = vec![
            serde_json::json!({"pos":20,"seq":1,"review":{"artifact_path":"/p.md","issues":[
                {"text":"真账","severity":"high","kind":"quality","resolution":"modify"},
                "garbage"
            ]}}),
        ];
        assert!(
            ledger_from_entries(&corrupt, "/p.md", 20).is_none(),
            "解不开的账目必须拒绝核账,不得静默变空账"
        );
        // 全部已结（解码成功、resolution 滤空）→ 空账仍进核账（设计内 pass 流程）。
        let all_closed = vec![
            serde_json::json!({"pos":20,"seq":1,"review":{"artifact_path":"/p.md","issues":[
                {"text":"已结","severity":"high","kind":"quality","resolution":"accept"}
            ]}}),
        ];
        let kept = ledger_from_entries(&all_closed, "/p.md", 20).expect("全已结空账该进核账");
        assert!(kept.is_empty(), "全已结滤空=合法空账,非损坏");
        // 全部未结且可解码 → 原样保留（回归护栏）。
        let healthy = vec![
            serde_json::json!({"pos":20,"seq":1,"review":{"artifact_path":"/p.md","issues":[
                {"text":"真账","severity":"high","kind":"quality","resolution":"modify"}
            ]}}),
        ];
        let kept = ledger_from_entries(&healthy, "/p.md", 20).expect("健康账目该进核账");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "真账");
    }

    /// r5 审 m1/m2：线材型号规范化=引擎家族别名表镜像——别名/大小写/`_`/空格
    /// 拼写收敛到规范 id（glm-5-3 → GLM-5.3 等），未收录 id 原样透传（k3/K3.1/
    /// gpt-* 底座 passthrough 短路；Moonshot 表只收敛 k2.7/k2.6 族且在 wire 上
    /// 已死）。r7 审 M1/m：补 DeepSeek 直营门（退休别名/紧凑/前缀收敛、有效 id
    /// 保大小写、未知/外语透传）、Siliconflow(-CN) slug 半臂、Together 行
    /// （inkling 别名收敛后 thinking 臂的 effort-only 例外才对别名命中）；并以
    /// openrouter 负钉记载刻意不收的大族表（补臂须先改钉，分歧有意识化）。
    #[test]
    fn canonical_wire_model_mirrors_engine_family_maps() {
        // (provider, base_url, model, expected)——base_url 参与引擎同款
        // custom-endpoint 门（r6 审 M1），官方/relay 两轴都必须可表达。
        let cases: &[(&str, &str, &str, &str)] = &[
            ("zai", "https://api.z.ai/api/paas/v4", "glm-5-3", "GLM-5.3"),
            (
                "zai",
                "https://api.z.ai/api/paas/v4",
                "zai_glm 5.3",
                "GLM-5.3",
            ),
            ("zai", "https://api.z.ai/api/paas/v4", "GLM-5.3", "GLM-5.3"),
            (
                "zai",
                "https://api.z.ai/api/paas/v4",
                "glm-5.3-flash",
                "GLM-5.3-Flash",
            ),
            ("zai", "https://api.z.ai/api/paas/v4", "glm-5-2", "GLM-5.2"),
            ("zai", "https://api.z.ai/api/paas/v4", "glm-5-1", "GLM-5.1"),
            (
                "zai",
                "https://api.z.ai/api/paas/v4",
                "glm-5turbo",
                "GLM-5-Turbo",
            ),
            (
                "zai",
                "https://api.z.ai/api/paas/v4",
                "glm-5.4-preview",
                "glm-5.4-preview",
            ),
            (
                "minimax",
                "https://api.minimax.io/v1",
                "minimax-m-3",
                "MiniMax-M3",
            ),
            (
                "minimax",
                "https://api.minimax.io/v1",
                "MINIMAX_M_3",
                "MiniMax-M3",
            ),
            (
                "minimax",
                "https://api.minimax.io/v1",
                "MiniMax-M3",
                "MiniMax-M3",
            ),
            (
                "minimax",
                "https://api.minimax.io/v1",
                "minimax-m-3-thinking",
                "MiniMax-M3",
            ),
            (
                "minimax",
                "https://api.minimax.io/v1",
                "minimax-m2-7-highspeed",
                "MiniMax-M2.7-highspeed",
            ),
            (
                "minimax",
                "https://api.minimax.io/v1",
                "minimax-m3.5",
                "minimax-m3.5",
            ),
            // Bare alias members converge through canonical_wire_model_for_review.
            (
                "minimax",
                "https://api.minimax.io/v1",
                "minimax",
                "MiniMax-M3",
            ),
            (
                "minimax",
                "https://api.minimax.io/v1",
                "minimax-m3",
                "MiniMax-M3",
            ),
            (
                "mimo",
                "https://api.xiaomimimo.com/v1",
                "xiaomi-mimo-v2.5-pro",
                "mimo-v2.5-pro",
            ),
            (
                "mimo",
                "https://api.xiaomimimo.com/v1",
                "MIMO V2 5 PRO",
                "mimo-v2.5-pro",
            ),
            (
                "mimo",
                "https://api.xiaomimimo.com/v1",
                "mimo-v2.5-pro-ultraspeed",
                "mimo-v2.5-pro-ultraspeed",
            ),
            (
                "mimo",
                "https://api.xiaomimimo.com/v1",
                "mimo-v2.5-asr",
                "mimo-v2.5-asr",
            ),
            (
                "mimo",
                "https://api.xiaomimimo.com/v1",
                "mimo-unknown",
                "mimo-unknown",
            ),
            (
                "moonshot",
                "https://api.moonshot.cn/v1",
                "kimi-k3",
                "kimi-k3",
            ),
            (
                "moonshot",
                "https://api.moonshot.cn/v1",
                "kimi-k3.1-pro[1m]",
                "kimi-k3.1-pro[1m]",
            ),
            (
                "openai",
                "https://api.openai.com/v1",
                "gpt-5.6-terra",
                "gpt-5.6-terra",
            ),
            (
                "together",
                "https://api.together.xyz/v1",
                "thinkingmachines/inkling",
                "thinkingmachines/inkling",
            ),
            // r7 审 M1：DeepSeek 直营门镜像（config.rs:1406-1425 同门）——退休
            // 别名/紧凑/前缀拼写收敛、有效 id 保调用方大小写、未知/外语透传。
            // 官方端点主对话发 canonical、审查发 raw 的劈线在本应用同名默认路由
            // 上重现即此臂缺位；删臂=这些行红。
            (
                "deepseek",
                "https://api.deepseek.com/v1",
                "deepseek-chat",
                "deepseek-v4-flash",
            ),
            (
                "deepseek",
                "https://api.deepseek.com/v1",
                "deepseek-reasoner",
                "deepseek-v4-flash",
            ),
            (
                "deepseek",
                "https://api.deepseek.com/v1",
                "deepseek-v4pro",
                "deepseek-v4-pro",
            ),
            (
                "deepseek",
                "https://api.deepseek.com/v1",
                "DeepSeek-V4-Flash",
                "DeepSeek-V4-Flash",
            ),
            (
                "deepseek",
                "https://api.deepseek.com/v1",
                "deepseek-ai/deepseek-v4-flash",
                "deepseek-v4-flash",
            ),
            (
                "deepseek",
                "https://api.deepseek.com/v1",
                "deepseek-r1",
                "deepseek-r1",
            ),
            (
                "deepseek",
                "https://api.deepseek.com/v1",
                "my-custom-model",
                "my-custom-model",
            ),
            // r7 审 m：Siliconflow slug 半臂——canonical 半臂 12 拼写收敛裸
            // canonical 后翻 deepseek-ai/ 前缀线材 slug；`pro`/`flash` 简写经
            // 紧凑表同达；非 deepseek id 原样透传（两半臂组合次序=引擎）。
            (
                "siliconflow",
                "https://api.siliconflow.com/v1",
                "deepseek-v4pro",
                "deepseek-ai/DeepSeek-V4-Pro",
            ),
            (
                "siliconflow",
                "https://api.siliconflow.com/v1",
                "deepseek-chat",
                "deepseek-ai/DeepSeek-V4-Flash",
            ),
            (
                "siliconflow",
                "https://api.siliconflow.cn/v1",
                "deepseek-ai/deepseek-v4-flash",
                "deepseek-ai/DeepSeek-V4-Flash",
            ),
            (
                "siliconflow",
                "https://api.siliconflow.com/v1",
                "flash",
                "deepseek-ai/DeepSeek-V4-Flash",
            ),
            (
                "siliconflow",
                "https://api.siliconflow.com/v1",
                "Qwen/Qwen3.6-Max",
                "Qwen/Qwen3.6-Max",
            ),
            (
                "siliconflow-cn",
                "https://api.siliconflow.cn/v1",
                "deepseek-chat",
                "deepseek-ai/DeepSeek-V4-Flash",
            ),
            // r7 审 m：Together slug 行（env `DEEPSEEK_PROVIDER=together` 才可
            // 达）——inkling 别名两拼写收敛；裸 deepseek id 翻前缀 slug；无行
            // 透传保大小写。
            (
                "together",
                "https://api.together.xyz/v1",
                "inkling",
                "thinkingmachines/inkling",
            ),
            (
                "together",
                "https://api.together.xyz/v1",
                "together-inkling",
                "thinkingmachines/inkling",
            ),
            (
                "together",
                "https://api.together.xyz/v1",
                "deepseek-chat",
                "deepseek-ai/DeepSeek-V4-Flash",
            ),
            (
                "together",
                "https://api.together.xyz/v1",
                "Qwen3.6-27B",
                "Qwen3.6-27B",
            ),
            // 刻意不收的负钉（分歧记载于 canonical_wire_model_for_review 注）：
            // Openrouter 大族表引擎收（canonical_openrouter_recent_model_id
            // trinity/gemma/glm/kimi/minimax/nemotron/qwen 行 + deepseek slug
            // 行）、审查透传——加臂必须先改这行红，让分歧收窄有意识化。
            (
                "openrouter",
                "https://openrouter.ai/api/v1",
                "trinity",
                "trinity",
            ),
            // r6 审 M1：custom-endpoint 门——relay 上引擎原样透传存储名
            // （lib.rs:4921 契约"自定义端点必须收到用户提供的原样选择器"），
            // canonical 化在 relay 上 model_not_found（主对话可用、审查炸=
            // 本 PR 要杀的 bug 类自引入）。删门=这三行红。
            ("zai", "https://relay.example/v1", "glm-5-3", "glm-5-3"),
            (
                "minimax",
                "https://relay.example/v1",
                "minimax-m-3",
                "minimax-m-3",
            ),
            ("mimo", "https://relay.example/v1", "mimo", "mimo"),
            // 引擎 passthrough 同款 trim（wire_model_for_provider_route 首行
            // `model.trim()`；旧版兜底返回未 trim 原串）。
            (
                "moonshot",
                "https://relay.example/v1",
                "  kimi-k3  ",
                "kimi-k3",
            ),
        ];
        for (provider, base_url, model, expected) in cases {
            assert_eq!(
                canonical_wire_model_for_review(review_api(provider), base_url, model),
                *expected,
                "{provider} × {base_url} × {model}"
            );
        }
    }

    /// 覆盖镜头:framework + coverage 必须从 ModelReview 透传进 PinvouReview,不被 guard 丢。
    #[test]
    fn guard_preserves_framework_and_coverage() {
        let raw = ModelReview {
            framework: vec!["签证".into(), "保险".into()],
            coverage: vec![PinvouGap {
                dimension: "签证".into(),
                coverage: "missing".into(),
                severity: "high".into(),
                text: "缺".into(),
                suggestion: "补".into(),
            }],
            ..Default::default()
        };
        let review = apply_guard(raw, "zh-Hans");
        assert_eq!(review.framework, vec!["签证", "保险"]);
        assert_eq!(review.coverage.len(), 1);
        assert_eq!(review.coverage[0].dimension, "签证");
    }

    /// 非中文 locale 追加输出语言指令(覆盖 prompt 的中文措辞);zh-Hans/未知 → None(no-op)。
    #[test]
    fn output_language_directive_per_locale() {
        let en = output_language_directive("en").expect("en 应有指令");
        assert!(en.contains("English") && en.contains("OVERRIDES"));
        assert!(
            output_language_directive("ja")
                .unwrap()
                .contains("Japanese")
        );
        assert!(
            output_language_directive("zh-Hans")
                .unwrap()
                .contains("简体中文"),
            "中文也要强制输出语言(实测在英文产物上会漂英文)"
        );
        assert!(output_language_directive("fr").is_none(), "未知回退 no-op");
    }

    /// 空 trace 兜底跟随 locale。
    #[test]
    fn default_trace_follows_locale() {
        assert_eq!(default_trace("zh-Hans", true), "看过了，没问题。");
        assert!(default_trace("en", true).starts_with("Looked"));
        assert!(default_trace("en", false).contains("confirm"));
        assert!(default_trace("ja", true).contains("問題ありません"));
    }

    /// 拒读轮的空白 trace 兜底（审阅 P3 @63cb3cb2b）：三语都不得复用肯定式
    /// 「看过了，没问题」措辞——未读轮的 trace 必须如实说「未审阅」。
    #[test]
    fn default_trace_unread_never_reads_affirmative() {
        let affirmative = [
            default_trace("en", true),
            default_trace("ja", true),
            default_trace("zh-Hans", true),
        ];
        for (locale, text) in [
            ("en", default_trace_unread("en")),
            ("ja", default_trace_unread("ja")),
            ("zh-Hans", default_trace_unread("zh-Hans")),
            ("unknown", default_trace_unread("unknown")),
        ] {
            assert!(
                !affirmative.iter().any(|a| a == &text),
                "{locale} 的拒读兜底不得复用肯定式文案: {text}"
            );
            assert!(
                text.contains("review") || text.contains("審査") || text.contains("审阅"),
                "{locale} 的拒读兜底必须如实说明未审阅: {text}"
            );
        }
    }

    fn user_text(t: &str) -> Message {
        Message {
            role: "user".into(),
            content: vec![ContentBlock::Text {
                text: t.into(),
                cache_control: None,
            }],
        }
    }

    fn assistant_tool(id: &str, name: &str, input: Value) -> Message {
        Message {
            role: "assistant".into(),
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
                caller: None,
                thought_signature: None,
            }],
        }
    }

    fn tool_result(tid: &str, content: &str) -> Message {
        Message {
            role: "user".into(),
            content: vec![ContentBlock::ToolResult {
                tool_use_id: tid.into(),
                content: content.into(),
                is_error: None,
                content_blocks: None,
            }],
        }
    }

    #[test]
    fn project_keeps_boss_words_and_facts_drops_noise() {
        let messages = vec![
            user_text("帮我做巴黎行程，预算 2 万，照顾老人"),
            assistant_tool("a1", "web_search", json!({"query": "巴黎"})),
            tool_result("a1", "人均报价：拓展 800 元……"),
            assistant_tool("a2", "checklist_update", json!({"id": 1})),
            tool_result("a2", "Todo #1 done"),
        ];
        let p = project(&messages);
        assert!(p.contains("预算 2 万"), "Boss 原话要留: {p}");
        assert!(!p.contains("Todo #1"), "checklist 噪音要丢: {p}");
        assert!(p.contains("人均报价"), "web_search 事实要留: {p}");
        // 产物不在 project（由 build_context 读 workspace 文件负责），这里只管需求+事实
    }

    #[test]
    fn project_keeps_canonical_web_search_facts() {
        let messages = vec![
            user_text("核对当前报价"),
            assistant_tool("w1", "Web", json!({"action": "search", "query": "报价"})),
            tool_result("w1", "当前报价：100 元"),
        ];
        let projected = project(&messages);
        assert!(projected.contains("当前报价：100 元"), "{projected}");
    }

    #[test]
    fn project_keeps_fact_cap_and_annotates_omitted_facts() {
        // 超出 FACT_PROJECTION_KEEP 的事实不静默丢弃：保留前 N 条，尾部标注省略数。
        let mut messages = vec![user_text("核对当前报价")];
        for i in 0..FACT_PROJECTION_KEEP + 3 {
            let id = format!("w{i}");
            messages.push(assistant_tool(&id, "web_search", json!({"query": "报价"})));
            messages.push(tool_result(&id, &format!("事实{i}：100 元")));
        }
        let p = project(&messages);
        assert!(p.contains("事实0：100 元"), "第一条事实要留: {p}");
        assert!(
            p.contains(&format!("事实{}：100 元", FACT_PROJECTION_KEEP - 1)),
            "保留数内的最后一条事实要留: {p}"
        );
        assert!(
            !p.contains(&format!("事实{}：100 元", FACT_PROJECTION_KEEP)),
            "保留数外的事实不逐条进投影: {p}"
        );
        assert!(
            p.contains("另有 3 条搜索事实未纳入投影"),
            "省略条数要显式标注: {p}"
        );
    }

    #[test]
    fn project_facts_without_overflow_has_no_omission_note() {
        let messages = vec![
            user_text("核对当前报价"),
            assistant_tool("w1", "web_search", json!({"query": "报价"})),
            tool_result("w1", "事实1：100 元"),
        ];
        let p = project(&messages);
        assert!(p.contains("事实1：100 元"), "{p}");
        assert!(!p.contains("未纳入投影"), "没省略就不要标注: {p}");
    }

    /// 行为测试是 cap-relative（期望从常量推导），12→8 全绿；500 原是裸
    /// 字面量。这里钉住两个字面量本身，静默回退（12×200→4×200 的旧口径）
    /// 会红（r16 审 NIT）。
    #[test]
    fn fact_projection_literals_hold_shipped_values() {
        assert_eq!(FACT_PROJECTION_KEEP, 12);
        assert_eq!(FACT_PROJECTION_CHARS, 500);
    }

    #[test]
    fn last_artifact_path_picks_latest_including_edit_file() {
        let messages = vec![
            assistant_tool(
                "a1",
                "write_file",
                json!({"path": "plan.md", "content": "v1"}),
            ),
            assistant_tool(
                "a2",
                "edit_file",
                json!({"path": "plan.md", "old_string": "v1", "new_string": "v2"}),
            ),
            assistant_tool(
                "a3",
                "edit_file",
                json!({"path": "plan.md", "old_string": "v2", "new_string": "v3"}),
            ),
        ];
        // 修 bug 关键：edit_file 也算产物，取最后一次的 path（旧逻辑只认 write_file 会漏）
        assert_eq!(last_artifact_path(&messages), Some("plan.md".to_string()));
    }

    #[test]
    fn last_artifact_path_picks_last_file_from_canonical_patch() {
        let messages = vec![assistant_tool(
            "p1",
            "File",
            json!({
                "action": "patch",
                "patch": "*** Begin Patch\n*** Update File: plan.md\n@@\n-old\n+new\n*** Add File: appendix.md\n+extra\n*** End Patch"
            }),
        )];
        assert_eq!(
            last_artifact_path(&messages),
            Some("appendix.md".to_string())
        );
    }

    #[test]
    fn reconcile_context_injects_prior_ledger() {
        let prior = vec![PinvouIssue {
            severity: "high".into(),
            kind: "quality".into(),
            persona: "travel".into(),
            text: "预算自相矛盾".into(),
            suggestion: "对齐".into(),
        }];
        let messages = vec![user_text("规划行程")];
        let (ctx, read) =
            build_reconcile_context(&prior, &messages, std::path::Path::new("/tmp"), None);
        assert_eq!(
            read,
            ArtifactReadState::Absent,
            "no artifact fixture stays absent"
        );
        assert!(ctx.starts_with("【上轮账目】"), "核账注入账目: {ctx}");
        assert!(ctx.contains("预算自相矛盾"), "账目内容在: {ctx}");
        // REVIEW round-3 REQUIRED: the `None` arm's ledger-only directive is a
        // fixed model-facing line and carries its own pin — the same doctrine
        // as the `Refused` leg below. Reverting the arm to the pre-fixwave
        // text (which told the model to check against a Boss-需求 section
        // this context never carries) kept all 44 tests green when executed,
        // so the distinctive content is asserted here.
        assert!(
            ctx.contains("产物不可读"),
            "the None leg must state the artifact was unreadable: {ctx}"
        );
        assert!(
            ctx.contains("凭空判闭合"),
            "the None leg must forbid pass-through closures: {ctx}"
        );
        assert!(
            ctx.contains("verdict=\"continue\""),
            "the None leg must direct the continue verdict: {ctx}"
        );
        // REVIEW round-4: the three needles above survive a PARTIAL revert
        // that restores the phantom directive clause while keeping them, so
        // the two clauses that were the fixwave's core are asserted too — the
        // ledger-only directive and the rule-2 exemption (RECONCILE_PROMPT's
        // 禁止新增问题 does not govern trace recording).
        assert!(
            ctx.contains("只按【上轮账目】逐条核对"),
            "the None leg must direct ledger-only checking: {ctx}"
        );
        assert!(
            ctx.contains("如实交代核对条件不算新增问题"),
            "the None leg must carry the record-is-not-a-new-issue exemption: {ctx}"
        );
    }

    /// REVIEW round-2 REQUIRED: the reconcile lane's `Refused` wording is a
    /// fixwave deliverable and must carry its own behavioral pin (the module
    /// doctrine: 修好的行没有自己的钉 = a fixed line without its own pin).
    /// Folding the `Refused` arm into the `None` arm's text must go red — the
    /// model would then be told "file unreadable" about an artifact that very
    /// much exists, the exact false claim the fixwave exists to prevent.
    #[test]
    fn reconcile_context_surfaces_a_refused_artifact_and_stays_ledger_only() {
        let dir =
            std::env::temp_dir().join(format!("pinvou-review-reconcile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp workspace");
        let big = dir.join("big.txt");
        std::fs::File::create(&big)
            .and_then(|f| f.set_len(crate::features::files::MAX_ARTIFACT_TEXT_BYTES + 1))
            .expect("sparse oversize fixture");

        let prior = vec![PinvouIssue {
            severity: "high".into(),
            kind: "quality".into(),
            persona: "travel".into(),
            text: "预算自相矛盾".into(),
            suggestion: "对齐".into(),
        }];
        let messages = vec![
            user_text("规划行程"),
            assistant_tool("w1", "File", json!({"action": "write", "path": "big.txt"})),
        ];
        // 锚定身份读取(审阅 P2):传 Some("big.txt") 走与 summon 相同的
        // 耦合路径,拒读状态也随上下文返回。
        let (ctx, read) = build_reconcile_context(&prior, &messages, &dir, Some("big.txt"));
        assert_eq!(
            read,
            ArtifactReadState::Refused,
            "the oversize artifact must surface as refused"
        );
        assert!(ctx.contains("预算自相矛盾"), "ledger injected: {ctx}");
        assert!(
            ctx.contains("超过硬读界"),
            "the Refused leg must name the over-cap refusal (not the None leg's wording): {ctx}"
        );
        assert!(
            ctx.contains("产物未能读入"),
            "the model must be told to record the refusal honestly: {ctx}"
        );
        assert!(
            ctx.contains("无法对照产物核账"),
            "the reconcile-only consequence must be stated: {ctx}"
        );
        // REVIEW round-3: the directive the two arms share, the stat'd bulk
        // and the cap all ride in the annotation — dropping any of them must
        // go red here.
        assert!(
            ctx.contains("凭空判闭合") && ctx.contains("verdict=\"continue\""),
            "the Refused leg must forbid pass-through closures and direct the \
             continue verdict: {ctx}"
        );
        // REVIEW round-5: the two ledger-only clauses are shared verbatim with
        // the None arm, whose pins live in reconcile_context_injects_prior_
        // ledger. Pinning them here too closes the partial-revert survivor
        // class: folding this arm's copies away while keeping the None arm's
        // used to stay green.
        assert!(
            ctx.contains("只按【上轮账目】逐条核对"),
            "the Refused leg must carry the ledger-only directive: {ctx}"
        );
        assert!(
            ctx.contains("如实交代核对条件不算新增问题"),
            "the Refused leg must carry the rule-2 exemption: {ctx}"
        );
        assert!(
            ctx.contains("约 51 MiB"),
            "the refusal must state the actual bulk (ceil of MAX+1 = 51): {ctx}"
        );
        assert!(
            ctx.contains("硬读界（50 MiB）"),
            "the refusal must state the cap (derived, no hardcoded drift): {ctx}"
        );
        assert!(
            !ctx.contains('\0'),
            "no byte of the oversize artifact may enter the reconcile context"
        );
        assert!(
            !ctx.contains("【当前产物"),
            "a refused artifact must not be presented as current-artifact content: {ctx}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// REVIEW round-4: the reconcile Content arm (a readable artifact) had no
    /// positive behavioral pin — the only Content-arm assertion in the file
    /// was the Refused test's negative `!contains("【当前产物")`, so a
    /// mutation of the header or the content injection stayed green. This
    /// test drives the arm and pins header, verbatim content, and the
    /// absence of refusal wording.
    #[test]
    fn reconcile_context_presents_a_readable_artifact_for_checking() {
        let dir =
            std::env::temp_dir().join(format!("pinvou-review-reconcile-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp workspace");
        std::fs::write(dir.join("plan.md"), "正文片段XYZQ").expect("artifact fixture");

        let prior = vec![PinvouIssue {
            severity: "high".into(),
            kind: "quality".into(),
            persona: "travel".into(),
            text: "预算自相矛盾".into(),
            suggestion: "对齐".into(),
        }];
        let messages = vec![
            user_text("规划行程"),
            assistant_tool("w1", "File", json!({"action": "write", "path": "plan.md"})),
        ];
        let (ctx, read) = build_reconcile_context(&prior, &messages, &dir, Some("plan.md"));
        assert_eq!(
            read,
            ArtifactReadState::Read,
            "the readable artifact must surface as read"
        );
        assert!(
            ctx.starts_with("【上轮账目】"),
            "ledger injected first: {ctx}"
        );
        // REVIEW round-5: the header assert alone would stay green if the
        // ledger loop dropped items; re-guard the item text so this test
        // independently pins the ledger injection on the Content path too.
        assert!(
            ctx.contains("预算自相矛盾"),
            "ledger items must survive into the Content arm: {ctx}"
        );
        assert!(
            ctx.contains("【当前产物 `plan.md`】"),
            "the artifact header must name the path: {ctx}"
        );
        assert!(
            ctx.contains("正文片段XYZQ"),
            "artifact content must be injected verbatim: {ctx}"
        );
        assert!(
            !ctx.contains("产物未能读入") && !ctx.contains("超过硬读界"),
            "a readable artifact must not carry refusal wording: {ctx}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_excludes_b1_transfer_messages() {
        // Both frontend bridges (tauri/chat.js, web/bridge.js) compose
        // resolvePinvouReview sections per checked action and any of the five
        // headers can lead — build one case per real prefix (strings taken
        // verbatim from the bridge sources). Since the trilingual copy audit
        // the bridges assemble the sections in the UI language, so every
        // localized header variant must be recognized too.
        let real_prefixes = [
            (
                "fix",
                "请按下面的检阅意见，**只定向修改对应段落，不要全文重写**：",
            ),
            (
                "verify",
                "以下几条涉及外部事实，**先查证再改、标明依据，别凭记忆直接改**：",
            ),
            ("adopt", "以下事项我已拍板，按此更新产物："),
            (
                "ask",
                "以下待定项请用 request_user_input 正式问我，别自己猜：",
            ),
            (
                "fill",
                "以下维度产物还缺，请补充进去（保留其余、只增不改）：",
            ),
            (
                "fix/en",
                "Apply the review notes below — **revise only the targeted sections, do not rewrite the whole document**:",
            ),
            (
                "verify/en",
                "The items below involve external facts — **verify first, cite your sources, and don't edit from memory**:",
            ),
            (
                "adopt/en",
                "The following decisions are final — update the artifacts accordingly:",
            ),
            (
                "ask/en",
                "For the pending items below, ask me formally via request_user_input instead of guessing:",
            ),
            (
                "fill/en",
                "The artifact is still missing the dimensions below — add them (keep everything else; add only, don't rewrite):",
            ),
            (
                "fix/ja",
                "下のレビュー意見に従い、**該当するセクションのみを修正してください。全文の書き直しはしないでください**：",
            ),
            (
                "verify/ja",
                "以下の項目は外部事実に関わります。**必ず検証してから修正し、根拠を示してください（記憶に頼った編集はしないでください）**：",
            ),
            (
                "adopt/ja",
                "以下の事項は確定しました。この通り成果物を更新してください：",
            ),
            (
                "ask/ja",
                "以下の未確定項目については、推測せず request_user_input で正式に私に質問してください：",
            ),
            (
                "fill/ja",
                "成果物には以下の観点が不足しています。補足してください（既存部分は保持し、追記のみで書き換えないでください）：",
            ),
        ];
        for (kind, prefix) in real_prefixes {
            let messages = vec![
                user_text("帮我规划欧洲游，预算 2 万"),
                user_text(&format!(
                    "{prefix}\n- 【预算】采纳 8.5w（国庆 5-7w 难实现）"
                )),
            ];
            let p = project(&messages);
            assert!(
                p.contains("帮我规划欧洲游"),
                "Boss's own words kept ({kind}): {p}"
            );
            assert!(
                !p.contains("5-7w"),
                "transfer message led by the {kind} header (with last round's stale numbers) must be excluded: {p}"
            );
        }
    }

    #[test]
    fn b1_transfer_prefixes_stay_in_sync_with_bridge_sources() {
        // The five section headers are owned by the frontend bridges
        // (resolvePinvouReview, en/ja/zh BT_TABLE blocks). When a bridge copy
        // changes its wording, this fails until B1_TRANSFER_PREFIXES follows;
        // the projection test above covers the reverse direction.
        let tauri_bridge = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../src/platform/tauri/bridge.js"
        ));
        let web_bridge = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../src/platform/web/bridge.js"
        ));
        for prefix in B1_TRANSFER_PREFIXES {
            assert!(
                tauri_bridge.contains(prefix),
                "prefix absent from the tauri bridge source: {prefix}"
            );
            assert!(
                web_bridge.contains(prefix),
                "prefix absent from the web bridge source: {prefix}"
            );
        }
    }

    #[test]
    fn project_extracts_request_user_input_decisions() {
        let messages = vec![
            user_text("订行程"),
            assistant_tool("q1", "request_user_input", json!({})),
            tool_result("q1", r#"{"answers":[{"id":"transport","label":"火车"}]}"#),
        ];
        let p = project(&messages);
        assert!(p.contains("transport=火车"), "Boss 选择要进需求: {p}");
    }

    /// L20 review + fixwave: an artifact already over the hard read cap must
    /// be refused by the metadata pre-check AND surfaced as a refusal — a
    /// silent drop would read as "no artifact" (the silent-truncation 反模式;
    /// a coverage review whose prompt promises the artifact would flag every
    /// dimension missing for an artifact that exists). The oversize fixture
    /// is a sparse file (set_len allocates no data blocks), so the >50 MiB
    /// case costs no disk while the gate holds. The assertions pin the
    /// OUTCOME (Refused verdict, the stat'd size payload, no content):
    /// deleting the pre-check routes the file into the Take-limited read,
    /// whose Content verdict and NUL-bearing text fail both legs. The
    /// zero-read property itself is structural, not behavioral — std::fs
    /// cannot be intercepted, so a read-then-refuse mutant is out of scope
    /// here; it is pinned in source by
    /// `artifact_size_precheck_precedes_the_read` below.
    #[test]
    fn oversize_artifact_is_surfaced_as_refused_without_reading_it() {
        let dir = std::env::temp_dir().join(format!(
            "pinvou-review-read-cap-{}-oversize",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp workspace");
        let big = dir.join("big.txt");
        std::fs::File::create(&big)
            .and_then(|f| f.set_len(crate::features::files::MAX_ARTIFACT_TEXT_BYTES + 1))
            .expect("sparse oversize fixture");
        let small = dir.join("small.txt");
        std::fs::write(&small, "正文").expect("in-range fixture");

        let over = vec![assistant_tool(
            "w1",
            "File",
            json!({"action": "write", "path": "big.txt"}),
        )];
        match latest_artifact_file(&over, &dir) {
            Some(LatestArtifact::Refused(path, size)) => {
                assert_eq!(path, "big.txt");
                assert_eq!(
                    size,
                    crate::features::files::MAX_ARTIFACT_TEXT_BYTES + 1,
                    "the stat'd size rides the payload at zero cost and feeds \
                     the 约 N MiB annotation"
                );
            }
            other => panic!(
                "an artifact already over the hard read cap must be surfaced as refused, got {other:?}"
            ),
        }

        let within = vec![assistant_tool(
            "w2",
            "File",
            json!({"action": "write", "path": "small.txt"}),
        )];
        match latest_artifact_file(&within, &dir) {
            Some(LatestArtifact::Content(path, content)) => {
                assert_eq!(path, "small.txt");
                assert_eq!(content, "正文", "in-range behaviour must stay as shipped");
            }
            other => panic!("an in-range artifact still feeds as content, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pre-check's boundary: exactly at the cap is in range (matching the
    /// Take's cap+1 semantics), one byte past it is refused, and a size that
    /// cannot be read at all stays on the unreadable path (not reported as
    /// "over cap" — a claim we cannot verify).
    #[test]
    fn read_cap_precheck_boundary_is_at_cap_inclusive() {
        let dir = std::env::temp_dir().join(format!(
            "pinvou-review-read-cap-{}-boundary",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp workspace");
        let p = dir.join("a.txt");
        std::fs::write(&p, "0123456789").expect("fixture");

        assert!(
            matches!(artifact_size_check(&p, 10), ArtifactSizeCheck::Within),
            "exactly at the cap must stay in range"
        );
        assert!(
            matches!(artifact_size_check(&p, 9), ArtifactSizeCheck::OverCap(_)),
            "one byte past the cap must be refused"
        );
        assert!(
            matches!(
                artifact_size_check(&dir.join("missing.txt"), u64::MAX),
                ArtifactSizeCheck::Unreadable
            ),
            "unreadable metadata must refuse, not admit"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// REVIEW fixwave: the composition §6 documents — transcript lane and
    /// artifact lane BOTH present with the artifact appended after the
    /// transcript — plus the refusal leg: an over-cap artifact yields the
    /// refusal block, not silence and not content.
    #[test]
    fn build_context_appends_the_artifact_lane_after_the_transcript() {
        let dir =
            std::env::temp_dir().join(format!("pinvou-review-compose-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp workspace");
        std::fs::write(dir.join("plan.md"), "正文内容").expect("artifact fixture");

        let messages = vec![
            user_text("一句短需求"),
            assistant_tool("w1", "File", json!({"action": "write", "path": "plan.md"})),
        ];
        let (ctx, read) = build_context(&messages, &dir, Some("plan.md"));
        assert_eq!(
            read,
            ArtifactReadState::Read,
            "the readable artifact must surface as read"
        );
        let transcript_at = ctx.find("完整对话记录").expect("transcript lane present");
        let artifact_at = ctx.find("最新产物").expect("artifact lane present");
        assert!(
            transcript_at < artifact_at,
            "the artifact lane is appended on top of the transcript"
        );
        assert!(ctx.contains("正文内容"), "the artifact content feeds whole");

        // Refusal leg: an over-cap artifact is surfaced, not silently dropped,
        // and no byte of it enters the context.
        let big = dir.join("big.txt");
        std::fs::File::create(&big)
            .and_then(|f| f.set_len(crate::features::files::MAX_ARTIFACT_TEXT_BYTES + 1))
            .expect("sparse oversize fixture");
        let messages = vec![
            user_text("一句短需求"),
            assistant_tool("w2", "File", json!({"action": "write", "path": "big.txt"})),
        ];
        let (ctx, read) = build_context(&messages, &dir, Some("big.txt"));
        assert_eq!(
            read,
            ArtifactReadState::Refused,
            "the oversize artifact must surface as refused"
        );
        assert!(
            ctx.contains("未读入"),
            "the refusal must be surfaced to the model: {ctx}"
        );
        // REVIEW round-3: the summon-lane refusal's distinctive content rides
        // in one fixed line — the cause, the stat'd bulk, the cap, the split
        // suggestion and its placement after the transcript are all pinned,
        // so a weakened annotation or a Refused-block-only reorder goes red.
        assert!(
            ctx.contains("超过硬读界"),
            "the refusal must name the over-cap cause: {ctx}"
        );
        assert!(
            ctx.contains("约 51 MiB") && ctx.contains("硬读界（50 MiB）"),
            "the refusal must state the actual bulk and the cap: {ctx}"
        );
        assert!(
            ctx.contains("拆分"),
            "the refusal must suggest splitting for Boss: {ctx}"
        );
        let ref_transcript_at = ctx.find("完整对话记录").expect("transcript lane present");
        let refusal_at = ctx
            .find("【AI 应对·最新产物")
            .expect("refusal block present");
        assert!(
            ref_transcript_at < refusal_at,
            "the refusal block is also appended after the transcript"
        );
        assert!(
            !ctx.contains('\0'),
            "no byte of the oversize artifact may enter the context"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 审阅 P2 @c26e9ba33（身份耦合）：召唤锚定可读的 A（focus），而消息里
    /// 最后写入的是超帽的 B——build_context 必须读锚定的 A（Read 状态、A 的
    /// 内容），不得独立重取 last-write 把 B 的拒读冠进 A 的评审。这与
    /// build_reconcile_context 的 pairing 披露（round-4/5）同源，此处把披露
    /// 变成行为钉。
    #[test]
    fn build_context_reads_the_anchored_identity_not_the_last_write() {
        let dir =
            std::env::temp_dir().join(format!("pinvou-review-anchored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp workspace");
        std::fs::write(dir.join("a.md"), "锚定产物甲的内容").expect("readable anchor fixture");
        let big = dir.join("b.txt");
        std::fs::File::create(&big)
            .and_then(|f| f.set_len(crate::features::files::MAX_ARTIFACT_TEXT_BYTES + 1))
            .expect("sparse oversize fixture");

        let messages = vec![
            user_text("一句短需求"),
            assistant_tool("w1", "File", json!({"action": "write", "path": "a.md"})),
            assistant_tool("w2", "File", json!({"action": "write", "path": "b.txt"})),
        ];
        // 锚定 A：读 A 的内容，而不是最后写入的 B 的拒读。
        let (ctx, read) = build_context(&messages, &dir, Some("a.md"));
        assert_eq!(
            read,
            ArtifactReadState::Read,
            "the anchored readable artifact must be read"
        );
        assert!(
            ctx.contains("锚定产物甲的内容"),
            "the anchored artifact's content must feed: {ctx}"
        );
        assert!(
            !ctx.contains("未读入") && !ctx.contains("超过硬读界"),
            "B's refusal must not ride in A's review: {ctx}"
        );
        // 反向对照：同一消息流不锚定（None）保持 last-write 推导——读到 B 的
        // 拒读。这钉住「Some 才锚定」的语义，防止锚定分支被静默改成永远重取。
        let (latest_ctx, latest_read) = build_context(&messages, &dir, None);
        assert_eq!(
            latest_read,
            ArtifactReadState::Refused,
            "the unanchored lane keeps the last-write derivation: {latest_ctx}"
        );
        assert!(
            !latest_ctx.contains("锚定产物甲的内容"),
            "the unanchored lane must not read the earlier artifact: {latest_ctx}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 审阅 P2 @c26e9ba33（结果处理）：已知拒读的 pass 必须在源头压回
    /// continue——「账目全闭 → pass」与「无产物证据不得判闭合 → continue」
    /// 两条指令可以被 pass+「产物未读」trace 同时满足，未读产物不得以 pass
    /// 徽章入 UI/账目。summon 走真 HTTP 无法单测，钳制规则独立成纯函数后
    /// 此处行为钉护（与悟镜头源钉同一纪律）。
    #[test]
    fn clamp_refused_pass_blocks_a_pass_on_an_unread_artifact() {
        // 拒读 + pass → 压回 continue。
        assert_eq!(
            clamp_refused_pass(Some("pass"), ArtifactReadState::Refused),
            Some("continue".to_string()),
            "an unread artifact must not pass"
        );
        // 拒读 + continue 原样保留（模型已经守约，不二次改写）。
        assert_eq!(
            clamp_refused_pass(Some("continue"), ArtifactReadState::Refused),
            Some("continue".to_string())
        );
        // 拒读 + 无 verdict 保持 None（悟镜头契约不受钳制影响）。
        assert_eq!(clamp_refused_pass(None, ArtifactReadState::Refused), None);
        // 已读/无可读产物的 pass 原样透传——钳制只针对「产物存在但未读」。
        assert_eq!(
            clamp_refused_pass(Some("pass"), ArtifactReadState::Read),
            Some("pass".to_string())
        );
        assert_eq!(
            clamp_refused_pass(Some("pass"), ArtifactReadState::Absent),
            Some("pass".to_string())
        );
    }

    #[test]
    fn build_context_full_feeds_short_session() {
        let messages = vec![user_text("一句短需求")];
        let (ctx, read) = build_context(&messages, std::path::Path::new("/tmp"), None);
        assert_eq!(read, ArtifactReadState::Absent);
        assert!(ctx.contains("完整对话记录"), "短 session 应全喂: {ctx}");
        assert!(ctx.contains("[Boss] 一句短需求"));
    }

    #[test]
    fn build_context_projects_when_over_limit() {
        // Far over the limit: the fixture is twice FULL_FEED_CHAR_LIMIT
        // ("约束" is two chars per repeat), plus full_transcript's "[Boss] "
        // prefix — so this leg proves the degraded branch in the aggregate,
        // not the exact boundary. The <=/< boundary itself is pinned by
        // build_context_full_feeds_a_transcript_exactly_at_the_limit below.
        let big = "约束".repeat(FULL_FEED_CHAR_LIMIT);
        let messages = vec![user_text(&big)];
        let (ctx, _) = build_context(&messages, std::path::Path::new("/tmp"), None);
        assert!(
            ctx.starts_with("【Boss 需求】"),
            "超长应投影: 头部={}",
            &ctx[..30.min(ctx.len())]
        );
    }

    #[test]
    fn build_context_full_feeds_a_transcript_exactly_at_the_limit() {
        // The `<=` in the lane decision is load-bearing: a transcript of
        // exactly FULL_FEED_CHAR_LIMIT chars — including full_transcript's
        // 7-char "[Boss] " prefix — must take the full-feed branch, and a
        // single char more must project. The far-over fixture above cannot
        // distinguish `<=` from `<`, so this test is the boundary's pin.
        let body_len = FULL_FEED_CHAR_LIMIT - "[Boss] ".chars().count();
        let messages = vec![user_text(&"A".repeat(body_len))];
        let (ctx, _) = build_context(&messages, std::path::Path::new("/tmp"), None);
        assert!(
            ctx.contains("完整对话记录"),
            "exactly-at-limit must full-feed: head={}",
            &ctx[..40.min(ctx.len())]
        );
        assert!(
            !ctx.starts_with("【Boss 需求】"),
            "at-limit must not project"
        );

        let over = vec![user_text(&"A".repeat(body_len + 1))];
        let (ctx, _) = build_context(&over, std::path::Path::new("/tmp"), None);
        assert!(
            ctx.starts_with("【Boss 需求】"),
            "one-past-limit must project: head={}",
            &ctx[..40.min(ctx.len())]
        );
    }

    #[test]
    fn guard_remaps_unknown_issue_persona_to_primary() {
        let raw = ModelReview {
            personas: vec![PinvouPersona {
                id: "travel".into(),
                label: "旅行规划".into(),
                primary: true,
            }],
            alternates: vec!["budget".into()],
            trace: "有问题".into(),
            recommendations: vec![PinvouRecommendation {
                topic: "预算".into(),
                pick: "中档".into(),
                why: "稳妥".into(),
            }],
            issues: vec![
                PinvouIssue {
                    severity: "high".into(),
                    kind: "risk".into(),
                    persona: "legal".into(), // 不在 personas∪alternates
                    text: "x".into(),
                    suggestion: "y".into(),
                },
                PinvouIssue {
                    severity: "low".into(),
                    kind: "quality".into(),
                    persona: "budget".into(), // 在 alternates，保留
                    text: "z".into(),
                    suggestion: String::new(),
                },
            ],
            verdict: None,
            framework: vec![],
            coverage: vec![],
        };
        let r = apply_guard(raw, "zh-Hans");
        assert_eq!(r.issues[0].persona, "travel", "未知 persona 归到 primary");
        assert_eq!(r.issues[1].persona, "budget", "合法 persona 保留");
        assert!(r.guard_reasons.iter().any(|g| g.contains("legal")));
        assert_eq!(r.recommendations.len(), 1, "recommendations 透传保留");
    }

    #[test]
    fn guard_fills_empty_trace_for_clean_review() {
        let raw = ModelReview {
            personas: vec![PinvouPersona {
                id: "writing".into(),
                label: "文字编辑".into(),
                primary: true,
            }],
            trace: "  ".into(),
            issues: vec![],
            ..Default::default()
        };
        let r = apply_guard(raw, "zh-Hans");
        assert_eq!(r.trace, "看过了，没问题。");
    }

    /// 字面量钉（r18 评审 MAJOR-3）：投影/截断预算是行为测试的输入来源，
    /// 行为测试全部随常数相对构造，删钉或改值都会全绿穿过——值钉是唯一的牙。
    #[test]
    fn review_feed_budgets_stay_at_their_audited_values() {
        assert_eq!(FULL_FEED_CHAR_LIMIT, 96_000);
        assert_eq!(ARTIFACT_CHAR_LIMIT, 100_000);
        assert_eq!(FACT_PROJECTION_KEEP, 12);
        assert_eq!(FACT_PROJECTION_CHARS, 500);
    }

    fn review_test_bridge(base_url: &str) -> Pinvou3Bridge {
        use crate::platform::prefs::SavedModel;
        Pinvou3Bridge::test_fixture(Some(SavedModel {
            id: "review-test".to_string(),
            name: "review-test".to_string(),
            alias: None,
            preset: ModelPreset::OpenaiCompatible,
            context_window_tokens: None,
            max_output_tokens: None,
            reasoning_effort: None,
            model: "test-model".to_string(),
            base_url: base_url.to_string(),
            provider_kind: None,
            vendor: None,
            endpoint_mode: None,
            auth_mode: None,
            image_capability_override: Default::default(),
            vision_model_id: None,
            api_key: "test-key".to_string(),
            credential_ref: None,
            credential_state: Default::default(),
            has_secret: false,
            credential_action: None,
            first_run_synthesized: false,
        }))
    }

    fn clear_review_env() {
        for name in [
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
            "CODEWHALE_MAX_OUTPUT_TOKENS",
            "DEEPSEEK_MAX_OUTPUT_TOKENS",
            "PINVOU3_MAX_OUTPUT_TOKENS",
        ] {
            // SAFETY: caller holds crate::platform::paths::tests::ENV_LOCK.
            unsafe { std::env::remove_var(name) };
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn model_review_reads_bounded_body_success() {
        use crate::core::model_endpoint::models_mock;

        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
            "CODEWHALE_MAX_OUTPUT_TOKENS",
            "DEEPSEEK_MAX_OUTPUT_TOKENS",
            "PINVOU3_MAX_OUTPUT_TOKENS",
        ]);
        clear_review_env();
        let content = r#"{"personas":[],"trace":"ok"}"#;
        let response = json!({
            "choices": [{"message": {"content": content}}]
        })
        .to_string();
        let mock = models_mock::spawn(&[("/chat/completions", 200, response)]);
        let bridge = review_test_bridge(&mock.base_url);
        let review = model_review(&bridge, "prompt", "user")
            .await
            .expect("bounded review response parses");
        assert_eq!(review.trace, "ok");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn model_review_accepts_exact_cap_body() {
        use crate::core::model_endpoint::{BOUNDED_JSON_BODY_CAP_BYTES, models_mock};

        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
            "CODEWHALE_MAX_OUTPUT_TOKENS",
            "DEEPSEEK_MAX_OUTPUT_TOKENS",
            "PINVOU3_MAX_OUTPUT_TOKENS",
        ]);
        clear_review_env();
        let content = r#"{"personas":[],"trace":"ok"}"#;
        let response = json!({
            "choices": [{"message": {"content": content}}]
        })
        .to_string();
        let response = format!(
            "{response}{}",
            " ".repeat(BOUNDED_JSON_BODY_CAP_BYTES - response.len())
        );
        assert_eq!(response.len(), BOUNDED_JSON_BODY_CAP_BYTES);
        let mock = models_mock::spawn(&[("/chat/completions", 200, response)]);
        let bridge = review_test_bridge(&mock.base_url);
        let review = model_review(&bridge, "prompt", "user")
            .await
            .expect("a review body of exactly cap bytes must be accepted");
        assert_eq!(review.trace, "ok");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn model_review_rejects_oversized_and_interrupted_bodies() {
        use crate::core::model_endpoint::{BOUNDED_JSON_BODY_CAP_BYTES, models_mock};

        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
            "CODEWHALE_MAX_OUTPUT_TOKENS",
            "DEEPSEEK_MAX_OUTPUT_TOKENS",
            "PINVOU3_MAX_OUTPUT_TOKENS",
        ]);
        clear_review_env();

        let oversized = BOUNDED_JSON_BODY_CAP_BYTES + 1;
        let mock = models_mock::spawn_truncated("/chat/completions", 200, "", oversized);
        let bridge = review_test_bridge(&mock.base_url);
        let err = model_review(&bridge, "prompt", "user")
            .await
            .expect_err("over-cap Content-Length must be rejected");
        assert_eq!(
            err.to_string(),
            "parse chat/completions json: response too large or invalid JSON"
        );

        let mock = models_mock::spawn_truncated("/chat/completions", 200, "{\"choices\":", 512);
        let bridge = review_test_bridge(&mock.base_url);
        let err = model_review(&bridge, "prompt", "user")
            .await
            .expect_err("mid-stream disconnect must error");
        assert_eq!(
            err.to_string(),
            "parse chat/completions json: response stream interrupted"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn model_review_reports_mid_stream_timeout() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "DEEPSEEK_BASE_URL",
            "DEEPSEEK_MODEL",
            "DEEPSEEK_API_KEY",
            "DEEPSEEK_PROVIDER",
            "CODEWHALE_MAX_OUTPUT_TOKENS",
            "DEEPSEEK_MAX_OUTPUT_TOKENS",
            "PINVOU3_MAX_OUTPUT_TOKENS",
        ]);
        clear_review_env();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let head = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 512\r\nconnection: close\r\n\r\n{\"choices\":";
                let _ = stream.write_all(head).await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        let client = Client::builder()
            .timeout(Duration::from_millis(300))
            .build()
            .unwrap();
        let bridge = review_test_bridge(&format!("http://{addr}"));
        let err = model_review_with_client(&bridge, &client, "prompt", "user")
            .await
            .expect_err("mid-stream timeout must error");
        assert_eq!(
            err.to_string(),
            "parse chat/completions json: response timed out"
        );
    }

    #[test]
    fn review_body_read_error_preserves_failure_kind() {
        use crate::core::endpoint_discovery::BodyReadFail;

        assert_eq!(
            review_body_read_error(BodyReadFail::MidStreamTimeout).to_string(),
            "parse chat/completions json: response timed out"
        );
        assert_eq!(
            review_body_read_error(BodyReadFail::MidStream).to_string(),
            "parse chat/completions json: response stream interrupted"
        );
        assert_eq!(
            review_body_read_error(BodyReadFail::Unusable).to_string(),
            "parse chat/completions json: response too large or invalid JSON"
        );
    }
}
