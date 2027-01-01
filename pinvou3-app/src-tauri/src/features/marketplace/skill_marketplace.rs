// architecture-guard: allow-target-cfg -- the unix regression tests in this file (the round-32 review of PR #653 marker-classification fixtures: a 0o000 `.installed-from` must abort the one-shot import and make the flat migration and the unmarked-cache retirement leg preserve the dir fail-closed) need an unreadable-marker fixture; test-only inline cfg(unix)+PermissionsExt (same exemption precedent as store.rs / scope.rs / package_export.rs, review #455); a real read() probe guards against running as root, Windows is covered by link checks.
//! 技能市场管理器 — 管理 skill(SKILL.md 目录)的安装/卸载/上传导入。
//!
//! 与 MCP 工具市场([`crate::features::marketplace`])刻意分开:MCP 工具是 server 进程(改
//! mcp.json),技能是磁盘上的 SKILL.md 目录。Phase 2 第十刀起按包聚合落盘:
//! 市场技能住 `~/.pinvou3/bundles/<pkg-id>/skills/<name>/`（§4 一个包 = 一个
//! 目录 = 一个属主，包 id 推导复用 `bundle::skill_owner_package`）；内置释放
//! 技能（visual-design 等，非市场包）仍住 `~/.pinvou3/bundle/skills/`。
//! `.installed-from` 标记已退役——来源与内容指纹进 BundleStore（bundles.json）。
//!
//! 预置技能(government-writing/pptx/visualizer/ima-skills)随 app 编译进二进制(`include_dir`),从嵌入资源复制到包目录——这是底座聊天**唯一加载**的 pinvou3 私有
//! skill 目录(fork patch #41 砍掉了其余扫描路径)。安装入口为 MCP 工具的配套技能
//! 联动(见 `marketplace::companion_skills`:装「公文写作」gongwen MCP 时一并装
//! government-writing、装「PPT 生成」pptx MCP 时一并装 pptx),已无独立「技能」市场页;用户上传 zip 技能包能力保留。
//!
//! 更新机制:无版本号。install/update 时把目录树内容指纹写入 BundleStore 记录
//! (`content_fingerprint`)；列出技能（打开插件中心）时按「记录指纹 vs 当前嵌入
//! 资源指纹（上游更新）∪ 磁盘指纹 vs 记录指纹（本地改动）」判定
//! `update_available`，前端显示"更新"按钮,用户确认后走 `install` 的原子覆盖重装(保留启用状态)。
//! 上传技能无嵌入对应物,不参与检测。
//!
//! 为何不复用底座 `skills::install`:那条通路对 monorepo / 带 plugin.json / 超
//! 5MiB 的仓库一律拒装,且选路逻辑私有硬编码。此处只做"已知来源的精确落盘",
//! zip pass-1 的路径穿越/symlink/大小安全闸与统一插件包导入共用
//! `plugin_import::checked_zip_entry_path` (the size cap now delegates to
//! the foundation's `skills::install::add_entry_size`; the traversal/symlink
//! verdicts keep the zip crate sanitizer and the unix-mode facet; see the
//! equivalence pins registered in plugin_import).

use std::path::{Path, PathBuf};

use include_dir::{Dir, include_dir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::platform::paths;

/// 预置技能资源:编译进二进制。每个子目录(如 government-writing/ pptx/)是一个含 SKILL.md 的 skill。
static MARKETPLACE_DIR: Dir<'static> =
    include_dir!("$CARGO_MANIFEST_DIR/resources/common/skill-marketplace");

// Installed-from marker file name: reuses the foundation `skills::install`
// public constant (embedder contract: reference it instead of restating the
// literal, so a foundation rename/format change surfaces at compile time).
// Legacy-layout migration/sweep logic uses it to recognize historical
// marketplace skills; uninstall verifies it exists to avoid mistakenly
// deleting builtin/manually placed skills.
use deepseek_tui::skills::install::INSTALLED_FROM_MARKER;

/// 底座每次启动会清掉的已下线 skill 名;安装时拒绝撞名,免得装了被清。
pub(crate) const RETIRED_SKILL_NAMES: &[&str] = &[
    "legacy-ppt-workflow",
    "pinvou-review-plan",
    "pinvou-review-final",
];

// 预置技能清单 ----------------------------------------------------------------

#[derive(Debug, Clone)]
struct SkillManifest {
    /// 市场 key(前端/卸载用),也是 MARKETPLACE_DIR 下的子目录名
    id: &'static str,
    /// = SKILL.md frontmatter name = 落盘目录名
    skill_name: &'static str,
    title: &'static str,
    subtitle: &'static str,
    description: &'static str,
    /// lucide 图标名(前端映射成组件)
    icon: &'static str,
    /// Tailwind 渐变 class
    color: &'static str,
}

fn preset_manifests() -> &'static [SkillManifest] {
    &[
        SkillManifest {
            id: "government-writing",
            skill_name: "government-writing",
            title: "党政机关公文写作",
            subtitle: "通知/意见等法定文种，套话术、层级序号、自检",
            description: "撰写规范的党政机关公文（通知、意见…）：内置文种结构骨架、固定话术库、层级序号体系与立账核账自检，产出结构化公文内容。配合插件中心的「公文写作」工具即可直出 GB/T 9704 合规 .docx。",
            icon: "FileText",
            color: "bg-gradient-to-b from-red-500 to-rose-700",
        },
        SkillManifest {
            id: "pptx",
            skill_name: "pptx",
            title: "PPT 生成",
            subtitle: "本地直出可编辑 PowerPoint，套主题模板、真图表、带封面",
            description: "本地直出可编辑 PowerPoint（.pptx）：先列大纲确认，再按内容自动选主题（9 套）产结构化 deck，渲染器套主题模板生成真·可编辑图表、自带封面缩略图的演示文稿，数据不出机。配合插件中心的「PPT 生成」工具即可直出 .pptx。",
            icon: "Presentation",
            color: "bg-gradient-to-b from-orange-400 to-rose-500",
        },
        SkillManifest {
            id: "visualizer",
            skill_name: "visualizer",
            title: "数据分析可视化",
            subtitle: "Chart.js 仪表盘 / 图表分析 / HTML 可视化",
            description: "将结构化数据、表格汇总和业务指标转成符合 Pinvou 宿主体验的 HTML 可视化仪表盘。默认使用 Chart.js、无障碍 canvas、自定义图例、扁平配色，并通过 .html 产物卡交付。",
            icon: "LineChart",
            color: "bg-gradient-to-b from-blue-500 to-cyan-600",
        },
        SkillManifest {
            id: "package-author",
            skill_name: "package-author",
            title: "插件包标准化",
            subtitle: "把技能/MCP/函数整理成可上传的标准插件包",
            description: "把散乱的技能（SKILL.md）、MCP 服务或它们的组合整理成 Pinvou 商店可导入的标准插件包：补 plugin.json、补 mcp/manifest.json、补 SKILL.md frontmatter、生成图标、校验命名与布局，最后产出目录或 zip。",
            icon: "Package",
            color: "bg-gradient-to-b from-emerald-500 to-teal-700",
        },
        SkillManifest {
            id: "skill-author",
            skill_name: "skill-author",
            title: "技能创建",
            subtitle: "用户描述一句话，生成规范的 SKILL.md 技能",
            description: "把用户的一句话描述变成一个可用的技能（SKILL.md 目录）：生成 name/description/正文指令，校验命名与结构；需要交付成可上传插件包时，可继续按「插件包标准化」规则补 plugin.json、图标并导出标准包，最后询问用户是否安装。",
            icon: "Package",
            color: "bg-gradient-to-b from-violet-500 to-purple-700",
        },
        SkillManifest {
            id: "ima-skills",
            skill_name: "ima-skills",
            title: "腾讯 ima",
            subtitle: "IMA OpenAPI 笔记 / 知识库读取、写入、检索",
            description: "接入腾讯 ima OpenAPI，用本机凭据调用官方接口管理 IMA 笔记与知识库。凭据由 Pinvou 工具市场写入本机系统凭据，不需要在对话里粘贴 Token。",
            icon: "BookOpen",
            color: "bg-gradient-to-b from-sky-500 to-indigo-600",
        },
        SkillManifest {
            id: "tencent-docs-skill",
            skill_name: "tencent-docs",
            title: "腾讯文档",
            subtitle: "在线文档/表格/幻灯片/智能表格 创建、编辑、管理",
            description: "腾讯文档官方 MCP Skill（v1.0.41 适配版）：配合插件中心「腾讯文档 MCP」连接器使用，内置官方品类路由（智能文档/Word/Excel/PPT/思维导图/流程图/智能表格）与完整工具 API 参考。Token 由连接器写入本机系统凭据。",
            icon: "FileText",
            color: "bg-gradient-to-b from-blue-500 to-indigo-600",
        },
    ]
}

/// Preset alias: one preset names its marketplace id
/// differently from its frontmatter skill_name / on-disk directory
/// (tencent-docs-skill <-> tencent-docs) — one package, two names. The
/// consent vocabulary (card id, stored deny entries, gate registrations)
/// uses the marketplace id while the materialization layer scans directory
/// names, so the admission side must try the id alias for a directory that
/// no owner claim covers, or the standalone preset's deny entry never
/// matches and the skill materializes into initialized DenyAll scopes
/// despite the recorded deny (fail-open).
///
/// Deliberately NOT folded into `bundle::skill_owner_package`: for this
/// preset the owning MCP package id (tencent-docs) collides with the
/// directory name string itself, and that function also normalizes MCP
/// package ids on the save/remove paths, where aliasing would cross-fire
/// and rewrite one package's consent entries into the other's vocabulary.
pub(crate) fn preset_id_for_skill_name(skill_name: &str) -> Option<&'static str> {
    preset_manifests()
        .iter()
        .find(|m| m.skill_name == skill_name && m.id != m.skill_name)
        .map(|m| m.id)
}

/// Shared error copy for an unknown preset skill id, so the feature layer and
/// the command layer (which resolves the same lookup) surface one message.
pub(crate) fn unknown_preset_skill_error(skill_id: &str) -> String {
    format!("未知预置技能 '{skill_id}'")
}

// 前端展示态 ------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketplaceSkillInfo {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub icon: String,
    pub color: String,
    pub installed: bool,
    /// true = 用户上传的(非预置),前端用默认图标渲染。
    pub user_uploaded: bool,
    /// true = 已安装预置技能的磁盘内容与当前嵌入资源不一致(App 升级带来新版,
    /// 或本地被改过),前端据此显示"更新"按钮;更新=覆盖重装,用户确认后执行。
    /// 无版本号概念:打开商店列表时做无状态目录树比对(见
    /// `SkillMarketplaceManager::preset_update_available`)。未安装/上传技能恒 false。
    pub update_available: bool,
    /// 用户自定义展示名/说明覆盖的**原值**（仅上传技能；存于 bundles.json extra，
    /// 供前端编辑弹窗预填）。title/description 已是应用覆盖后的生效值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_description: Option<String>,
}

// 停用开关(按模式 scope 持久化)------------------------------------------------
//
// 技能停用按会话模式 scope 持久化到统一 `~/.pinvou3/disabled_bundles.json`
// (`{scopes: {<mode>: [...]}, initialized: [...]}`,scope 键即模式名,与连接器
// 开关同构),过滤职责移交
// **按会话拼的组合 skills_dir**(`features/assistant/skill_materialization.rs`):
// 组合目录内容 = 该会话 scope 的启用技能集,底座每轮重扫组合目录渲染
// `## Skills`。旧的全局进程级 `DISABLED_SKILLS` 通道已退役；组合目录为空时
// 整个块不渲染,路径泄露面随之封闭。
// companion 联动(禁用连接器 → 其配套技能一并隐藏)保留,改在组合目录计算时
// 按 scope 排除(见 `skill_materialization::disabled_skill_names_for`)。

// Manager ---------------------------------------------------------------------

pub struct SkillMarketplaceManager {
    /// 包目录根：市场技能落 `bundles/<pkg-id>/skills/<skill-name>/`（§4）
    packages_root: PathBuf,
    /// 旧扁平布局 `bundle/skills/`（内置释放技能仍住这里；迁移前市场技能残留
    /// 由读路径回退兼容，见 `find_skill_dir`）。
    legacy_skills_dir: PathBuf,
    /// bundles.json 写入口（Phase 2 起为安装态/来源/指纹的登记处；写失败不翻盘
    /// 主操作，fail loud 到日志）
    bundle_store: super::store::BundleStore,
    /// 回收站写入口（Upload 来源卸载 = 整包搬入回收站，用户唯一副本不删）
    recycle_bin: super::recycle_bin::RecycleBin,
}

/// Builtin-ownership predicate for the skill lane (review round-3 M2): a
/// skill is pinned to the feature-switch mechanism only when a builtin
/// package actually CLAIMS it — the owner package differs from the skill
/// itself, same shape as the import pipeline's ownership check
/// (`owner != skill_name && owner != id`). Self-claim (`skill_owner_package`
/// identity fallback) is not ownership: a standalone user skill that happens
/// to share a builtin package id stays uninstallable instead of wedging as
/// "belongs to builtin plugin".
pub(crate) fn builtin_claims_skill(skill_id: &str) -> bool {
    let owner_package = super::scope::to_package_id(skill_id);
    let skill_name = skill_id.strip_prefix("skill:").unwrap_or(skill_id);
    owner_package != skill_name && super::builtin::is_builtin_tool(&owner_package)
}

impl SkillMarketplaceManager {
    pub fn new() -> Self {
        Self {
            packages_root: paths::bundles_root(),
            legacy_skills_dir: paths::bundle_skills_dir(),
            bundle_store: super::store::BundleStore::new(),
            recycle_bin: super::recycle_bin::RecycleBin::new(),
        }
    }

    /// 测试用：三套根都指到同一临时目录下，不碰真实 ~/.pinvou3。
    /// 认领（`skill_owner_package` → `bundle_installed`）经全局 env 读家目录，
    /// 须持 ENV_LOCK 与 env-mutating 测试串行——否则并行窗口内认领翻转，
    /// `package_skill_dir` 推导结果不稳定（测试间互相制造 flaky）。
    #[cfg(test)]
    fn with_roots(dir: PathBuf) -> LockedSkillManager {
        LockedSkillManager {
            _guard: crate::platform::paths::tests::ENV_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner()),
            inner: Self {
                packages_root: dir.join("bundles"),
                legacy_skills_dir: dir.join("bundle/skills"),
                bundle_store: super::store::BundleStore::with_file(dir.join("bundles.json")),
                recycle_bin: super::recycle_bin::RecycleBin::with_roots(dir.clone()),
            },
        }
    }

    /// 技能所属包目录：`bundles/<owner>/skills/<skill-name>`（属主推导复用
    /// `bundle::skill_owner_package`，与注册表同口径）。
    fn package_skill_dir(&self, skill_name: &str) -> PathBuf {
        self.packages_root
            .join(super::bundle::skill_owner_package(skill_name))
            .join("skills")
            .join(skill_name)
    }

    /// 已装技能目录定位：认领包目录 → 其余 `bundles/*/skills/<name>` 滞留副本
    /// （认领翻转/迁移失败留下的，see `package_candidate_dirs`）→ 旧扁平布局
    /// `bundle/skills/<name>` 回退读取——一次性迁移
    /// （`migrate_flat_skills_layout`）失败或目标已存在时保留旧位置，读路径在此
    /// 兜底，避免迁移失败/认领翻转后 is_installed / list / uninstall 与技能失联。
    pub(crate) fn find_skill_dir(&self, skill_name: &str) -> Option<PathBuf> {
        for cand in self.package_candidate_dirs(skill_name) {
            if cand.is_dir() {
                return Some(cand);
            }
        }
        let legacy_path = self.legacy_skills_dir.join(skill_name);
        if legacy_path.is_dir() {
            return Some(legacy_path);
        }
        None
    }

    /// 前端列表:预置技能(带 installed 状态) + 用户上传的技能（BundleStore 里
    /// `source=Upload` 的记录——`.installed-from` 标记已退役，登记即来源）。
    pub fn list_skills(&self) -> Vec<MarketplaceSkillInfo> {
        let presets = preset_manifests();
        let mut out: Vec<MarketplaceSkillInfo> = presets
            .iter()
            .map(|m| MarketplaceSkillInfo {
                id: m.id.to_string(),
                title: m.title.to_string(),
                subtitle: m.subtitle.to_string(),
                description: m.description.to_string(),
                icon: m.icon.to_string(),
                color: m.color.to_string(),
                installed: self.is_installed(m.skill_name),
                user_uploaded: false,
                update_available: self.preset_update_available(m),
                display_name: None,
                display_description: None,
            })
            .collect();

        // 上传技能：store 记录驱动（读失败回退为空列表 + warn，与 installed
        // 反转的回退纪律一致）
        match self.bundle_store.records() {
            Ok(records) => {
                for record in records {
                    if !matches!(record.source, super::store::BundleSource::Upload(_)) {
                        continue;
                    }
                    let Some(dir) = self.find_skill_dir(&record.id) else {
                        continue; // 登记在、目录不在（已卸载/迁移异常）→ 不列
                    };
                    if !dir.join("SKILL.md").is_file() {
                        continue;
                    }
                    // User-defined display overrides (bundles.json extra) win;
                    // an empty/missing key falls back to the current behavior
                    // (title = uploaded filename without extension → record id,
                    // description = SKILL.md frontmatter). Records are already
                    // filtered to the Upload source, and this override lookup
                    // shares `apply_display_override` with the other two lists
                    // (list_tools / list_bundles).
                    let (display_name, display_description) =
                        super::store::apply_display_override(&record, None, None);
                    out.push(MarketplaceSkillInfo {
                        id: record.id.clone(),
                        title: display_name
                            .clone()
                            .or_else(|| super::store::upload_display_fallback(&record))
                            .unwrap_or_else(|| record.id.clone()),
                        // 空 subtitle 让前端回退三语 localized 文案(上传技能无自有副标题)
                        subtitle: String::new(),
                        // 解析 SKILL.md frontmatter description 展示;缺失则空
                        description: display_description.clone().unwrap_or_else(|| {
                            read_skill_description(&dir.join("SKILL.md")).unwrap_or_default()
                        }),
                        icon: "Package".to_string(),
                        color: "bg-gradient-to-b from-slate-400 to-slate-600".to_string(),
                        installed: true,
                        user_uploaded: true,
                        // 上传技能无嵌入对应物,不参与更新检测
                        update_available: false,
                        display_name,
                        display_description,
                    });
                }
            }
            Err(e) => log::warn!("[skill-marketplace] BundleStore 读取失败，上传技能列表为空: {e}"),
        }
        out
    }

    fn is_installed(&self, skill_name: &str) -> bool {
        self.find_skill_dir(skill_name)
            .is_some_and(|d| d.join("SKILL.md").is_file())
    }

    /// 预置技能"可更新"检测（刀十起基于内容指纹）：
    /// - 记录指纹 ≠ 当前嵌入资源指纹 → 上游更新（App 升级带入新版）；
    /// - 磁盘指纹 ≠ 记录指纹 → 本地被改过（完整性视角，重装即复原）；
    /// - 无指纹记录（旧版安装/异常态）回退「磁盘 vs 嵌入」直比（与指纹同一豁免口径）。
    /// 未安装恒 false；磁盘遍历失败按 true 处理（提示可更新,重装即自愈）。
    fn preset_update_available(&self, m: &SkillManifest) -> bool {
        let Some(dir) = self.find_skill_dir(m.skill_name) else {
            return false;
        };
        if !dir.join("SKILL.md").is_file() {
            return false;
        }
        let Ok(disk_fp) = dir_fingerprint(&dir) else {
            return true;
        };
        let embedded_fp = embedded_skill_fingerprint(m);
        let record_fp = self
            .bundle_store
            .get(m.id)
            .ok()
            .flatten()
            .and_then(|r| r.content_fingerprint);
        match (record_fp, embedded_fp) {
            (Some(record_fp), Some(embedded_fp)) => {
                record_fp != embedded_fp || disk_fp != record_fp
            }
            (None, Some(embedded_fp)) => disk_fp != embedded_fp,
            _ => false,
        }
    }

    /// Market ids of installed skills (presets and user uploads). Source of the
    /// "deny all installed skills by default" fallback set for an uninitialized
    /// code scope (see `scope::load_disabled_bundles_for`), plus the display/list
    /// paths.
    ///
    /// Deliberately does not go through `list_skills`: that assembly path computes
    /// a directory-tree SHA-256 fingerprint per installed preset skill
    /// (`preset_update_available`); these paths only care about install state.
    /// Lenient read: a per-entry IO failure counts as "not installed" and is
    /// swallowed — fine for display/list paths. In the consent gate a miss
    /// errs toward "not known", i.e. toward REGISTRATION (over-denial,
    /// fail-closed), so the leniency is safe there too. The
    /// DenyAll default computation must still use `installed_skill_ids_strict`.
    pub fn installed_skill_ids(&self) -> Vec<String> {
        let mut out: Vec<String> = preset_manifests()
            .iter()
            .filter(|m| self.is_installed(m.skill_name))
            .map(|m| m.id.to_string())
            .collect();
        match self.bundle_store.records() {
            Ok(records) => {
                for record in records {
                    if !matches!(record.source, super::store::BundleSource::Upload(_)) {
                        continue;
                    }
                    if self.is_installed(&record.id) {
                        out.push(record.id);
                    }
                }
            }
            Err(e) => log::warn!(
                "[skill-marketplace] failed to read BundleStore; installed_skill_ids falls back to bundled skills only: {e}"
            ),
        }
        out
    }

    /// Strict variant of `installed_skill_ids`, used only by the DenyAll default
    /// deny-list computation (`resolve_scope_disabled_ids`); display/list paths
    /// keep the lenient read. Returns `(ids, degraded)`:
    ///
    /// - `degraded = false`: `ids` is the trusted full set, with the same id
    ///   vocabulary as the lenient path (preset market ids / upload skill names).
    /// - `degraded = true`: some probe could not distinguish "installed" from
    ///   "absent" (permissions / transient IO, #531), so `ids` may be missing
    ///   installed skills. The caller must then blanket over-deny — see
    ///   `scope::resolve_scope_disabled_ids`, which unions the owner packages
    ///   of all preset skills and all store-known upload records (a superset of
    ///   everything this enumeration can name).
    ///
    /// Accepted residuals, logged loudly when hit: with an unreadable bundle
    /// store the upload population itself is unknowable, and a *missing* store
    /// file reads as "no uploads" (a fresh install is indistinguishable from an
    /// empty registry). A packages root that is structurally not a directory
    /// (NotFound / ENOTDIR family) answers "no skills on disk" without
    /// degrading.
    pub(crate) fn installed_skill_ids_strict(&self) -> (Vec<String>, bool) {
        let mut degraded = false;
        // A packages-root read failure (non-structural) blinds both the
        // claimed-dir context checks and the straggler-copy scan.
        if let Err(e) = std::fs::read_dir(&self.packages_root) {
            if !matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) {
                log::warn!(
                    "[skill-marketplace] failed to scan {} ({e}); DenyAll default degrades (over-deny)",
                    self.packages_root.display()
                );
                degraded = true;
            }
        }
        let mut ids: Vec<String> = Vec::new();
        for m in preset_manifests() {
            if probe_installed_by_name(self, m.skill_name, &mut degraded) {
                ids.push(m.id.to_string());
            }
        }
        // Uploads: an unreadable store makes the population unknowable (no
        // recoverable truth) → degrade. A missing skill dir still reads as
        // "uninstalled" (same semantics as the lenient path); only a failed
        // probe degrades.
        match self.bundle_store.records() {
            Ok(records) => {
                for record in records {
                    if !matches!(record.source, super::store::BundleSource::Upload(_)) {
                        continue;
                    }
                    if probe_installed_by_name(self, &record.id, &mut degraded) {
                        ids.push(record.id.clone());
                    }
                }
            }
            Err(e) => {
                log::warn!(
                    "[skill-marketplace] failed to read the bundle store; upload skills unenumerable ({e}); DenyAll default degrades (over-deny)"
                );
                degraded = true;
            }
        }
        (ids, degraded)
    }

    /// Market ids of all preset skills (compile-time embedded manifests, disk
    /// independent). The DenyAll default computation blanket-unions their owner
    /// packages into the deny set when enumeration degrades (over-denial
    /// fallback).
    pub(crate) fn preset_skill_ids() -> impl Iterator<Item = String> {
        preset_manifests().iter().map(|m| m.id.to_string())
    }

    /// Market ids of user-uploaded skills, read leniently from the bundle store
    /// (a failing store yields an empty list). Used only by the DenyAll default
    /// computation's degraded blanket union in `resolve_scope_disabled_ids`, to
    /// keep possibly-installed upload owner packages denied when per-skill
    /// probes are blinded (e.g. by an unreadable packages root).
    pub(crate) fn uploaded_skill_ids(&self) -> Vec<String> {
        self.bundle_store
            .records()
            .unwrap_or_default()
            .into_iter()
            .filter(|record| matches!(record.source, super::store::BundleSource::Upload(_)))
            .map(|record| record.id)
            .collect()
    }

    fn preset(&self, id: &str) -> Option<&'static SkillManifest> {
        preset_manifests().iter().find(|m| m.id == id)
    }

    /// 安装预置技能:从嵌入资源复制到 `bundles/<owner>/skills/<name>/`
    /// （原子:.tmp → rename；owner 由 `bundle::skill_owner_package` 推导）。
    /// `.installed-from` 标记已退役——来源与内容指纹写入 BundleStore 记录。
    pub fn install(&self, skill_id: &str) -> Result<(), String> {
        let m = self
            .preset(skill_id)
            .ok_or_else(|| unknown_preset_skill_error(skill_id))?;
        if RETIRED_SKILL_NAMES.contains(&m.skill_name) {
            return Err(format!("技能名 '{}' 与已下线内置冲突", m.skill_name));
        }
        let src = MARKETPLACE_DIR
            .get_dir(m.id)
            .ok_or_else(|| format!("嵌入资源缺失: {}", m.id))?;

        let dest = self.package_skill_dir(m.skill_name);
        // bundles/<owner>/skills/<name> is joined from the root, so it always
        // has a parent; still fall back to an error return.
        let Some(parent) = dest.parent() else {
            return Err(format!(
                "skill package dir has no parent: {}",
                dest.display()
            ));
        };
        // Round-51 review: install was the one preset-skill lane that held no
        // `import_lock_for` at all — its fixed `{}.tmp` staging and the
        // remove-dest → rename tail could interleave with a concurrent
        // uninstall / display-meta edit in-process, and with ANY second
        // process (the CLI's `plugins skills install`) cross-process. Hold
        // the same id lock as uninstall/import_legacy/display-meta, keyed on
        // the destination name, plus the cross-process market file lock, in
        // the shared order (import_lock → market file lock → store file
        // lock) through the end of the function.
        let import_lock = super::plugin_import::import_lock_for(m.skill_name);
        let _import_lock_guard = import_lock.lock().unwrap_or_else(|p| p.into_inner());
        let _market_lock = super::plugin_import::MarketplaceWriteLock::acquire_map_err()?;
        std::fs::create_dir_all(parent).map_err(|e| format!("创建包 skills 目录: {e}"))?;
        let staged = parent.join(format!("{}.tmp", m.skill_name));
        let _ = std::fs::remove_dir_all(&staged);
        std::fs::create_dir_all(&staged).map_err(|e| format!("创建暂存目录: {e}"))?;

        let result = (|| -> Result<String, String> {
            extract_embedded_subdir(src, m.id, &staged)
                .map_err(|e| format!("解包嵌入资源: {e}"))?;
            // 校验 SKILL.md 存在 + name 与预期一致
            let name = read_skill_name_for_import(&staged.join("SKILL.md"))?;
            if name != m.skill_name {
                return Err(format!(
                    "SKILL.md name '{name}' 与预期 '{}' 不符",
                    m.skill_name
                ));
            }
            dir_fingerprint(&staged).map_err(|e| format!("计算内容指纹: {e}"))
        })();
        let fingerprint = match result {
            Ok(fp) => fp,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&staged);
                return Err(e);
            }
        };

        // 登记（预置 source=Preset + 内容指纹；更新走同一 install 管线，
        // upsert_preserving 保留首次安装时间）。
        let mut record =
            super::store::BundleRecord::installed_now(m.id, super::store::BundleSource::Preset);
        record.content_fingerprint = Some(fingerprint);
        self.land_staged_and_register(&staged, &dest, m.skill_name, record, "install")
    }

    /// Land the staged skill dir at `dest` and register it: delete-then-rename
    /// (abort rather than leave a half-deleted old dir; same discipline as
    /// mcp_catalog::release_package), sweep other physical copies (one skill keeps
    /// exactly one market copy), upsert the store record (failure only logs; the
    /// landed directory is authoritative). Caller holds the per-id import lock;
    /// any failure removes `staged`.
    fn land_staged_and_register(
        &self,
        staged: &Path,
        dest: &Path,
        skill_name: &str,
        record: super::store::BundleRecord,
        ctx: &str,
    ) -> Result<(), String> {
        // 与 mcp_catalog::release_package 同一纪律：删旧目录失败即中止（吞错误
        // 会让"删一半"的残缺目录静默残留，rename 也必然失败）。
        if dest.exists() {
            std::fs::remove_dir_all(dest).map_err(|e| {
                let _ = std::fs::remove_dir_all(staged);
                format!("清理旧技能目录失败（已中止，原目录可能部分删除）: {e}")
            })?;
        }
        std::fs::rename(staged, dest).map_err(|e| {
            let _ = std::fs::remove_dir_all(staged);
            format!("落盘: {e}")
        })?;

        // 一个技能只留一份市场副本：清扫认领翻转滞留/双份安装的其余物理副本
        // （F2：独立安装后又装 companion MCP；F3：迁移 kept 留下的双份）。
        self.sweep_duplicate_skill_dirs(skill_name, dest);

        // 失败只记日志，目录落盘仍是权威。
        let id = record.id.clone();
        if let Err(e) = self.bundle_store.upsert_preserving(record) {
            log::warn!("[skill-marketplace] bundles.json 镜像写入失败（{ctx} {id}）: {e}");
        }
        Ok(())
    }

    /// `bundles/*/skills/<name>` 的全部候选（认领目录 + 其余包目录下的滞留
    /// 副本）。认领（`skill_owner_package`）随安装态时变，认领翻转/迁移失败/
    /// 双份安装都会留下与现算认领不一致的物理副本（F1/F2）；按包聚合布局本身
    /// 即市场属主契约，扫描只用于定位/删除市场副本，不碰用户目录。
    fn package_candidate_dirs(&self, skill_name: &str) -> Vec<PathBuf> {
        let mut out = vec![self.package_skill_dir(skill_name)];
        if let Ok(entries) = std::fs::read_dir(&self.packages_root) {
            for entry in entries.flatten() {
                let cand = entry.path().join("skills").join(skill_name);
                if cand.is_dir() && !out.contains(&cand) {
                    out.push(cand);
                }
            }
        }
        out
    }

    /// 落盘后清扫同名技能的其余物理副本，保证一个技能只有一份市场副本：
    /// 其余 `bundles/*/skills/<name>`（滞留/双份）与带市场标记的旧扁平目录
    /// 一律删除。Unmarked legacy flat dirs are not touched here — but note
    /// `bundle/skills/` is a builtin-managed area, not protected user storage:
    /// its unmarked residue is converged by self-heal step 4, and hand-placed
    /// user skills belong in `~/.pinvou3/user/skills/`.
    fn sweep_duplicate_skill_dirs(&self, skill_name: &str, keep: &Path) {
        for dir in self.package_candidate_dirs(skill_name) {
            if dir == *keep || !dir.is_dir() {
                continue;
            }
            if let Err(e) = std::fs::remove_dir_all(&dir) {
                log::warn!(
                    "[skill-marketplace] 清扫重复技能副本失败（{}）: {e}",
                    dir.display()
                );
                continue;
            }
            if let Some(skills_parent) = dir.parent() {
                let _ = std::fs::remove_dir(skills_parent); // 仅空目录能删掉
                if let Some(pkg_dir) = skills_parent.parent() {
                    let _ = std::fs::remove_dir(pkg_dir);
                }
            }
        }
        let legacy = self.legacy_skills_dir.join(skill_name);
        if legacy != *keep && legacy.is_dir() && legacy.join(INSTALLED_FROM_MARKER).is_file() {
            if let Err(e) = std::fs::remove_dir_all(&legacy) {
                log::warn!(
                    "[skill-marketplace] 清扫旧布局技能副本失败（{}）: {e}",
                    legacy.display()
                );
            }
        }
    }

    /// 自愈对账（名称无关，按**归属证明**判定残旧；各发行版构建自动适配——
    /// 判定只依赖「本构建内嵌什么 / 登记在册什么 / CLI 门控静态所有什么」，
    /// 不使用任何硬编码技能名单）。启动路径在技能布局迁移之后、CLI gates 之前
    /// 调用。返回报告供启动标记观测。
    ///
    /// 1. **认领错位归位**：`bundles/<pkg>/skills/<name>` 的活认领（
    ///    `skill_owner_package`，随安装态时变）≠ pkg → 正确位置已有副本则去重
    ///    删除（按包聚合布局 = 市场属主契约），无则移动归位（保留用户安装；
    ///    rename 失败保留，下个启动周期重试）。
    /// 2. **孤儿副本清理**：`bundles/` 下技能目录无 BundleStore 记录、非预置
    ///    技能（可重释放）、非 CLI 门控静态所有 → 残旧删除。store 不可读 →
    ///    整段跳过（fail-closed：登记丢失时不得误删用户安装）。
    /// 3. **瘫记录清理**：Upload 记录但任何候选位置都找不到目录 → 内容不可
    ///    再生，记录即死配置，删除（Preset/Builtin 保留：可重释放/再装）。
    /// 4. **Builtin-release convergence**: unmarked, unrecorded dirs under
    ///    `bundle/skills/` that are not in this build's embedded builtin set
    ///    `builtin_released` are deleted as stale residue. Another edition
    ///    embedding a same-named skill keeps it
    ///    via its own builtin set — the essential difference from a name-list
    ///    cleanup. Marked dirs are left to the layout migration.
    ///    `bundle/skills/` is a builtin-managed area, not user storage:
    ///    hand-placed user skills belong in `~/.pinvou3/user/skills/`.
    ///
    /// **Package-layout ownership guard** (applies to steps 1-3): a package dir
    /// carrying `plugin.json` (always landed by `plugin_import`) or an `mcp/`
    /// sibling owns its whole `skills/` subtree — plugin packages may contain
    /// multiple skills whose names differ from the single registered package
    /// id, and pure-MCP uploads have no skill dir at all. Name-based
    /// rehome/orphan/stale-record heuristics must never touch package-owned
    /// content, otherwise user uploads are destroyed within two launches.
    pub fn self_heal_skills(&self, builtin_released: &[&str]) -> SkillSelfHealReport {
        // 锁序：认领归位/去重、孤儿与退役目录删除、瘫记录清理动的是 bundles/
        // 下的市场目录与登记，与市场写者同持跨进程市场写锁（boot 从 extraction
        // 进入时未持其他市场锁，这里是真实获取；flock 之上有事务锁的调用方按
        // 持有深度 join），store file_lock 在其后取。本函数返回报告而非
        // Result：获取失败只能警告并按空报告跳过本轮——自愈每个启动周期重跑，
        // 锁只在写者秒级暂存窗口内被占用，缺一轮安全，不得因此中断启动。
        let _market_write_lock = match super::plugin_import::MarketplaceWriteLock::acquire() {
            Ok(lock) => lock,
            Err(e) => {
                log::warn!(
                    "[skill-marketplace] 创建市场写入锁失败，本轮自愈对账跳过（下个启动周期重试）: {e}"
                );
                return SkillSelfHealReport::default();
            }
        };
        let mut report = SkillSelfHealReport::default();
        // Fail-closed when the store is unreadable OR missing: a missing
        // bundles.json yields an empty record set that is indistinguishable
        // from "everything is an orphan" — with user content on disk, steps
        // 2-4 would mass-delete it. (Startup runs import_legacy before
        // self-heal, so a missing file means the registry was lost, not that
        // nothing was ever installed.)
        let records = if self.bundle_store.file_path().is_file() {
            match self.bundle_store.records() {
                Ok(recs) => Some(recs),
                Err(_) => {
                    // fail-closed：登记读不出时只做不依赖登记的错位归位
                    log::warn!("[skill-marketplace] BundleStore 不可读，自愈仅执行认领错位归位");
                    None
                }
            }
        } else {
            log::warn!(
                "[skill-marketplace] bundles.json 缺失，自愈仅执行认领错位归位（fail-closed）"
            );
            None
        };

        // 1 + 2：扫描 bundles/<pkg>/skills/<name>。本轮归位落入的目标目录跳过
        // 当轮孤儿判定（read_dir 顺序不定，归位目标可能在本轮稍后被扫到；
        // 无记录的归位副本留给下轮对账，不在同轮边搬边删）。
        let mut rehomed_this_run: Vec<PathBuf> = Vec::new();
        if let Ok(pkgs) = std::fs::read_dir(&self.packages_root) {
            for pkg_entry in pkgs.flatten() {
                let pkg = pkg_entry.file_name().to_string_lossy().into_owned();
                let pkg_path = pkg_entry.path();
                // Package-layout ownership guard: plugin-import packages
                // (plugin.json) and MCP-bearing packages (mcp/ sibling) own
                // their skills/ subtree regardless of skill dir names —
                // multi-skill packages and plugin.json id != skill name layouts
                // register only one record (the package id), so the name-based
                // heuristics below would rehome/delete user content.
                if pkg_path.join("plugin.json").is_file() || pkg_path.join("mcp").is_dir() {
                    continue;
                }
                let skills_dir = pkg_path.join("skills");
                let Ok(rd) = std::fs::read_dir(&skills_dir) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let dir = entry.path();
                    if !dir.is_dir() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !is_safe_skill_name(&name) {
                        continue;
                    }
                    let owner = super::bundle::skill_owner_package(&name);
                    if owner != pkg {
                        // 1. 错位归位/去重
                        let dest = self.packages_root.join(&owner).join("skills").join(&name);
                        if dest.is_dir() {
                            if std::fs::remove_dir_all(&dir).is_ok() {
                                report.deduped.push(format!("{pkg}/{name}"));
                            }
                        } else {
                            let staged_ok = dest
                                .parent()
                                .map(|p| std::fs::create_dir_all(p).is_ok())
                                .unwrap_or(false);
                            match staged_ok.then(|| std::fs::rename(&dir, &dest)) {
                                Some(Ok(())) => {
                                    rehomed_this_run.push(dest);
                                    report
                                        .rehomed
                                        .push(format!("{pkg}/{name} → {owner}/{name}"));
                                }
                                _ => log::warn!(
                                    "[skill-marketplace] 错位技能归位失败（{} → {}），下个启动周期重试",
                                    dir.display(),
                                    dest.display()
                                ),
                            }
                        }
                        continue;
                    }
                    // 2. 孤儿（无记录 + 非预置 + 非 CLI 静态所有 + 非本轮归位）
                    if let Some(recs) = &records {
                        if !self.has_install_record(recs, &name)
                            && self.preset_by_skill_name(&name).is_none()
                            && super::bundle::cli_bundle_of_skill(&name).is_none()
                            && !rehomed_this_run.iter().any(|d| d == &dir)
                            && std::fs::remove_dir_all(&dir).is_ok()
                        {
                            report.removed_orphan_dirs.push(format!("{pkg}/{name}"));
                        }
                    }
                }
                // 清理腾空的 skills/ 与包目录（仅空目录能删掉）
                let _ = std::fs::remove_dir(&skills_dir);
                let _ = std::fs::remove_dir(pkg_entry.path());
            }
        }

        if let Some(recs) = &records {
            // 3. 瘫记录（Upload 且无目录）
            for record in recs {
                if !matches!(record.source, super::store::BundleSource::Upload(_)) {
                    continue;
                }
                // Package-layout ownership guard: plugin_import registers one
                // record per package whose id is the package id — not
                // necessarily a skill dir name (multi-skill packages,
                // plugin.json id != skill names, pure-MCP uploads with no
                // skills/ at all). The existing package dir is the content
                // proof; only a record with neither skill dir nor package dir
                // is stale.
                if self.find_skill_dir(&record.id).is_none()
                    && !self.packages_root.join(&record.id).is_dir()
                    && self.bundle_store.remove(&record.id).is_ok()
                {
                    report.removed_stale_records.push(record.id.clone());
                }
            }

            // 4. 内置释放目录收敛
            if let Ok(rd) = std::fs::read_dir(&self.legacy_skills_dir) {
                for entry in rd.flatten() {
                    let dir = entry.path();
                    if !dir.is_dir() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !is_safe_skill_name(&name)
                        || builtin_released.contains(&name.as_str())
                        || dir.join(INSTALLED_FROM_MARKER).is_file()
                        || self.has_install_record(recs, &name)
                    {
                        continue;
                    }
                    if std::fs::remove_dir_all(&dir).is_ok() {
                        report.converged_builtin_dirs.push(name);
                    }
                }
            }
        }

        report
    }

    /// 技能是否有安装登记：记录 id = 目录名（上传/同名预置），或预置 id 与
    /// 技能名异名（如 tencent-docs-skill ↔ tencent-docs）时按预置 id 命中。
    fn has_install_record(&self, records: &[super::store::BundleRecord], skill_name: &str) -> bool {
        records.iter().any(|r| r.id == skill_name)
            || self
                .preset_by_skill_name(skill_name)
                .is_some_and(|m| records.iter().any(|r| r.id == m.id))
    }

    fn preset_by_skill_name(&self, skill_name: &str) -> Option<&'static SkillManifest> {
        preset_manifests()
            .iter()
            .find(|m| m.skill_name == skill_name)
    }

    /// 卸载:按**实际物理位置**删除（不按认领现算——认领随安装态时变，现算
    /// 会在认领翻转后算错目录、把滞留副本判成"非市场安装"，F1/F3）：
    /// - `bundles/*/skills/<name>` 全部候选副本（按包聚合布局 = 市场属主证明）；
    /// - legacy flat-layout residue is deleted only when it carries the
    ///   `.installed-from` marker. Unmarked `bundle/skills/` dirs are refused
    ///   here — that area is builtin-managed (unmarked residue there is
    ///   converged by self-heal step 4), and hand-placed user skills belong
    ///   in `~/.pinvou3/user/skills/`;
    /// - 目录已不存在（外部删除/安装中途失败）时仍删 BundleStore 记录——记录
    ///   即安装态登记，删记录不以目录存在为前提，否则卡成永远"已安装"的瘫记录。
    ///
    /// 例外（回收站）：Upload 来源的独立上传技能包（属主 = 技能自身）不做物理
    /// 删除——整个 `bundles/<id>/` 搬入回收站（用户唯一副本，可恢复/手动彻底
    /// 删除）；companion 技能随属主 MCP 包整包回收，其候选目录已随包搬离，
    /// 下方循环自然跳过、结尾清登记即可（recycle-aware）。
    ///
    /// Returns whether an installation was actually torn down (a store record
    /// was present, candidate content was deleted, or an Upload package was
    /// recycled). A vacuous `Ok(false)` — nothing on disk and no record — lets
    /// callers keep the deny entries: stripping them there would remove the
    /// deny-first consent entry a concurrent same-id install may have just
    /// registered (its install record lands after the gate) and re-enable the
    /// skill as it lands. Same guard as the MCP tool uninstall's
    /// `removed_install_record == false` legs.
    pub fn uninstall(&self, skill_id: &str) -> Result<bool, String> {
        self.uninstall_with_upload_preflight(skill_id, || Ok(()))
    }

    /// Check the host's Upload-only runtime precondition under the installation
    /// locks, before changing persistent state or moving the current package.
    pub(crate) fn uninstall_with_upload_preflight<G>(
        &self,
        skill_id: &str,
        upload_preflight: impl FnOnce() -> Result<G, String>,
    ) -> Result<bool, String> {
        let dir_name = self.precheck_uninstall(skill_id)?;
        // From here the same-id import lock is held to the end of the
        // critical section: the unified import, the legacy import, and the
        // display edit (`update_display_meta`) share this one lock and lock
        // order (import lock → store file lock).
        // The one guard spans the whole teardown (`uninstall_locked`); for
        // `uninstall_and_strip_scope` that same guard also spans the scope
        // strip — the strip never runs after the lock-protected teardown
        // returned.
        // Disclosed residual: process-local mutex — a
        // cross-process UNIFIED IMPORT of the same id (which holds the
        // landing lease this lane does not take) can still recycle a
        // just-landed standalone pack between landing and record upsert;
        // registered in §3.2 alongside the install twin above.
        let import_lock = super::plugin_import::import_lock_for(skill_id);
        let _import_lock_guard = import_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.uninstall_locked(skill_id, &dir_name, upload_preflight)
    }

    /// Pre-lock validation shared by `uninstall` and
    /// `uninstall_and_strip_scope`: the builtin guard,
    /// the id → directory resolution, and the name safety check run before
    /// the per-id import lock is taken, so a refusal never touches the lock.
    /// Returns the resolved on-disk directory name.
    fn precheck_uninstall(&self, skill_id: &str) -> Result<String, String> {
        // Builtin guard (docs/builtin-toolset-contract.md §3.1, defense in
        // depth): a builtin package's companion skill must not be removable
        // through the skill lane either — builtin exposure changes go through
        // the feature-switch mechanism (§3.3). Normalized like the MCP-side
        // uninstall guard so a `skill:`-prefixed alias cannot slip past.
        if builtin_claims_skill(skill_id) {
            let owner_package = super::scope::to_package_id(skill_id);
            return Err(format!(
                "skill '{skill_id}' belongs to builtin plugin '{owner_package}', which is part of the application and cannot be uninstalled"
            ));
        }
        // 预置 id(tencent-docs-skill) → skill_name(tencent-docs);上传技能 id 即目录名本身。
        let dir_name = self
            .preset(skill_id)
            .map(|m| m.skill_name.to_string())
            .unwrap_or_else(|| skill_id.to_string());
        if !is_safe_skill_name(&dir_name) {
            return Err(format!("非法技能名 '{dir_name}'"));
        }
        Ok(dir_name)
    }

    /// The lock-protected teardown of `uninstall`: deletes the on-disk
    /// copies and the bundles.json mirror entry, and reports whether an
    /// installation was actually torn down (see `uninstall`'s contract).
    /// Caller MUST hold the per-id `import_lock_for(skill_id)`; split out of
    /// `uninstall` so `uninstall_and_strip_scope` can hold ONE guard across
    /// this teardown and its scope strip.

    fn uninstall_locked<G>(
        &self,
        skill_id: &str,
        dir_name: &str,
        upload_preflight: impl FnOnce() -> Result<G, String>,
    ) -> Result<bool, String> {
        // Round-51 review: the in-process mutex held by the caller cannot see
        // the CLI's second process — hold the same cross-process market lock
        // every market mutator holds (order: import_lock → market file lock →
        // store file lock).
        let _market_lock = super::plugin_import::MarketplaceWriteLock::acquire_map_err()?;
        let legacy = self.legacy_skills_dir.join(dir_name);

        // Upload 独立技能包回收（必须先于一切物理删除；fail-closed 与 MCP 卸载
        // 同口径：bundles.json 读不出按可能 Upload 处理 —— 中止卸载报错，不照删
        // 用户唯一副本）。属主 = 技能自身且包目录在 → 整包搬入回收站，return。
        let record = self.bundle_store.get(skill_id).map_err(|e| {
            format!("读取 bundles.json 失败，中止卸载 {skill_id}（fail-closed）: {e}")
        })?;
        let record_present = record.is_some();
        if let Some(record) = record {
            if matches!(record.source, super::store::BundleSource::Upload(_)) {
                let owner = super::bundle::skill_owner_package(dir_name);
                let pkg_dir = self.packages_root.join(skill_id);
                if owner == skill_id && pkg_dir.is_dir() {
                    return super::file_lock::with_prelocked_file_writes(
                        vec![self.bundle_store.file_path(), self.recycle_bin.file_path()],
                        || {
                            let _runtime_guard = upload_preflight()?;
                            // Standalone uploaded skill package: move the whole
                            // bundles/<id>/ into the recycle bin (the skill content is
                            // the user's only copy) and skip the remove_dir_all below.
                            // kind is pinned to KIND_SKILL (the record id is the skill
                            // name; no directory-shape inference); it shares the
                            // recycle_upload_package core with the two MCP recycle
                            // paths.
                            if let Err(e) = self.bundle_store.remove(skill_id) {
                                log::warn!(
                                    "[skill-marketplace] bundles.json 镜像删除失败（uninstall {skill_id}）: {e}"
                                );
                            }
                            if let Err(e) = super::recycle_bin::recycle_upload_package(
                                &self.recycle_bin,
                                skill_id,
                                &record,
                                super::recycle_bin::KIND_SKILL,
                            ) {
                                // 回收失败（目录已回滚原位）：登记回写保持一致，卸载 fail loud。
                                if let Err(re) = self.bundle_store.upsert(record) {
                                    log::warn!(
                                        "[skill-marketplace] 回收失败后登记回写失败（{skill_id}）: {re}"
                                    );
                                }
                                return Err(format!("移入回收站失败（{skill_id}）: {e}"));
                            }
                            Ok(true)
                        },
                    );
                }
                if owner != skill_id && pkg_dir.is_dir() {
                    // Upload 登记且包目录仍在，但属主被其他已装包认领（例如回收
                    // 期间导入了同名 companion 的包后又从回收站恢复）：落到下方
                    // 候选目录物理删除会把用户唯一副本与他包副本一并删掉且无回收
                    // 条目 —— fail-closed 拒绝卸载，不动任何目录；冲突消除（卸载
                    // 占用包）后可正常整包回收。
                    return Err(format!(
                        "技能 '{skill_id}' 属于上传包，但已被已安装包 '{owner}' 的同名配套技能占用，已拒绝卸载以保护唯一副本；请先卸载占用包 '{owner}' 再重试"
                    ));
                }
                // 其余 Upload 落空情形（own 包目录缺失的瘫记录/滞留副本）：删记录
                // 不以目录存在为前提，沿用既有目录无关清理语义。
            }
        }

        let mut deleted_any = false;
        for dir in self.package_candidate_dirs(dir_name) {
            if !dir.is_dir() {
                continue;
            }
            std::fs::remove_dir_all(&dir).map_err(|e| format!("删除失败: {e}"))?;
            deleted_any = true;
            // 清理腾空的父目录（skills/ 空 → 删；独立包的 bundles/<id>/ 空 → 删；
            // companion 的包目录还装着 MCP 资源，非空自然保留）
            if let Some(skills_parent) = dir.parent() {
                let _ = std::fs::remove_dir(skills_parent); // 仅空目录能删掉
                if let Some(pkg_dir) = skills_parent.parent() {
                    let _ = std::fs::remove_dir(pkg_dir);
                }
            }
        }
        if legacy.is_dir() && legacy.join(INSTALLED_FROM_MARKER).is_file() {
            std::fs::remove_dir_all(&legacy).map_err(|e| format!("删除失败: {e}"))?;
            deleted_any = true;
        }
        if !deleted_any && legacy.is_dir() {
            // 只剩无标记旧扁平目录：内置/手放保护对象，维持拒绝语义且不动记录。
            return Err(format!("技能 '{dir_name}' 非市场安装(不在包目录),拒绝删除"));
        }
        // 镜像删除（预置 id 即记录 id；上传技能 id = 目录名，与 install 的登记口径一致）。
        if let Err(e) = self.bundle_store.remove(skill_id) {
            log::warn!(
                "[skill-marketplace] failed to delete bundles.json mirror entry (uninstall {skill_id}): {e}"
            );
        }
        Ok(record_present || deleted_any)
    }

    /// Uninstall plus the caller-side scope strip, with the per-id import
    /// lock held across BOTH: the teardown and the strip share one critical
    /// section, so a deny-first registration a concurrent same-id install
    /// makes after this function returns survives, and the strip can never
    /// delete a just-registered fresh entry. The residual is the same
    /// in-section window the MCP tool lane has: a gate that reads the store
    /// in the instant between the record removal and the strip still
    /// registers and is then stripped (microsecond scale, fail-open,
    /// disclosed in capability-governance §3.2). A vacuous `Ok(false)`
    /// strips nothing; a refused strip only logs (the leftover entry fails
    /// closed). The strip targets the pre-teardown owner snapshot via the
    /// exact form. Only for teardown paths with no outer transaction lock
    /// (ima logout); the skill command lane keeps its own post-return strip
    /// with a pre-teardown owner snapshot (its callers are the ones that
    /// know the owner), and the tool uninstall's companion legs strip inside
    /// `cleanup_uninstalled_tool_state` instead.
    pub fn uninstall_and_strip_scope(&self, skill_id: &str) -> Result<bool, String> {
        let dir_name = self.precheck_uninstall(skill_id)?;
        let import_lock = super::plugin_import::import_lock_for(skill_id);
        let _import_lock_guard = import_lock.lock().unwrap_or_else(|p| p.into_inner());
        // Exact-form rule: the rows were owned by the
        // pre-teardown owner mapping, so snapshot it while the claims are
        // alive — re-normalizing the id after `uninstall_locked` deleted the
        // directories is hijackable by a foreign claim. Today's only caller
        // passes `ima-skills`, whose owner is the dir-independent hard rule
        // (`ima-skills` → `ima`), so behavior is unchanged; this closes the
        // latent hazard for a future caller with a generic skill id.
        let owner = crate::features::marketplace::bundle::skill_owner_package(skill_id);
        let torn_down = self.uninstall_locked(skill_id, &dir_name, || Ok(()))?;
        if torn_down {
            if let Err(error) = super::scope::remove_bundle_from_disabled_scopes_exact(&owner) {
                log::warn!("[skill-marketplace] scope cleanup for {skill_id} skipped: {error}");
            }
        }
        Ok(torn_down)
    }

    /// Test-only scaffolding: imports a user-uploaded zip skill package
    /// (unpack, locate SKILL.md, safety-check, install under
    /// `bundles/<name>/skills/<name>`; the zip-entry guard is the shared
    /// `plugin_import::checked_zip_entry_path`, whose size cap delegates to
    /// the foundation's `skills::install::add_entry_size`; returns the
    /// installed skill name from the frontmatter).
    /// The production zip channel is `plugin_import::import_plugin_package`
    /// behind the plugin-package commands; the legacy command surface this
    /// served was removed as dead code.
    #[cfg(test)]
    pub fn import_package(&self, zip_path: &str) -> Result<String, String> {
        let fname = Path::new(zip_path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "package.zip".to_string());
        self.import_package_named(zip_path, &fname)
    }

    /// Test-only scaffolding (see `import_package`): `display_name` is only
    /// recorded as the `BundleSource::Upload` payload of the bundles.json
    /// record (it keeps the user's original zip name for uninstall hints;
    /// the `.installed-from` marker is retired). The drag-drop
    /// bytes channel that used to pass a sanitized display name from the
    /// command layer was removed as dead code.
    #[cfg(test)]
    pub fn import_package_named(
        &self,
        zip_path: &str,
        display_name: &str,
    ) -> Result<String, String> {
        let file = std::fs::File::open(zip_path).map_err(|e| format!("打开 zip: {e}"))?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("读取 zip: {e}"))?;

        // pass1:逐 entry 安全校验 + 累计头部声明大小（真实解压字节由 pass2 兜底
        // 计量，声明可被伪造）+ 找最优 SKILL.md(定 skill_root)。安全闸与统一插件
        // 包导入共用 `plugin_import::checked_zip_entry_path` (the size cap
        // delegates to the foundation's `skills::install::add_entry_size`).
        let mut best: Option<(usize, String)> = None; // (rank, skill_root)
        let mut total: u64 = 0;
        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| format!("zip 条目 #{i}: {e}"))?;
            let path_str = super::plugin_import::checked_zip_entry_path(
                &mut entry,
                &mut total,
                super::plugin_import::MAX_PLUGIN_SIZE_BYTES,
                "技能包",
            )?;
            if entry.is_dir() {
                continue;
            }
            if let Some(rank) = skill_md_rank(&path_str) {
                let root = skill_root_of(&path_str);
                if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                    best = Some((rank, root));
                }
            }
        }
        let (_, skill_root) = best.ok_or("zip 里没找到 SKILL.md")?;

        // 读 SKILL.md 拿 frontmatter name
        let md_rel = if skill_root.is_empty() {
            "SKILL.md".to_string()
        } else {
            format!("{skill_root}/SKILL.md")
        };
        let name = {
            let mut md = archive
                .by_name(&md_rel)
                .map_err(|e| format!("读 SKILL.md: {e}"))?;
            // 有界预读（六轮评审 R2）：伪造 size=0 头部的 SKILL.md 在不受限
            // read_to_string 下会整流读入内存；take(声明+1) 超即拒，与 pass2 /
            // plugin_import 同一收口。
            let declared = md.size();
            let buf = super::plugin_import::read_zip_entry_bounded(&mut md, declared, "SKILL.md")?;
            let text = String::from_utf8(buf).map_err(|e| format!("读 SKILL.md: {e}"))?;
            read_skill_name_from_str(&text).ok_or("SKILL.md 缺 name 字段")?
        };
        if !is_safe_skill_name(&name) {
            return Err(format!("非法技能名 '{name}'"));
        }
        if RETIRED_SKILL_NAMES.contains(&name.as_str()) {
            return Err(format!("技能名 '{name}' 与已下线内置冲突,拒绝"));
        }
        // Preset/companion name collisions are rejected up front: the market
        // lifecycle (post-install sweep, claim-driven rehome in self-heal)
        // owns these names, so an uploaded copy would be shadowed or swept
        // away (review: collision must not escalate from shadowed to swept).
        if is_preset_skill_name(&name) {
            return Err(format!("技能名 '{name}' 与市场预置技能冲突，请改名后重试"));
        }
        // Same vocabulary guard as the plugin-package pipeline: an upload
        // keyed under a preset MARKET id would make the consent gate treat
        // the real preset as already known and fold the alias vocabulary
        // onto the upload.
        if is_preset_market_id(&name) {
            return Err(format!(
                "skill name '{name}' conflicts with a marketplace preset skill id; rename and retry"
            ));
        }
        let owner = super::bundle::skill_owner_package(&name);
        if owner != name {
            return Err(format!(
                "技能名 '{name}' 已被包 '{owner}' 的配套技能占用，请改名后重试"
            ));
        }
        // A copy under another package dir would be swept by the post-install
        // dedupe below — destroying that package's component. Reject instead.
        if let Some(other) = foreign_skill_copies_under(&self.packages_root, &name, &name)
            .into_iter()
            .next()
        {
            return Err(format!(
                "技能 '{name}' 已存在于包 '{other}'，请先卸载该包或改名后重试"
            ));
        }

        // 自此持同 id import_lock 至函数尾：staged 暂存目录就位于共享路径
        // `bundles/<name>/skills/` 之下，锁外 staging 会与统一导入的 rename、
        // 与持锁展示编辑的技能目录计数交错（同 id 双通道并发可能静默混内容），
        // 故从暂存前即持锁——锁序一致（import_lock → store file_lock），与
        // plugin_import 统一路径的 M-4 口径对齐。
        let import_lock = super::plugin_import::import_lock_for(&name);
        let _import_lock_guard = import_lock.lock().unwrap_or_else(|p| p.into_inner());
        // Round-51 review: cross-process market lock (same order as every
        // market mutator; the CLI's `plugins skills` lanes are a second
        // process against the same staged paths).
        let _market_lock = super::plugin_import::MarketplaceWriteLock::acquire_map_err()?;
        // pass2:写出 skill_root 子树到 staged（上传技能独立成包：bundles/<name>/skills/）
        let dest = self.packages_root.join(&name).join("skills").join(&name);
        // Same as above: joined from the root, so a parent always exists;
        // still fall back to an error return.
        let Some(parent) = dest.parent() else {
            return Err(format!(
                "skill package dir has no parent: {}",
                dest.display()
            ));
        };
        std::fs::create_dir_all(parent).map_err(|e| format!("创建包 skills 目录: {e}"))?;
        let staged = parent.join(format!("{name}.tmp"));
        let _ = std::fs::remove_dir_all(&staged);
        std::fs::create_dir_all(&staged).map_err(|e| format!("暂存目录: {e}"))?;
        let prefix = if skill_root.is_empty() {
            String::new()
        } else {
            format!("{skill_root}/")
        };

        let result = (|| -> Result<String, String> {
            // 实际写盘字节计量：pass1 只累计 zip 头部声明 size，可被伪造（声明很小、
            // 真实解压很大的 zip bomb）。读取经 read_zip_entry_bounded 有界收口
            // （take(声明+1)，伪造 size=0 头部的单条 zip bomb 先被拒，不会完整读入
            // 内存，与新管线 plugin_import 对齐，五轮评审 M-5），再按真实字节累计
            // 兜底（四轮评审 M-4）。超限由外层清 staged 拒收。
            let mut actual_total: u64 = 0;
            for i in 0..archive.len() {
                let mut entry = archive
                    .by_index(i)
                    .map_err(|e| format!("zip 条目 #{i}: {e}"))?;
                if entry.is_dir() {
                    continue;
                }
                let Some(enclosed) = entry.enclosed_name() else {
                    continue;
                };
                let path_str = enclosed.to_string_lossy().replace('\\', "/");
                // 只取 skill_root 子树
                let rel = if prefix.is_empty() {
                    path_str.clone()
                } else {
                    match path_str.strip_prefix(&prefix) {
                        Some(r) => r.to_string(),
                        None => continue,
                    }
                };
                if rel.is_empty() {
                    continue;
                }
                // 跳过隐藏/版本控制目录(.git/.github 等)
                if rel.split('/').any(|c| c.starts_with('.')) {
                    continue;
                }
                let target = staged.join(&rel);
                if !target.starts_with(&staged) {
                    return Err("路径穿越,拒绝".to_string());
                }
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p).map_err(|e| format!("建目录: {e}"))?;
                }
                let declared = entry.size();
                let buf =
                    super::plugin_import::read_zip_entry_bounded(&mut entry, declared, "条目")?;
                actual_total = actual_total.saturating_add(buf.len() as u64);
                // 与生产通道同一收口：上限取 plugin_import::MAX_PLUGIN_SIZE_BYTES
                //（200 MiB），不再维护 fork 本地的 5 MiB 遗留闸（历史
                // MAX_SKILL_SIZE_BYTES 已删除；伪造头部由上方
                // read_zip_entry_bounded 的声明/实际互洽校验拒收）。
                if actual_total > super::plugin_import::MAX_PLUGIN_SIZE_BYTES {
                    return Err(format!(
                        "技能包实际解压超过 {} MiB 上限（zip 头声明与真实大小不符，可能为 zip bomb）",
                        super::plugin_import::MAX_PLUGIN_SIZE_BYTES / 1024 / 1024
                    ));
                }
                std::fs::write(&target, buf).map_err(|e| format!("写文件: {e}"))?;
            }
            dir_fingerprint(&staged).map_err(|e| format!("计算内容指纹: {e}"))
        })();
        let fingerprint = match result {
            Ok(fp) => fp,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&staged);
                return Err(e);
            }
        };

        // 落盘改写段已自暂存前持同 id import_lock（见上）：与 update_display_meta
        // 的 SKILL.md 读改写段、与统一导入的 rename/重基线互斥，rename/清扫/
        // 重基线整段在锁内完成。
        // 登记（上传 source=Upload(zip 展示名) + 内容指纹，记录 id = 落盘技能名，
        // 与 import_legacy 的反推口径一致；`.installed-from` 标记已退役）。
        let mut record = super::store::BundleRecord::installed_now(
            name.clone(),
            super::store::BundleSource::Upload(display_name.to_string()),
        );
        record.content_fingerprint = Some(fingerprint);
        self.land_staged_and_register(&staged, &dest, &name, record, "import")?;
        // 包内容整体替换后，旧包的 SKILL.md 原说明备份（若有）随之失效——
        // upsert_preserving 原样保留 extra，备份里存的是**旧包**的引擎口径原值，
        // 不清掉会让之后的「清覆盖恢复」把旧描述写进新包。导入即重基线。
        // （展示名/说明覆盖本身按既定语义跨重导入保留，不动。）
        rebaseline_skill_desc_backup(&self.bundle_store, &name, "遗留导入");
        Ok(name)
    }

    /// 上传包展示名/说明覆盖的统一编排（`update_bundle_display_meta` 命令的
    /// 特性层入口，存在/来源门禁与长度/字符校验都在这里，命令层只做搬运）。
    ///
    /// 顺序契约（「报错但包内容已变」中间态的最小化）：
    /// 1. 门禁（存在 + Upload）与校验（`validate_display_meta`）先于一切落盘；
    /// 2. 展示说明非空 → 单技能包回写 SKILL.md（含互洽校验、原值备份、指纹
    ///    重算）；空（清覆盖）→ 单技能包从备份恢复原值。非单技能包两向都跳过；
    /// 3. 最后 `set_display_meta` 写 extra（与门禁同口径兜底）。
    /// 并发契约：全程持有同 id 的 `import_lock_for`（锁序与导入路径一致：
    /// import_lock → store file_lock，无死锁面），SKILL.md 读改写段与同 id
    /// 重导入（rename + 备份重基线）真正互斥。步骤 2 与 3 之间仍存在窄窗口
    /// （并发卸载时 SKILL.md 已改而命令 Err），展示回退链读 SKILL.md 所以状态
    /// 自洽；可接受，注释如实记录。
    pub fn update_display_meta(
        &self,
        bundle_id: &str,
        display_name: Option<&str>,
        display_description: Option<&str>,
    ) -> Result<(), String> {
        use super::store::BundleSource;
        // 与同 id 导入互斥（含重基线段），guard 持有至函数尾；必须在门禁之前
        // 取，避免「门禁读到的旧记录在同步段被重导入整体替换」的插队。
        let import_lock = super::plugin_import::import_lock_for(bundle_id);
        let _import_guard = import_lock.lock().unwrap_or_else(|p| p.into_inner());
        // Round-51 review: cross-process market lock (same order as every
        // market mutator; the CLI's `plugins` lanes are a second process
        // against the same directories).
        let _market_lock = super::plugin_import::MarketplaceWriteLock::acquire_map_err()?;
        // 门禁必须在回写之前：先挡住预置/内置包与未登记 id，避免改写非上传包
        // 的技能内容；set_display_meta 内同口径兜底（防 TOCTOU）。
        let record = self
            .bundle_store
            .get(bundle_id)?
            .ok_or_else(|| format!("包 '{bundle_id}' 未登记，无法设置展示名/说明"))?;
        if !matches!(record.source, BundleSource::Upload(_)) {
            return Err(format!(
                "包 '{bundle_id}' 非用户上传来源，预置/内置包不允许覆盖展示名/说明"
            ));
        }
        super::store::validate_display_meta(display_name, display_description)?;
        // None = 不动 SKILL.md（只更新展示字段）；Some("") = 清覆盖恢复备份；
        // Some(非空) = 回写新说明。
        if let Some(desc) = display_description.map(str::trim) {
            let desc = if desc.is_empty() { None } else { Some(desc) };
            self.sync_display_description(bundle_id, desc)?;
        }
        self.bundle_store
            .set_display_meta(bundle_id, display_name, display_description)
    }

    /// 单技能上传包的 SKILL.md description 双向同步（设覆盖时回写新值、清覆盖时
    /// 恢复原值；模型侧看到的技能描述与展示侧一致，展示层仍由 extra 覆盖优先）。
    ///
    /// 仅当 `bundles/<id>/skills/` 下恰有一个技能目录且内含 SKILL.md 时动文件；
    /// 多技能包、纯 MCP 包、目录缺失一律跳过（返回 Ok(())，不报错）。改文件后
    /// 重算**整包目录**内容指纹并经 upsert_preserving 补写登记（保留
    /// extra/来源/首装时间——display_* 覆盖与说明备份都在 extra，一并保留）。
    ///
    /// `desc`：Some = 回写新说明值；None = 清覆盖，从备份恢复 frontmatter 原值。
    fn sync_display_description(&self, bundle_id: &str, desc: Option<&str>) -> Result<(), String> {
        let skills_dir = self.packages_root.join(bundle_id).join("skills");
        let Ok(rd) = std::fs::read_dir(&skills_dir) else {
            return Ok(()); // 非按包布局（纯 MCP 包/旧扁平残留）→ 跳过
        };
        let dirs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        if dirs.len() != 1 {
            // 多技能包是既定跳过形态；但 0 个目录或残留杂目录（如 .tmp 暂存）
            // 往往意味着包布局异常，静默跳过会让「说明不同步」无从排查。
            log::warn!(
                "[skill-marketplace] {} 下技能目录数为 {}（期望 1），跳过说明同步",
                skills_dir.display(),
                dirs.len()
            );
            return Ok(()); // 多技能包/空包/杂目录 → 跳过
        }
        let md_path = dirs[0].join("SKILL.md");
        if !md_path.is_file() {
            return Ok(());
        }
        match desc {
            Some(desc) => {
                let content = read_skill_md_capped_strict(&md_path)?;
                // 先纯校验/改写（rewrite 无 IO）：值不可表达（控制字符/结构畸形）
                // 时在任何落盘之前报错——备份 key 与 SKILL.md 都不被触碰，不留下
                // 「命令 Err 但 extra 已写入」的中间态。引号/反斜杠经无损渲染器
                // 正常回写（与 Restore 路径同一口径），不再是拒绝形态。
                let new_content = rewrite_frontmatter_description(&content, desc)?;
                // 审读尺寸契约（review P2，写入侧同读侧）：描述编辑可以把已
                // 近顶的 SKILL.md 推过 AUDIT 上限——读侧会从此跳过该技能、恢复
                // 动作拒开。在备份/落盘之前拒绝（「校验失败不动任何东西」契约
                // 保持：备份 key 与 SKILL.md 均不触碰）。
                if new_content.len() as u64 > MAX_SKILL_MD_READ_BYTES {
                    return Err(format!(
                        "改写后的 SKILL.md 将超过 {} KiB 审读上限，已拒绝保存（请缩短描述或精简 SKILL.md）",
                        MAX_SKILL_MD_READ_BYTES / 1024
                    ));
                }
                // 首次回写前备份引擎口径原值（含「原本没有」空串哨兵）——
                // 清覆盖时据此恢复，frontmatter 默认值不因覆盖过一次而丢失。
                // 互斥（同锁 RMW）+ 时机（首写前）保证不会备份到自己的回写值。
                if self.bundle_store.skill_desc_backup(bundle_id)?.is_none() {
                    let original = read_skill_description_from_str(&content);
                    // 空串哨兵 = 原本没有 description（Some("")），不是 Option None
                    self.bundle_store.set_skill_desc_backup(
                        bundle_id,
                        Some(original.as_deref().unwrap_or("")),
                    )?;
                }
                self.write_skill_md_and_fingerprint(bundle_id, &md_path, content, new_content)?;
                Ok(())
            }
            None => {
                // 无备份（从未回写过，或非单技能包形态）→ 不动文件。
                let Some(backup) = self.bundle_store.skill_desc_backup(bundle_id)? else {
                    return Ok(());
                };
                let content = read_skill_md_capped_strict(&md_path)?;
                // 当前 frontmatter 值已是原值（用户手动改回/已恢复）→ 不重写，
                // 只清备份 key。空备份哨兵 = 原本没有 description → 删行恢复。
                let current = read_skill_description_from_str(&content);
                if current.as_deref() != Some(backup.as_str()) {
                    let new_content = if backup.is_empty() {
                        remove_frontmatter_description(&content)?
                    } else {
                        // 备份原值可能是块状多行或含引号（引擎口径原样留存），
                        // Set 路径的单行 rewrite 会把它拒之门外 → 清空从此
                        // 永久 Err。恢复走无损渲染（单行 plain 或块状字面量），
                        // 任何生产路径产出的备份都能回读。
                        restore_frontmatter_description(&content, &backup)?
                    };
                    // 同款尺寸契约（恢复路径）：备份原值的无损渲染推过上限时
                    // 拒绝，文件保持不动（否则恢复后读侧拒开、恢复动作永久
                    // 失败）。
                    if new_content.len() as u64 > MAX_SKILL_MD_READ_BYTES {
                        return Err(format!(
                            "恢复后的 SKILL.md 将超过 {} KiB 审读上限，已拒绝恢复（请手工精简 SKILL.md）",
                            MAX_SKILL_MD_READ_BYTES / 1024
                        ));
                    }
                    self.write_skill_md_and_fingerprint(bundle_id, &md_path, content, new_content)?;
                }
                // 恢复完成（或本就是原值）→ 清备份 key，回到「从未回写过」状态。
                self.bundle_store.set_skill_desc_backup(bundle_id, None)?;
                Ok(())
            }
        }
    }

    /// SKILL.md 变更落盘 + 整包指纹重算补写登记（回写/恢复共用）。
    /// 内容没变（no-op 保存）则不动指纹，避免无谓 churn。
    fn write_skill_md_and_fingerprint(
        &self,
        bundle_id: &str,
        md_path: &Path,
        old_content: String,
        new_content: String,
    ) -> Result<(), String> {
        if new_content == old_content {
            return Ok(());
        }
        crate::platform::filesystem::atomic_write_private(md_path, new_content.as_bytes())
            .map_err(|e| format!("写入 {} 失败: {e}", md_path.display()))?;
        // 整包口径指纹（算技能子目录会静默缩窄上传包的整包指纹，按整包口径比对的完整性校验会对编辑过的包永久误报）+ `update_content_fingerprint_if_exists` 单锁 RMW（登记已不在（并发卸载）则跳过，不复活已删记录）。
        let fingerprint = dir_fingerprint(&self.packages_root.join(bundle_id))?;
        self.bundle_store
            .update_content_fingerprint_if_exists(bundle_id, &fingerprint)
            .map_err(|e| format!("更新 {bundle_id} 内容指纹失败: {e}"))?;
        Ok(())
    }

    /// Unified startup entry point for the skill layout reconciliation (the
    /// single cross-feature call site in extraction's gate block; the
    /// cyclic-reference ratchet motive: the two branches merged into one call
    /// with the registration trust flag passed as a parameter).
    /// `records_trusted` = whether this cycle's legacy registration import is
    /// trustworthy: trusted → full migration
    /// ([`Self::migrate_flat_skills_layout`]) + self-heal reconciliation
    /// ([`Self::self_heal_skills`]); untrusted → registration-dependent moves
    /// and sweeps stay deferred (round-31 review of PR #653) and only the
    /// registration-independent "confirmed unmarked" cache retirement leg
    /// runs (round-32 review of PR #653 P2-2,
    /// [`Self::retire_unmarked_flat_cache_dirs`]; the self-heal report stays
    /// empty — its orphan sweep / stale-record removal / builtin convergence
    /// all read the registration).
    pub fn reconcile_flat_skill_layout(
        &self,
        records_trusted: bool,
        builtin_released: &[&str],
    ) -> (SkillsMigrationReport, SkillSelfHealReport) {
        if records_trusted {
            let migration = self.migrate_flat_skills_layout();
            let heal = self.self_heal_skills(builtin_released);
            (migration, heal)
        } else {
            let retired = self.retire_unmarked_flat_cache_dirs();
            (retired, SkillSelfHealReport::default())
        }
    }

    /// Registration-independent retirement leg for cycles whose registration
    /// import failed (round-32 review of PR #653 P2-2). The full migration's
    /// ([`Self::migrate_flat_skills_layout`]) moves and fingerprint backfill
    /// depend on the registration and stay deferred with
    /// `legacy_registration_ok`; but retiring "confirmed unmarked" cache dirs
    /// by name does not — when a disconnected connector's stale flat cache
    /// stays in place, the read-path fallback (`find_skill_dir`) and session
    /// skill composition (`skill_source_dirs` ends with the legacy flat dir)
    /// keep feeding it into sessions and its instructions keep reaching
    /// them. Only confirmed-unmarked dirs are deleted: marked dirs
    /// (registered content) and dirs whose marker cannot be read
    /// (classification unavailable) are preserved for the full migration
    /// after registration recovers. Lock order matches the migration;
    /// returns the report for startup-mark observation (`moved` and
    /// `moved_connector_caches` stay empty).
    pub fn retire_unmarked_flat_cache_dirs(&self) -> SkillsMigrationReport {
        let _market_write_lock = match super::plugin_import::MarketplaceWriteLock::acquire() {
            Ok(lock) => lock,
            Err(e) => {
                log::warn!(
                    "[skill-marketplace] 创建市场写入锁失败，本轮无标记缓存退役跳过（下个启动周期重试）: {e}"
                );
                return SkillsMigrationReport::default();
            }
        };
        let mut report = SkillsMigrationReport::default();
        let Ok(rd) = std::fs::read_dir(&self.legacy_skills_dir) else {
            return report;
        };
        for entry in rd.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_safe_skill_name(&name) {
                continue;
            }
            if !flat_cache_retirement_confirmed(&dir) {
                continue;
            }
            let Some(reason) = unmarked_cache_retirement_reason(&name) else {
                continue;
            };
            if std::fs::remove_dir_all(&dir).is_ok() {
                log::info!("[skill-marketplace] 退役无标记缓存目录（{reason}）: {name}");
                report.removed_stale.push(name);
            }
        }
        report
    }

    /// 扁平技能布局（`bundle/skills/<name>/`）→ 按包聚合（`bundles/<pkg>/skills/
    /// <name>/`）的一次性迁移（§9.1），由启动路径（runtime_bundle ensure_extracted，
    /// import_legacy 之后）调用。幂等：旧位置不在即 no-op。
    ///
    /// - 市场技能（带 `.installed-from` 标记）→ 移动到所属包目录；预置技能迁移后
    ///   把目录指纹补写进既有 BundleStore 记录（update_available 的比对基准）；
    /// - marker on disk but unreadable → classification unavailable, the
    ///   whole dir is preserved this cycle with a warn (fail-closed, round-32
    ///   review of PR #653 P2-1: treating the read failure as "unmarked"
    ///   would delete registered content by name in the retirement branch,
    ///   irrecoverably);
    /// - wecom 0.1.9 retired dirs (msg/schedule, confirmed unmarked) →
    ///   delete instead of moving: once moved into `bundles/wecom/skills/`
    ///   the gate's legacy cleanup (which only scans the old flat dir) cannot
    ///   reach them, so the retired skills would remain forever and be
    ///   materialized into sessions (five-round review must-fix 3);
    /// - CLI companion (confirmed unmarked, builtin manifest dir name): moved
    ///   only while its connector is currently visible; invisible =
    ///   post-disconnect residue, deleted per the gate semantics (immutable
    ///   resource, re-extracted on reconnect, no user data);
    /// - other unmarked dirs (builtin-released skills like visual-design) →
    ///   untouched here; stale unmarked residue in `bundle/skills/` is
    ///   converged by self-heal step 4. `bundle/skills/` is not user storage —
    ///   hand-placed user skills belong in `~/.pinvou3/user/skills/`;
    /// - 目标已存在或 rename 失败 → 保留旧位置并 warn（读路径 `find_skill_dir`
    ///   对旧位置有回退，迁移下个启动周期自愈）。
    pub fn migrate_flat_skills_layout(&self) -> SkillsMigrationReport {
        // 锁序：旧扁平目录搬移与退役/断连残留删除动的是 bundles/ 下的市场
        // 目录，与市场写者同持跨进程市场写锁（boot 从 extraction 进入时未持
        // 其他市场锁，这里是真实获取；flock 之上有事务锁的调用方按持有深度
        // join），迁移补写指纹的 store file_lock 在其后取。本函数返回报告而
        // 非 Result：获取失败只能警告并按空报告跳过本轮——迁移幂等、每个
        // 启动周期重跑，锁只在写者秒级暂存窗口内被占用，缺一轮安全，不得
        // 因此中断启动。
        let _market_write_lock = match super::plugin_import::MarketplaceWriteLock::acquire() {
            Ok(lock) => lock,
            Err(e) => {
                log::warn!(
                    "[skill-marketplace] 创建市场写入锁失败，本轮技能布局迁移跳过（下个启动周期重试）: {e}"
                );
                return SkillsMigrationReport::default();
            }
        };
        let mut report = SkillsMigrationReport::default();
        let Ok(rd) = std::fs::read_dir(&self.legacy_skills_dir) else {
            return report;
        };
        // 迁移期 companion 归属兜底：extraction 顺序为 import_legacy →
        // migrate_custom_mcp_layout → 技能迁移（M-7），正常路径下自定义 MCP 已搬到
        // 新布局，`available_tools` 能读到其 manifest 的 companion_skills 声明，
        // `skill_owner_package` 直接条件认领；仅当自定义 MCP 迁移被门控跳过（明文
        // 密钥迁移失败）时旧布局仍在，companion 声明需从旧目录现算。映射本身是
        // 条件认领（MCP 已装才归 MCP，未装则技能独立成包），与查询层
        // `skill_owner_package` 同口径（M-7）。
        let legacy_companions = legacy_companion_owners();
        for entry in rd.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_safe_skill_name(&name) {
                continue;
            }
            let target = self.migration_skill_dir(&name, &legacy_companions);
            // Hardened open: boot-path read; a planted FIFO at the marker would
            // otherwise block the migration. Classification is fail-closed
            // (round-32 review of PR #653 P2-1): a marker that exists but
            // cannot be read leaves the dir untouched this cycle — treating
            // the refusal as "unmarked" would retire registered uploads under
            // a retired name (or a disconnected companion) irrecoverably.
            let Some(marker) = read_flat_install_marker(&dir) else {
                log::warn!(
                    "[skill-marketplace] {} 的 .installed-from 读不出，分类不可用——本周期保留，下个启动周期重试",
                    dir.display()
                );
                continue;
            };
            if marker.is_empty() {
                match unmarked_cache_retirement_reason(&name) {
                    // wecom 0.1.9 retired names (msg/schedule) and
                    // disconnected connectors' companion caches: no move,
                    // delete in place (immutable resource, re-extracted on
                    // reconnect, no user data; retired names moved into the
                    // new layout are unreachable by the gate's legacy cleanup
                    // and would stay forever — five-round review must-fix 3).
                    Some(reason) => {
                        let _ = std::fs::remove_dir_all(&dir);
                        log::info!(
                            "[skill-marketplace] 迁移退役无标记缓存目录（{reason}）: {name}"
                        );
                        report.removed_stale.push(name);
                    }
                    None => {
                        // Unmarked CLI companion cache: reached here only while
                        // the connector is visible (invisible = post-disconnect
                        // residue, deleted above per the gate semantics). A
                        // successful move is recorded in moved_connector_caches
                        // so the gate consumer forces a refresh on this boot
                        // (round-37 review of PR #653 P2).
                        if let Some(cli) = super::bundle::cli_bundle_of_skill(&name)
                            && self.move_skill_dir(&dir, &name, &target, &mut report)
                        {
                            report.moved_connector_caches.push(cli.to_string());
                        }
                        // Unmarked and not a CLI companion (e.g. the
                        // builtin-released skill visual-design) → kept in place
                        // (read-path find_skill_dir fallback; self-heal step 4
                        // converges stale residue).
                    }
                }
                continue;
            }
            let is_preset = marker.starts_with("pinvou3-marketplace:");
            if self.move_skill_dir(&dir, &name, &target, &mut report) && is_preset {
                // 补写指纹到既有记录（import_legacy 先跑，记录应已存在；
                // 不存在则不擅自新建——异常态留给下一周期）
                if let Ok(fp) = dir_fingerprint(&target) {
                    match self.bundle_store.get(&name) {
                        Ok(Some(mut record)) => {
                            record.content_fingerprint = Some(fp);
                            if let Err(e) = self.bundle_store.upsert_preserving(record) {
                                log::warn!("[skill-marketplace] 迁移补写指纹失败（{name}）: {e}");
                            }
                        }
                        Ok(None) => {
                            log::warn!("[skill-marketplace] 迁移补写指纹跳过：{name} 无 store 记录")
                        }
                        Err(e) => {
                            log::warn!("[skill-marketplace] 迁移补写指纹读取失败（{name}）: {e}")
                        }
                    }
                }
            }
        }
        report
    }

    /// 迁移目标目录：`bundles/<owner>/skills/<skill-name>`。属主推导复用
    /// `bundle::skill_owner_package`（条件认领）；推导结果为「独立成包」（owner =
    /// 技能名自身）时回退查迁移期的旧布局 companion 映射（同样条件口径：所属
    /// MCP 已装才归 MCP；仅自定义 MCP 迁移被门控跳过时才用得到，见
    /// `migrate_flat_skills_layout` 注释）。
    fn migration_skill_dir(
        &self,
        skill_name: &str,
        legacy_companions: &std::collections::HashMap<String, String>,
    ) -> PathBuf {
        let mut owner = super::bundle::skill_owner_package(skill_name);
        if owner == skill_name {
            if let Some(legacy_owner) = legacy_companions.get(skill_name) {
                owner = legacy_owner.clone();
            }
        }
        self.packages_root
            .join(owner)
            .join("skills")
            .join(skill_name)
    }

    /// 移动单个技能目录到所属包目录。返回是否完成移动。
    fn move_skill_dir(
        &self,
        dir: &Path,
        name: &str,
        target: &Path,
        report: &mut SkillsMigrationReport,
    ) -> bool {
        if target.exists() {
            log::warn!(
                "[skill-marketplace] 迁移跳过 {name}：目标已存在（{}），保留旧位置 {}",
                target.display(),
                dir.display()
            );
            return false;
        }
        // The migration target is joined from the root, so it always has a
        // parent; treat the anomalous shape as "migration failed, keep the
        // old location".
        let Some(parent) = target.parent() else {
            log::warn!(
                "[skill-marketplace] failed to migrate {name}: target dir has no parent ({}), keeping the old location",
                target.display()
            );
            return false;
        };
        let result = std::fs::create_dir_all(parent).and_then(|()| std::fs::rename(dir, target));
        match result {
            Ok(()) => {
                report.moved.push(name.to_string());
                true
            }
            Err(e) => {
                log::warn!(
                    "[skill-marketplace] 迁移 {name} 失败（{} → {}）: {e}，保留旧位置",
                    dir.display(),
                    target.display()
                );
                false
            }
        }
    }
}

/// Classifies a flat-layout skill dir's `.installed-from` marker (hardened
/// boot-path read, round-32 review of PR #653 P2-1/P2-2). Returns
/// `Some(marker)` = classification trustworthy (empty string = confirmed
/// unmarked cache dir, non-empty = registered content); `None` =
/// classification unavailable (marker on disk but unreadable: permissions /
/// FIFO and other non-NotFound failures) — the caller must preserve the dir
/// and retry on a later startup cycle; retirement/move decisions run only on
/// trustworthy classifications.
pub(crate) fn read_flat_install_marker(dir: &Path) -> Option<String> {
    match crate::platform::filesystem::read_private_data_file(&dir.join(INSTALLED_FROM_MARKER)) {
        Ok(content) => Some(content.trim().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(String::new()),
        Err(_) => None,
    }
}

/// Only "confirmed unmarked" cache dirs may be retired by name: marked dirs
/// (registered content) and dirs whose marker cannot be read (classification
/// unavailable) are always false — by-name cleanup targets only the caches a
/// connector ships itself; registered content and classification-unreadable
/// dirs are left to the layout migration (round-32 review of PR #653 P2-1).
pub(crate) fn flat_cache_retirement_confirmed(dir: &Path) -> bool {
    matches!(read_flat_install_marker(dir), Some(marker) if marker.is_empty())
}

/// By-name retirement verdict for confirmed-unmarked flat cache dirs
/// (registration-independent): wecom 0.1.9 retired names are stale for good
/// (no longer in the builtin manifest; the gate's legacy cleanup only scans
/// the old flat dir); a CLI companion is stale per the gate semantics while
/// its connector is currently invisible (immutable resource, re-extracted on
/// reconnect, no user data). `Some(reason)` = should be deleted, for the log
/// and the startup mark.
fn unmarked_cache_retirement_reason(name: &str) -> Option<&'static str> {
    if crate::platform::connector_skills::WECOM_LEGACY_SKILL_DIRS.contains(&name) {
        return Some("retired 0.1.9 wecomcli skill");
    }
    super::bundle::cli_bundle_of_skill(name)
        .filter(|cli| !crate::platform::connector_state::skills_visible_for(cli))
        .map(|_| "disconnected CLI companion cache")
}

/// Per-skill installation probe for
/// `SkillMarketplaceManager::installed_skill_ids_strict`: candidate dirs in the
/// same order as `find_skill_dir` (claimed dir → straggler copies → legacy flat
/// layout), each probed with an error-visible SKILL.md check.
///
/// - `NotFound` / `NotADirectory` continue as "not installed": both structurally
///   answer "no skill dir here" (a stray file in the packages root makes joined
///   candidates ENOTDIR and must not read as degradation on a healthy system).
/// - Any other IO error (permissions / transient IO) may hide an installed
///   skill: it is logged loudly and recorded in `degraded`, so the caller can
///   bias its default toward over-denial instead of trusting a shrunk list.
///
/// Unlike `find_skill_dir` (first existing dir wins), acceptance ORs SKILL.md
/// across all candidates — a deliberately stricter "installed" verdict for a
/// consent-gate default. Returns whether the skill is installed.
fn probe_installed_by_name(
    manager: &SkillMarketplaceManager,
    name: &str,
    degraded: &mut bool,
) -> bool {
    let mut candidates = vec![manager.package_skill_dir(name)];
    match std::fs::read_dir(&manager.packages_root) {
        Ok(rd) => {
            for entry in rd {
                // A mid-listing error can hide straggler copies; swallowing it
                // would read as "absent", so it must degrade instead.
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(e) => {
                        log::warn!(
                            "[skill-marketplace] failed to list entries under {} ({e}); DenyAll default degrades (over-deny)",
                            manager.packages_root.display()
                        );
                        *degraded = true;
                        continue;
                    }
                };
                let cand = entry.path().join("skills").join(name);
                if !candidates.contains(&cand) {
                    candidates.push(cand);
                }
            }
        }
        // Structural absence (or not-a-directory) of the packages root answers
        // "no straggler copies"; the caller's preamble flags every other
        // root-read failure.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) => {}
        Err(e) => {
            log::warn!(
                "[skill-marketplace] failed to scan {} ({e}); DenyAll default degrades (over-deny)",
                manager.packages_root.display()
            );
            *degraded = true;
        }
    }
    candidates.push(manager.legacy_skills_dir.join(name));
    let mut installed = false;
    for cand in candidates {
        let md_path = cand.join("SKILL.md");
        match std::fs::metadata(&md_path) {
            Ok(md) => installed |= md.is_file(),
            // ENOTDIR joins NotFound as structural absence (see fn doc).
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(e) => {
                log::warn!(
                    "[skill-marketplace] failed to probe {} ({e}); DenyAll default degrades (over-deny)",
                    md_path.display()
                );
                *degraded = true;
            }
        }
    }
    installed
}

/// 技能布局迁移报告（启动标记/日志观测用）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillsMigrationReport {
    /// 成功移动到包目录的技能名
    pub moved: Vec<String>,
    /// 连接器不可见而按门控语义删除的 CLI companion 残留
    pub removed_stale: Vec<String>,
    /// CLI connector ids whose flat caches this boot actually moved (round-37
    /// review of PR #653 P2). Only moves of an unmarked companion whose
    /// connector was visible at the time count — a disconnected connector's
    /// cache is retired per the gate semantics (`removed_stale`), and
    /// registered content is moved by owner but is not a connector cache, so
    /// neither appears here. The consumer (runtime_bundle gates) uses this to
    /// force a connector-gate refresh on the boot where the move completed:
    /// the old flat bytes moved into the package dir are pre-upgrade content,
    /// and if that boot skips the gates (version already stamped, the pending
    /// refresh latch already consumed on the registration-recovery boot), the
    /// package dir keeps serving the old bytes forever in fully-materialized
    /// form — headless starts have no first-screen probe to correct the
    /// gates.
    pub moved_connector_caches: Vec<String>,
}

/// 自愈对账报告（启动标记/日志观测用），见
/// [`SkillMarketplaceManager::self_heal_skills`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillSelfHealReport {
    /// 认领错位后移动归位的 `<旧pkg>/<name> → <认领pkg>/<name>`
    pub rehomed: Vec<String>,
    /// 认领错位且正确位置已有副本，去重删除的 `<pkg>/<name>`
    pub deduped: Vec<String>,
    /// 无记录、非预置、非 CLI 静态所有的孤儿副本 `<pkg>/<name>`
    pub removed_orphan_dirs: Vec<String>,
    /// 任何位置都找不到目录的 Upload 瘫记录 id
    pub removed_stale_records: Vec<String>,
    /// 内置释放目录收敛删除的残旧目录名
    pub converged_builtin_dirs: Vec<String>,
}

// 辅助 ------------------------------------------------------------------------

/// 导入即重基线：包内容整体替换后，旧包的 SKILL.md 说明备份（存于 extra）
/// 随之失效，必须丢弃——否则「清覆盖恢复」会把旧包描述写进新包。统一导入
/// 与遗留导入共用；`ctx` 仅为日志定位。
/// 失败口径：读失败不得静默跳过（残留备份将无任何痕迹）；写失败重试一次
/// （瞬时 IO 抖动），仍失败升 error——此刻磁盘已是新包而备份仍指旧包，后续
/// 「清覆盖恢复」可能把旧描述写进新 SKILL.md，日志必须留可定位痕迹；下一次
/// 成功重导入会自然重基线自愈。
pub(crate) fn rebaseline_skill_desc_backup(store: &super::store::BundleStore, id: &str, ctx: &str) {
    match store.skill_desc_backup(id) {
        Ok(Some(_)) => {
            let mut last = Ok(());
            for _ in 0..2 {
                last = store.set_skill_desc_backup(id, None);
                if last.is_ok() {
                    break;
                }
            }
            if let Err(e) = last {
                log::error!(
                    "[skill-marketplace] 清理说明备份失败（{ctx} {id}），旧包备份残留，清覆盖恢复可能把旧描述写进新包: {e}"
                );
            }
        }
        Err(e) => {
            log::warn!("[skill-marketplace] 读取说明备份失败（{ctx} {id}），跳过重基线: {e}")
        }
        Ok(None) => {}
    }
}

/// 迁移期 companion 归属映射：扫描旧布局 `bundle/mcp-servers/<id>/manifest.json`
/// 的 `companion_skills` 声明，产出 技能名 → 所属 MCP 包 id。仅供
/// `migrate_flat_skills_layout` 使用——正常路径下自定义 MCP 已先于技能迁移搬到
/// 新布局（extraction：import_legacy → migrate_custom_mcp_layout → 技能迁移），
/// `available_tools` 可直接读到 companion 声明；本函数只兜底自定义 MCP 迁移被
/// 门控跳过（明文密钥迁移失败，旧布局仍在）的异常路径。manifest 缺失/损坏的目录
/// 跳过（其技能按独立包迁移，下个启动周期自愈）。
///
/// **条件认领**（四轮评审 M-7，与查询层 `skill_owner_package` 的 V5 口径一致）：
/// 所属 MCP 包当前已装才归 MCP；未装时技能按独立包迁移（owner = 技能名自身）。
/// 否则 companion 单装（MCP 未装）会被迁进未装包的目录，UI 恒显未装、卸载失联。
/// 安装态读 BundleStore——启动序列里 import_legacy 先于技能迁移跑完，安装态可读。
fn legacy_companion_owners() -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Ok(rd) = std::fs::read_dir(paths::bundle_mcp_servers_dir()) else {
        return map;
    };
    for entry in rd.flatten() {
        let manifest_path = entry.path().join("manifest.json");
        // This runs on the boot migration thread;
        // a planted FIFO at a manifest path must refuse through the hardened
        // primitive (skip the dir, same as corrupt/missing) instead of
        // blocking `open()`.
        let content = match crate::platform::filesystem::read_private_data_file(&manifest_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                log::warn!(
                    "[skill-marketplace] legacy companion manifest read refused ({}): {e}",
                    manifest_path.display()
                );
                continue;
            }
        };
        let Ok(manifest) = serde_json::from_str::<super::types::ToolManifest>(&content) else {
            continue;
        };
        if !super::bundle::bundle_installed(&manifest.id) {
            continue;
        }
        for skill in &manifest.companion_skills {
            map.insert(skill.clone(), manifest.id.clone());
        }
    }
    map
}

/// `with_roots` 的返回包装：持有 ENV_LOCK 的 manager，经 Deref 透明调用方法，
/// guard 随测试绑定结束自动释放。
#[cfg(test)]
struct LockedSkillManager {
    _guard: std::sync::MutexGuard<'static, ()>,
    inner: SkillMarketplaceManager,
}

#[cfg(test)]
impl std::ops::Deref for LockedSkillManager {
    type Target = SkillMarketplaceManager;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// Collect the `(relative path, contents)` list of the embedded resource
/// subtree for update detection.
/// Same rules as [`extract_embedded_subdir`]: strip the `source_dir` prefix,
/// skip SOURCE.md, and skip `__pycache__`/`*.pyc` (the shared
/// `plugin_import::is_python_cache_rel_path` predicate used by package import
/// comparison and package export) — otherwise pyc files mixed in at build
/// time would make the embedded fingerprint permanently differ from the
/// on-disk fingerprint, keeping `update_available` stuck on (G6).
fn collect_embedded_files(dir: &Dir<'_>, source_dir: &str, out: &mut Vec<(String, Vec<u8>)>) {
    let prefix = format!("{source_dir}/");
    for file in dir.files() {
        let p = file.path().to_string_lossy();
        let rel = p.strip_prefix(&prefix).unwrap_or(&p);
        if Path::new(rel).file_name().and_then(|s| s.to_str()) == Some("SOURCE.md") {
            continue;
        }
        if super::plugin_import::is_python_cache_rel_path(rel) {
            continue;
        }
        out.push((rel.to_string(), file.contents().to_vec()));
    }
    for sub in dir.dirs() {
        collect_embedded_files(sub, source_dir, out);
    }
}

/// 递归收集磁盘技能目录的 `(相对路径, 内容)` 列表,供更新检测比对。
/// 跳过 `.installed-from` 安装标记(非技能内容);相对路径统一用 `/` 分隔,
/// 与嵌入侧口径一致。遍历失败返回 Err(调用方按"可更新"处理,重装自愈)。
fn collect_disk_files(dir: &Path, out: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
    collect_disk_files_under(dir, dir, out)
}

fn collect_disk_files_under(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, Vec<u8>)>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_disk_files_under(root, &path, out)?;
            continue;
        }
        if entry.file_name().to_string_lossy() == INSTALLED_FROM_MARKER {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        // The fingerprint walk feeds the update
        // probe and the display-edit path; a FIFO planted as a non-SKILL.md
        // file in an installed tree must refuse through the hardened
        // primitive (surfaces as a fingerprint/read error like any other IO
        // failure) instead of blocking `read()` forever.
        let bytes = crate::platform::filesystem::read_private_data_file_bytes(&path)?;
        out.push((rel, bytes));
    }
    Ok(())
}

/// 递归写出 `include_dir` 子目录到 `dest`,strip 掉 `source_dir` 前缀
/// (`file.path()` 是相对最外层 include_dir 根的完整路径,如 "pptx/SKILL.md")。
/// 跳过 vendored 来源标注文件 SOURCE.md(非 skill 运行内容)。
/// 同样排除 `__pycache__/` 与 `*.pyc`(判定复用
/// `plugin_import::is_python_cache_rel_path`):include_dir! 按文件系统内嵌
/// (不受 .gitignore 约束),在仓库里直接运行技能脚本产生的 Python 编译缓存
/// 若不排除,会在用户安装预置技能时物化到运行时目录(跨平台 cpython 版本耦合)。
fn extract_embedded_subdir(dir: &Dir<'_>, source_dir: &str, dest: &Path) -> std::io::Result<()> {
    let prefix = format!("{source_dir}/");
    for file in dir.files() {
        let p = file.path();
        if super::plugin_import::is_python_cache_rel_path(&p.to_string_lossy()) {
            continue;
        }
        let p = p.to_string_lossy();
        let rel = p.strip_prefix(&prefix).unwrap_or(&p);
        if Path::new(rel).file_name().and_then(|s| s.to_str()) == Some("SOURCE.md") {
            continue;
        }
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, file.contents())?;
    }
    for sub in dir.dirs() {
        if sub
            .path()
            .components()
            .any(|c| c.as_os_str() == "__pycache__")
        {
            continue;
        }
        extract_embedded_subdir(sub, source_dir, dest)?;
    }
    Ok(())
}

/// 目录树内容指纹：SHA-256（排序后的 相对路径+字节 流），路径统一 '/' 分隔。
/// 豁免口径与既有比对一致：磁盘侧跳过 `.installed-from`（旧布局标记），
/// 嵌入侧跳过 SOURCE.md（见 collect_* 两个收集器）。
/// `pub(crate)`：MCP 包目录指纹（mcp_catalog 释放/校验）复用同一实现。
pub(crate) fn dir_fingerprint(dir: &Path) -> Result<String, String> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    collect_disk_files(dir, &mut files).map_err(|e| format!("遍历 {} 失败: {e}", dir.display()))?;
    Ok(fingerprint_of(&mut files))
}

/// 嵌入资源（预置技能当前版本）的内容指纹；嵌入目录缺失 → None。
fn embedded_skill_fingerprint(m: &SkillManifest) -> Option<String> {
    let dir = MARKETPLACE_DIR.get_dir(m.id)?;
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    collect_embedded_files(dir, m.id, &mut files);
    Some(fingerprint_of(&mut files))
}

fn fingerprint_of(files: &mut [(String, Vec<u8>)]) -> String {
    files.sort();
    let mut digest = Sha256::new();
    for (rel, bytes) in files.iter() {
        digest.update(rel.as_bytes());
        digest.update(b"\0");
        digest.update(bytes);
        digest.update(b"\0");
    }
    crate::platform::encoding::hex_lower(&digest.finalize())
}

/// Installed-skills listing reads SKILL.md whole for name/description; cap
/// the read at the same 512 KiB the fork-side discovery/audit gate uses,
/// so a hand-placed oversized SKILL.md cannot balloon the listing either
/// (r4 review). Over-cap reads as None — the same treatment as an
/// unreadable file, consistent with discovery's "skill skipped" semantics.
/// Aliased to the fork gate's own const (the dependency is in this crate's
/// graph) so the two gates cannot drift (r5 review).
pub(crate) const MAX_SKILL_MD_READ_BYTES: u64 =
    deepseek_tui::skills::audit::AUDIT_MAX_SKILL_MD_BYTES;

fn read_skill_md_capped(md_path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(md_path).ok()?;
    let bytes =
        crate::platform::filesystem::read_capped(&mut file, MAX_SKILL_MD_READ_BYTES).ok()?;
    String::from_utf8(bytes).ok()
}

/// Same cap as [`read_skill_md_capped`], but loud: the display-edit lanes
/// are user-driven writes over the same file, so a hand-placed oversized
/// SKILL.md must fail the edit with a readable reason instead of being
/// silently skipped (the listing would never even show that skill) —
/// an unbounded `read_to_string` was the last whole-file allocation left
/// on this tree (r5 review).
fn read_skill_md_capped_strict(md_path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(md_path)
        .map_err(|e| format!("读取 {} 失败: {e}", md_path.display()))?;
    let bytes = crate::platform::filesystem::read_capped(&mut file, MAX_SKILL_MD_READ_BYTES)
        .map_err(|e| {
            // 只有真正超界才补「超上限」诊断；普通 IO 失败(EACCES/EIO)挂上
            // 这句会让用户把权限问题当尺寸问题排查（r8 审）。
            if e.kind() == std::io::ErrorKind::InvalidData {
                format!(
                    "读取 {} 失败: {e}（SKILL.md 超过 {} KiB 审读上限）",
                    md_path.display(),
                    MAX_SKILL_MD_READ_BYTES / 1024
                )
            } else {
                format!("读取 {} 失败: {e}", md_path.display())
            }
        })?;
    String::from_utf8(bytes).map_err(|e| format!("{} 不是有效 UTF-8: {e}", md_path.display()))
}

fn read_skill_name(md_path: &Path) -> Option<String> {
    read_skill_name_from_str(&read_skill_md_capped(md_path)?)
}

/// Import-lane twin of [`read_skill_name`], loud per the r8 annotation
/// discipline: an over-cap SKILL.md (InvalidData from the capped read)
/// must report the size cap, not masquerade as a missing-name error —
/// a 600 KiB SKILL.md with valid frontmatter is far under the 200 MiB
/// plugin-subtree import gate, and 「缺 name 字段」 sends the user debugging
/// their frontmatter for a size problem (r11 review minor). Plain IO
/// failures keep their plain message for the same reason as
/// [`read_skill_md_capped_strict`].
fn read_skill_name_for_import(md_path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(md_path).map_err(|e| format!("解包后读取 SKILL.md 失败: {e}"))?;
    let bytes = crate::platform::filesystem::read_capped(&mut file, MAX_SKILL_MD_READ_BYTES)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::InvalidData {
                format!(
                    "解包后 SKILL.md 超过 {} KiB 审读上限，无法导入（请精简 SKILL.md 后重试）",
                    MAX_SKILL_MD_READ_BYTES / 1024
                )
            } else {
                format!("解包后读取 SKILL.md 失败: {e}")
            }
        })?;
    let text =
        String::from_utf8(bytes).map_err(|e| format!("解包后 SKILL.md 不是有效 UTF-8: {e}"))?;
    read_skill_name_from_str(&text).ok_or_else(|| "解包后 SKILL.md 缺 name 字段".to_string())
}

/// 解析 SKILL.md frontmatter 的 `name:`(前两个 `---` 之间的第一个顶层 name 行)。
/// `pub(crate)`：统一插件导入（plugin_import）的裸技能回退复用同一解析口径。
/// `pub` (round-41 review): the CLI's `plugins skills install/import` uses
/// the very frontmatter reader the GUI pipeline runs, so a fallback-name
/// decision cannot drift between surfaces.
pub fn read_skill_name_from_str(content: &str) -> Option<String> {
    let mut lines = content.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let t = line.trim();
        if t == "---" {
            break;
        }
        if let Some(rest) = t.strip_prefix("name:") {
            let v = rest.trim().trim_matches('"').trim_matches('\'').trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn read_skill_description(md_path: &Path) -> Option<String> {
    let raw = read_skill_description_from_str(&read_skill_md_capped(md_path)?)?;
    // 展示口径截断（与 MAX_DISPLAY_DESCRIPTION_CHARS 对齐）；备份/互洽校验用
    // `read_skill_description_from_str` 的原值，不截断。
    Some(
        raw.chars()
            .take(super::store::MAX_DISPLAY_DESCRIPTION_CHARS)
            .collect(),
    )
}

/// 解析 SKILL.md frontmatter 的 `description:` **原值**（不截断；展示读取与
/// SKILL.md 回写互洽校验/原值备份共用）。语义**镜像 CodeWhale 平铺 frontmatter
/// 解析器**（`CodeWhale/crates/tui/src/skills/mod.rs` 的 `parse_skill`）：
///
/// - 任意缩进的 `description:` 行都算（平摊解析不区分嵌套），重复键 last-wins，
///   后出现的空值覆盖先出现的非空值；**例外**：其他键的 `|`/`>` 块状续行属于
///   那个键的值（引擎对任意键消费块续行），块内的 `description:` 行不算；
/// - 支持六种块状标记（`|` `>` 及 `|-` `|+` `>-` `>+` chomping）：续行 = 缩进
///   大于键行基准缩进的行与空行，按首个非空行缩进剥一层；literal 按 `\n` 连接，
///   folded 非空行以空格折叠、空行成段间换行；
/// - 单行值剥**成对**单/双引号；`#` 开头的整行注释跳过（行内注释不算）；
/// - 首 `---` 前容忍空白；BOM / 无 frontmatter → 引擎走 `# Heading` 降级
///   路径（description 为空）→ None；缺结束 `---` 时引擎直接拒绝该技能
///   （`parse_skill` Err），展示口径同样按 None 处理。
///
/// 为何镜像而不复用：引擎的 from-str 解析入口是 `pub(crate)`，应用侧做
/// 「回写结果能否被引擎读回」的互洽校验无可调用的公共 API（读侧虽可经
/// `SkillRegistry::discover` 走真实解析器，但写侧校验不行）。上游暴露解析
/// 入口是更优解（fork 政策：可复用基础能力优先上游）；在此之前，两端口径
/// 一致由本镜像 + `skill_description_mirrors_engine_flat_parser` 测试钉住
/// ——该测试锁定的是语义清单而非引擎本身，CodeWhale 侧改动 `parse_skill`
/// 时须人工对照同步这里。改这里前先对照引擎实现。
fn read_skill_description_from_str(content: &str) -> Option<String> {
    if !content.trim_start().starts_with("---") {
        return None;
    }
    let start = content.find("---")?;
    let rest = &content[start + 3..];
    let end = rest.find("---")?;
    let frontmatter = &rest[..end];
    let lines: Vec<&str> = frontmatter.lines().collect();
    let mut description: Option<String> = None;
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            i += 1;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            i += 1;
            continue;
        };
        let value = value.trim();
        let is_block_scalar = matches!(value, ">" | "|" | ">-" | ">+" | "|-" | "|+");
        if !key.trim().eq_ignore_ascii_case("description") {
            // 引擎对**任意键**消费块状续行（is_block_scalar 判定在键过滤之前，
            // `|`/`>` 块整块进那个键的值）——其他键块内的 `description:` 行
            // 不是 description。镜像必须同样跳过这些续行，否则会读出引擎侧
            // 不存在的幻影 description。
            if is_block_scalar {
                let base_indent = raw.len() - raw.trim_start().len();
                i += 1;
                while i < lines.len() {
                    let raw_line = lines[i];
                    if raw_line.trim().is_empty() {
                        i += 1;
                        continue;
                    }
                    if raw_line.len() - raw_line.trim_start().len() > base_indent {
                        i += 1;
                    } else {
                        break;
                    }
                }
            } else {
                i += 1;
            }
            continue;
        }
        if is_block_scalar {
            let is_folded = value.starts_with('>');
            let chomp_strip = value.ends_with('-');
            let chomp_keep = value.ends_with('+');
            let base_indent = raw.len() - raw.trim_start().len();
            let mut block: Vec<&str> = Vec::new();
            let mut content_indent: Option<usize> = None;
            i += 1;
            while i < lines.len() {
                let raw_line = lines[i];
                if raw_line.trim().is_empty() {
                    block.push("");
                    i += 1;
                    continue;
                }
                let indent = raw_line.len() - raw_line.trim_start().len();
                if indent > base_indent {
                    if content_indent.is_none() {
                        content_indent = Some(indent);
                    }
                    block.push(raw_line);
                    i += 1;
                } else {
                    break;
                }
            }
            let content_indent = content_indent.unwrap_or(base_indent);
            let block: Vec<&str> = block
                .into_iter()
                .map(|l| {
                    if l.is_empty() {
                        ""
                    } else {
                        let indent = l.len() - l.trim_start().len();
                        // trim_start 会剥多字节空白（U+3000/NBSP），字节计数
                        // 的 min 可能落在字符中间——钳到最近字符边界再切，
                        // 防 panic。引擎同款切片在此形态上自身 panic（上游
                        // 隐患）：这是防御性分歧，仅影响引擎无法处理的形态，
                        // 非 panic 输入两侧逐字节一致（不得加入差分矩阵）。
                        let mut strip = indent.min(content_indent);
                        while !l.is_char_boundary(strip) {
                            strip -= 1;
                        }
                        &l[strip..]
                    }
                })
                .collect();
            // chomping 作用于尾部空行：strip 全删 / clip 至多留一行 / keep 全留
            let block = if chomp_strip {
                let mut b = block;
                while b.last().is_some_and(|s| s.is_empty()) {
                    b.pop();
                }
                b
            } else if !chomp_keep {
                let mut b = block;
                while b.len() >= 2 && b[b.len() - 1].is_empty() && b[b.len() - 2].is_empty() {
                    b.pop();
                }
                b
            } else {
                block
            };
            let joined = if is_folded {
                // 折叠：非空行以空格连接，空行成段间换行
                let mut result = String::new();
                let mut pending_space = false;
                for l in &block {
                    if l.is_empty() {
                        result.push('\n');
                        pending_space = false;
                    } else {
                        if pending_space {
                            result.push(' ');
                        }
                        result.push_str(l);
                        pending_space = true;
                    }
                }
                result
            } else {
                block.join("\n")
            };
            // 与引擎一致：块结果无条件采用，仅「完全为空」归一为 None（空串与
            // 「原本没有」在展示/备份哨兵口径下等价；引擎对空串返回 Some("")，
            // 属已知可接受的归一化）。纯空白非空值（如 keep 块的全空行 → "\n"）
            // 必须原样保留——引擎看得到它，备份/恢复口径才有意义。
            description = if joined.is_empty() {
                None
            } else {
                Some(joined)
            };
        } else {
            let unquoted = if (value.starts_with('"') && value.ends_with('"') && value.len() >= 2)
                || (value.starts_with('\'') && value.ends_with('\'') && value.len() >= 2)
            {
                &value[1..value.len() - 1]
            } else {
                value
            };
            description = if unquoted.is_empty() {
                None
            } else {
                Some(unquoted.to_string())
            };
            i += 1;
        }
    }
    description
}

/// 把 SKILL.md frontmatter 的 description 重写为新值（`sync_display_description`
/// 用），写口径与 [`read_skill_description_from_str`]（CodeWhale 引擎平铺解析器
/// 镜像）互洽：
///
/// - 已有**顶层** description（含 `|`/`>` 块状及其 `|-`/`>-`/`|+`/`>+` chomping
///   变体——续行按引擎消费口径一并删除）→ 原地替换（大小写不敏感，统一写小写
///   规范形）；嵌套 map 的缩进 `description:` 行**不在原位替换**（会破坏嵌套
///   结构），改为在 frontmatter 末尾插入顶层行——引擎平铺解析重复键 last-wins，
///   插在嵌套行之前会被盖回旧值；
/// - 没有 description → 插在 name 行之后（无 name 行则插在 opening `---` 后）；
/// - 值渲染复用 Restore 路径的无损渲染器 [`render_description_lines_lossless`]：
///   plain 安全单行写 plain；含 `"`/`\`/首尾 `'`/不便 plain 形态的单行写成对
///   单引号或块状字面量，逐字回读。曾对引号/反斜杠一律 Err 拒绝，合法文案
///   （如引用用户原话）被迫改写措辞——limits-audit 后 Set 与 Restore 同口径，
///   互洽校验兜底保证写读一致；仅控制字符（含换行）仍拒绝（生产 Set 流的
///   `validate_display_meta` 已先行同口径拒绝，这里保留防线）；
/// - 替换机制/结构守卫见 [`replace_top_level_description`]（frontmatter 边界取
///   **前两个 `---`**，与引擎一致；区间内第二个 `description:` 结构性拒绝）。
fn rewrite_frontmatter_description(content: &str, description: &str) -> Result<String, String> {
    let v = description.trim();
    if v.is_empty() {
        return Err("回写说明为空（清空覆盖走 extra 删 key，不回写 SKILL.md）".to_string());
    }
    if v.chars().any(|c| c.is_control()) {
        return Err("说明含控制字符/换行，无法写入单行 frontmatter".to_string());
    }
    let new_lines = render_description_lines_lossless(v)?;
    replace_top_level_description(content, &new_lines, v)
}

/// 清覆盖恢复专用：把备份的引擎口径**原值**无损渲染成 frontmatter 行。与 Set
/// 路径的单行严格校验不同——备份值可能天然多行（原文件 `|`/`>` 块）或含引号
/// （原文件 plain 值内嵌引号），单行 rewrite 会把它们拒之门外，清空从此永久
/// Err。渲染策略：
///
/// - 单行值能以 plain 形无损回读（无换行/引号/反斜杠/首尾空白、plain 安全）→
///   写单行（与常见原文件形态一致，字节最省）；
/// - 单行但不便 plain（首尾空白会被读端 trim 掉、或 plain 指示符形态）且不含
///   引号/反斜杠/换行 → 写**成对单引号**行：两侧读端（引擎/镜像）都只剥引号、
///   不动引号内空白，`description: '  x'` 逐字读回 `  x`——这是带前导/尾随
///   空白的单行备份（如原文件 `description: "  x"`）唯一能无损落盘的形态
///   （块状渲染会把首行空白当基准缩进剥掉，回写即丢字符、清空从此卡死）；
/// - 其余值写块状字面量 `|-`（无尾换行）/`|+`（有尾换行，chomping 保尾部空行），
///   续行按 2 空格缩进**逐字**保留——块内容只剥一层基准缩进，引号、行内空白、
///   多行结构都原样回读，互洽校验（[`replace_top_level_description`]）兜底。
///
/// 限制：多行值的首个非空行不得带前导空格（引擎块读取以它定基准缩进，剥掉后
/// 无法还原）。生产读取器产出的备份天然满足（单行值被 trim、块值首行剥尽
/// 缩进）；其余表达不了的畸形备份由互洽校验 Err 拒绝（fail-closed，不动文件）。
fn render_description_lines_lossless(v: &str) -> Result<Vec<String>, String> {
    if v.is_empty() {
        return Err("恢复说明为空（空哨兵走删行恢复，不进块状渲染）".to_string());
    }
    // \t 在单引号行与块内容里都能逐字回读（读端只 trim 行首尾、tab 不触发
    // 行边界），放行；其余控制字符仍拒绝。
    if v.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err("备份说明含换行/制表符之外的控制字符，拒绝恢复".to_string());
    }
    let has_newline = v.contains('\n');
    // plain 形只剥行首尾空白（读端 value.trim()），首尾带空白（含 tab）的值
    // 一律走单引号/块状，不走 plain。
    let plain_safe = !has_newline
        && v.trim() == v
        && !v.contains('"')
        && !v.contains('\\')
        && !v.starts_with('\'')
        && !v.ends_with('\'')
        && !yaml_plain_needs_quotes(v);
    if plain_safe {
        return Ok(vec![format!("description: {v}")]);
    }
    // 单行单引号兜底：值内不能有引号/反斜杠（会破坏成对剥引号），tab 放行。
    let single_quotable =
        !has_newline && !v.contains('\'') && !v.contains('"') && !v.contains('\\');
    if single_quotable {
        return Ok(vec![format!("description: '{v}'")]);
    }
    let marker = if v.ends_with('\n') { "|+" } else { "|-" };
    let mut out = vec![format!("description: {marker}")];
    for l in v.split('\n') {
        out.push(if l.is_empty() {
            String::new()
        } else {
            format!("  {l}")
        });
    }
    Ok(out)
}

/// 清覆盖时把 SKILL.md frontmatter 的 description 恢复为备份原值（无损渲染，
/// 见 [`render_description_lines_lossless`]）。空串哨兵的删行恢复不走这里
/// （调用方走 [`remove_frontmatter_description`]）。
fn restore_frontmatter_description(content: &str, backup: &str) -> Result<String, String> {
    let new_lines = render_description_lines_lossless(backup)?;
    replace_top_level_description(content, &new_lines, backup)
}

/// Frontmatter scaffolding shared by the description writers: split into lines
/// with the closing-`---` index validated (both writers reject the same two
/// malformed shapes, same messages). Returns `(lines, fm_end,
/// had_trailing_newline)`; `fm_end` is the closing `---` line index.
fn split_frontmatter(content: &str) -> Result<(Vec<&str>, usize, bool), String> {
    let had_trailing_newline = content.ends_with('\n');
    let lines: Vec<&str> = content.lines().collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return Err("SKILL.md 缺 frontmatter（首行非 ---），拒绝回写".to_string());
    }
    // 前两个 --- 区间为 frontmatter；缺结束标记 = 畸形 frontmatter，拒绝改。
    let Some(fm_end) = lines
        .iter()
        .skip(1)
        .position(|l| l.trim() == "---")
        .map(|p| p + 1)
    else {
        return Err("SKILL.md frontmatter 缺结束 ---，拒绝回写".to_string());
    };
    Ok((lines, fm_end, had_trailing_newline))
}

/// 把改写后的行按原文件换行风格与尾随换行拼回全文（[`split_frontmatter`]
/// 拆分结果的逆操作）。
fn rejoin_content(lines: Vec<String>, newline: &str, had_trailing_newline: bool) -> String {
    let mut s = lines.join(newline);
    if had_trailing_newline {
        s.push_str(newline);
    }
    s
}

/// 把顶层 description 行替换为 `new_lines`（单行 plain 或块状多行），Set 回写与
/// Restore 共用：frontmatter 边界判定（前两个 `---`）、旧块状续行消费、插入
/// 位置选择（嵌套 description 时插 frontmatter 末尾——last-wins）与全部结构
/// 守卫。互洽校验以 `expect` 为准：改写结果经镜像读取器必须**精确**读回
/// `expect`（Set 传 trim 后新值；Restore 传备份原值，不 trim——恢复不得静默
/// 归一化原值）。任何读写口径分歧直接 Err，不落盘。
fn replace_top_level_description(
    content: &str,
    new_lines: &[String],
    expect: &str,
) -> Result<String, String> {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let (lines, fm_end, had_trailing_newline) = split_frontmatter(content)?;

    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 1);
    out.push(lines[0].to_string());
    let mut name_insert_at: Option<usize> = None;
    // name 值为引擎块标记时为 true：其续行（空行/缩进行）逐行经过期间，
    // 插入点持续后移到块尾（见下方 name 分支注释）。
    let mut name_block_open = false;
    let mut name_block_start = 0;
    let mut replaced = false;
    // 嵌套 map 里的 description（缩进行，任意大小写）：不动它，但插入点须在其后。
    let mut nested_desc_seen = false;
    let mut i = 1;
    while i < fm_end {
        let raw = lines[i];
        let t = raw.trim();
        let indent = raw.len() - raw.trim_start().len();
        // 键匹配只认顶层（indent == 0）：缩进行的 `description:`/`name:` 属嵌套
        // map 字段，原位改写会破坏嵌套结构（trim 后前缀匹配会误命中）。
        if indent == 0 {
            if let Some(colon) = t.find(':') {
                // 键名去空白再比对（读端/引擎同样 trim 键）——`description : old`
                // 这种键-冒号间带空格的写法对引擎是 description，写端不得漏判。
                let key = t[..colon].trim();
                let rest = t[colon + 1..].trim();
                if key.eq_ignore_ascii_case("description") {
                    out.extend(new_lines.iter().cloned());
                    replaced = true;
                    i += 1;
                    // 块状：续行 = 空行或缩进行（与读端消费口径一致），遇顶层字段
                    // 结束。判定与引擎/读端同口径：**六个精确标记**。`|2` 这类带
                    // 缩进指示符的写法对引擎是普通值，其缩进续行是独立平铺键
                    // （里面可以有引擎可见的 `name:`）——按前缀匹配去消费会把
                    // 这些键一并吞掉，轻则技能静默改名、重则缺 name 被引擎整包
                    // 拒收；不消费时它们留在原位，平铺 last-wins 语义不受影响。
                    if is_engine_block_marker(rest) {
                        while i < fm_end {
                            let l = lines[i];
                            if !l.trim().is_empty() && l.len() == l.trim_start().len() {
                                break;
                            }
                            i += 1;
                        }
                    }
                    continue;
                }
                if key.eq_ignore_ascii_case("name") {
                    // 插入点缺省紧随 name 行（out.len() 是 name 行将落入的
                    // 下标，+1 即其后）；name 值为引擎块标记时其续行（空行/
                    // 缩进行，口径同上方 description 替换分支）也属 name 的
                    // 块——插入点须越过整块，否则插入行把块切断，引擎把
                    // name 读成残块（空块 → 缺 name 整包拒收，模型侧技能
                    // 静默消失），而 description 口径的互洽校验看
                    // 不见这种损坏。
                    name_insert_at = Some(out.len() + 1);
                    name_block_open = is_engine_block_marker(rest);
                    name_block_start = i;
                }
            }
        } else if t
            .split_once(':')
            // 无冒号的裸 `description` 单词行不是 description（读端/引擎都不认），
            // 不得触发「插到末尾」分支——口径同顶层替换匹配。
            .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("description"))
        {
            nested_desc_seen = true;
        }
        out.push(lines[i].to_string());
        i += 1;
        // name 块续行（空行或缩进行）逐行经过期间，插入点后移到块尾；
        // 遇顶层非空行（无缩进）即闭块——口径与 description 替换分支一致。
        // name 行自身是顶层非空行，但属块头，不参与闭块判定。
        if name_block_open && i - 1 != name_block_start {
            let pushed = lines[i - 1];
            if pushed.trim().is_empty() || pushed.len() != pushed.trim_start().len() {
                name_insert_at = Some(out.len());
            } else {
                name_block_open = false;
            }
        }
    }
    if !replaced {
        let at = if nested_desc_seen {
            // frontmatter 末尾（closing --- 之前）：CodeWhale 平摊解析重复键
            // last-wins，插在嵌套 description 之前会被盖回旧值（模型侧不同步）。
            out.len()
        } else {
            name_insert_at.unwrap_or(1)
        };
        out.splice(at..at, new_lines.iter().cloned());
    }
    for l in &lines[fm_end..] {
        out.push((*l).to_string());
    }
    let s = rejoin_content(out, newline, had_trailing_newline);
    // 结构守卫：改写后行视图（第一个整行 --- 边界内）不得残留多个顶层
    // description。输入侧显式重复键（都替换成新值仍留两行）、或块状续行里的
    // 裸 `---` 让部分旧 description 落在写入器行边界外未被替换——这两种畸形
    // 输入虽经引擎子串边界读回新值（下方互洽校验会过），但行视图留下重复
    // 顶层键，任何按行/真实 YAML 的读者都会歧义。畸形输入不值得猜，拒绝。
    if count_top_level_description_lines(&s) > 1 {
        return Err("SKILL.md frontmatter 内存在多个 description 定义，拒绝回写".to_string());
    }
    // 互洽校验（生产路径常开，非 debug_assert）：改写结果经镜像读取器必须读回
    // expect（Set = trim 后新值；Restore = 备份原值，不 trim——恢复不得静默
    // 归一化原值）。嵌套 description 走「frontmatter 末尾插入」，last-wins
    // 语义下该断言同时验证插入位置正确。失败说明写口径与引擎镜像读口径出现了
    // 分歧——直接 Err，不落盘一个引擎读不回的值。
    if read_skill_description_from_str(&s).as_deref() != Some(expect) {
        return Err("SKILL.md 回写结果与读取口径互洽校验失败（内部不一致），拒绝落盘".to_string());
    }
    Ok(s)
}

/// 删除 SKILL.md frontmatter 里的顶层 description 行（含块状续行）——恢复
/// 「原本没有 description」的空备份哨兵用。与 [`rewrite_frontmatter_description`]
/// 同一套结构守卫（frontmatter 边界、多重定义拒绝、块状续行消费）；嵌套缩进的
/// description 不动（属嵌套 map 字段）。删完经镜像读取器校验读回 None。
fn remove_frontmatter_description(content: &str) -> Result<String, String> {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let (lines, fm_end, had_trailing_newline) = split_frontmatter(content)?;

    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    out.push(lines[0].to_string());
    let mut i = 1;
    while i < fm_end {
        let raw = lines[i];
        let t = raw.trim();
        let indent = raw.len() - raw.trim_start().len();
        if indent == 0 {
            if let Some(colon) = t.find(':') {
                // 键名去空白再比对（读端/引擎同样 trim 键）——`description : old`
                // 这种键-冒号间带空格的写法对引擎是 description，写端不得漏判。
                let key = t[..colon].trim();
                let rest = t[colon + 1..].trim();
                if key.eq_ignore_ascii_case("description") {
                    i += 1;
                    // 块状续行一并删除（口径同 rewrite_frontmatter_description：
                    // 六个精确标记才消费，`|2` 续行是引擎可见的独立键，不动）
                    if is_engine_block_marker(rest) {
                        while i < fm_end {
                            let l = lines[i];
                            if !l.trim().is_empty() && l.len() == l.trim_start().len() {
                                break;
                            }
                            i += 1;
                        }
                    }
                    continue;
                }
            }
        }
        out.push(lines[i].to_string());
        i += 1;
    }
    for l in &lines[fm_end..] {
        out.push((*l).to_string());
    }
    let s = rejoin_content(out, newline, had_trailing_newline);
    // 结构守卫：删行后行视图不得残留任何顶层 description（显式重复键只删一个
    // 会留一个——畸形输入拒绝，口径同 rewrite_frontmatter_description）。
    if count_top_level_description_lines(&s) > 0 {
        return Err("SKILL.md frontmatter 内存在多个 description 定义，拒绝回写".to_string());
    }
    if read_skill_description_from_str(&s).is_some() {
        return Err("SKILL.md 删行结果与读取口径互洽校验失败（内部不一致），拒绝落盘".to_string());
    }
    Ok(s)
}

/// 引擎块标量判定：**六个精确变体**（`|`/`>` 及其 `-`/`+` chomping），与
/// `parse_skill` 的精确匹配、读端 [`read_skill_description_from_str`] 的
/// `is_block_scalar` 同口径。`|2` 等带缩进指示符的写法对引擎是**普通值**，
/// 其缩进续行是独立平铺键（可含引擎可见的 `name:`）——写端消费旧 description
/// 块续行前必须用本判定，前缀匹配会把这类续行误吞。
fn is_engine_block_marker(value: &str) -> bool {
    matches!(value, ">" | "|" | ">-" | ">+" | "|-" | "|+")
}

/// 行视图（第一个整行 `---` 边界内）的顶层 `description:` 行数——写端口径的
/// 结构守卫用（引擎按子串边界解析，与行边界不同；见
/// [`rewrite_frontmatter_description`] 的结构守卫注释）。口径与写端替换匹配、
/// 读端解析对齐：必须有冒号、键名 trim 后等于 description——无冒号的裸
/// `description` 单词行对三方都不是 description，不得计入（计入会让守卫对
/// 合法输入误报「多重定义」拒绝回写）。
fn count_top_level_description_lines(content: &str) -> usize {
    split_frontmatter(content)
        .map(|(lines, fm_end, _)| {
            lines[1..fm_end]
                .iter()
                .filter(|l| {
                    let lt = l.trim();
                    lt.len() == l.len()
                        && lt
                            .split_once(':')
                            // 键名 trim 后再比对，口径同读端/引擎（`description : x` 也算）
                            .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("description"))
                })
                .count()
        })
        .unwrap_or(0)
}

/// 值按 YAML plain scalar 写是否不安全（需双引号包裹）。保守口径：宁可多引。
/// 调用方已保证值内无 `"` / `\`，包裹后两种解析口径（本模块剥引号读法与真实
/// YAML 解析器）得到同一字符串。
fn yaml_plain_needs_quotes(v: &str) -> bool {
    let Some(first) = v.chars().next() else {
        return false;
    };
    // 起始指示符（含读端的块状标记 | >）；- ? : 保守一律算（后随空白/结尾才是
    // 真指示符，但包裹无害）。
    if matches!(
        first,
        '!' | '&'
            | '*'
            | '?'
            | '|'
            | '>'
            | '%'
            | '@'
            | '`'
            | '#'
            | ','
            | '['
            | ']'
            | '{'
            | '}'
            | '-'
            | ':'
    ) {
        return true;
    }
    // 内嵌 ": " / " #"、以 ':' 结尾
    if v.contains(": ") || v.contains(" #") || v.ends_with(':') {
        return true;
    }
    // YAML 非字符串形态（真实 YAML 解析器会变类型）
    if matches!(
        v.to_ascii_lowercase().as_str(),
        "null" | "true" | "false" | "yes" | "no" | "on" | "off" | "~"
    ) || v.parse::<f64>().is_ok()
    {
        return true;
    }
    false
}

/// SKILL.md 布局优先级(越小越优先):根 SKILL.md(0) > `*/skills/<n>/SKILL.md`(1)
/// > `<n>/SKILL.md`(2) > 更深嵌套(3)。仿底座 scan_tarball 的 rank。
/// `pub(crate)`：统一插件导入的裸技能回退复用同一优先级。
pub(crate) fn skill_md_rank(path: &str) -> Option<usize> {
    if !path.eq_ignore_ascii_case("SKILL.md") && !path.to_ascii_lowercase().ends_with("/skill.md") {
        return None;
    }
    let parts: Vec<&str> = path.split('/').collect();
    match parts.len() {
        1 => Some(0),
        2 => Some(2),
        n if parts[n - 3].eq_ignore_ascii_case("skills") => Some(1),
        _ => Some(3),
    }
}

/// 含 SKILL.md 的目录(skill_root);根级 SKILL.md → 空串。
/// `pub(crate)`：统一插件导入的裸技能/裸 MCP 回退复用同一父目录推导。
pub(crate) fn skill_root_of(path: &str) -> String {
    match path.rfind('/') {
        Some(i) => path[..i].to_string(),
        None => String::new(),
    }
}

/// 技能名安全校验（`[a-zA-Z0-9_-]{1,64}`，禁 `.`/`..`）。`pub(crate)`：
/// 统一插件导入的裸技能回退复用同一口径。
pub(crate) fn is_safe_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Whether `skill_name` collides with a preset skill (embedded marketplace
/// manifest, by frontmatter/dir name). Upload channels must reject such names
/// up front: the preset install pipeline owns the name and its sweep/rehome
/// lifecycle would destroy or absorb the uploaded copy.
/// `pub(crate)`: the unified plugin import pipeline applies the same check.
pub(crate) fn is_preset_skill_name(skill_name: &str) -> bool {
    preset_manifests()
        .iter()
        .any(|m| m.skill_name == skill_name)
}

/// Whether `name` collides with a preset skill's MARKET id — the id install
/// records and deny entries are keyed under. Upload channels must reject
/// such ids up front: a record or deny entry under a preset market id makes
/// the consent gate treat the real preset as already known (its install
/// skips registration — fail-open), and read-time normalization would fold
/// the preset's alias vocabulary onto the upload.
pub(crate) fn is_preset_market_id(name: &str) -> bool {
    preset_manifests().iter().any(|m| m.id == name)
}

/// On-disk copies of `skill_name` under `<packages_root>/*/skills/` whose
/// package dir name differs from `own_pkg` (staging dirs like `<id>.tmp` /
/// `<id>.old` are excluded by the component-id check). Upload channels use
/// this to reject cross-package name collisions up front: another package's
/// copy must never be silently shadowed or swept away.
/// `pub(crate)`: the unified plugin import pipeline applies the same check.
pub(crate) fn foreign_skill_copies_under(
    packages_root: &Path,
    skill_name: &str,
    own_pkg: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(packages_root) {
        for entry in entries.flatten() {
            let pkg = entry.file_name().to_string_lossy().into_owned();
            if pkg == own_pkg || !super::plugin_import::is_safe_component_id(&pkg) {
                continue;
            }
            if entry.path().join("skills").join(skill_name).is_dir() {
                out.push(pkg);
            }
        }
    }
    out
}

/// 回收站恢复碰撞 preflight：导入通道拒绝的技能名碰撞对恢复同样成立 —— 回收
/// 期间市场状态可能已变（例如导入了把同名技能作为 companion 的包），碰撞状态
/// 下恢复会造出同技能的双份物理副本，此后技能卸载的候选目录清理会把唯一副本
/// 连他包副本一起删掉。与上传通道（`install_upload_skill`）同三查：预置名占用 /
/// The owner-claim and foreign-copy arms anchor "own" on `restoring_pkg` —
/// round-32 minor 5 (review #455): anchoring on the skill name misjudges a
/// live S pack as "own" when a single-skill pack happens to be named exactly
/// like the skill (both the claim and the physical nesting resolve to the
/// S-named pack == the skill name), so restoring P's skills/S/ would
/// double-materialize beside live bundles/S/. The identity fallback
/// (owner == skill name — no claim, no live copy) is NOT refused: it is the
/// restored pack's own undeclared skill, and the foreign-copy arm already
/// excludes live copies under other packs. Read-only registry/disk
/// inspection, no state changes; the colliding pack's import holds no shared
/// id lock here — extreme interleavings are backstopped by the
/// fail-closed refusal in skill uninstall. `pub(crate)`:
/// recycle_bin's `restore_plugin` applies the same check before taking the
/// directory back.
pub(crate) fn ensure_skill_restorable(restoring_pkg: &str, skill_name: &str) -> Result<(), String> {
    if is_preset_skill_name(skill_name) {
        return Err(format!(
            "技能名 '{skill_name}' 与市场预置技能冲突，无法恢复；请先卸载同名预置技能，或从回收站彻底删除后改名重新导入"
        ));
    }
    let owner = super::bundle::skill_owner_package(skill_name);
    // Round-32 minor 5 (review #455): refuse a real claim by ANOTHER pack.
    // The identity fallback (owner == skill_name — no manifest claim, no live
    // physical copy) is the "unclaimed skill of the pack being restored"
    // shape (a corrupt or under-declared combo's skills resolve to
    // themselves); the foreign-copy arm below already excludes live copies
    // under other packs at this point, so refusing on the fallback would
    // strand that legitimate restore (round-33 correction after it broke
    // restore_unreadable_bin_manifest_fails_toward_force et al.).
    if owner != skill_name && owner != restoring_pkg {
        return Err(format!(
            "技能名 '{skill_name}' 已被已安装包 '{owner}' 的配套技能占用，无法恢复；请先卸载该包再从回收站恢复"
        ));
    }
    if let Some(other) = foreign_skill_copies_under(
        &SkillMarketplaceManager::new().packages_root,
        skill_name,
        restoring_pkg,
    )
    .into_iter()
    .next()
    {
        return Err(format!(
            "技能 '{skill_name}' 已存在于包 '{other}'，无法恢复；请先卸载该包再从回收站恢复"
        ));
    }
    Ok(())
}

/// 把任意字符串（文件名 stem 等）净化为合法技能名：非 `[a-zA-Z0-9_-]` 字符 → `-`，
/// 掐头去尾的 `-` 去掉、截 64；空结果兜底 "skill"。`pub(crate)`：单 .md 导入的
/// 文件名兜底命名用。
/// `pub` (round-41 review): the CLI import fallback names skills through
/// the same sanitizer the GUI stores, byte-for-byte.
pub fn sanitize_skill_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "skill".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::marketplace::mcp_catalog;
    use crate::platform::test_support::with_temp_home;

    /// The marker constant now references the foundation `skills::install`
    /// public constant; this pin anchors the on-disk historical format (the
    /// legacy-layout `.installed-from` plaintext spec) to the foundation
    /// constant's current value — a foundation value change turns this red,
    /// while a foundation rename is exposed at compile time by the `use`
    /// import (a rename needs no separate assertion; an aliased comparison
    /// would be a tautology).
    #[test]
    fn forkguard_installed_from_marker_delegates_to_engine_constant() {
        assert_eq!(INSTALLED_FROM_MARKER, ".installed-from");
    }

    /// `extract_embedded_subdir` 的 Python 编译缓存排除与 runtime_bundle 的
    /// `extract_dir` 同规则:仓库内跑技能脚本产生的 `__pycache__/`/`*.pyc`
    /// 会被 include_dir! 内嵌,不得在用户安装预置技能时物化到运行时目录。
    #[test]
    fn python_cache_paths_are_excluded_from_extraction() {
        use crate::features::marketplace::plugin_import::is_python_cache_rel_path;
        assert!(is_python_cache_rel_path(
            "visualizer/scripts/__pycache__/validate.cpython-311.pyc"
        ));
        assert!(is_python_cache_rel_path("visualizer/scripts/validate.PYC"));
        assert!(!is_python_cache_rel_path(
            "visualizer/scripts/validate_visualizer_html.py"
        ));
        assert!(!is_python_cache_rel_path("pua/SKILL.md"));
    }

    #[test]
    fn parses_frontmatter_name() {
        let md = "---\nname: pua\ndescription: x\n---\n# h";
        assert_eq!(read_skill_name_from_str(md).as_deref(), Some("pua"));
        let multiline = "---\nname: huashu-nuwa\ndescription: |\n  多行\n  描述\n---\n";
        assert_eq!(
            read_skill_name_from_str(multiline).as_deref(),
            Some("huashu-nuwa")
        );
        assert!(read_skill_name_from_str("no frontmatter").is_none());
    }

    #[test]
    fn parses_frontmatter_description() {
        // 单行
        assert_eq!(
            read_skill_description_from_str("---\nname: x\ndescription: 整理会议纪要\n---\n")
                .as_deref(),
            Some("整理会议纪要")
        );
        // 引号剥离
        assert_eq!(
            read_skill_description_from_str("---\ndescription: \"带 引号\"\n---\n").as_deref(),
            Some("带 引号")
        );
        // | 块状（literal）：换行连接，空行保留（clip 至多一段尾换行）
        assert_eq!(
            read_skill_description_from_str(
                "---\ndescription: |\n  第一行\n  第二行\nname: x\n---\n"
            )
            .as_deref(),
            Some("第一行\n第二行")
        );
        // > 块状（folded）：非空行空格折叠
        assert_eq!(
            read_skill_description_from_str("---\ndescription: >\n  fold\n  ed\n---\n").as_deref(),
            Some("fold ed")
        );
        // 缺失 / 空 / 无 frontmatter
        assert!(read_skill_description_from_str("---\nname: x\n---\n").is_none());
        assert!(read_skill_description_from_str("---\ndescription: ''\n---\n").is_none());
        assert!(read_skill_description_from_str("no frontmatter").is_none());
    }

    /// 读取器是 CodeWhale 引擎平铺解析器（`parse_skill`）的镜像：本测试把引擎
    /// 语义逐条钉住——嵌套缩进 description 也算（平摊不区分嵌套；其他键的
    /// `|`/`>` 块状续行除外，见用例）、重复键 last-wins、chomping 变体、成对
    /// 引号剥离、`#` 注释行跳过、首 --- 前容忍空白、BOM 降级 None、空值覆盖。
    /// 改读取器前先对照引擎实现再同步本测试。
    #[test]
    fn skill_description_mirrors_engine_flat_parser() {
        // 嵌套（缩进）description 也算——引擎平摊解析不区分嵌套 map
        assert_eq!(
            read_skill_description_from_str(
                "---\nname: x\nmetadata:\n  description: 嵌套说明\n---\n"
            )
            .as_deref(),
            Some("嵌套说明"),
            "引擎平摊读取嵌套 description，镜像不得只认顶层"
        );
        // **例外**：其他键的块状续行属于那个键的值——引擎对任意键消费
        // `|`/`>` 块（is_block_scalar 判定在键过滤之前），块内的
        // `description:` 行不是 description。镜像若只跳键行会读出引擎侧
        // 不存在的幻影 description（回归钉：镜像曾在此分歧）。
        assert_eq!(
            read_skill_description_from_str(
                "---\nname: x\ninstructions: |\n  description: fake\n---\nbody\n"
            ),
            None,
            "其他键的 literal 块内 description 行不得算作 description"
        );
        assert_eq!(
            read_skill_description_from_str(
                "---\nname: x\nnotes: >\n  description: folded-fake\n---\n"
            ),
            None,
            "其他键的 folded 块内 description 行不得算作 description"
        );
        // 块消费结束后，真正的顶层 description 仍能读到（last-wins 到它）
        assert_eq!(
            read_skill_description_from_str(
                "---\nname: x\ninstructions: |\n  任意内容\ndescription: 真说明\n---\n"
            )
            .as_deref(),
            Some("真说明")
        );
        // 重复键 last-wins；后出现的空值覆盖先出现的非空值
        assert_eq!(
            read_skill_description_from_str("---\ndescription: 第一\ndescription: 第二\n---\n")
                .as_deref(),
            Some("第二")
        );
        assert_eq!(
            read_skill_description_from_str(
                "---\ndescription: 第一\nname: x\ndescription: ''\n---\n"
            )
            .as_deref(),
            None,
            "last-wins 下后出现的空值应覆盖"
        );
        // chomping 变体：|- strip / |+ keep / >- folded+strip
        assert_eq!(
            read_skill_description_from_str("---\ndescription: |-\n  a\n  b\n---\n").as_deref(),
            Some("a\nb")
        );
        assert_eq!(
            read_skill_description_from_str("---\ndescription: >-\n  fold\n  ed\n---\n").as_deref(),
            Some("fold ed")
        );
        // key 大小写不敏感（引擎统一小写）
        assert_eq!(
            read_skill_description_from_str("---\nDescription: 大写键\n---\n").as_deref(),
            Some("大写键")
        );
        // `#` 开头整行注释跳过（非注释行内的 # 不特殊处理）
        assert_eq!(
            read_skill_description_from_str("---\n# 注释\ndescription: 值\n---\n").as_deref(),
            Some("值")
        );
        // 首 --- 前容忍空白（引擎 trim_start 后判 starts_with）
        assert_eq!(
            read_skill_description_from_str("\n---\ndescription: 前置空白\n---\n").as_deref(),
            Some("前置空白")
        );
        // BOM：Rust trim 不剥 U+FEFF，引擎 starts_with("---") 不成立 → 降级路径
        assert!(read_skill_description_from_str("\u{feff}---\ndescription: x\n---\n").is_none());
        // 缺 name：镜像仍照读 description（展示/备份语义不依赖 name）——
        // 引擎 parse_skill 对缺 name 整包 Err、discover 丢弃（读不到），
        // 这是与引擎的既定差异边界而非镜像缺陷，故不进引擎等价比对矩阵。
        assert_eq!(
            read_skill_description_from_str("---\ndescription: 无名说明\n---\n").as_deref(),
            Some("无名说明"),
            "无 name 的 frontmatter 镜像仍应读出 description"
        );
        // keep-chomping 块只含空行：引擎无条件采用连接结果（Some("\n")），
        // 镜像不得 trim 归一成 None——否则备份会误打「原本没有」空串哨兵，
        // 清覆盖时把该删行恢复（评审发现的分歧）。
        assert_eq!(
            read_skill_description_from_str("---\ndescription: |+\n\n\n---\n").as_deref(),
            Some("\n"),
            "纯空白非空块值必须与引擎一致保留"
        );
        // 展示读取截断在 read_skill_description（文件版）做，from_str 返回原值
        let long = format!("---\ndescription: {}\n---\n", "字".repeat(300));
        assert_eq!(
            read_skill_description_from_str(&long)
                .unwrap()
                .chars()
                .count(),
            300
        );
    }

    /// 机械差异测试（differential guard）：上面的
    /// `skill_description_mirrors_engine_flat_parser` 只钉住手写期望，
    /// 引擎侧 `parse_skill` 改动时不会让 CI 变红；本测试把同一份 fixture
    /// 矩阵写成临时目录的真实 SKILL.md，让引擎
    /// [`deepseek_tui::skills::SkillRegistry::discover`] 走真实解析器，
    /// 与镜像 [`read_skill_description_from_str`] 逐条比对——引擎口径漂移
    /// （含 chomping/折叠/块边界/嵌套等任何语义变化）直接变成 CI 失败，
    /// 写侧互洽校验不再自洽于过期镜像。
    ///
    /// 发现布局契约：引擎 `discover_recursive` 只把**子目录**里的 SKILL.md
    /// 当技能（`<dir>/<subdir>/SKILL.md`），根目录直接放一份 SKILL.md 文件
    /// 会被按普通文件跳过——所以每个 fixture 包一层 `skill/` 子目录，
    /// discover 指向包装目录（此前指向叶子目录导致引擎侧恒空、矩阵整体失真）。
    ///
    /// 注意差异边界：引擎 `parse_skill` 缺 `name` 时整体 Err（discover 丢弃
    /// 该技能 → 引擎侧按 None 计）；镜像对无 name 的 frontmatter 仍照读
    /// description（展示/备份语义不依赖 name）。这类 fixture 放进等价比对
    /// 恒不成立，已移出手写矩阵、边界改由
    /// [`skill_description_mirrors_engine_flat_parser`] 钉住。
    #[test]
    fn skill_description_mirror_differs_from_engine_discover_nowhere() {
        let fixtures: &[&str] = &[
            // 基础：嵌套缩进也算（引擎平摊解析）
            "---\nname: x\nmetadata:\n  description: 嵌套说明\n---\n",
            // 其他键的 literal 块内 description 行不算
            "---\nname: x\ninstructions: |\n  description: fake\n---\nbody\n",
            // 其他键的 folded 块内 description 行不算
            "---\nname: x\nnotes: >\n  description: folded-fake\n---\n",
            // 块消费结束后顶层 description 仍可读（last-wins）
            "---\nname: x\ninstructions: |\n  任意内容\ndescription: 真说明\n---\n",
            // 重复键 last-wins
            "---\nname: x\ndescription: 第一\ndescription: 第二\n---\n",
            // 后出现的空值覆盖
            "---\nname: x\ndescription: 第一\nname: x\ndescription: ''\n---\n",
            // chomping：strip
            "---\nname: x\ndescription: |-\n  a\n  b\n---\n",
            // chomping：folded + strip
            "---\nname: x\ndescription: >-\n  fold\n  ed\n---\n",
            // keep：尾随空行保留
            "---\nname: x\ndescription: |+\n  a\n\n\n---\n",
            // 默认 clip：至多保留一个尾随空行
            "---\nname: x\ndescription: |\n  a\n\n\n---\n",
            // keep 块只含空行：两侧块内空行都无条件入块、keep 全保，
            // 字面量连接为 "\\n"（引擎 metadata 无条件采用，非空即保留）
            "---\nname: x\ndescription: |+\n\n\n---\n",
            // 大小写不敏感键
            "---\nName: X\ndescription: 小写值\n---\n",
            // 整行注释跳过
            "---\nname: x\n# 注释\ndescription: 值\n---\n",
            // 首 --- 前容忍空白
            "\n---\nname: x\ndescription: 前置空白\n---\n",
            // BOM：引擎 starts_with("---") 不成立 → 降级路径，description 空
            "\u{feff}---\nname: x\ndescription: x\n---\n",
            // 成对引号剥离
            "---\nname: x\ndescription: \"带 引号\"\n---\n",
            // 单引号行引号内首尾空白逐字回读（备份恢复的单引号兜底形态依赖
            // 此等价：两读端先 trim 后剥引号、剥后不再 trim，引号挡住内部空白）
            "---\nname: x\ndescription: '  前导空白  '\n---\n",
            // 引号内制表符同理逐字回读（单引号兜底对 tab 放行）
            "---\nname: x\ndescription: '\t制表符开头'\n---\n",
            // 缺结束 ---：引擎 parse_skill 因缺闭合围栏 Err，discover 丢弃该技能
            // （list() 查无此技 → 引擎侧 None）；镜像 rest.find("---") 同样失败
            // → None，两侧恰好吻合
            "---\nname: x\ndescription: 没闭合\n",
        ];

        let dir = std::env::temp_dir().join(format!(
            "pinvou-mirror-diff-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        for (i, fixture) in fixtures.iter().enumerate() {
            // 发现布局契约（见 doc 注释）：SKILL.md 必须在 discover 根的
            // 子目录里，包一层 `skill/`，discover 指向 case 目录。
            let case_dir = dir.join(format!("case-{i:02}"));
            let skill_dir = case_dir.join("skill");
            std::fs::create_dir_all(&skill_dir).unwrap();
            let md = skill_dir.join("SKILL.md");
            std::fs::write(&md, fixture).unwrap();

            // 引擎侧：真实解析器（缺闭合围栏 / 缺 name → parse Err →
            // discover 丢弃该技能并只记 warning，list() 里查无此技 → None）
            let registry = deepseek_tui::skills::SkillRegistry::discover(&case_dir);
            let engine_desc = registry
                .list()
                .first()
                .map(|s| s.description.clone())
                .filter(|d| !d.is_empty());
            // 镜像侧
            let mirror_desc = read_skill_description_from_str(fixture);

            assert_eq!(
                engine_desc, mirror_desc,
                "fixture #{i} 引擎/镜像分歧：\n{fixture:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ranks_skill_md_layouts() {
        assert_eq!(skill_md_rank("SKILL.md"), Some(0));
        assert_eq!(skill_md_rank("my-skill/SKILL.md"), Some(2));
        assert_eq!(skill_md_rank("repo/skills/foo/SKILL.md"), Some(1));
        assert_eq!(skill_md_rank("a/b/c/SKILL.md"), Some(3));
        assert_eq!(skill_md_rank("README.md"), None);
    }

    #[test]
    fn rejects_unsafe_names() {
        assert!(is_safe_skill_name("pua"));
        assert!(is_safe_skill_name("huashu-nuwa"));
        assert!(!is_safe_skill_name(""));
        assert!(!is_safe_skill_name(".."));
        assert!(!is_safe_skill_name("a/b"));
        assert!(!is_safe_skill_name("../etc"));
    }

    /// The import lane's SKILL.md errors must be attributable (r11 review
    /// minor): an over-cap file reports the size cap (InvalidData from the
    /// capped read), NOT the missing-name message — a valid-frontmatter
    /// 600 KiB file is under the 200 MiB import gate and the old
    /// `ok_or("缺 name 字段")` sent users debugging the wrong thing.
    #[test]
    fn skill_import_name_errors_name_the_size_cap_on_oversized_files() {
        let dir = fresh_dir("import_name_oversize");
        let md = dir.join("SKILL.md");
        let oversized = format!(
            "---\nname: big-skill\ndescription: x\n---\n\n{}",
            "x".repeat(600 * 1024)
        );
        std::fs::write(&md, oversized).expect("write oversized SKILL.md");
        let error = read_skill_name_for_import(&md).expect_err("over-cap must fail the read");
        assert!(
            error.contains("审读上限"),
            "error must name the cap: {error}"
        );
        assert!(
            !error.contains("缺 name"),
            "must not masquerade as missing-name: {error}"
        );

        // Valid frontmatter under the cap parses through the same lane.
        std::fs::write(&md, "---\nname: ok-skill\ndescription: x\n---\n\nbody").expect("rewrite");
        assert_eq!(
            read_skill_name_for_import(&md).expect("under-cap parses"),
            "ok-skill"
        );
        // A genuinely missing name still reports the missing-name error.
        std::fs::write(&md, "---\ndescription: no name here\n---\n\nbody").expect("rewrite");
        let error = read_skill_name_for_import(&md).expect_err("missing name must fail");
        assert!(
            error.contains("缺 name"),
            "missing name keeps its message: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fresh_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pinvou3_skilltest_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// round-32 review of PR #653 P2-1: when the marker cannot be read
    /// (classification unavailable) the migration must preserve the dir —
    /// treating the read failure fail-open as "unmarked" would delete
    /// registered content by name in the retirement branch (irrecoverable).
    /// wecomcli-msg with a 0o000 marker (retired name + an `upload:` marker)
    /// is kept as-is and enters no migration branch.
    #[cfg(unix)]
    #[test]
    fn flat_migration_preserves_dir_with_unreadable_marker() {
        use std::os::unix::fs::PermissionsExt;
        with_temp_home("pinvou3-flat-migration-unreadable-marker", || {
            let mgr = SkillMarketplaceManager::new();
            let dir = mgr.legacy_skills_dir.join("wecomcli-msg");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                "---\nname: wecomcli-msg\n---\nuser content",
            )
            .unwrap();
            let marker = dir.join(INSTALLED_FROM_MARKER);
            std::fs::write(&marker, "upload:user.zip").unwrap();
            std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o000)).unwrap();
            if !crate::platform::test_support::file_unreadable_or_skip(
                &marker,
                "flat_migration_preserves_dir_with_unreadable_marker",
            ) {
                return;
            }
            let report = mgr.migrate_flat_skills_layout();
            assert!(
                dir.join("SKILL.md").is_file(),
                "a classification-unavailable dir must be preserved (skipped \
                 this cycle, retried after registration recovers), never \
                 deleted under a retired name"
            );
            assert!(
                report.moved.is_empty() && report.removed_stale.is_empty(),
                "a classification-unavailable dir must enter no migration \
                 branch: {report:?}"
            );
        });
    }

    /// round-32 review of PR #653 P2-2: the retirement leg available on
    /// registration-import-failed cycles only touches cache dirs that are
    /// "confirmed unmarked + confirmed stale" — a disconnected connector's
    /// unmarked companion is deleted (otherwise the read-path fallback and
    /// session skill composition keep reaching sessions), a connected
    /// companion is kept (its move follows registration recovery), and
    /// marked / non-companion dirs are all preserved.
    #[test]
    fn retire_unmarked_flat_cache_only_touches_confirmed_unmarked_stale() {
        with_temp_home("pinvou3-retire-unmarked-flat-cache", || {
            // feishu disconnected (the feishu_disabled marker is on disk),
            // dingtalk connected (no marker).
            std::fs::write(
                crate::platform::paths::pinvou3_home().join("feishu_disabled"),
                b"",
            )
            .unwrap();
            let mgr = SkillMarketplaceManager::new();
            let legacy = &mgr.legacy_skills_dir;
            let seed = |name: &str, marker: Option<&str>| {
                let dir = legacy.join(name);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\nx")).unwrap();
                if let Some(m) = marker {
                    std::fs::write(dir.join(INSTALLED_FROM_MARKER), m).unwrap();
                }
                dir
            };
            let disconnected = seed("lark-shared", None); // unmarked + disconnected → delete
            let connected = seed("dws", None); // unmarked + connected → keep
            let non_companion = seed("visual-design", None); // unmarked + non-companion → keep
            let marked = seed("wecomcli-msg", Some("upload:user.zip")); // marked → keep
            let retired_name = seed("wecomcli-schedule", None); // unmarked retired name → delete
            let report = mgr.retire_unmarked_flat_cache_dirs();
            assert!(
                !disconnected.exists(),
                "a disconnected connector's unmarked cache must be retired \
                 (registration-independent), otherwise it still reaches sessions"
            );
            assert!(
                !retired_name.exists(),
                "an unmarked retired-name cache must be retired"
            );
            assert!(
                connected.join("SKILL.md").is_file(),
                "a connected companion must not be retired (its move is \
                 registration-dependent and follows the recovery cycle)"
            );
            assert!(
                non_companion.join("SKILL.md").is_file(),
                "an unmarked non-companion dir must not be retired"
            );
            assert!(
                marked.join("SKILL.md").is_file(),
                "marked registered content must not be retired (left for the \
                 full migration to move)"
            );
            assert!(
                report.moved.is_empty(),
                "the retirement leg performs no moves: {report:?}"
            );
            let mut stale = report.removed_stale.clone();
            stale.sort();
            assert_eq!(
                stale,
                vec!["lark-shared".to_string(), "wecomcli-schedule".to_string()],
                "the retirement report contains only confirmed-unmarked stale dirs"
            );
        });
    }

    /// 预置 government-writing 从嵌入资源落盘（按包聚合布局）→ list 反映
    /// installed → 卸载删目录的全链路。技能目录经 `package_skill_dir` 取
    /// （owner 推导依赖 manifest 环境，测试不硬编码绝对布局）。
    /// 走 env 隔离（with_temp_home + SkillMarketplaceManager::new()）：owner 推导
    /// （skill_owner_package 的条件认领）读 env 安装态，with_roots 注入的路径管
    /// 不到它——真实家目录装有 gongwen（本技能的认领属主）时，with_roots 版本会
    /// 与并发的 env 测试互相干扰（实测竞态 flake）。
    #[test]
    fn install_then_uninstall_preset_roundtrip() {
        with_temp_home("pinvou3-skillmigrate", || {
            let mgr = SkillMarketplaceManager::new();

            mgr.install("government-writing").unwrap();
            let skill_dir = mgr.package_skill_dir("government-writing");
            assert!(skill_dir.join("SKILL.md").is_file(), "SKILL.md 应落盘");
            assert!(
                !skill_dir.join(".installed-from").exists(),
                "标记已退役，不应再写"
            );
            assert!(
                skill_dir.join("templates").is_dir(),
                "templates/ 应一并复制"
            );
            assert_eq!(
                read_skill_name(&skill_dir.join("SKILL.md")).as_deref(),
                Some("government-writing")
            );
            // install 登记内容指纹（update_available 的比对基准）
            let store = crate::features::marketplace::store::BundleStore::new();
            assert!(
                store
                    .get("government-writing")
                    .unwrap()
                    .expect("install 应登记")
                    .content_fingerprint
                    .is_some()
            );
            assert!(
                mgr.list_skills()
                    .iter()
                    .any(|s| s.id == "government-writing" && s.installed)
            );

            mgr.uninstall("government-writing").unwrap();
            assert!(!skill_dir.exists(), "卸载应删目录");
            assert!(
                mgr.list_skills()
                    .iter()
                    .any(|s| s.id == "government-writing" && !s.installed)
            );
        });
    }

    /// F1 回归：认领翻转后的滞留副本（物理在 `bundles/<其他包>/skills/<name>`，
    /// 与现算认领目录不一致）必须可按实际物理位置删除并清除记录——旧实现按
    /// 认领现算目录，判「非市场安装」让残留永驻且持续物化进会话。
    #[test]
    fn uninstall_removes_stranded_claim_mismatch_copy() {
        let tmp = fresh_dir("stranded");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let stranded = tmp.join("bundles/gongwen/skills/ghost-writer");
        std::fs::create_dir_all(&stranded).unwrap();
        std::fs::write(stranded.join("SKILL.md"), "---\nname: ghost-writer\n---\n").unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "ghost-writer".to_string(),
                    crate::features::marketplace::store::BundleSource::Upload("x.zip".to_string()),
                ),
            )
            .unwrap();
        // 现算认领目录（未知技能 owner=自身）并不存在——旧实现在此报错
        assert!(!mgr.package_skill_dir("ghost-writer").is_dir());
        // find_skill_dir 应能定位滞留副本（可见、可管）
        assert_eq!(mgr.find_skill_dir("ghost-writer"), Some(stranded.clone()));

        mgr.uninstall("ghost-writer").unwrap();
        assert!(!stranded.exists(), "滞留副本应被删除");
        assert!(
            !tmp.join("bundles/gongwen").exists(),
            "腾空的包目录应被清理"
        );
        assert!(
            store.get("ghost-writer").unwrap().is_none(),
            "记录应同步删除"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 瘫记录回归：目录已不存在（外部删除/安装中途失败）时卸载仍须删记录——
    /// 记录即安装态登记，删记录不以目录存在为前提，否则卡成永远「已安装」。
    #[test]
    fn uninstall_removes_record_when_dir_missing() {
        let tmp = fresh_dir("ghostrec");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "ghost-skill".to_string(),
                    crate::features::marketplace::store::BundleSource::Upload("x.zip".to_string()),
                ),
            )
            .unwrap();
        mgr.uninstall("ghost-skill").unwrap();
        assert!(store.get("ghost-skill").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 保护契约回归：只剩无标记旧扁平目录（内置/手放,任意名字含历史用例 pua）时
    /// 仍拒绝删除。
    #[test]
    fn uninstall_still_protects_unmarked_legacy_dir() {
        let tmp = fresh_dir("protect_unmarked");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let legacy = tmp.join("bundle/skills/hand-placed");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("SKILL.md"), "---\nname: hand-placed\n---\n").unwrap();
        assert!(mgr.uninstall("hand-placed").is_err(), "无标记旧扁平应拒绝");
        assert!(legacy.join("SKILL.md").is_file(), "保护对象不得被动");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Builtin guard (docs/builtin-toolset-contract.md §3.1): only a skill
    /// actually CLAIMED by a builtin package is rejected by the skill lane
    /// (a builtin's companion skill must never be removable outside the
    /// feature-switch mechanism), including the `skill:`-prefixed alias.
    /// Self-claim is not ownership: a standalone user skill that merely shares
    /// the builtin's id stays uninstallable (review round-3 M2).
    #[test]
    fn uninstall_rejects_only_claimed_builtin_skills() {
        // Hermetic: every phase runs under a clean PINVOU3_HOME — the guard's
        // claim lookup reads the marketplace store, and a developer machine's
        // live store (flocked by a running app) must not leak into the test.
        with_temp_home("pinvou3-builtin-claim", || {
            // Self-claimed standalone skill (owner == the skill itself): the
            // builtin guard must NOT fire. The predicate is the guard —
            // uninstall returns exactly this error — so the predicate
            // assertion pins the behavior without the uninstall flow's
            // not-installed side paths.
            for raw in ["session-reader", "skill:session-reader"] {
                assert!(!builtin_claims_skill(raw));
            }

            // Genuinely claimed companion: a released builtin manifest
            // declaring the skill as companion, with the package installed,
            // maps the skill to the builtin package (owner != the skill
            // itself) — rejected, including the `skill:`-prefixed alias.
            let mcp_dir = mcp_catalog::package_mcp_dir("session-reader");
            std::fs::create_dir_all(&mcp_dir).unwrap();
            std::fs::write(
                mcp_dir.join("manifest.json"),
                crate::features::marketplace::tests::tool_manifest_fixture(
                    "session-reader",
                    "s",
                    r#""mcp_tools":[],"command":"python","args":[],"builtin":true,"companion_skills":["trip-notes"]"#,
                ),
            )
            .unwrap();
            let store_file = crate::platform::paths::pinvou3_home()
                .join("marketplace")
                .join("bundles.json");
            std::fs::create_dir_all(store_file.parent().unwrap()).unwrap();
            std::fs::write(
                &store_file,
                r#"{"schema_version":1,"records":[{"id":"session-reader","source":"Preset","installed":true,"installed_at":"2026-01-01T00:00:00Z"}]}"#,
            )
            .unwrap();
            assert!(builtin_claims_skill("trip-notes"));
            assert!(builtin_claims_skill("skill:trip-notes"));
            // End-to-end wiring pin (review round-4 minor 1): the guard lives
            // in `uninstall`'s precheck (`precheck_uninstall`, shared with
            // `uninstall_and_strip_scope`), so a real call through the
            // default-roots manager must hit the same rejection — deleting
            // the `builtin_claims_skill` block there turns this red (new()
            // takes no ENV_LOCK, so it is safe inside with_temp_home).
            let mgr = SkillMarketplaceManager::new();
            let err = mgr.uninstall("trip-notes").unwrap_err();
            assert!(
                err.contains("belongs to builtin plugin"),
                "a claimed companion must be builtin-rejected end-to-end: {err}"
            );
            // `uninstall`'s guard IS this predicate (`if builtin_claims_skill
            // { return Err("belongs to builtin plugin ...") }`), so the
            // predicate assertions pin the rejection; constructing the
            // manager here would deadlock — `with_roots` takes ENV_LOCK,
            // which with_temp_home already holds.
        });
    }

    /// Shared blocked-worker harness for the per-id import-lock pins: locks
    /// `lock`, spawns `lane` on a worker, samples whether the worker stayed
    /// parked for the bounded contention window, runs
    /// `observe_while_parked` mid-flight (before the lock is released), then
    /// releases the lock, waits out the lane, and joins the worker. Bounded:
    /// a regressed lane that skips the lock completes inside the window
    /// (`parked = false`); a correct one stays parked on the mutex. The
    /// worker is always drained (and joined) BEFORE the caller can assert on
    /// the result, so the env restore can never race a still-running lane
    /// onto the real home.
    fn blocked_worker_on_import_lock<R, F, O>(
        lock: &std::sync::Mutex<()>,
        lane: F,
        observe_while_parked: O,
    ) -> (bool, Result<R, String>)
    where
        R: Send + 'static,
        F: FnOnce() -> Result<R, String> + Send + 'static,
        O: FnOnce(),
    {
        let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = lane();
            tx.send(result).expect("worker should send its result");
        });
        let parked = rx.recv_timeout(std::time::Duration::from_secs(2)).is_err();
        observe_while_parked();
        drop(guard);
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the lane completes once the lock is released");
        worker.join().expect("worker should finish");
        (parked, result)
    }

    /// The skill lane's consent strip must run while the per-id import lock
    /// is still held: a strip that runs before the lock
    /// is taken can delete a deny-first registration a concurrent same-id
    /// install just made. Behavioral twin on the file's blocked-worker
    /// harness (`blocked_worker_on_import_lock`, mod.rs's
    /// `uninstall_waits_for_the_cross_process_landing_lease`): a
    /// real pack is installed, the owner row the strip must remove is
    /// seeded, and the fixture holds the per-id lock while the
    /// uninstall-and-strip runs on a worker. While parked the worker must
    /// NOT have touched the row (the discriminator that catches a pre-lock
    /// strip); after the release the teardown completes and the row is gone.
    #[test]
    fn uninstall_and_strip_scope_strips_under_import_lock() {
        with_temp_home("pinvou3-skill-strip-lock", || {
            let id = "visualizer";
            SkillMarketplaceManager::new()
                .install(id)
                .expect("fixture: the preset skill installs");
            // The deny-first row the strip must remove, seeded under the
            // same owner mapping the strip targets (the exact form).
            let owner = crate::features::marketplace::bundle::skill_owner_package(id);
            crate::features::marketplace::scope::save_disabled_bundles_for(
                crate::features::marketplace::ConnectorScope::Plain,
                std::slice::from_ref(&owner),
            )
            .expect("fixture: the owner row seeds");
            let plain_rows = || {
                crate::features::marketplace::scope::load_disabled_bundles_for(
                    crate::features::marketplace::ConnectorScope::Plain,
                )
            };
            assert!(
                plain_rows().iter().any(|row| row == &owner),
                "fixture: the owner row is live before the teardown"
            );

            // The peer-lane shape: hold the per-id import lock the helper
            // must take before it strips.
            let lock = crate::features::marketplace::plugin_import::import_lock_for(id);
            let mut row_while_parked = false;
            let (parked, result) = blocked_worker_on_import_lock(
                &lock,
                move || SkillMarketplaceManager::new().uninstall_and_strip_scope(id),
                || {
                    row_while_parked = plain_rows().iter().any(|row| row == &owner);
                },
            );
            assert!(
                parked,
                "the uninstall-and-strip must wait while the fixture holds the per-id import lock"
            );
            assert!(
                row_while_parked,
                "the consent strip must not run before the import lock is held"
            );
            result.expect("the uninstall-and-strip succeeds after waiting out the peer lane");
            assert!(
                !plain_rows().iter().any(|row| row == &owner),
                "the strip removed the owner row under the import lock"
            );
        });
    }

    /// The preset install pipeline must hold the same
    /// per-id import lock the uninstall / display-edit / unified-import
    /// lanes hold. A lock excludes only lock-takers: an unlocked install
    /// racing a lock-holding uninstall can rename its dirs back in and
    /// upsert an `installed=true` record after the uninstall's consent
    /// strip — a persistent fail-open the record-with-content known-clause
    /// then vouches for on every future gate run. Behaviorally pinned with
    /// the mod.rs uninstall-lease test's blocked-worker pattern: while a
    /// fixture holds the lock, install must stay parked.
    #[test]
    fn install_waits_for_the_per_id_import_lock() {
        with_temp_home("pinvou3-skill-install-lock", || {
            // The uninstall lane's shape: the fixture holds the per-id lock
            // across the lane's whole body.
            let lock = crate::features::marketplace::plugin_import::import_lock_for("visualizer");
            let (parked, result) = blocked_worker_on_import_lock(
                &lock,
                || SkillMarketplaceManager::new().install("visualizer"),
                || (),
            );
            assert!(
                parked,
                "install must wait while a same-id lane holds the per-id import lock"
            );
            result.expect("install succeeds after waiting out the peer lane");
        });
    }

    /// F2/F3 回归：install 落盘后清扫同名其余物理副本（滞留包目录 + 带标记
    /// 旧扁平），保证一个技能只有一份市场副本；无标记旧扁平（内置/手放）不动。
    #[test]
    fn install_sweeps_duplicate_copies() {
        let tmp = fresh_dir("sweep");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let stray = tmp.join("bundles/stray-pkg/skills/government-writing");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(
            stray.join("SKILL.md"),
            "---\nname: government-writing\n---\nstray",
        )
        .unwrap();
        let legacy = tmp.join("bundle/skills/government-writing");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join("SKILL.md"),
            "---\nname: government-writing\n---\nlegacy",
        )
        .unwrap();
        std::fs::write(
            legacy.join(".installed-from"),
            "pinvou3-marketplace:government-writing",
        )
        .unwrap();

        mgr.install("government-writing").unwrap();
        let dest = mgr.package_skill_dir("government-writing");
        assert!(dest.join("SKILL.md").is_file());
        assert!(!stray.exists(), "滞留副本应被清扫");
        assert!(!legacy.exists(), "带标记旧扁平副本应被清扫");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 自愈对账回归：认领错位目录归位（无正确副本 → 移动保留用户安装；
    /// 有正确副本 → 去重删除）。判定名称无关，纯归属证明驱动。
    #[test]
    fn self_heal_rehomes_and_dedupes_claim_mismatch() {
        let tmp = fresh_dir("heal_rehome");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        // ghost-skill 活认领 = 自身（未知技能），物理在 wrong-pkg 下 = 错位
        let stray = tmp.join("bundles/wrong-pkg/skills/ghost-skill");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join("SKILL.md"), "---\nname: ghost-skill\n---\n").unwrap();
        // dup-skill 同样错位，且正确位置已有副本
        let dup_stray = tmp.join("bundles/wrong-pkg/skills/dup-skill");
        std::fs::create_dir_all(&dup_stray).unwrap();
        std::fs::write(
            dup_stray.join("SKILL.md"),
            "---\nname: dup-skill\n---\nstray",
        )
        .unwrap();
        let dup_right = tmp.join("bundles/dup-skill/skills/dup-skill");
        std::fs::create_dir_all(&dup_right).unwrap();
        std::fs::write(
            dup_right.join("SKILL.md"),
            "---\nname: dup-skill\n---\nright",
        )
        .unwrap();
        // 正确位置副本需有登记（生产语义：已装技能必有记录），否则它自身即孤儿
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "dup-skill".to_string(),
                    crate::features::marketplace::store::BundleSource::Upload("x.zip".to_string()),
                ),
            )
            .unwrap();

        let report = mgr.self_heal_skills(&["visual-design"]);
        let rightful = tmp.join("bundles/ghost-skill/skills/ghost-skill");
        assert!(rightful.join("SKILL.md").is_file(), "错位副本应归位");
        assert!(!stray.exists(), "原错位目录应消失");
        assert_eq!(report.rehomed.len(), 1);
        assert!(!dup_stray.exists(), "有正确副本的错位副本应去重删除");
        assert_eq!(
            std::fs::read_to_string(dup_right.join("SKILL.md")).unwrap(),
            "---\nname: dup-skill\n---\nright",
            "正确位置副本内容应保持"
        );
        assert_eq!(report.deduped.len(), 1);
        assert!(!tmp.join("bundles/wrong-pkg").exists(), "腾空包目录应清理");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 自愈对账回归：孤儿副本（无记录/非预置/非 CLI 静态所有）删除；有记录、
    /// 预置名、CLI 静态所有的目录保留；Upload 瘫记录删除；内置释放目录收敛
    /// （无标记/无记录/不在内嵌集 → 删；内嵌集内与带标记 → 留）。
    #[test]
    fn self_heal_cleans_orphans_stale_records_and_builtin_residue() {
        let tmp = fresh_dir("heal_clean");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        let write_skill = |pkg: &str, name: &str| {
            let dir = tmp.join("bundles").join(pkg).join("skills").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
            dir
        };
        // 孤儿（无记录、非预置、非 CLI）→ 删
        let orphan = write_skill("orphan-skill", "orphan-skill");
        // 有记录 → 留
        let recorded = write_skill("recorded-skill", "recorded-skill");
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "recorded-skill".to_string(),
                    crate::features::marketplace::store::BundleSource::Upload("x.zip".to_string()),
                ),
            )
            .unwrap();
        // 预置名无记录（可重释放）→ 留
        let preset_dir = write_skill("visualizer", "visualizer");
        // CLI 静态所有（lark-doc 属 feishu 门控）→ 留
        let cli_dir = write_skill("feishu", "lark-doc");
        // Upload 瘫记录（无目录）→ 删记录
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "ghost-upload".to_string(),
                    crate::features::marketplace::store::BundleSource::Upload("y.zip".to_string()),
                ),
            )
            .unwrap();
        // 内置释放目录：残旧（无标记/无记录/非内嵌）→ 删；内嵌集内 → 留；带标记 → 留
        let stale_builtin = tmp.join("bundle/skills/old-thing");
        std::fs::create_dir_all(&stale_builtin).unwrap();
        std::fs::write(
            stale_builtin.join("SKILL.md"),
            "---\nname: old-thing\n---\n",
        )
        .unwrap();
        let embedded = tmp.join("bundle/skills/visual-design");
        std::fs::create_dir_all(&embedded).unwrap();
        std::fs::write(embedded.join("SKILL.md"), "---\nname: visual-design\n---\n").unwrap();
        let marked = tmp.join("bundle/skills/marked-thing");
        std::fs::create_dir_all(&marked).unwrap();
        std::fs::write(marked.join("SKILL.md"), "---\nname: marked-thing\n---\n").unwrap();
        std::fs::write(
            marked.join(".installed-from"),
            "pinvou3-marketplace:marked-thing",
        )
        .unwrap();

        let report = mgr.self_heal_skills(&["visual-design"]);
        assert!(!orphan.exists(), "孤儿副本应删除");
        assert!(
            report
                .removed_orphan_dirs
                .contains(&"orphan-skill/orphan-skill".to_string())
        );
        assert!(recorded.exists(), "有记录副本应保留");
        assert!(preset_dir.exists(), "预置名副本应保留（可重释放）");
        assert!(cli_dir.exists(), "CLI 静态所有副本应保留");
        assert!(
            store.get("ghost-upload").unwrap().is_none(),
            "Upload 瘫记录应删除"
        );
        assert!(
            store.get("recorded-skill").unwrap().is_some(),
            "有目录的 Upload 记录应保留"
        );
        assert!(!stale_builtin.exists(), "内置释放目录残旧应收敛删除");
        assert!(embedded.exists(), "内嵌集内目录应保留");
        assert!(marked.exists(), "带市场标记目录应留给布局迁移");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Plugin-package layouts (plugin_import): one BundleStore record per
    /// package whose id need not equal any skill dir name. self_heal must
    /// leave package-owned content untouched on every launch — no rehome, no
    /// orphan deletion, no stale-record removal — otherwise multi-skill
    /// packages, id != skill name packages, and pure-MCP uploads lose user
    /// content within two launches (review BLOCKER).
    #[test]
    fn self_heal_preserves_plugin_package_layouts() {
        let tmp = fresh_dir("heal_plugin_layout");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        let write_skill = |pkg: &str, name: &str| {
            let dir = tmp.join("bundles").join(pkg).join("skills").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
            dir
        };
        let upload_record = |id: &str| {
            store
                .upsert(
                    crate::features::marketplace::store::BundleRecord::installed_now(
                        id.to_string(),
                        crate::features::marketplace::store::BundleSource::Upload(
                            "pkg.zip".to_string(),
                        ),
                    ),
                )
                .unwrap();
        };
        // 1) Multi-skill package, record id = first skill name.
        let alpha = write_skill("alpha", "alpha");
        let beta = write_skill("alpha", "beta");
        std::fs::write(tmp.join("bundles/alpha/plugin.json"), "{}").unwrap();
        upload_record("alpha");
        // 2) plugin.json id != skill component names.
        let gamma = write_skill("combo", "gamma");
        let delta = write_skill("combo", "delta");
        std::fs::write(tmp.join("bundles/combo/plugin.json"), "{}").unwrap();
        upload_record("combo");
        // 3) Pure-MCP upload (no skills/ subtree at all).
        let mcp_manifest = tmp.join("bundles/puremcp/mcp/manifest.json");
        std::fs::create_dir_all(mcp_manifest.parent().unwrap()).unwrap();
        std::fs::write(&mcp_manifest, "{}").unwrap();
        std::fs::write(tmp.join("bundles/puremcp/plugin.json"), "{}").unwrap();
        upload_record("puremcp");

        for round in 1..=2 {
            let report = mgr.self_heal_skills(&["visual-design"]);
            assert!(alpha.join("SKILL.md").is_file(), "round {round}: alpha");
            assert!(beta.join("SKILL.md").is_file(), "round {round}: beta");
            assert!(gamma.join("SKILL.md").is_file(), "round {round}: gamma");
            assert!(delta.join("SKILL.md").is_file(), "round {round}: delta");
            assert!(mcp_manifest.is_file(), "round {round}: pure-MCP manifest");
            assert!(
                report.rehomed.is_empty()
                    && report.deduped.is_empty()
                    && report.removed_orphan_dirs.is_empty()
                    && report.removed_stale_records.is_empty(),
                "round {round}: package-owned content must be untouched: {report:?}"
            );
            for id in ["alpha", "combo", "puremcp"] {
                assert!(
                    store.get(id).unwrap().is_some(),
                    "round {round}: package record {id} must survive"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// MCP-bearing package without plugin.json (preset MCP release layout):
    /// its skills/ subtree is package-owned even when the claim no longer
    /// resolves (store record gone) — fail closed, leave content in place
    /// instead of rehoming it into a phantom standalone package.
    #[test]
    fn self_heal_keeps_skills_under_mcp_bearing_package() {
        let tmp = fresh_dir("heal_mcp_sibling");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        // Unrelated record so bundles.json exists (record-dependent steps run).
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "unrelated".to_string(),
                    crate::features::marketplace::store::BundleSource::Upload("x.zip".to_string()),
                ),
            )
            .unwrap();
        let skill = tmp.join("bundles/gongwen/skills/ghost-helper");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: ghost-helper\n---\n").unwrap();
        std::fs::create_dir_all(tmp.join("bundles/gongwen/mcp")).unwrap();
        std::fs::write(tmp.join("bundles/gongwen/mcp/manifest.json"), "{}").unwrap();

        for round in 1..=2 {
            let report = mgr.self_heal_skills(&["visual-design"]);
            assert!(
                skill.join("SKILL.md").is_file(),
                "round {round}: skill under mcp-bearing package must stay put"
            );
            assert!(
                !tmp.join("bundles/ghost-helper").exists(),
                "round {round}: must not rehome into a phantom standalone package"
            );
            assert!(
                report.rehomed.is_empty() && report.removed_orphan_dirs.is_empty(),
                "round {round}: {report:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A missing bundles.json must not be treated as an empty registry: with
    /// the store file absent, self-heal skips the record-dependent steps
    /// (orphan/stale/converge) instead of mass-deleting unregistered skills.
    #[test]
    fn self_heal_fail_closed_when_store_file_missing() {
        let tmp = fresh_dir("heal_no_store");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let orphan = tmp.join("bundles/orphan-skill/skills/orphan-skill");
        std::fs::create_dir_all(&orphan).unwrap();
        std::fs::write(orphan.join("SKILL.md"), "---\nname: orphan-skill\n---\n").unwrap();
        let stale_builtin = tmp.join("bundle/skills/old-thing");
        std::fs::create_dir_all(&stale_builtin).unwrap();
        std::fs::write(
            stale_builtin.join("SKILL.md"),
            "---\nname: old-thing\n---\n",
        )
        .unwrap();

        let report = mgr.self_heal_skills(&["visual-design"]);
        assert!(orphan.exists(), "store 缺失时孤儿判定不得执行");
        assert!(stale_builtin.exists(), "store 缺失时内置收敛不得执行");
        assert!(report.removed_orphan_dirs.is_empty());
        assert!(report.removed_stale_records.is_empty());
        assert!(report.converged_builtin_dirs.is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Upload channels reject preset/companion/cross-package name collisions
    /// up front instead of shadowing or sweeping package-owned copies
    /// (review MINOR: collision must not escalate from shadowed to swept).
    #[test]
    fn import_rejects_colliding_skill_names() {
        use std::io::Write;
        let tmp = fresh_dir("import_collision");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let write_zip = |file: &str, name: &str| {
            let zip_path = tmp.join(file);
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("s/SKILL.md", opts).unwrap();
            zw.write_all(format!("---\nname: {name}\n---\n# hi").as_bytes())
                .unwrap();
            zw.finish().unwrap();
            zip_path
        };

        // Preset skill name → reject.
        let zip_path = write_zip("preset.zip", "visualizer");
        let err = mgr.import_package(zip_path.to_str().unwrap()).unwrap_err();
        assert!(err.contains("预置技能冲突"), "实际: {err}");

        // Skill already on disk under another package dir → reject (the
        // post-install sweep would otherwise destroy that package's copy).
        let foreign = tmp.join("bundles/other-pkg/skills/taken-skill");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join("SKILL.md"), "---\nname: taken-skill\n---\n").unwrap();
        let zip_path = write_zip("taken.zip", "taken-skill");
        let err = mgr.import_package(zip_path.to_str().unwrap()).unwrap_err();
        assert!(err.contains("已存在于包 'other-pkg'"), "实际: {err}");
        assert!(foreign.join("SKILL.md").is_file(), "外来副本不得被动");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Companion-claimed name collision (claim depends on install state, so
    /// this test needs an env-isolated home with an installed MCP package
    /// whose manifest declares the skill as companion).
    #[test]
    fn import_rejects_companion_claimed_skill_name() {
        use std::io::Write;
        with_temp_home("pinvou3-skillmigrate", || {
            let home = paths::pinvou3_home();
            // Installed custom MCP package claiming "helper-skill" as companion.
            let manifest_dir = home.join("bundles/custom-mcp/mcp");
            std::fs::create_dir_all(&manifest_dir).unwrap();
            std::fs::write(
                manifest_dir.join("manifest.json"),
                r#"{"id":"custom-mcp","name":"x","description":"d","version":"1.0.0","icon":"","category":"office","mcp_tools":[],"command":"python","args":["server.py"],"companion_skills":["helper-skill"]}"#,
            )
            .unwrap();
            crate::features::marketplace::store::BundleStore::new()
                .upsert(
                    crate::features::marketplace::store::BundleRecord::installed_now(
                        "custom-mcp".to_string(),
                        crate::features::marketplace::store::BundleSource::Upload(
                            "x.zip".to_string(),
                        ),
                    ),
                )
                .unwrap();
            let zip_path = home.join("companion.zip");
            {
                let f = std::fs::File::create(&zip_path).unwrap();
                let mut zw = zip::ZipWriter::new(f);
                let opts = zip::write::SimpleFileOptions::default();
                zw.start_file("s/SKILL.md", opts).unwrap();
                zw.write_all(b"---\nname: helper-skill\n---\n# hi").unwrap();
                zw.finish().unwrap();
            }
            let mgr = SkillMarketplaceManager::new();
            let err = mgr.import_package(zip_path.to_str().unwrap()).unwrap_err();
            assert!(
                err.contains("配套技能占用"),
                "companion 撞名应拒收，实际: {err}"
            );
        });
    }

    /// 预置 pptx 从嵌入资源落盘 → list 反映 installed → 卸载删目录的全链路。
    /// pptx 是「PPT 生成」MCP 的同名 companion 技能(manifest `companion_skills`)。
    /// env 隔离原因同 install_then_uninstall_preset_roundtrip。
    #[test]
    fn install_then_uninstall_pptx_preset_roundtrip() {
        with_temp_home("pinvou3-skillmigrate", || {
            let mgr = SkillMarketplaceManager::new();

            mgr.install("pptx").unwrap();
            let skill_dir = mgr.package_skill_dir("pptx");
            assert!(skill_dir.join("SKILL.md").is_file(), "SKILL.md 应落盘");
            assert!(!skill_dir.join(".installed-from").exists(), "标记已退役");
            assert_eq!(
                read_skill_name(&skill_dir.join("SKILL.md")).as_deref(),
                Some("pptx")
            );
            let skill_md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
            assert!(
                skill_md.contains("mcp_pptx_make_pptx"),
                "应引导调用 pptx MCP 工具"
            );
            assert!(
                skill_md.contains("present_artifact(path, title)"),
                "应要求产物卡交付"
            );
            assert!(
                mgr.list_skills()
                    .iter()
                    .any(|s| s.id == "pptx" && s.installed)
            );

            mgr.uninstall("pptx").unwrap();
            assert!(!skill_dir.exists(), "卸载应删目录");
            assert!(
                mgr.list_skills()
                    .iter()
                    .any(|s| s.id == "pptx" && !s.installed)
            );
        });
    }

    /// Visualizer 预置技能带 references/ 子树,安装后必须可被 SkillRegistry 读取。
    #[test]
    fn install_visualizer_preset_with_references() {
        let tmp = fresh_dir("visualizer");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());

        mgr.install("visualizer").unwrap();
        // 独立技能包：owner = 自身 → bundles/visualizer/skills/visualizer
        let skill_dir = tmp.join("bundles/visualizer/skills/visualizer");
        assert!(skill_dir.join("SKILL.md").is_file(), "SKILL.md 应落盘");
        assert!(
            skill_dir
                .join("references")
                .join("visualizer-design-system.md")
                .is_file(),
            "references/ 应一并复制"
        );
        assert!(
            skill_dir
                .join("scripts")
                .join("validate_visualizer_html.py")
                .is_file(),
            "scripts/ 校验器应一并复制"
        );
        assert_eq!(
            read_skill_name(&skill_dir.join("SKILL.md")).as_deref(),
            Some("visualizer")
        );
        // install 登记的指纹应与嵌入资源指纹一致（刚装即一致 → 无更新提示）
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        let record = store
            .get("visualizer")
            .unwrap()
            .expect("install should register the skill");
        let embedded_fp = embedded_skill_fingerprint(mgr.preset("visualizer").unwrap());
        assert_eq!(record.content_fingerprint, embedded_fp);
        let skill_md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(
            skill_md.contains("https://cdnjs.cloudflare.com/ajax/libs/Chart.js/4.4.1/chart.umd.js"),
            "Visualizer 应固定使用 cdnjs Chart.js UMD"
        );
        assert!(
            skill_md.contains("present_artifact(path, title)"),
            "Visualizer 应要求用 artifact 卡片交付"
        );
        assert!(
            skill_md.contains("role=\"img\""),
            "Visualizer 应要求 canvas 无障碍属性"
        );
        assert!(
            skill_md.contains("ECharts") && skill_md.contains("Plotly"),
            "Visualizer 应显式禁止默认回退到其他图库"
        );
        assert!(
            skill_md.contains("失败判定"),
            "Visualizer 应保留失败判定段，便于生成前自检"
        );
        let design_system = std::fs::read_to_string(
            skill_dir
                .join("references")
                .join("visualizer-design-system.md"),
        )
        .unwrap();
        assert!(
            design_system.contains("Chart.js UMD")
                && design_system.contains("present_artifact(path, title)")
                && design_system.contains("role=\"img\""),
            "Visualizer reference 应包含 Chart.js、artifact 和 canvas 无障碍规则"
        );
        assert!(
            mgr.list_skills()
                .iter()
                .any(|s| s.id == "visualizer" && s.installed)
        );

        mgr.uninstall("visualizer").unwrap();
        assert!(!skill_dir.exists(), "卸载应删目录");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn install_ima_preset_with_native_tool_instructions() {
        let tmp = fresh_dir("ima");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());

        mgr.install("ima-skills").unwrap();
        // ima 凭据包认领：bundles/ima/skills/ima-skills
        let skill_dir = tmp.join("bundles/ima/skills/ima-skills");
        assert!(skill_dir.join("SKILL.md").is_file(), "SKILL.md 应落盘");
        assert!(
            !skill_dir.join("ima_api.cjs").exists(),
            "不得复制本地凭据 helper"
        );
        assert!(
            skill_dir.join("knowledge-base").join("SKILL.md").is_file(),
            "knowledge-base 子模块说明应一并复制"
        );
        assert_eq!(
            read_skill_name(&skill_dir.join("SKILL.md")).as_deref(),
            Some("ima-skills")
        );
        assert!(
            mgr.list_skills()
                .iter()
                .any(|s| s.id == "ima-skills" && s.installed)
        );

        mgr.uninstall("ima-skills").unwrap();
        assert!(!skill_dir.exists(), "卸载应删目录");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 腾讯文档官方 skill(vendored):安装落盘到 frontmatter name(tencent-docs),
    /// 品类参考与 smartcanvas 模板随包;mcporter 依赖脚本(setup.sh/import_file.sh/
    /// ocr.js)不应存在,适配版 get_slide_info.sh 应在。
    /// setup.js(slidep 全局安装脚本)已移除:工作流不调用 slidep CLI,保留一条可被
    /// 诱导执行的无校验和全局安装路径没有收益。
    #[test]
    fn install_tencent_docs_preset_with_official_references() {
        // env 隔离原因同 install_then_uninstall_preset_roundtrip（tencent-docs
        // 被同名 MCP 条件认领，owner 推导读 env 安装态）。
        with_temp_home("pinvou3-skillmigrate", || {
            let mgr = SkillMarketplaceManager::new();

            mgr.install("tencent-docs-skill").unwrap();
            // 预置 id 是市场名(tencent-docs-skill),落盘按 frontmatter name(tencent-docs)
            // 经 package_skill_dir 推导 owner——与 gongwen 等同名 companion 不同,勿硬编码。
            let skill_dir = mgr.package_skill_dir("tencent-docs");
            assert!(skill_dir.join("SKILL.md").is_file(), "SKILL.md 应落盘");
            assert_eq!(
                read_skill_name(&skill_dir.join("SKILL.md")).as_deref(),
                Some("tencent-docs")
            );
            for reference in [
                "references/manage_references.md",
                "references/smartsheet_references.md",
                "references/docengine_references.md",
                "references/slideengine_references.md",
                "sheet/api/mcp-api.md",
                "smartcanvas/entry.md",
                "slide/entry.md",
            ] {
                assert!(
                    skill_dir.join(reference).is_file(),
                    "{reference} 应随包落盘"
                );
            }
            // mcporter 依赖脚本不应 vendored 进来
            for dropped in ["setup.sh", "import_file.sh", "ocr.js"] {
                assert!(
                    !skill_dir.join(dropped).exists(),
                    "{dropped} 依赖 mcporter,不应保留"
                );
            }
            assert!(
                !skill_dir
                    .join("sidebar-pptx-generator/scripts/setup.js")
                    .exists(),
                "setup.js 是无校验和的全局安装脚本,工作流不使用 slidep CLI,不应保留"
            );
            assert!(
                skill_dir
                    .join("sidebar-pptx-generator/scripts/get_slide_info.sh")
                    .is_file(),
                "适配版状态脚本应在"
            );
            let skmd = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
            assert!(
                !skmd.contains("mcporter"),
                "SKILL.md 不应残留 mcporter 调用说明"
            );
            assert!(
                mgr.list_skills()
                    .iter()
                    .any(|s| s.id == "tencent-docs-skill" && s.installed)
            );

            mgr.uninstall("tencent-docs-skill").unwrap();
            assert!(!skill_dir.exists(), "卸载应删目录");
        });
    }

    /// 用户上传 zip:解压找 SKILL.md → 按 frontmatter name 落盘 → list 标 user_uploaded。
    #[test]
    fn import_zip_lands_subtree_by_frontmatter_name() {
        use std::io::Write;
        let tmp = fresh_dir("import");
        let zip_path = tmp.join("pkg.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            // 顶层目录包裹(rank 2)：my-skill/ 下含 SKILL.md + 辅助 + 应被跳过的 .git/
            zw.start_file("my-skill/SKILL.md", opts).unwrap();
            zw.write_all(b"---\nname: my-test-skill\ndescription: t\n---\n# hi")
                .unwrap();
            zw.start_file("my-skill/ref.md", opts).unwrap();
            zw.write_all(b"reference body").unwrap();
            zw.start_file("my-skill/.git/config", opts).unwrap();
            zw.write_all(b"[core]").unwrap();
            zw.finish().unwrap();
        }
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        mgr.import_package(zip_path.to_str().unwrap()).unwrap();

        // 上传技能独立成包：bundles/<name>/skills/<name>/
        let dest = tmp.join("bundles/my-test-skill/skills/my-test-skill");
        assert!(dest.join("SKILL.md").is_file(), "按 frontmatter name 落盘");
        assert!(dest.join("ref.md").is_file(), "辅助文件应带过来");
        assert!(!dest.join(".git").exists(), ".git 等隐藏目录应跳过");
        assert!(!dest.join(".installed-from").exists(), "标记已退役");
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        assert_eq!(
            store.get("my-test-skill").unwrap().unwrap().source,
            crate::features::marketplace::store::BundleSource::Upload("pkg.zip".to_string()),
            "来源应登记进 BundleStore"
        );
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "my-test-skill")
            .expect("list 应含上传技能");
        assert!(listed.user_uploaded && listed.installed);
        // frontmatter description 应被解析展示;subtitle 留空交前端回退
        assert_eq!(listed.description, "t");
        assert!(listed.subtitle.is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Upload 技能卸载 → 整包搬入回收站（不物理删除）：目录从 bundles_root 搬走、
    /// 登记移除、回收清单有记录（含原 zip 展示名与记录快照）。
    #[test]
    fn uninstall_uploaded_skill_recycles_package() {
        use std::io::Write;
        let tmp = fresh_dir("uninstall_upload");
        let zip_path = tmp.join("pkg.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("up-skill/SKILL.md", opts).unwrap();
            zw.write_all(b"---\nname: up-skill\ndescription: d\n---\n# hi")
                .unwrap();
            zw.start_file("up-skill/ref.md", opts).unwrap();
            zw.write_all(b"reference body").unwrap();
            zw.finish().unwrap();
        }
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        mgr.import_package_named(zip_path.to_str().unwrap(), "pkg.zip")
            .unwrap();
        let pkg_dir = tmp.join("bundles/up-skill");
        assert!(pkg_dir.join("skills/up-skill/SKILL.md").is_file());

        let error = mgr
            .uninstall_with_upload_preflight("up-skill", || {
                Err::<(), String>("runtime_not_released".into())
            })
            .unwrap_err();
        assert_eq!(error, "runtime_not_released");
        assert!(pkg_dir.join("skills/up-skill/SKILL.md").is_file());
        assert!(mgr.bundle_store.get("up-skill").unwrap().is_some());
        assert!(mgr.recycle_bin.list().unwrap().is_empty());

        mgr.uninstall("up-skill").unwrap();

        assert!(!pkg_dir.exists(), "Upload 卸载后包目录应搬离 bundles_root");
        let recycled_dir = tmp.join("recycle-bin/up-skill");
        assert!(
            recycled_dir.join("skills/up-skill/SKILL.md").is_file(),
            "技能内容应完整保留在回收站"
        );
        assert!(
            recycled_dir.join("skills/up-skill/ref.md").is_file(),
            "辅助文件应一并保留"
        );
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        assert!(
            store.get("up-skill").unwrap().is_none(),
            "卸载应移除 bundles.json 登记"
        );
        let list = mgr.recycle_bin.list().unwrap();
        assert_eq!(list.len(), 1, "回收清单应有记录");
        assert_eq!(list[0].id, "up-skill");
        assert_eq!(list[0].display_name, "pkg.zip");
        assert_eq!(
            list[0].kind,
            crate::features::marketplace::recycle_bin::KIND_SKILL
        );
        assert!(!list[0].package_missing);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Upload 登记且包目录仍在，但属主被其他已装包认领（回收期间导入了同名
    /// companion 的包后又从回收站恢复的历史状态）时，卸载 fail-closed 拒绝：
    /// 不动任何目录、保留登记。此前落入候选目录物理删除，会把用户唯一副本与
    /// 他包副本一起删掉且无回收条目（review P1）。走真实 paths（属主认领经
    /// `MarketplaceManager::new()` 现算），借 ENV_LOCK 与其它 env 测试串行。
    #[test]
    fn uninstall_upload_skill_refuses_when_recycle_not_safe() {
        let _g = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let prev = std::env::var("PINVOU3_HOME").ok();
        let tmp = fresh_dir("uninstall_refuse");
        // SAFETY: ENV_LOCK held by _g (first statement of this test); env
        // writes are serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        // 已装包 m：manifest 声明 companion up-skill，且实体化了同名副本。
        let m_dir = crate::platform::paths::bundles_root().join("m");
        std::fs::create_dir_all(m_dir.join("mcp")).unwrap();
        std::fs::write(
            m_dir.join("mcp/manifest.json"),
            crate::features::marketplace::tests::tool_manifest_fixture(
                "m",
                "M",
                r#""mcp_tools":[],"command":"python","args":["server.py"],"companion_skills":["up-skill"]"#,
            ),
        )
        .unwrap();
        let foreign = m_dir.join("skills/up-skill");
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join("SKILL.md"), "---\nname: up-skill\n---\n").unwrap();
        // Upload 独立技能包 up-skill（用户唯一副本）+ 已装包 m 的登记（V5 认领）。
        let own = crate::platform::paths::bundles_root().join("up-skill/skills/up-skill");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("SKILL.md"), "---\nname: up-skill\n---\n").unwrap();
        let store = crate::features::marketplace::store::BundleStore::new();
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "m",
                    crate::features::marketplace::store::BundleSource::Preset,
                ),
            )
            .unwrap();
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "up-skill",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();

        let err = SkillMarketplaceManager::new()
            .uninstall("up-skill")
            .unwrap_err();
        assert!(
            err.contains("拒绝卸载"),
            "应 fail-closed 拒绝卸载并保护唯一副本: {err}"
        );
        assert!(own.join("SKILL.md").is_file(), "用户唯一副本不得被物理删除");
        assert!(
            foreign.join("SKILL.md").is_file(),
            "他包同名副本不得被物理删除"
        );
        assert!(
            store.get("up-skill").unwrap().is_some(),
            "拒绝卸载应保留登记"
        );
        assert!(
            crate::features::marketplace::recycle_bin::RecycleBin::new()
                .list()
                .unwrap()
                .is_empty(),
            "不得产生回收条目"
        );

        match prev {
            // SAFETY: ENV_LOCK still held by _g (alive to the end of this
            // test); env writes are serialized in-process.
            Some(v) => unsafe { std::env::set_var("PINVOU3_HOME", v) },
            // SAFETY: ENV_LOCK still held by _g (alive to the end of this
            // test); env writes are serialized in-process.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Preset 技能卸载维持物理删除（可重释放），不进回收站。
    #[test]
    fn uninstall_preset_skill_stays_physical_delete() {
        let tmp = fresh_dir("uninstall_preset");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        mgr.install("visualizer").unwrap();
        let skill_dir = tmp.join("bundles/visualizer/skills/visualizer");
        assert!(skill_dir.join("SKILL.md").is_file());

        mgr.uninstall("visualizer").unwrap();

        assert!(!skill_dir.exists(), "Preset 卸载应物理删除目录");
        assert!(
            mgr.recycle_bin.list().unwrap().is_empty(),
            "Preset 卸载不得进回收站"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// companion 联动（recycle-aware）：Upload 组合包卸载 MCP 时整包已被搬入
    /// 回收站，随后联动卸载 companion 技能时目录已不在 bundles_root —— 候选
    /// 清扫只扫 bundles_root（不碰回收站），结尾「无目录也删登记」自然收尾：
    /// 返回 Ok、不报错、不误删回收站内容。
    #[test]
    fn uninstall_companion_after_package_recycled_is_recycle_aware() {
        let tmp = fresh_dir("recycle_aware");
        // 模拟「组合包已整包回收」：回收站里存在含该技能的包目录。
        let recycled_skill = tmp.join("recycle-bin/some-bundle/skills/recycle-aware-skill");
        std::fs::create_dir_all(&recycled_skill).unwrap();
        std::fs::write(
            recycled_skill.join("SKILL.md"),
            "---\nname: recycle-aware-skill\n---",
        )
        .unwrap();
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());

        mgr.uninstall("recycle-aware-skill")
            .expect("包已回收的 companion 卸载应 recycle-aware 成功");
        assert!(
            recycled_skill.join("SKILL.md").is_file(),
            "回收站内容不得被误删"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 未知技能（无目录、无登记）：新语义（候选清扫 + 删记录不以目录存在为前提，
    /// 见 uninstall_removes_record_when_dir_missing）下为 Ok no-op；保护对象
    /// （无标记旧扁平目录）的拒绝语义由 uninstall_still_protects_unmarked_legacy_dir 覆盖。
    #[test]
    fn uninstall_unknown_skill_is_noop() {
        let tmp = fresh_dir("unknown_noop");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        assert!(
            mgr.uninstall("never-installed").is_ok(),
            "无目录无登记应为 Ok no-op"
        );
        assert!(
            mgr.recycle_bin.list().unwrap().is_empty(),
            "no-op 卸载不得产生回收站条目"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// `import_package_named` 用调用方给的 display_name 登记 Upload 来源
    /// (拖放字节通道的 zip 名经命令层净化后传入；标记文件已退役)。
    /// 未设展示覆盖时卡片标题回退到上传文件名（去扩展名），不直接露出机读 id。
    #[test]
    fn import_package_named_records_upload_source() {
        use std::io::Write;
        let tmp = fresh_dir("named");
        let zip_path = tmp.join("pkg.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("my-skill/SKILL.md", opts).unwrap();
            zw.write_all(b"---\nname: named-skill\ndescription: d\n---\n# hi")
                .unwrap();
            zw.finish().unwrap();
        }
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        mgr.import_package_named(zip_path.to_str().unwrap(), "my skill.zip")
            .unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        assert_eq!(
            store.get("named-skill").unwrap().unwrap().source,
            crate::features::marketplace::store::BundleSource::Upload("my skill.zip".to_string())
        );
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "named-skill")
            .expect("list 应含上传技能");
        assert_eq!(
            listed.title, "my skill",
            "未设覆盖时标题应回退上传文件名（去扩展名），而非机读 id"
        );

        // 用户覆盖优先于文件名回退；清空覆盖回到文件名回退（而非机读 id）。
        store
            .set_display_meta("named-skill", Some("我的技能"), None)
            .unwrap();
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "named-skill")
            .unwrap();
        assert_eq!(listed.title, "我的技能", "extra 覆盖应最优先");
        store
            .set_display_meta("named-skill", Some("  "), None)
            .unwrap();
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "named-skill")
            .unwrap();
        assert_eq!(listed.title, "my skill", "清空覆盖应回到上传文件名回退");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 回归（评审发现）：重导入会整体替换包内容，旧包的 SKILL.md 原说明备份
    /// 必须随之丢弃——否则之后「清覆盖恢复」会把**旧包**的描述写进**新包**。
    #[test]
    fn reimport_drops_stale_skill_description_backup() {
        use std::io::Write;
        let tmp = fresh_dir("reimport_backup");
        let make_zip = |path: &std::path::Path, desc: &str| {
            let f = std::fs::File::create(path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("my-skill/SKILL.md", opts).unwrap();
            zw.write_all(format!("---\nname: re-skill\ndescription: {desc}\n---\n# hi").as_bytes())
                .unwrap();
            zw.finish().unwrap();
        };
        let zip_v1 = tmp.join("v1.zip");
        make_zip(&zip_v1, "orig1");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        mgr.import_package_named(zip_v1.to_str().unwrap(), "v1.zip")
            .unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));

        // 设展示说明覆盖 → 回写 SKILL.md 并备份引擎口径原值（orig1）。
        mgr.update_display_meta("re-skill", None, Some("override"))
            .unwrap();
        assert_eq!(
            store.skill_desc_backup("re-skill").unwrap().as_deref(),
            Some("orig1")
        );

        // 重导入内容不同的 v2：包目录整体替换，备份必须重基线（丢弃）。
        let zip_v2 = tmp.join("v2.zip");
        make_zip(&zip_v2, "orig2");
        mgr.import_package_named(zip_v2.to_str().unwrap(), "v2.zip")
            .unwrap();
        assert_eq!(
            store.skill_desc_backup("re-skill").unwrap(),
            None,
            "重导入后旧包的说明备份不得残留"
        );

        // 清覆盖：不得把旧包的 orig1 写回新包，SKILL.md 保持 v2 原值。
        mgr.update_display_meta("re-skill", None, Some("")).unwrap();
        let md =
            std::fs::read_to_string(tmp.join("bundles/re-skill/skills/re-skill/SKILL.md")).unwrap();
        assert!(md.contains("description: orig2"), "实际内容: {md}");
        assert!(!md.contains("orig1"), "旧包描述不得写入新包: {md}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 同 id 双 legacy 并发导入必须在锁内串行：staged 暂存目录就位于共享路径
    /// `bundles/<id>/skills/` 之下，锁外 staging 会与统一导入的 rename、与持锁
    /// 展示编辑的技能目录计数交错（可能静默混内容/双方报成功）——回归：锁须
    /// 自暂存前持至函数尾（与统一路径 M-4 的并发串行化回归同口径）。主线程持
    /// ENV_LOCK（认领推导读全局 env），工作线程按 `with_roots` 同布局直接构造
    /// manager、不再各自取 ENV_LOCK（会与主线程自锁）。
    #[test]
    fn import_package_named_same_id_concurrent_is_serialized() {
        use std::io::Write;
        let _env = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = fresh_dir("named-concurrent");
        let zip_path = tmp.join("pkg.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("my-skill/SKILL.md", opts).unwrap();
            zw.write_all(b"---\nname: named-conc\ndescription: d\n---\n# hi")
                .unwrap();
            zw.finish().unwrap();
        }
        let zip_str = zip_path.to_string_lossy().into_owned();
        let mut handles = Vec::new();
        for _ in 0..2 {
            let z = zip_str.clone();
            let root = tmp.clone();
            handles.push(std::thread::spawn(move || {
                let mgr = SkillMarketplaceManager {
                    packages_root: root.join("bundles"),
                    legacy_skills_dir: root.join("bundle/skills"),
                    bundle_store: crate::features::marketplace::store::BundleStore::with_file(
                        root.join("bundles.json"),
                    ),
                    recycle_bin: crate::features::marketplace::recycle_bin::RecycleBin::with_roots(
                        root.clone(),
                    ),
                };
                mgr.import_package_named(&z, "pkg.zip")
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        for r in &results {
            assert!(r.is_ok(), "并发同名导入应双方成功，实际: {results:?}");
        }
        let skills_dir = tmp.join("bundles/named-conc/skills");
        assert!(
            skills_dir.join("named-conc").join("SKILL.md").is_file(),
            "串行落盘后技能目录应完整: {:?}",
            std::fs::read_dir(&skills_dir).map(|rd| rd
                .flatten()
                .map(|e| e.path().display().to_string())
                .collect::<Vec<_>>())
        );
        assert!(
            !skills_dir.join("named-conc.tmp").exists(),
            "并发导入结束后不得残留 staged 目录"
        );
    }

    /// 伪造 zip 头部（中央目录声明 size=0、压缩流真实解压非空）的条目必须被
    /// pass2 有界读取（read_zip_entry_bounded）响亮拒收，不能完整读入内存
    /// （五轮评审 M-5：旧管线与新管线 plugin_import 防护对齐）。
    #[test]
    fn import_package_named_rejects_forged_size_header() {
        use std::io::Write;
        let tmp = fresh_dir("forged_header");
        let zip_path = tmp.join("pkg.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("bomb-skill/SKILL.md", opts).unwrap();
            zw.write_all(b"---\nname: bomb-skill\ndescription: d\n---\n# hi")
                .unwrap();
            zw.start_file("bomb-skill/big.txt", opts).unwrap();
            zw.write_all(&[b'x'; 64]).unwrap();
            zw.finish().unwrap();
        }
        // 篡改中央目录：把 big.txt 条目的「未压缩大小」字段（条目内偏移 24）
        // 改为 0（伪造头部）；压缩流保持原样，真实解压仍非空。
        let mut bytes = std::fs::read(&zip_path).unwrap();
        let name = b"bomb-skill/big.txt";
        let sig = 0x02014b50u32.to_le_bytes();
        let pos = (0..bytes.len().saturating_sub(50 + name.len()))
            .find(|&p| bytes[p..p + 4] == sig && &bytes[p + 46..p + 46 + name.len()] == name)
            .expect("中央目录应含 big.txt 条目");
        bytes[pos + 24..pos + 28].copy_from_slice(&0u32.to_le_bytes());
        std::fs::write(&zip_path, &bytes).unwrap();

        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let err = mgr
            .import_package_named(zip_path.to_str().unwrap(), "pkg.zip")
            .unwrap_err();
        assert!(
            err.contains("超过 zip 头声明"),
            "伪造头部条目应被有界读取拒收，实际: {err}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 伪造 SKILL.md 自身的头部（中央目录声明 size=0、压缩流真实解压非空）：
    /// frontmatter 预读也必须走有界读取（read_zip_entry_bounded）响亮拒收，
    /// 不能整流读入内存（六轮评审 R2：pass2 已收口，预读取名同一防护）。
    #[test]
    fn import_package_named_rejects_forged_skill_md_header() {
        use std::io::Write;
        let tmp = fresh_dir("forged_skill_md");
        let zip_path = tmp.join("pkg.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("bomb-skill/SKILL.md", opts).unwrap();
            zw.write_all(b"---\nname: bomb-skill\ndescription: d\n---\n# hi")
                .unwrap();
            zw.finish().unwrap();
        }
        // 篡改中央目录：把 SKILL.md 条目的「未压缩大小」字段（条目内偏移 24）
        // 改为 0（伪造头部）；压缩流保持原样，真实解压仍非空。
        let mut bytes = std::fs::read(&zip_path).unwrap();
        let name = b"bomb-skill/SKILL.md";
        let sig = 0x02014b50u32.to_le_bytes();
        let pos = (0..bytes.len().saturating_sub(50 + name.len()))
            .find(|&p| bytes[p..p + 4] == sig && &bytes[p + 46..p + 46 + name.len()] == name)
            .expect("中央目录应含 SKILL.md 条目");
        bytes[pos + 24..pos + 28].copy_from_slice(&0u32.to_le_bytes());
        std::fs::write(&zip_path, &bytes).unwrap();

        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let err = mgr
            .import_package_named(zip_path.to_str().unwrap(), "pkg.zip")
            .unwrap_err();
        assert!(
            err.contains("超过 zip 头声明"),
            "伪造 SKILL.md 头部应被有界预读拒收，实际: {err}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn update_available_detects_disk_drift() {
        let tmp = fresh_dir("update");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let flagged = |mgr: &SkillMarketplaceManager| {
            mgr.list_skills()
                .into_iter()
                .find(|s| s.id == "visualizer")
                .unwrap()
                .update_available
        };

        assert!(!flagged(&mgr), "未安装应恒 false");

        mgr.install("visualizer").unwrap();
        assert!(!flagged(&mgr), "刚安装应与嵌入资源一致");

        // 篡改文件内容（磁盘 ≠ 记录）→ true
        let skill_dir = mgr.package_skill_dir("visualizer");
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: visualizer\n---\n本地改过",
        )
        .unwrap();
        assert!(flagged(&mgr), "内容被改应检出");

        // 重装(=更新)后复原 → false
        mgr.install("visualizer").unwrap();
        assert!(!flagged(&mgr), "重装后应恢复一致");

        // 删除文件 → true
        std::fs::remove_file(
            skill_dir
                .join("references")
                .join("visualizer-design-system.md"),
        )
        .unwrap();
        assert!(flagged(&mgr), "缺文件应检出");

        // 复原后新增多余文件 → true
        mgr.install("visualizer").unwrap();
        std::fs::write(skill_dir.join("local-notes.md"), "my notes").unwrap();
        assert!(flagged(&mgr), "多文件应检出");

        // 模拟上游更新：磁盘与记录同步、但记录指纹滞后于嵌入资源 → true
        mgr.install("visualizer").unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        let mut record = store.get("visualizer").unwrap().unwrap();
        record.content_fingerprint = Some("stale-upstream-fingerprint".to_string());
        store.upsert(record).unwrap();
        assert!(flagged(&mgr), "上游更新（记录 ≠ 嵌入）应检出");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 上传技能无嵌入对应物,不参与更新检测(改内容也恒 false)。
    #[test]
    fn uploaded_skill_never_update_available() {
        use std::io::Write;
        let tmp = fresh_dir("upload_no_update");
        let zip_path = tmp.join("pkg.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("up-skill/SKILL.md", opts).unwrap();
            zw.write_all(b"---\nname: up-skill\ndescription: d\n---\n# hi")
                .unwrap();
            zw.finish().unwrap();
        }
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        mgr.import_package(zip_path.to_str().unwrap()).unwrap();
        std::fs::write(
            tmp.join("bundles/up-skill/skills/up-skill")
                .join("SKILL.md"),
            "---\nname: up-skill\n---\n改过",
        )
        .unwrap();
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "up-skill")
            .unwrap();
        assert!(listed.user_uploaded && !listed.update_available);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Phase 2 镜像：预置 install → bundles.json 登记 Preset 记录；uninstall → 删除。
    /// 镜像文件随 `with_roots` 落在同一临时目录，不碰真实家目录。
    #[test]
    fn install_and_uninstall_mirror_bundle_store_record() {
        let tmp = fresh_dir("mirror_preset");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));

        mgr.install("visualizer").unwrap();
        let record = store
            .get("visualizer")
            .unwrap()
            .expect("install 应镜像登记 bundles.json");
        assert_eq!(
            record.source,
            crate::features::marketplace::store::BundleSource::Preset
        );
        assert!(record.installed);

        mgr.uninstall("visualizer").unwrap();
        assert!(
            store.get("visualizer").unwrap().is_none(),
            "uninstall 应镜像删除记录"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 旧扁平布局 → 按包聚合迁移：四个分支（纯技能 / MCP companion / CLI companion /
    /// 上传）+ 内置技能不动 + 预置指纹补写 + 幂等。companion 归属是条件认领（M-7）：
    /// 所属 MCP 已装（installed.json → import_legacy 登记）才归 MCP 包目录；未装的
    /// MCP companion 按独立包迁移。
    #[test]
    fn migrate_flat_skills_layout_covers_all_branches() {
        with_temp_home("pinvou3-skillmigrate", || {
            let home = paths::pinvou3_home();
            let legacy = paths::bundle_skills_dir();
            let seed = |rel: &str, content: &str| {
                let p = home.join(rel);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, content).unwrap();
            };
            // gongwen 已装（installed.json → import_legacy 登记），manifest 声明
            // companion（companion 归 MCP 分支的归属依据）
            seed("marketplace/installed.json", r#"["gongwen"]"#);
            seed(
                "bundle/mcp-servers/gongwen/manifest.json",
                r#"{"id":"gongwen","name":"公文写作","description":"d","version":"1.0.0","icon":"","category":"office","mcp_tools":[],"command":"","args":[],"companion_skills":["government-writing"]}"#,
            );
            // ghost 未装（仅旧布局 manifest 声明 companion）→ 条件认领不成立，
            // 其 companion 应按独立包迁移
            seed(
                "bundle/mcp-servers/ghost/manifest.json",
                r#"{"id":"ghost","name":"未装","description":"d","version":"1.0.0","icon":"","category":"office","mcp_tools":[],"command":"","args":[],"companion_skills":["ghost-helper"]}"#,
            );
            // 纯技能（无包认领）
            seed(
                "bundle/skills/visualizer/SKILL.md",
                "---\nname: visualizer\n---\n",
            );
            seed(
                "bundle/skills/visualizer/.installed-from",
                "pinvou3-marketplace:visualizer",
            );
            // MCP companion（所属包已装）
            seed(
                "bundle/skills/government-writing/SKILL.md",
                "---\nname: government-writing\n---\n",
            );
            seed(
                "bundle/skills/government-writing/.installed-from",
                "pinvou3-marketplace:government-writing",
            );
            // MCP companion（所属包未装 → 独立成包）
            seed(
                "bundle/skills/ghost-helper/SKILL.md",
                "---\nname: ghost-helper\n---\n",
            );
            seed(
                "bundle/skills/ghost-helper/.installed-from",
                "pinvou3-marketplace:ghost-helper",
            );
            // 上传技能
            seed(
                "bundle/skills/my-upload/SKILL.md",
                "---\nname: my-upload\n---\n",
            );
            seed("bundle/skills/my-upload/.installed-from", "upload:pkg.zip");
            // CLI companion（无标记；连接器可见 = 无 feishu_disabled 文件）
            seed(
                "bundle/skills/lark-shared/SKILL.md",
                "---\nname: lark-shared\n---\n",
            );
            // 内置释放技能（无标记、非 CLI 清单）→ 不动
            seed(
                "bundle/skills/visual-design/SKILL.md",
                "---\nname: visual-design\n---\n",
            );

            // 先跑 import（生产顺序：import 登记 → 迁移搬目录）
            let store = crate::features::marketplace::store::BundleStore::new();
            store.import_legacy().unwrap();

            let mgr = SkillMarketplaceManager::new();
            let report = mgr.migrate_flat_skills_layout();

            assert!(
                home.join("bundles/visualizer/skills/visualizer/SKILL.md")
                    .is_file(),
                "纯技能 → 独立包目录"
            );
            assert!(
                home.join("bundles/gongwen/skills/government-writing/SKILL.md")
                    .is_file(),
                "companion（MCP 已装）→ 所属 MCP 包目录"
            );
            assert!(
                home.join("bundles/ghost-helper/skills/ghost-helper/SKILL.md")
                    .is_file(),
                "companion（MCP 未装）→ 独立包目录（条件认领，M-7）"
            );
            assert!(
                !home.join("bundles/ghost").exists(),
                "未装 MCP 不应因 companion 迁移而空建包目录"
            );
            assert!(
                home.join("bundles/feishu/skills/lark-shared/SKILL.md")
                    .is_file(),
                "CLI companion → 连接器包目录"
            );
            assert!(
                home.join("bundles/my-upload/skills/my-upload/SKILL.md")
                    .is_file(),
                "上传技能 → 独立包目录"
            );
            assert!(
                legacy.join("visual-design/SKILL.md").is_file(),
                "内置技能不动"
            );
            assert!(!legacy.join("visualizer").exists(), "旧位置已搬空");
            assert!(report.moved.len() == 5, "应移动 5 个: {report:?}");

            // 预置指纹补写（update_available 比对基准）
            let fp = store
                .get("visualizer")
                .unwrap()
                .expect("visualizer 记录应在")
                .content_fingerprint;
            assert!(fp.is_some(), "迁移应补写预置技能指纹");

            // 幂等：二次迁移零移动
            let report2 = mgr.migrate_flat_skills_layout();
            assert!(report2.moved.is_empty(), "二次迁移应无移动");
            assert!(report2.removed_stale.is_empty());
        });
    }

    /// CLI companion 在连接器不可见（停用标记在）时是断开残留：按门控语义删除，
    /// 不迁移（immutable 资源，重连重解包）。
    #[test]
    fn migrate_removes_stale_cli_skills_when_connector_hidden() {
        with_temp_home("pinvou3-skillmigrate", || {
            let home = paths::pinvou3_home();
            let legacy = paths::bundle_skills_dir();
            let dir = legacy.join("lark-shared");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), "---\nname: lark-shared\n---\n").unwrap();
            std::fs::write(home.join("feishu_disabled"), "1").unwrap();

            let report = SkillMarketplaceManager::new().migrate_flat_skills_layout();
            assert!(!dir.exists(), "不可见连接器的残留应删除");
            assert!(
                !home.join("bundles/feishu").exists(),
                "不应迁移出连接器包目录"
            );
            assert_eq!(report.removed_stale, vec!["lark-shared".to_string()]);
        });
    }

    /// 企微 0.1.9 退役目录（msg/schedule）迁移走删除而非搬移：搬进
    /// `bundles/wecom/skills/` 后门控的 legacy 清理（只扫旧扁平目录）够不到，
    /// 退役技能会永久残留并被物化进会话（五轮评审必修 3）。新名目录（本测试
    /// 构造 wecomcli-message 一个）正常搬移。
    #[test]
    fn migrate_deletes_retired_wecom_skills_instead_of_moving() {
        with_temp_home("pinvou3-skillmigrate", || {
            let home = paths::pinvou3_home();
            let legacy = paths::bundle_skills_dir();
            // 退役名 + 一个新名（连接器可见 = 无 wecom_disabled 文件）
            for name in ["wecomcli-msg", "wecomcli-schedule", "wecomcli-message"] {
                let dir = legacy.join(name);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
            }

            let report = SkillMarketplaceManager::new().migrate_flat_skills_layout();

            for retired in ["wecomcli-msg", "wecomcli-schedule"] {
                assert!(!legacy.join(retired).exists(), "{retired} 旧位置应删除");
                assert!(
                    !home
                        .join(format!("bundles/wecom/skills/{retired}"))
                        .exists(),
                    "{retired} 不得搬入新布局"
                );
                assert!(
                    report.removed_stale.contains(&retired.to_string()),
                    "{retired} 应记入 removed_stale: {report:?}"
                );
            }
            assert!(
                home.join("bundles/wecom/skills/wecomcli-message/SKILL.md")
                    .is_file(),
                "新名应正常搬移到连接器包目录"
            );
            assert_eq!(report.moved, vec!["wecomcli-message".to_string()]);
        });
    }

    // ------------------------------------------------------------------
    // SKILL.md description 回写（编辑上传包展示说明时联动）
    // ------------------------------------------------------------------

    /// 单行替换 + 读口径互洽：改写后再经 read_skill_description_from_str 读回原值。
    #[test]
    fn rewrite_description_replaces_single_line() {
        let md = "---\nname: x\ndescription: 旧描述\n---\n# 正文\n";
        let out = rewrite_frontmatter_description(md, "新描述").unwrap();
        assert_eq!(out, "---\nname: x\ndescription: 新描述\n---\n# 正文\n");
        assert_eq!(
            read_skill_description_from_str(&out).as_deref(),
            Some("新描述"),
            "写完必须能读回同一值"
        );
    }

    /// 块状 `|` 替换：缩进/空行续行被一并清除（与读端消费口径一致），后续顶层字段保留。
    #[test]
    fn rewrite_description_replaces_block_and_drops_continuations() {
        let md = "---\nname: x\ndescription: |\n  第一行\n\n  第二行\nversion: 1\n---\n";
        let out = rewrite_frontmatter_description(md, "折叠后的新描述").unwrap();
        assert_eq!(
            out,
            "---\nname: x\ndescription: 折叠后的新描述\nversion: 1\n---\n"
        );
        assert_eq!(
            read_skill_description_from_str(&out).as_deref(),
            Some("折叠后的新描述")
        );
    }

    /// 块状 chomping 变体（|- >- |+ >+）同样替换并清除续行：模型侧解析器
    /// （CodeWhale parse_skill）支持四种变体，只认 `|`/`>` 会残留续行——
    /// 续行里再出现 `description:` 形态时 last-wins 会取回旧值，回写静默失效。
    #[test]
    fn rewrite_description_replaces_chomping_variants() {
        for marker in ["|-", ">-", "|+", ">+"] {
            let md = format!(
                "---\nname: x\ndescription: {marker}\n  第一行\n  description: 旧文案\nversion: 1\n---\n"
            );
            let out = rewrite_frontmatter_description(&md, "新描述").unwrap();
            assert_eq!(
                out, "---\nname: x\ndescription: 新描述\nversion: 1\n---\n",
                "chomping 变体 {marker} 的续行必须一并清除"
            );
            assert_eq!(
                read_skill_description_from_str(&out).as_deref(),
                Some("新描述")
            );
        }
    }

    /// 带缩进指示符的块标记（`|2`）对引擎是**普通值**，其缩进续行是独立平铺键
    /// ——里面可以有引擎可见的 `name:`。写端按前缀匹配消费续行会把这些键一并
    /// 吞掉：轻则技能静默改名（name 落回前面的顶层值），重则 name 只存在于
    /// 续行里、消费后引擎整包拒收（技能消失）。必须只对六个精确标记消费续行。
    #[test]
    fn rewrite_keeps_indent_indicator_continuations_as_flat_keys() {
        // name 在续行里 last-wins 生效（引擎口径）——消费续行会让 name 落回
        // "real"（静默改名）
        let md = "---\nname: real\ndescription: |2\n  name: flat-wins\n---\n# hi";
        let out = rewrite_frontmatter_description(md, "新描述").unwrap();
        assert!(
            out.contains("  name: flat-wins"),
            "缩进指示符续行是引擎可见的平铺键，不得被消费: {out}"
        );
        assert_eq!(
            out.match_indices("name:").count(),
            2,
            "两个 name 键都必须保留"
        );
        assert_eq!(
            read_skill_description_from_str(&out).as_deref(),
            Some("新描述")
        );

        // name 只存在于续行里（引擎接受）——消费续行会让 SKILL.md 缺 name、
        // 引擎整包拒收。删行恢复（清覆盖空哨兵）同样不得消费。
        let md_only = "---\ndescription: |2\n  name: in-continuation\n---\n# hi";
        let out = rewrite_frontmatter_description(md_only, "新描述").unwrap();
        assert!(
            out.contains("  name: in-continuation"),
            "不得吞掉唯一 name: {out}"
        );
        let out_rm = remove_frontmatter_description(&out).unwrap();
        assert!(
            out_rm.contains("  name: in-continuation"),
            "删行恢复同样不得消费缩进指示符续行: {out_rm}"
        );
        assert_eq!(read_skill_description_from_str(&out_rm), None);
    }

    /// 嵌套 map 的缩进 `description:` 行不在原位替换（会破坏嵌套结构）：
    /// 顶层新行插在 frontmatter 末尾——平摊解析（CodeWhale）重复键 last-wins，
    /// 插在嵌套行之前会被盖回旧值。嵌套行原样保留。
    #[test]
    fn rewrite_description_appends_top_level_when_nested_description_present() {
        let md = "---\nname: x\nmetadata:\n  description: 内部备注\n  author: 张三\n---\n";
        let out = rewrite_frontmatter_description(md, "新描述").unwrap();
        assert_eq!(
            out,
            "---\nname: x\nmetadata:\n  description: 内部备注\n  author: 张三\ndescription: 新描述\n---\n"
        );
        // 本模块读端取首个顶层 description → 新值
        assert_eq!(
            read_skill_description_from_str(&out).as_deref(),
            Some("新描述")
        );
    }

    /// 顶层 `Description:`（大写）原地替换为规范小写形——平摊解析键不区分大小写，
    /// 不识别会走插入分支，留下重复键且 last-wins 取旧值（模型侧不同步）。
    #[test]
    fn rewrite_description_matches_top_level_case_insensitively() {
        let md = "---\nname: x\nDescription: 旧描述\n---\n";
        let out = rewrite_frontmatter_description(md, "新描述").unwrap();
        assert_eq!(out, "---\nname: x\ndescription: 新描述\n---\n");
        assert_eq!(
            read_skill_description_from_str(&out).as_deref(),
            Some("新描述")
        );
    }

    /// 键-冒号间带空格（`description : old`）：读端/引擎 trim 键名后算
    /// description，写端也必须同口径识别——漏判会走插入分支留下重复顶层键
    /// （评审发现：写端曾按未 trim 的键名比对）。
    #[test]
    fn rewrite_description_matches_space_before_colon() {
        let md = "---\nname: x\ndescription : 旧描述\n---\n";
        let out = rewrite_frontmatter_description(md, "新描述").unwrap();
        assert_eq!(out, "---\nname: x\ndescription: 新描述\n---\n");
        assert_eq!(count_top_level_description_lines(&out), 1);
        assert_eq!(
            read_skill_description_from_str(&out).as_deref(),
            Some("新描述")
        );
        // 删行恢复路径同口径
        let out = remove_frontmatter_description(md).unwrap();
        assert_eq!(out, "---\nname: x\n---\n");
        assert!(read_skill_description_from_str(&out).is_none());
    }

    /// 无 description → 插在 name 行之后；无 name 行 → 插在 opening --- 之后。
    #[test]
    fn rewrite_description_inserts_after_name_line() {
        let out = rewrite_frontmatter_description("---\nname: x\n---\n", "补充描述").unwrap();
        assert_eq!(out, "---\nname: x\ndescription: 补充描述\n---\n");
        let no_name =
            rewrite_frontmatter_description("---\nversion: 1\n---\n", "补充描述").unwrap();
        assert_eq!(no_name, "---\ndescription: 补充描述\nversion: 1\n---\n");
    }

    /// YAML plain scalar 不安全的值不能裸写：Set 路径复用无损渲染器后，不便
    /// plain 的单行值（无引号/反斜杠/换行）整体单引号包裹，读端剥引号即得原值。
    #[test]
    fn rewrite_description_quotes_yaml_unsafe_values() {
        for v in ["true", "123", "含: 冒号", "|开头"] {
            let out = rewrite_frontmatter_description("---\nname: x\n---\n", v).unwrap();
            assert!(
                out.contains(&format!("description: '{v}'")),
                "{v} 应被单引号包裹: {out}"
            );
            assert_eq!(read_skill_description_from_str(&out).as_deref(), Some(v));
        }
    }

    /// 互洽口径：含双引号/反斜杠/首尾单引号的值不再拒绝（曾一律 Err，合法文案
    /// 被迫改写措辞）——Set 路径复用 Restore 的无损渲染器，回写后镜像读取器
    /// 必须逐字读回。换行/控制字符仍拒绝（生产流 `validate_display_meta` 同口径
    /// 先行拒绝）；畸形 frontmatter（缺 opening/closing ---）也拒绝。
    #[test]
    fn rewrite_description_roundtrips_quoted_values_losslessly() {
        for v in ["含\"双引号", "含\\反斜杠", "'首尾单引号'"] {
            let out = rewrite_frontmatter_description("---\nname: x\n---\n", v)
                .unwrap_or_else(|e| panic!("{v:?} 应无损回写: {e}"));
            assert_eq!(
                read_skill_description_from_str(&out).as_deref(),
                Some(v),
                "{v:?} 写完必须逐字读回: {out}"
            );
        }
        // 换行/控制字符仍拒绝
        assert!(rewrite_frontmatter_description("---\nname: x\n---\n", "含\n换行").is_err());
        assert!(rewrite_frontmatter_description("---\nname: x\n---\n", "带\u{7}控制符").is_err());
        // 畸形 frontmatter（缺 opening/closing ---）也拒绝
        assert!(rewrite_frontmatter_description("no frontmatter", "x").is_err());
        assert!(rewrite_frontmatter_description("---\nname: x\n", "x").is_err());
    }

    /// 结构守卫：显式重复顶层 description（替换后行视图仍留两行）→ 拒绝；
    /// 块标量续行里的裸 `---`（写入器行边界=引擎子串边界都落在续行内，旧值行
    /// 在边界外 body 中）→ 插入行进引擎 frontmatter，读回新值，正确放行。
    #[test]
    fn rewrite_description_structural_guard_for_duplicate_keys() {
        // 显式重复键：两行都替换成新值，行视图仍留两行顶层 description → Err
        assert!(
            rewrite_frontmatter_description(
                "---\ndescription: 第一\ndescription: 第二\n---\n",
                "新"
            )
            .is_err()
        );
        // remove 路径：循环删所有顶层行（不 break），重复键被全删 → 成功且无残留
        let out =
            remove_frontmatter_description("---\ndescription: 第一\ndescription: 第二\n---\n")
                .expect("remove 循环删所有顶层 description，重复键应全删成功");
        assert!(read_skill_description_from_str(&out).is_none());
        // 块内裸 ---：旧顶层 description 在边界外（引擎不读），插入新值在边界内
        let block_with_fence = "---\nname: x\nlicense: |\n  ---\n  MIT\ndescription: 旧值\n---\n";
        let out = rewrite_frontmatter_description(block_with_fence, "新")
            .expect("边界外旧值不算重复，应放行");
        assert_eq!(read_skill_description_from_str(&out).as_deref(), Some("新"));
    }

    /// 无冒号的裸 `description` 单词行（顶层或缩进）对读端/引擎都不是
    /// description：计数守卫不得计入（否则误报「多重定义」拒绝回写），嵌套
    /// 检测也不得触发「插到末尾」分支（回归：计数与嵌套检测曾按无冒号前缀
    /// 匹配，裸单词行两处都误命中）。
    #[test]
    fn rewrite_ignores_bare_description_word_lines() {
        // 顶层裸单词：不算定义 → 回写正常插入 name 后，读回新值
        let out = rewrite_frontmatter_description("---\nname: x\ndescription\n---\n", "新")
            .expect("顶层裸 description 单词不算定义，应放行");
        assert_eq!(out, "---\nname: x\ndescription: 新\ndescription\n---\n");
        assert_eq!(read_skill_description_from_str(&out).as_deref(), Some("新"));
        // 缩进裸单词：不触发「插到末尾」→ 仍插在 name 后
        let out =
            rewrite_frontmatter_description("---\nname: x\nmetadata:\n  description\n---\n", "新")
                .expect("缩进裸 description 单词不算嵌套定义，应放行");
        assert_eq!(
            out,
            "---\nname: x\ndescription: 新\nmetadata:\n  description\n---\n"
        );
        assert_eq!(read_skill_description_from_str(&out).as_deref(), Some("新"));
        // remove 路径同理：裸单词行保留（不是 description），删行后读不到值
        let out =
            remove_frontmatter_description("---\nname: x\ndescription: v\ndescription\n---\n")
                .expect("remove 只删带冒号的顶层 description 行");
        assert_eq!(out, "---\nname: x\ndescription\n---\n");
        assert!(read_skill_description_from_str(&out).is_none());
    }

    /// 块标量内容缩进剥离按字节计数，而 `trim_start` 会剥多字节空白
    /// （U+3000 全角空格、NBSP）：当 `min(行缩进, content_indent)` 落在
    /// 多字节字符中间时按字节切片会 panic。回归：曾直接 panic，
    /// `list_skills`/`bundle_readiness` 对含此形态的包全量崩溃且每次
    /// 重试复现，商店持久性不可用。镜像读端钳到字符边界——引擎
    /// `parse_skill` 同款切片在此形态上自身 panic（上游隐患），这是对
    /// 引擎无法处理形态的防御性分歧：非 panic 输入两侧逐字节一致，
    /// 本形态不得加入差分矩阵（引擎侧会 panic）。
    #[test]
    fn mirror_reader_survives_multibyte_whitespace_block_indent() {
        // content_indent 由 ASCII 续行 " a" 定为 1 字节；下一行以 U+3000
        // （3 字节）开头，min(3, 1) = 1 落在 U+3000 内部——旧代码在此 panic。
        let content = "---\nname: nb\ndescription: |\n a\n\u{3000}b\n---\nbody";
        let desc = read_skill_description_from_str(content)
            .expect("多字节空白缩进不得 panic，也不得整块丢弃");
        assert_eq!(desc, "a\n\u{3000}b");
    }

    /// name 值是引擎块标记（如 `name: |`）且无顶层 description：插入点必须
    /// 越过 name 的整块续行，否则插入行把块切断——引擎把 name 读成残块
    /// （空块 → 缺 name 整包拒收，技能从模型侧静默消失），而 description
    /// 口径的互洽校验看不见这种损坏（description 本身读得回新值）。回归：
    /// 曾插在 name 行后直接切断块。
    #[test]
    fn rewrite_inserts_after_block_scalar_name_not_inside_it() {
        let out = rewrite_frontmatter_description("---\nname: |\n  my-skill\n---\nbody", "新说明")
            .expect("块标量 name 上的回写不得失败");
        assert_eq!(
            out, "---\nname: |\n  my-skill\ndescription: 新说明\n---\nbody",
            "插入行必须落在 name 块续行之后"
        );
        assert_eq!(
            read_skill_description_from_str(&out).as_deref(),
            Some("新说明")
        );
        // 多续行 + strip 指示符同口径
        let out = rewrite_frontmatter_description("---\nname: |-\n  my-skill\n  v2\n---\n", "新")
            .expect("多续行块标量 name 同样不得切断");
        assert_eq!(
            out,
            "---\nname: |-\n  my-skill\n  v2\ndescription: 新\n---\n"
        );
    }

    /// 单技能上传包：编排入口设覆盖 → 回写落盘 + 原值备份 + 内容指纹重算补写
    /// 登记（extra 展示覆盖必须保留）。
    #[test]
    fn writeback_updates_skill_md_and_fingerprint_preserving_extra() {
        let tmp = fresh_dir("writeback_single");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let skill_dir = tmp.join("bundles/wb-skill/skills/wb-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: wb-skill\ndescription: 旧描述\n---\n",
        )
        .unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "wb-skill",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();
        let fp_before = store.get("wb-skill").unwrap().unwrap().content_fingerprint;

        mgr.update_display_meta("wb-skill", Some("我的技能"), Some("新描述"))
            .unwrap();
        let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(md.contains("description: 新描述"), "{md}");
        let rec = store.get("wb-skill").unwrap().unwrap();
        assert!(
            rec.content_fingerprint.is_some() && rec.content_fingerprint != fp_before,
            "回写后指纹应被重算补写"
        );
        // 指纹口径 = 整包目录（与 plugin_import 的登记基线一致），非技能子目录。
        assert_eq!(
            rec.content_fingerprint.as_deref(),
            dir_fingerprint(&tmp.join("bundles/wb-skill"))
                .ok()
                .as_deref(),
            "回写后指纹应为整包目录口径（plugin_import 同口径）"
        );
        assert_eq!(
            crate::features::marketplace::store::display_override(
                &rec,
                crate::features::marketplace::store::EXTRA_DISPLAY_NAME
            )
            .as_deref(),
            Some("我的技能"),
            "指纹补写不得丢 extra 展示覆盖"
        );
        // 首次回写备份了引擎口径原值（清覆盖时恢复用）
        assert_eq!(
            store.skill_desc_backup("wb-skill").unwrap().as_deref(),
            Some("旧描述"),
            "首次回写应备份 frontmatter 原值"
        );
        assert_eq!(
            rec.source,
            crate::features::marketplace::store::BundleSource::Upload("pkg.zip".to_string())
        );
    }

    /// 单技能包设覆盖后清覆盖：SKILL.md 恢复备份原值、备份 key 清除、
    /// 展示回退 frontmatter 现值；再次清（无备份）为 no-op 不动文件。
    #[test]
    fn restore_reverts_skill_md_description_from_backup_on_clear() {
        let tmp = fresh_dir("writeback_restore");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let skill_dir = tmp.join("bundles/rb-skill/skills/rb-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: rb-skill\ndescription: 原描述\n---\n",
        )
        .unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "rb-skill",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();

        mgr.update_display_meta("rb-skill", None, Some("覆盖描述"))
            .unwrap();
        let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(md.contains("description: 覆盖描述"), "{md}");

        // 清覆盖 → SKILL.md 恢复原值、备份 key 删除
        mgr.update_display_meta("rb-skill", None, Some("  "))
            .unwrap();
        let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(
            md.contains("description: 原描述") && !md.contains("覆盖描述"),
            "清覆盖应恢复原值: {md}"
        );
        assert!(store.skill_desc_backup("rb-skill").unwrap().is_none());
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "rb-skill")
            .unwrap();
        assert_eq!(listed.description, "原描述");
        assert_eq!(listed.display_description, None);

        // 再清一次（无备份）→ no-op，文件不动
        let md_before = md.clone();
        mgr.update_display_meta("rb-skill", None, Some("")).unwrap();
        assert_eq!(
            std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
            md_before,
            "无备份的清覆盖不得动文件"
        );
    }

    /// 清覆盖恢复的两个手改分支（此前零测试钉住）：备份存续期间用户手工改过
    /// SKILL.md 的 description——(a) 改回备份原值 → 跳过重写只清备份 key；
    /// (b) 改成第三值 → 恢复以备份为准覆盖手改（文档 §12 明示语义）。
    #[test]
    fn restore_skips_rewrite_when_hand_edited_back_and_overwrites_third_value() {
        let setup = |tag: &str| {
            let tmp = fresh_dir(tag);
            let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
            let skill_dir = tmp.join("bundles/rb2-skill/skills/rb2-skill");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md"),
                "---\nname: rb2-skill\ndescription: 原描述\n---\n",
            )
            .unwrap();
            let store = crate::features::marketplace::store::BundleStore::with_file(
                tmp.join("bundles.json"),
            );
            store
                .upsert(
                    crate::features::marketplace::store::BundleRecord::installed_now(
                        "rb2-skill",
                        crate::features::marketplace::store::BundleSource::Upload(
                            "pkg.zip".to_string(),
                        ),
                    ),
                )
                .unwrap();
            mgr.update_display_meta("rb2-skill", None, Some("覆盖描述"))
                .unwrap();
            (tmp, mgr, skill_dir, store)
        };

        // (a) 手改回备份原值：文件已是目标态，恢复应跳过重写（字节不变）只清 key。
        // mgr 持有 ENV_LOCK 守卫（with_roots 语义），场景结束必须显式 drop 再进
        // 下一场景，否则第二个 setup 的 with_roots 永久等锁。
        {
            let (_tmp_a, mgr_a, skill_dir_a, store_a) = setup("restore_hand_back");
            let md_a = std::fs::read_to_string(skill_dir_a.join("SKILL.md")).unwrap();
            let hand_back = md_a.replace("description: 覆盖描述", "description: 原描述");
            std::fs::write(skill_dir_a.join("SKILL.md"), &hand_back).unwrap();
            mgr_a
                .update_display_meta("rb2-skill", None, Some(""))
                .unwrap();
            assert_eq!(
                std::fs::read_to_string(skill_dir_a.join("SKILL.md")).unwrap(),
                hand_back,
                "手改回原值后清覆盖不得重写文件（no-op 路径）"
            );
            assert!(store_a.skill_desc_backup("rb2-skill").unwrap().is_none());
        }

        // (b) 手改成第三值：恢复以备份为准，覆盖手改
        {
            let (_tmp_b, mgr_b, skill_dir_b, store_b) = setup("restore_hand_third");
            let md_b = std::fs::read_to_string(skill_dir_b.join("SKILL.md")).unwrap();
            std::fs::write(
                skill_dir_b.join("SKILL.md"),
                md_b.replace("description: 覆盖描述", "description: 手改的第三值"),
            )
            .unwrap();
            mgr_b
                .update_display_meta("rb2-skill", None, Some(""))
                .unwrap();
            let md_b = std::fs::read_to_string(skill_dir_b.join("SKILL.md")).unwrap();
            assert!(
                md_b.contains("description: 原描述") && !md_b.contains("手改的第三值"),
                "手改第三值时恢复应以备份原值覆盖: {md_b}"
            );
            assert!(store_b.skill_desc_backup("rb2-skill").unwrap().is_none());
        }
    }

    /// 原本没有 description 的单技能包：回写备份空串哨兵，清覆盖删行恢复缺失态。
    #[test]
    fn restore_removes_description_line_when_backup_is_empty_sentinel() {
        let tmp = fresh_dir("writeback_restore_missing");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let skill_dir = tmp.join("bundles/nb-skill/skills/nb-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"), "---\nname: nb-skill\n---\n").unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "nb-skill",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();

        mgr.update_display_meta("nb-skill", None, Some("临时描述"))
            .unwrap();
        assert_eq!(
            store.skill_desc_backup("nb-skill").unwrap().as_deref(),
            Some(""),
            "原缺失哨兵应为空串"
        );
        mgr.update_display_meta("nb-skill", None, Some("")).unwrap();
        let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(
            !md.contains("description"),
            "清覆盖应删除 description 行: {md}"
        );
        assert_eq!(md, "---\nname: nb-skill\n---\n");
    }

    /// 原说明为**块状多行**或**含引号**的单技能包：设覆盖成功（备份为引擎口径
    /// 原值，多行/含引号）后清空不再永久报错——恢复走无损渲染（安全值写单行
    /// plain，其余写块状字面量），引擎读回值与备份逐字一致；备份 key 清除。
    /// 回归钉：此前恢复把备份值送进 Set 路径的单行 rewrite，含 `\n`/引号必被
    /// 拒 → 清空从此永久 Err、覆盖永远清不掉（唯一自愈是手改 SKILL.md 与备份
    /// 逐字一致）。
    #[test]
    fn restore_reverts_block_scalar_and_quoted_description_backup_on_clear() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "block_literal",
                "---\nname: mb-skill\ndescription: |\n  第一行\n  第二行\n---\n正文\n",
                "第一行\n第二行",
            ),
            (
                "plain_with_quotes",
                "---\nname: mq-skill\ndescription: 说\"你好\"，含\\反斜杠\n---\n",
                "说\"你好\"，含\\反斜杠",
            ),
            // 回归（评审发现）：双引号内的前导/尾随空白——读端剥引号后空白原样
            // 进备份；块状渲染会把首行空白当基准缩进剥掉（回写即丢字符、清空
            // 从此卡死），必须走单引号行逐字回读。
            (
                "quoted_leading_spaces",
                "---\nname: ml-skill\ndescription: \"  前导空白  \"\n---\n",
                "  前导空白  ",
            ),
        ];
        for (tag, original_md, expected_backup) in cases {
            let tmp = fresh_dir(tag);
            let id = format!("{tag}-skill");
            let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
            let skill_dir = tmp.join(format!("bundles/{id}/skills/{id}"));
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(skill_dir.join("SKILL.md"), original_md).unwrap();
            let store = crate::features::marketplace::store::BundleStore::with_file(
                tmp.join("bundles.json"),
            );
            store
                .upsert(
                    crate::features::marketplace::store::BundleRecord::installed_now(
                        &id,
                        crate::features::marketplace::store::BundleSource::Upload(
                            "pkg.zip".to_string(),
                        ),
                    ),
                )
                .unwrap();

            mgr.update_display_meta(&id, None, Some("覆盖描述"))
                .unwrap();
            let backup = store.skill_desc_backup(&id).unwrap().expect("应已备份原值");
            assert_eq!(&backup, expected_backup, "[{tag}] 备份应为引擎口径原值");
            let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
            assert!(md.contains("description: 覆盖描述"), "[{tag}] {md}");

            // 此前正是在这一步永久报错（备份值被 Set 路径单行校验拒绝）
            mgr.update_display_meta(&id, None, Some("  ")).unwrap();
            let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
            assert!(
                !md.contains("覆盖描述"),
                "[{tag}] 清覆盖后不得残留覆盖值: {md}"
            );
            assert_eq!(
                read_skill_description_from_str(&md).as_deref(),
                Some(*expected_backup),
                "[{tag}] 恢复后引擎读值必须与备份逐字一致: {md}"
            );
            assert!(
                store.skill_desc_backup(&id).unwrap().is_none(),
                "[{tag}] 恢复后备份 key 应清除"
            );
        }
    }

    /// Set 路径的顺序契约：值非法（控制字符，门禁必拒）时**先**校验后备份——
    /// 命令 Err 且 extra 不落任何 key、SKILL.md 字节不变（不留下「报错但
    /// 备份 key 已持久化」的中间态）。曾用双引号值触发（rewrite 拒引号），
    /// 引号值经无损渲染器回写后改用仍被拒绝的控制字符触发同一顺序路径。
    #[test]
    fn set_description_rejected_before_backup_write() {
        let tmp = fresh_dir("set_quote_reject");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let skill_dir = tmp.join("bundles/q-skill/skills/q-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let original = "---\nname: q-skill\ndescription: 原描述\n---\n";
        std::fs::write(skill_dir.join("SKILL.md"), original).unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "q-skill",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();

        let err = mgr
            .update_display_meta("q-skill", Some("新名"), Some("带\u{7}控制符的说明"))
            .unwrap_err();
        assert!(err.contains("控制字符"), "{err}");
        assert!(
            store.skill_desc_backup("q-skill").unwrap().is_none(),
            "校验失败的 Set 不得落备份 key"
        );
        assert_eq!(
            std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
            original,
            "校验失败的 Set 不得动 SKILL.md"
        );

        // 引号值不再被拒：无损回写 + 逐字回读 + 原值备份，随后清空恢复原值。
        let value = "带\"引号\"与\\反斜杠的说明";
        mgr.update_display_meta("q-skill", Some("新名"), Some(value))
            .unwrap_or_else(|e| panic!("引号说明应无损回写: {e}"));
        assert_eq!(
            store.skill_desc_backup("q-skill").unwrap().as_deref(),
            Some("原描述"),
            "首次回写前应备份引擎口径原值"
        );
        let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert_eq!(
            read_skill_description_from_str(&md).as_deref(),
            Some(value),
            "引号说明必须逐字读回: {md}"
        );
        mgr.update_display_meta("q-skill", None, Some("  "))
            .unwrap();
        let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert_eq!(
            read_skill_description_from_str(&md).as_deref(),
            Some("原描述"),
            "清空后恢复备份原值: {md}"
        );
        assert!(store.skill_desc_backup("q-skill").unwrap().is_none());
    }

    /// 无损恢复渲染器单测：单行安全值写 plain、多行/含引号值写块状字面量，
    /// 经镜像读取器逐字回读；畸形控制字符拒绝。
    #[test]
    fn renders_lossless_description_lines() {
        let roundtrip = |v: &str| {
            let md = restore_frontmatter_description("---\nname: x\ndescription: 占位\n---\n", v)
                .unwrap();
            assert_eq!(
                read_skill_description_from_str(&md).as_deref(),
                Some(v),
                "{md}"
            );
            md
        };
        // 单行 plain 安全 → 单行写法
        let md = roundtrip("单行说明");
        assert!(md.contains("description: 单行说明"), "{md}");
        // 首尾空白（含 tab）→ 成对单引号行：读端剥引号不动引号内空白，逐字回读
        // （回归：块状渲染把首行空白当基准缩进剥掉，带前导空白的备份清空即卡死）
        let md = roundtrip("  前导空白  ");
        assert!(md.contains("description: '  前导空白  '"), "{md}");
        let md = roundtrip("\t制表符开头");
        assert!(md.contains("description: '\t制表符开头'"), "{md}");
        // 多行（含空行与缩进保留）→ 块状字面量 |-
        let md = roundtrip("第一行\n\n  缩进行\n第二行");
        assert!(md.contains("description: |-\n"), "{md}");
        // 含双引号/反斜杠（plain 单行被 Set 路径拒绝的形态）→ 也走块状
        let md = roundtrip("说\"你好\"含\\反斜杠");
        assert!(md.contains("description: |-\n"), "{md}");
        // 尾换行 → |+ 保形 chomping
        let md = roundtrip("值\n\n");
        assert!(md.contains("description: |+\n"), "{md}");
        // 除换行/制表符外的控制字符 → 拒绝（fail-closed，不动文件）
        assert!(render_description_lines_lossless("带\u{7}控制符").is_err());
        assert!(render_description_lines_lossless("").is_err());
    }

    /// CRLF 文件回写/恢复都保持 CRLF 行尾（写端口径按文件现有行尾 join，见
    /// replace_top_level_description）；顺带钉住 set→clear 全链路字节形态。
    #[test]
    fn writeback_and_restore_preserve_crlf_line_endings() {
        let tmp = fresh_dir("crlf_roundtrip");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let skill_dir = tmp.join("bundles/cl-skill/skills/cl-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let original = "---\r\nname: cl-skill\r\ndescription: 原描述\r\n---\r\n# hi\r\n";
        std::fs::write(skill_dir.join("SKILL.md"), original).unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "cl-skill",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();

        mgr.update_display_meta("cl-skill", None, Some("覆盖描述"))
            .unwrap();
        let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(md.contains("description: 覆盖描述"), "{md}");
        assert!(
            !md.contains('\n') || md.matches("\r\n").count() >= md.matches('\n').count(),
            "回写后不得混入裸 LF 行尾: {md:?}"
        );

        mgr.update_display_meta("cl-skill", None, Some("  "))
            .unwrap();
        let md = std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap();
        assert!(
            md.contains("description: 原描述") && md.ends_with("# hi\r\n"),
            "恢复后应保持原 CRLF 形态: {md:?}"
        );
        assert!(store.skill_desc_backup("cl-skill").unwrap().is_none());
    }

    /// 编排门禁：未登记 / 预置来源拒绝；超长说明在回写**之前**被拒（SKILL.md
    /// 字节不变、指纹不变——「报错但包内容已变」中间态的命令级顺序契约）。
    #[test]
    fn update_display_meta_rejects_before_mutating_package() {
        let tmp = fresh_dir("display_meta_gate");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let skill_dir = tmp.join("bundles/g-skill/skills/g-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let original_md = "---\nname: g-skill\ndescription: 原描述\n---\n";
        std::fs::write(skill_dir.join("SKILL.md"), original_md).unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "g-skill",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "preset-x",
                    crate::features::marketplace::store::BundleSource::Preset,
                ),
            )
            .unwrap();

        // 未登记 / 预置来源 → Err，且不动文件不写 extra
        assert!(mgr.update_display_meta("ghost", None, Some("x")).is_err());
        assert!(
            mgr.update_display_meta("preset-x", None, Some("x"))
                .is_err()
        );
        assert!(store.skill_desc_backup("preset-x").unwrap().is_none());

        // 超长说明（>240）→ 校验先于回写：SKILL.md 字节不变、无备份、无 extra
        let long_desc = "x".repeat(241);
        assert!(
            mgr.update_display_meta("g-skill", None, Some(&long_desc))
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
            original_md,
            "超长拒绝不得动 SKILL.md"
        );
        assert!(store.skill_desc_backup("g-skill").unwrap().is_none());
        let rec = store.get("g-skill").unwrap().unwrap();
        assert!(
            rec.extra.is_empty(),
            "拒绝路径不得写 extra: {:?}",
            rec.extra
        );

        // 控制字符/换行说明 → 同样先于回写拒绝
        assert!(
            mgr.update_display_meta("g-skill", None, Some("含\n换行"))
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(skill_dir.join("SKILL.md")).unwrap(),
            original_md,
            "控制字符拒绝不得动 SKILL.md"
        );
    }

    /// 多技能包 / 无 skills 目录（纯 MCP 包）→ 说明同步跳过，不报错、不动文件、
    /// 不留备份（说明覆盖仍写入 extra）。
    #[test]
    fn writeback_skips_multi_skill_and_non_skill_packages() {
        let tmp = fresh_dir("writeback_skip");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        // 多技能包
        for s in ["s1", "s2"] {
            let dir = tmp.join(format!("bundles/multi/skills/{s}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), format!("---\nname: {s}\n---\n")).unwrap();
        }
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "multi",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();
        // 无 bundles/<id>/skills/ 目录（纯 MCP 包）
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "pure-mcp",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();

        mgr.update_display_meta("multi", None, Some("x")).unwrap();
        // 纯 MCP 包必须真实走一遍编排（无 skills 目录 → 同步跳过、不留备份、
        // 覆盖仍落 extra），否则下面的断言是空转。
        mgr.update_display_meta("pure-mcp", None, Some("x"))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(tmp.join("bundles/multi/skills/s1/SKILL.md")).unwrap(),
            "---\nname: s1\n---\n",
            "多技能包不得改写"
        );
        assert!(store.skill_desc_backup("multi").unwrap().is_none());
        assert!(
            store.skill_desc_backup("pure-mcp").unwrap().is_none(),
            "纯 MCP 包不留备份"
        );
        // 覆盖本身仍写入 extra
        assert_eq!(
            crate::features::marketplace::store::display_override(
                &store.get("multi").unwrap().unwrap(),
                crate::features::marketplace::store::EXTRA_DISPLAY_DESCRIPTION
            )
            .as_deref(),
            Some("x")
        );
    }

    /// 展示优先级：extra 覆盖 > 上传文件名回退 > record.id / SKILL.md frontmatter；
    /// 清空后回退。
    #[test]
    fn list_skills_prefers_display_overrides_for_uploads() {
        let tmp = fresh_dir("display_override");
        let mgr = SkillMarketplaceManager::with_roots(tmp.clone());
        let skill_dir = tmp.join("bundles/ov-skill/skills/ov-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: ov-skill\ndescription: frontmatter 描述\n---\n",
        )
        .unwrap();
        let store =
            crate::features::marketplace::store::BundleStore::with_file(tmp.join("bundles.json"));
        store
            .upsert(
                crate::features::marketplace::store::BundleRecord::installed_now(
                    "ov-skill",
                    crate::features::marketplace::store::BundleSource::Upload(
                        "pkg.zip".to_string(),
                    ),
                ),
            )
            .unwrap();

        // 无覆盖：回退现状（title=上传文件名去扩展名，description=frontmatter）
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "ov-skill")
            .expect("上传技能应列出");
        assert_eq!(listed.title, "pkg");
        assert_eq!(listed.description, "frontmatter 描述");
        assert_eq!(listed.display_name, None);
        assert_eq!(listed.display_description, None);

        // 覆盖优先
        store
            .set_display_meta("ov-skill", Some("我的天气"), Some("覆盖后的说明"))
            .unwrap();
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "ov-skill")
            .unwrap();
        assert_eq!(listed.title, "我的天气");
        assert_eq!(listed.description, "覆盖后的说明");
        assert_eq!(listed.display_name.as_deref(), Some("我的天气"));
        assert_eq!(listed.display_description.as_deref(), Some("覆盖后的说明"));

        // 清空（trim 空串删 key）→ 回退上传文件名
        store
            .set_display_meta("ov-skill", Some(" "), Some(" "))
            .unwrap();
        let listed = mgr
            .list_skills()
            .into_iter()
            .find(|s| s.id == "ov-skill")
            .unwrap();
        assert_eq!(listed.title, "pkg");
        assert_eq!(listed.description, "frontmatter 描述");
    }
}
