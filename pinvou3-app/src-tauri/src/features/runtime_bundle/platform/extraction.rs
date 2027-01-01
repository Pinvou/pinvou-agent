//! Bundle 提取逻辑:版本比对、skills/workflow 解包、连接器技能门控、MCP server 写入。
//!
//! 从 mod.rs 抽离——mod.rs 保留 fork-guard 指纹(install_prompt_overrides 的
//! set_static_prompt_composer_override + tests 的 forkguard_builtin_visual_skill)
//! 与提示词静态层常量;本模块只含运行时提取逻辑,通过 `use super::*` 复用
//! mod.rs 的资产常量(SKILL_DIRS/Dir/MANIFEST/SERVER_PY 等)。

use super::*;

use deepseek_tui::skills::install::INSTALLED_FROM_MARKER;

#[cfg(target_os = "linux")]
fn find_webkit_webdriver() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PINVOU3_WEBKIT_WEBDRIVER_BIN")
        .map(PathBuf::from)
        .filter(|path| crate::platform::filesystem::is_executable_file(path))
    {
        return Some(path);
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|directory| directory.join("WebKitWebDriver"))
        .find(|candidate| crate::platform::filesystem::is_executable_file(candidate))
}

#[derive(Debug, Clone)]
pub struct Pinvou3Bundle {
    root: PathBuf,
    pub skills_dir: PathBuf,
    pub(super) mcp_json: PathBuf,
    pub deny_sensitive_sh: PathBuf,
    pub deny_sensitive_ps1: PathBuf,
    pub multiagent_depth_guard_sh: PathBuf,
    pub multiagent_depth_guard_ps1: PathBuf,
    pub shell_env_sh: PathBuf,
}

const BROWSER_LAST_ERROR_TTL_SECS: u64 = 24 * 60 * 60;
const BROWSER_LAST_ERROR_MAX_FUTURE_SKEW_SECS: u64 = 5 * 60;
// Keep this table enumerable so tests can verify that the JavaScript wrapper
// persists exactly the codes for which Rust provides model-visible hints.
pub(super) const BROWSER_LAST_ERROR_HINTS: &[(&str, &str)] = &[
    (
        "browser/host-backend-unavailable",
        "The in-app browser host is not ready.",
    ),
    (
        "unsupported/host-backend-unavailable",
        "No in-app native browser automation backend is available on this platform.",
    ),
    (
        "browser/node-runtime-too-old",
        "The Node.js runtime required by Browser MCP is incompatible.",
    ),
    (
        "browser/mcp-runtime-start-failed",
        "The Browser MCP runtime failed to start.",
    ),
    (
        "browser/core-backend-unavailable",
        "The in-app BrowserCore automation backend is not ready.",
    ),
    (
        "browser/webkit-webdriver-not-found",
        "WebKitWebDriver was not found on this system.",
    ),
    (
        "browser/webkit-webdriver-unavailable",
        "WebKitWebDriver is currently unavailable.",
    ),
    (
        "browser/webkit-webdriver-session-timeout",
        "The WebKitWebDriver session timed out during startup.",
    ),
];

/// Parse the wrapper's deliberately small persistence contract. The returned
/// text is compiled into the app rather than copied from disk, so legacy
/// `reason` values and crafted paths can never cross into model instructions.
pub(super) fn browser_last_error_hint(raw: &str, now: u64) -> Option<(&'static str, &'static str)> {
    let state = serde_json::from_str::<serde_json::Value>(raw).ok()?;
    let code = state.get("code")?.as_str()?;
    let at = state.get("at")?.as_u64()?;
    if at == 0
        || at > now.saturating_add(BROWSER_LAST_ERROR_MAX_FUTURE_SKEW_SECS)
        || now.saturating_sub(at) > BROWSER_LAST_ERROR_TTL_SECS
    {
        return None;
    }
    BROWSER_LAST_ERROR_HINTS
        .iter()
        .copied()
        .find(|(candidate, _)| *candidate == code)
}

impl Pinvou3Bundle {
    pub fn paths() -> Self {
        Self {
            root: paths::bundle_root(),
            skills_dir: paths::bundle_skills_dir(),
            mcp_json: paths::bundle_mcp_json(),
            deny_sensitive_sh: paths::bundle_root().join("deny_sensitive_paths.sh"),
            deny_sensitive_ps1: paths::bundle_root().join("deny_sensitive_paths.ps1"),
            multiagent_depth_guard_sh: paths::bundle_root().join("multiagent_depth_guard.sh"),
            multiagent_depth_guard_ps1: paths::bundle_root().join("multiagent_depth_guard.ps1"),
            shell_env_sh: paths::bundle_root().join("shell_env.sh"),
        }
    }

    /// Pending-refresh latch file (round-32 review of PR #653 P2-3): an
    /// upgrade boot whose registration import failed still stamps VERSION (an
    /// upgrade must not rerun every start), so the recovery boot's
    /// `bundle_changed` is already false — the latch makes the recovery boot
    /// (registration complete, deferred moves complete) re-apply the
    /// connector gates: the moved stale flat caches are refreshed to the
    /// embedded bytes instead of serving pre-upgrade content forever
    /// (headless starts have no first-screen probe to correct the gates).
    /// Round-38 review of PR #653 P2: the latch is also written on any boot
    /// whose migration actually moves an enabled connector's cache, so the
    /// refresh obligation survives that boot — a gate rewrite failing after
    /// the move (e.g. a write-denied SKILL.md) must not strand the moved
    /// pre-upgrade bytes once the in-memory move report dies with the boot.
    /// The content does not matter (existence means latched); writing the
    /// version that triggered the upgrade merely aids diagnosis.
    fn skills_refresh_pending_file() -> std::path::PathBuf {
        paths::pinvou3_home().join("skills_refresh_pending")
    }

    fn skills_refresh_pending() -> bool {
        Self::skills_refresh_pending_file().is_file()
    }

    /// 比对 `bundle/VERSION` 与 [`BUNDLE_VERSION`]：相同跳过；
    /// 不同则覆写 bundle 内文件并更新 VERSION。**不动 user/ 和 settings.json**。
    ///
    /// 引擎侧 system prompt 走 `mod.rs` 的 `instructions_md()` 内嵌渲染
    /// （per-session locale / workspace / sudo 占位符在会话渲染层就地替换），
    /// 不再落盘 `bundle/instructions.md` 副本。
    pub fn ensure_extracted(&self) -> std::io::Result<()> {
        let marketplace = crate::features::marketplace::MarketplaceManager::new();
        self.ensure_extracted_with_marketplace(&marketplace, |manager| {
            manager.repair_installed_python_tools()
        })
    }

    pub(super) fn ensure_extracted_with_marketplace<S, F>(
        &self,
        marketplace: &crate::features::marketplace::MarketplaceManager<S>,
        repair_python_tools: F,
    ) -> std::io::Result<()>
    where
        S: crate::platform::credential_store::CredentialStore,
        F: FnOnce(
            &crate::features::marketplace::MarketplaceManager<S>,
        ) -> Result<Vec<String>, String>,
    {
        paths::ensure_dirs()?;
        let version_file = paths::bundle_version_file();
        // Hardened read — family rationale on `open_private_data_file_within`. Any
        // refusal (or absence) degrades to the empty string, so the bundle
        // re-extracts.
        let current =
            crate::platform::filesystem::read_private_data_file(&version_file).unwrap_or_default();
        let bundle_changed = current.trim() != BUNDLE_VERSION;

        // 已下线 skills 每次启动都清理(防御性):既有装机的残留目录若不清,
        // SkillRegistry 仍会从 disk 发现它们、重新触发对应协议 prompt。
        crate::platform::startup::mark("bundle_extract:cleanup_retired:start");
        self.cleanup_retired_skills()?;
        // 已从技能市场下架的预置技能(pua/女娲/头脑风暴):它们曾走 marketplace 装、带
        // `pinvou3-marketplace:` 标记,故按标记内容精确删,只跳过用户上传的同名目录。
        self.cleanup_removed_marketplace_skills()?;
        // Round-32 minor 6 (review #455): resolve import-crash residue BEFORE
        // any other cleanup walks bundles_root — a crashed import's landed dir
        // must be quarantined, not admitted live-by-absence with zero consent
        // (nor swept by a later cleanup). Best-effort: a failure is logged and
        // retried next boot.
        if let Err(e) = crate::features::marketplace::plugin_import::reconcile_import_journal() {
            log::warn!("[runtime-bundle] import-crash journal reconciliation failed: {e}");
        }
        // 已从工具市场下架的预置 MCP 工具也要清理运行态残留;否则旧 manifest 仍会被
        // MarketplaceManager 扫到,在 composer「已接入工具」里继续出现。
        self.cleanup_removed_marketplace_tools()?;
        crate::platform::startup::mark("bundle_extract:cleanup_retired:done");
        // PR #132 早期构建曾把 CLI 解包进 immutable bundle；统一在线安装后清掉该
        // app 自有旧目录，避免旧二进制掩盖按需安装与 hash 校验。
        let _ = std::fs::remove_dir_all(paths::bundle_root().join("connectors"));
        // Migrate plaintext MCP secrets before bundled manifests are rewritten. If migration
        // fails, keep the old files as a recoverable source instead of overwriting the only
        // remaining plaintext copy.
        crate::platform::startup::mark("bundle_extract:migrate_mcp_secrets:start");
        let mcp_secret_migration_ok = match marketplace.migrate_mcp_plaintext_secrets() {
            Ok(_) => true,
            Err(err) => {
                eprintln!("[pinvou3-app] MCP secret migration skipped: {err}");
                false
            }
        };
        crate::platform::startup::mark("bundle_extract:migrate_mcp_secrets:done");
        // Built-in skills and workflow resources are immutable bundle assets.
        crate::platform::startup::mark("bundle_extract:write_builtin_skills:start");
        self.write_builtin_skills()?;
        crate::platform::startup::mark("bundle_extract:write_builtin_skills:done");
        // 首启一次性导入旧布局安装态到 BundleStore（marketplace-unification §9）。
        // 位置：cleanups 之后（退役目录不导入）、技能迁移与 gates 之前（迁移按 import
        // 的登记反推归属；gates 会把 CLI companion 技能解包到新布局，见下）；manifest
        // 清单取自内嵌目录，不再依赖 write_mcp_servers 的落盘。必须在
        // `if !bundle_changed` 提前返回之前——bundle 版本不变的老用户首次跑到新版本时
        // 也要完成导入；`legacy_imported` 闸使后续启动成为读一次的廉价 no-op。
        // 登记本周期是否可信：false = 首启导入失败（完整镜像未落盘，闸未锁存）。
        // 依赖登记的技能布局迁移与自愈对账随其延后（见下方 gated 块），否则
        // 孤儿清扫会把已搬移但未登记的独立上传判成残旧删除。
        let legacy_registration_ok = Self::import_legacy_bundle_store();
        // Round-32 review of PR #653 P2-3: the failed-registration boot below
        // still stamps VERSION (the upgrade must not re-run every boot), so
        // the recovery boot's `bundle_changed` is already false. Latch a
        // pending connector-cache refresh: the recovery boot (registration
        // completed, deferred moves done) then re-applies the gates even
        // though nothing else changed — otherwise a moved flat cache keeps
        // serving pre-upgrade bytes in headless starts, where no first-screen
        // probe ever corrects the gates.
        let carried_refresh = Self::skills_refresh_pending();
        if bundle_changed
            && !legacy_registration_ok
            && let Err(e) = crate::platform::filesystem::write_private_data_file(
                &Self::skills_refresh_pending_file(),
                BUNDLE_VERSION.as_bytes(),
            )
        {
            log::warn!(
                "[runtime-bundle] 待刷新标记写入失败（恢复启动可能跳过连接器缓存刷新，下一次升级可重建）: {e}"
            );
        }
        let mut force_connector_refresh = bundle_changed || carried_refresh;
        // Boot seed for default-installed preset MCP tools (session-reader
        // etc.): installs only when no BundleStore record exists; placed
        // before write_mcp_servers' embedded-content check of installed
        // records so release and registration complete within the same boot.
        // Skipped for this cycle when the plaintext secret migration failed
        // (same gating as write_mcp_servers' relocation: install reruns the
        // migration internally and failure paths must not touch the old
        // layout); the next boot self-heals.
        if mcp_secret_migration_ok {
            marketplace.ensure_default_installed_mcp_tools();
        }
        // Boot-time replay of the builtin feature-switch state file from
        // prefs (the authoritative store): heals a crash window between the
        // prefs commit and the state write. Best-effort, failures only log.
        crate::features::marketplace::builtin::replay_feature_state_from_prefs();
        // 强制迁移自定义 MCP（不在内嵌目录）到新布局：bundle/mcp-servers/<id>/ →
        // bundles/<id>/mcp/。排在技能迁移之前（四轮评审 M-7）：迁完后 available_tools
        // 才能从新布局读到自定义 MCP manifest 的 companion_skills 声明，技能迁移的
        // companion 归属（条件认领）才有直接依据，不必只靠旧布局现算兜底。沿用原
        // write_mcp_servers 的门控：明文密钥迁移失败时不搬动旧目录（保留可救援副本），
        // 此时技能迁移回退旧布局现算映射（legacy_companion_owners），口径一致。幂等。
        if mcp_secret_migration_ok {
            match crate::features::marketplace::migrate_custom_mcp_layout() {
                Ok((moved, kept)) => {
                    if moved > 0 || kept > 0 {
                        log::info!("[runtime-bundle] 自定义 MCP 迁移: moved={moved} kept={kept}");
                    }
                }
                Err(e) => log::warn!("[runtime-bundle] 自定义 MCP 迁移失败: {e}"),
            }
        }
        // 扁平技能布局 → 按包聚合的一次性物理迁移（§9.1，刀十）与自愈对账：两者
        // 都依赖 legacy 登记完整（迁移按 import 的登记反推归属；自愈的孤儿清扫
        // 按「无登记记录」删目录），import 失败的本周期必须延后——搬移 + 清扫
        // 在未登记安装上运行 = 数据丢失（孤儿清扫删掉已搬移的独立上传；
        // round-31 review of PR #653）。迁移幂等、自愈每周期重跑，下个启动周期
        // import 重试成功后自然恢复。其余排序约束不变：迁移排在 gates 之前
        // （已连接 CLI 的存量用户首启时，若 gates 先把技能解包到新布局，迁移会撞
        // move_skill_dir 的 target.exists()，每次启动都留下 warn 与双份物理拷贝；
        // 先迁移则 gates 的防御性重写天然幂等）。单个目录失败保留旧位置（读路径
        // find_skill_dir 回退）。
        // One cross-feature call performs the whole reconciliation
        // (cyclic-reference ratchet: the trusted and deferred branches merged
        // into a single call site, the registration trust flag passed as a
        // parameter, the branching executed on the marketplace side). On a
        // cycle whose registration is untrusted: registration-dependent moves
        // and sweeps stay deferred (see the comment above), while retiring
        // "confirmed unmarked" cache dirs by name is registration-independent
        // — if a disconnected connector's stale flat cache stayed in place it
        // would keep entering sessions via the read-path fallback
        // (find_skill_dir) and session skill composition, its instructions
        // still reaching them (round-32 review of PR #653 P2-2). Marked and
        // classification-unreadable dirs are always preserved.
        let (migration, heal) =
            crate::features::marketplace::skill_marketplace::SkillMarketplaceManager::new()
                .reconcile_flat_skill_layout(
                    legacy_registration_ok,
                    Self::BUILTIN_RELEASED_SKILL_DIRS,
                );
        if legacy_registration_ok {
            crate::platform::startup::mark_with_detail(
                "rust",
                "bundle_extract:skills_migration:done",
                &format!(
                    "moved={} stale={} connector_caches={}",
                    migration.moved.len(),
                    migration.removed_stale.len(),
                    migration.moved_connector_caches.join(",")
                ),
            );
            // 自愈对账：认领错位归位/去重、孤儿副本、瘫记录、内置释放目录残旧收敛。
            // 名称无关（按归属证明判定，各发行版构建自动适配），排在布局迁移之后
            // （旧扁平目录已搬完）、gates 之前（CLI 静态所有目录不受影响）。
            crate::platform::startup::mark_with_detail(
                "rust",
                "bundle_extract:skills_self_heal:done",
                &format!(
                    "rehomed={} deduped={} orphan={} stale_records={} converged={}",
                    heal.rehomed.len(),
                    heal.deduped.len(),
                    heal.removed_orphan_dirs.len(),
                    heal.removed_stale_records.len(),
                    heal.converged_builtin_dirs.len()
                ),
            );
        } else {
            crate::platform::startup::mark("bundle_extract:skills_migration:deferred");
            crate::platform::startup::mark_with_detail(
                "rust",
                "bundle_extract:skills_migration:retired_unmarked_cache",
                &format!("stale={}", migration.removed_stale.len()),
            );
        }
        // round-37 review of PR #653 P2: the pending-refresh latch above is
        // consumed on registration success alone, but the deferred
        // companion-cache moves can still fail on the consuming boot (e.g. a
        // temporarily read-only legacy skills dir on Unix). That boot takes
        // the gates' hidden branch — the package is not yet materialized, so
        // no embedded content lands — and the boot that finally moves the
        // stale flat cache into the package finds it fully materialized
        // (`cli_connector_skills_materialized`), with the version already
        // current and no pending latch: the gates are skipped and headless
        // sessions keep serving the moved pre-upgrade bytes forever. The
        // migration therefore reports which enabled connectors' caches it
        // actually moved this boot (unmarked companions move only while
        // their connector is visible — a disconnected cache is retired, a
        // marked upload is not a connector cache), and any such boot forces
        // the gates exactly like the carried latch does. Round-38 review of
        // PR #653 P2: the forcing is re-latched durably at move time — the
        // report lives only for this boot, so a gate rewrite failing after
        // the move (e.g. a write-denied SKILL.md under the moved cache)
        // would otherwise strand the moved pre-upgrade bytes: the next
        // healthy start has no new move, no version change and no pending
        // latch, yet the moved cache counts as fully materialized
        // (`cli_connector_skills_materialized`) and skips the gates.
        let moved_connector_cache = !migration.moved_connector_caches.is_empty();
        if moved_connector_cache
            && let Err(e) = crate::platform::filesystem::write_private_data_file(
                &Self::skills_refresh_pending_file(),
                BUNDLE_VERSION.as_bytes(),
            )
        {
            log::warn!(
                "[runtime-bundle] 待刷新标记写入失败（迁移启动的连接器缓存刷新无法跨启动延续，下一次移动或升级可重建）: {e}"
            );
        }
        force_connector_refresh = force_connector_refresh || moved_connector_cache;
        // 飞书 / 企微 / 钉钉鉴权 CLI 不得阻塞 Tauri setup。启动阶段只沿用上次落盘的完整
        // 技能目录作为缓存；React 首屏提交后调用 refresh_connector_auth_gates 并行
        // 实时探测，再按真实状态修正目录。bundle 升级时仅刷新当前可见的缓存目录。
        crate::platform::startup::mark("bundle_extract:apply_skill_gates:start");
        let feishu_show = self.cached_feishu_skills_visible();
        crate::platform::startup::mark_with_detail(
            "rust",
            "bundle_extract:feishu_cached_gate",
            &format!("show={feishu_show}"),
        );
        if force_connector_refresh || !feishu_show {
            self.apply_feishu_skills(feishu_show)?;
        }
        let wecom_show = self.cached_wecom_skills_visible();
        crate::platform::startup::mark_with_detail(
            "rust",
            "bundle_extract:wecom_cached_gate",
            &format!("show={wecom_show}"),
        );
        if force_connector_refresh || !wecom_show {
            self.apply_wecom_skills(wecom_show)?;
        }
        let dingtalk_show = self.cached_dingtalk_skills_visible();
        crate::platform::startup::mark_with_detail(
            "rust",
            "bundle_extract:dingtalk_cached_gate",
            &format!("show={dingtalk_show}"),
        );
        if force_connector_refresh || !dingtalk_show {
            self.apply_dingtalk_skills(dingtalk_show)?;
        }
        let tmeet_show = self.cached_tmeet_skills_visible();
        crate::platform::startup::mark_with_detail(
            "rust",
            "bundle_extract:tmeet_cached_gate",
            &format!("show={tmeet_show}"),
        );
        if force_connector_refresh || !tmeet_show {
            self.apply_tmeet_skills(tmeet_show)?;
        }
        crate::platform::startup::mark("bundle_extract:apply_skill_gates:done");
        // Pending-refresh latch consumption (round-32 review of PR #653
        // P2-3): the gates have already been forced this boot (a gate error
        // aborts the boot before reaching this point); the latch is cleared
        // only on the boot where registration recovered — if registration
        // still fails it is kept for the next startup cycle (unfinished
        // moves keep getting the refresh re-applied next cycle). round-37
        // review P2: moves that still fail after registration recovers are
        // backstopped by `moved_connector_cache`, which re-applies the gates
        // on the boot where the move actually completes. round-38 review P2:
        // the cleared obligation is "the gates ran and applied the embedded
        // content on a registration-trusted cycle", so the condition keys on
        // `force_connector_refresh` (any refresh signal this boot — carried
        // latch, actual version change, or a completed move), not on the
        // carried latch alone: a move-latched boot that succeeds discharges
        // its own obligation in the same cycle.
        if legacy_registration_ok && force_connector_refresh {
            let _ = std::fs::remove_file(Self::skills_refresh_pending_file());
        }

        // MCP server scripts are immutable as well, but wait for secret migration to avoid
        // deleting legacy plaintext before it has been copied into the credential store.
        crate::platform::startup::mark("bundle_extract:write_mcp_servers:start");
        self.write_mcp_servers(mcp_secret_migration_ok)?;
        // Reconcile → Python repair → builtin upsert, in that order; see
        // `run_mcp_startup_maintenance` for why the order is load-bearing.
        // Coverage boundary: tests pin the order and the corrupt-file gate
        // *inside* `run_mcp_startup_maintenance`
        // (`startup_maintenance_restores_missing_entry_before_python_repair`,
        // `startup_maintenance_preserves_corrupt_mcp_json_bytes`); this call
        // site itself is driven end to end by
        // `ensure_extracted_preserves_corrupt_mcp_json_bytes`, which runs the
        // real boot chain including the retired-tool cleanup that precedes it.
        self.run_mcp_startup_maintenance(marketplace, repair_python_tools)?;
        crate::platform::startup::mark("bundle_extract:write_mcp_servers:done");

        if !bundle_changed {
            return Ok(());
        }
        std::fs::create_dir_all(&self.root)?;
        std::fs::create_dir_all(&self.skills_dir)?;
        // PINVOU 自有 hooks：写入 + 加可执行位。加固写族文档见
        // `open_private_data_file_within`；write 的 0600 创建模式随后被下方 0o755
        // 循环补回可执行位。
        crate::platform::filesystem::write_private_data_file(
            &self.deny_sensitive_sh,
            DENY_SENSITIVE_PATHS_SH.as_bytes(),
        )?;
        crate::platform::filesystem::write_private_data_file(
            &self.deny_sensitive_ps1,
            DENY_SENSITIVE_PATHS_PS1.as_bytes(),
        )?;
        crate::platform::filesystem::write_private_data_file(
            &self.multiagent_depth_guard_sh,
            MULTIAGENT_DEPTH_GUARD_SH.as_bytes(),
        )?;
        crate::platform::filesystem::write_private_data_file(
            &self.multiagent_depth_guard_ps1,
            MULTIAGENT_DEPTH_GUARD_PS1.as_bytes(),
        )?;
        crate::platform::filesystem::write_private_data_file(
            &self.shell_env_sh,
            SHELL_ENV_SH.as_bytes(),
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for script in [
                &self.deny_sensitive_sh,
                &self.multiagent_depth_guard_sh,
                &self.shell_env_sh,
            ] {
                let mut perm = std::fs::metadata(script)?.permissions();
                perm.set_mode(0o755);
                std::fs::set_permissions(script, perm)?;
            }
        }
        crate::platform::filesystem::write_private_data_file(
            &version_file,
            BUNDLE_VERSION.as_bytes(),
        )?;
        eprintln!(
            "[pinvou3-app] bundle extracted to {} (version {})",
            self.root.display(),
            BUNDLE_VERSION
        );
        Ok(())
    }

    /// MCP startup maintenance, in a fixed order: reconcile the marketplace
    /// registry into mcp.json first (the managed-runtime patch fails while an
    /// entry is missing entirely, so restoring missing/dead entries first lets
    /// one startup converge to the managed form), then the Python repair
    /// (upgrades a restored entry to the managed-runtime form before any engine
    /// reads mcp.json), then the builtin-server upsert. Engine-owned keys
    /// (pinvou3/pinvou/browser — see `ENGINE_OWNED_MCP_SERVER_KEYS`) are skipped
    /// by the reconcile, and `ensure_builtin_mcp_servers` re-asserts them
    /// afterwards; note it also runs `refresh_mcp_python_commands`, which may
    /// rewrite the python command of any stale entry — a complementary self-heal
    /// outside the key-set footprint.
    ///
    /// A corrupt mcp.json is preserved for the whole boot: the reconcile backs
    /// it up and returns early, and the builtin upsert below is skipped (its
    /// repair loader would reset the file to a builtin-only skeleton). Sessions
    /// degrade to an empty MCP pool rather than fail, and the recovery path is
    /// the backup plus the timeline note. Pinned end to end by
    /// `startup_maintenance_preserves_corrupt_mcp_json_bytes`.
    ///
    /// The ordering and the reconcile call itself are load-bearing and pinned by
    /// `startup_maintenance_restores_missing_entry_before_python_repair`:
    /// deleting the reconcile call, or moving it after the repair, fails that
    /// test. Reconcile actions go through the startup timeline, keeping their
    /// outcomes visible independent of the rotating app log. Reconcile failures
    /// never block startup; the repair closure's integrity result and the
    /// builtin upsert's structural errors propagate to the caller, which treats
    /// them like any other extraction failure.
    pub(super) fn run_mcp_startup_maintenance<S, F>(
        &self,
        marketplace: &crate::features::marketplace::MarketplaceManager<S>,
        repair_python_tools: F,
    ) -> std::io::Result<Vec<String>>
    where
        S: crate::platform::credential_store::CredentialStore,
        F: FnOnce(
            &crate::features::marketplace::MarketplaceManager<S>,
        ) -> Result<Vec<String>, String>,
    {
        let reconcile_actions = match marketplace.reconcile_installed_mcp_entries() {
            Ok(actions) => actions,
            Err(error) => {
                log::warn!("[pinvou3-app] mcp.json reconcile failed (non-blocking): {error}");
                crate::platform::startup::mark_with_detail("rust", "mcp_reconcile:failed", &error);
                Vec::new()
            }
        };
        for action in &reconcile_actions {
            log::info!("[pinvou3-app] mcp.json reconcile: {action}");
            crate::platform::startup::mark_with_detail("rust", "mcp_reconcile", action);
        }
        // Existing Python MCP entries may still launch server.py directly without the managed
        // dependency environment. Repair or atomically downgrade them before any engine reads
        // mcp.json, leaving a stable install target for the UI to retry.
        let repair_errors = repair_python_tools(marketplace).map_err(std::io::Error::other)?;
        for error in repair_errors {
            // The packaged Windows GUI has no stderr; the log is the only way users see downgrade/retry outcomes.
            log::warn!("[pinvou3-app] {error}");
        }
        // mcp.json merge:每次启动 upsert 内置 pinvou server,保留 marketplace 条目。
        // 不受 VERSION gate 限制——marketplace 安装可能在任何时候发生。启动自愈(刷新
        // 陈旧的本地 python server command)也在同一次调用里完成,两者共享一次读盘
        // +parse;必须在引擎 spawn 前跑(引擎从 mcp.json 拉起 server)。
        // 损坏文件例外:reconcile 刚刚备份过的坏文件绝不能在这里被 repair loader
        // 重置成 builtin-only 骨架——那会毁掉备份刚保护下来的自定义条目。跳过本次
        // upsert(引擎对解析失败降级为空 MCP 池,会话不受阻),恢复路径 = 备份 +
        // timeline 提示。检测独立于 reconcile 的返回值:即使 reconcile 因其它原因
        // 提前失败,这条防线依然挡住对坏文件的重写。
        if crate::features::marketplace::mcp_json_unparseable() {
            let note = "mcp.json is unparseable; builtin MCP upsert skipped this boot to \
                        preserve the backed-up original — fix or delete the file to restore \
                        MCP servers";
            log::warn!("[pinvou3-app] {note}");
            crate::platform::startup::mark_with_detail("rust", "mcp_builtin_skip", note);
        } else {
            // 跨进程锁在 ensure_builtin_mcp_servers 内部取得(写方自带锁,#521)。
            self.ensure_builtin_mcp_servers()?;
        }
        Ok(reconcile_actions)
    }

    /// 清理已下线内置 skills 的残留目录(被 ensure_extracted 在 VERSION check 前
    /// 调用,每次启动都跑):
    /// - legacy-ppt-workflow:0.5 下线(workflow 功能转"开发中")
    /// - pinvou-review-plan / pinvou-review-final:0.7 下线(EXIT GATE 评审被推翻)
    ///
    /// 技能市场([`super::skill_marketplace`])装的技能带 `.installed-from` 标记、
    /// 落在同一 `bundle/skills/` 目录。清理时显式跳过带标记的目录——这是保护契约,
    /// 任何未来对 `skills_dir` 的全量重写也必须遵守,否则会误删用户装的技能。
    fn cleanup_retired_skills(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.skills_dir)?;
        for retired in [
            "legacy-ppt-workflow",
            "pinvou-review-plan",
            "pinvou-review-final",
        ] {
            let dir = self.skills_dir.join(retired);
            if dir.join(INSTALLED_FROM_MARKER).is_file() {
                continue; // marketplace 技能占用了该名,保护不删
            }
            let _ = std::fs::remove_dir_all(dir);
        }
        Ok(())
    }

    /// 清理已从技能市场移除的预置技能残留(dir 名 → 原市场 id)。
    ///
    /// 与 [`Self::cleanup_retired_skills`] 相反:这些**曾是** marketplace 技能、装时写了
    /// `pinvou3-marketplace:<id>` 标记,所以不能沿用"带标记即跳过"的保护——否则永远删不掉。
    /// 改为**按标记内容精确匹配**:只删标记恰为本技能市场安装(或无标记的裸残留),
    /// 显式跳过 `upload:` 开头的用户上传目录,避免误删用户自己传的同名技能。
    pub(super) fn cleanup_removed_marketplace_skills(&self) -> std::io::Result<()> {
        for (dir_name, market_id) in [
            ("pua", "pua"),
            ("huashu-nuwa", "nuwa"),
            ("brainstorming", "brainstorming"),
        ] {
            let dir = self.skills_dir.join(dir_name);
            if !dir.exists() {
                continue;
            }
            // Hardened read — family rationale on `open_private_data_file_within`.
            // 数据保底：只有"标记确实不存在"（裸残留）或"读到内容且恰为空/本市场
            // id"才允许删除；其余任何读 refusal（symlink 不穿透、FIFO/设备、超
            // cap、非 UTF-8、权限）一律保留目录——main 的 read_to_string 会穿透
            // symlink 读到 upload: 内容并据此保护，硬化读把这一类变成 Err，若
            // fail-open 成空标记会把用户内容连同目录一起删掉。
            let marker = match crate::platform::filesystem::read_private_data_file(
                &dir.join(INSTALLED_FROM_MARKER),
            ) {
                Ok(content) => content,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(error) => {
                    log::warn!(
                        "[pinvou3-app] marketplace skill cleanup preserved '{}' (unreadable {INSTALLED_FROM_MARKER}: {error})",
                        dir.display()
                    );
                    continue;
                }
            };
            let marker = marker.trim();
            if marker.starts_with("upload:") {
                continue; // 用户上传的同名技能,保护不删
            }
            if marker.is_empty() || marker == format!("pinvou3-marketplace:{market_id}") {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        Ok(())
    }

    /// 清理已从工具市场移除的预置 MCP 工具残留。
    ///
    /// 不能删除所有未知目录:未来/本地可能有自定义 MCP 工具。这里只精确处理曾经内置、
    /// 现在源码资源已经移除的 marketplace 工具。
    pub(super) fn cleanup_removed_marketplace_tools(&self) -> std::io::Result<()> {
        let tool_id = "data_analysis";
        // 退役 id 保护：`bundles/` 已是用户上传落盘区，用户可能上传过
        // 同名包——其 Upload 记录存在时跳过整段清理（不删登记、不删 mcp.json），
        // 只清理确定无主的内嵌退役残留。
        // Fail-closed like the uninstall path's `source_may_be_upload`: an
        // unreadable store means "may be an upload" → skip the cleanup
        // entirely (its last step deletes `bundles/<id>` wholesale).
        if Self::user_upload_record_exists(tool_id) {
            return Ok(());
        }
        // The id's import lock (the
        // same lock the import path serializes its landing under) is
        // held from here down — the top probe above is pre-lock and
        // advisory only; the LOAD-BEARING piece is the under-lock
        // re-check below (the earlier, narrower lock covered only the final
        // re-probe + delete pair, so an Upload import completing
        // between the top probe and the uninstall still got its
        // just-landed pack recycled wholesale by that uninstall).
        // Landing lease over the whole sweep, before the import mutex:
        // a same-id import landing in another process must not be
        // uninstalled mid-landing; failure defers fail-closed.
        let defer = |detail: &str| {
            crate::platform::startup::mark_with_detail(
                "rust",
                "retired_tool_cleanup:deferred",
                detail,
            );
        };
        let mut landing_lease =
            match crate::features::marketplace::plugin_import::open_landing_lease(tool_id) {
                Ok(lease) => lease,
                Err(error) => {
                    log::warn!(
                        "[cleanup] retired tool '{tool_id}': the landing lease is \
                     unavailable, deferring the residue sweep to the next startup: {error}"
                    );
                    defer("landing lease unavailable");
                    return Ok(());
                }
            };
        let _landing_lease_guard = match landing_lease.try_write() {
            Ok(guard) => guard,
            // Both refusals defer fail-closed, each with its own wording.
            Err(error) => {
                let contended = error.kind() == std::io::ErrorKind::WouldBlock;
                if contended {
                    log::warn!(
                        "[cleanup] retired tool '{tool_id}': an import for the same id \
                         holds the landing lease; deferring the residue sweep to the next \
                         startup"
                    );
                } else {
                    log::warn!(
                        "[cleanup] retired tool '{tool_id}': the landing lease is \
                         un-lockable, deferring the residue sweep to the next startup: {error}"
                    );
                }
                defer(if contended {
                    "landing lease contended"
                } else {
                    "landing lease un-lockable"
                });
                return Ok(());
            }
        };
        let import_lock = crate::features::marketplace::plugin_import::import_lock_for(tool_id);
        let _import_guard = import_lock.lock().unwrap_or_else(|p| p.into_inner());
        // 锁序（round-52 review M2）：下面的 remove_dir_all 动的是
        // bundles/<id>，与市场写者同持跨进程市场写锁（import_lock →
        // 市场锁，与导入临界区同序）。acquire 阻塞等锁，取不到即真错误，
        // 按错误传播交由启动提取失败重试。
        let _market_write_lock =
            crate::features::marketplace::plugin_import::MarketplaceWriteLock::acquire()
                .map_err(|e| std::io::Error::other(format!("retired-tool cleanup lock: {e}")))?;
        // The pre-lock probe above may have read a no-record store
        // while an import for the same id was mid-landing (it had not
        // committed when the probe ran, and holds this very lock
        // until it does). Re-check under the lock before any
        // destructive step, same defer-with-retry contract as the
        // deletion-point arm below.
        if Self::user_upload_record_exists(tool_id) {
            log::warn!(
                "[cleanup] retired tool '{tool_id}': an Upload record for the same id is \
                 present under the import lock; keeping bundles/<id> and deferring the \
                 residue sweep to the next startup"
            );
            defer("upload-record present under import lock");
            return Ok(());
        }
        // 廉价残留探测:所有清理面都干净时直接返回——uninstall 会无条件重写
        // installed.json / mcp.json(manifest 声明 secret_targets 时还会清
        // 系统 keyring),不值得每次启动都实例化 MarketplaceManager 跑一遍。
        // 探测只读私有布局文件,不实例化管理器;BundleStore 记录的读取开销
        // 与探测同量级,保护判定前置不亏。
        if !Self::marketplace_tool_residue_present(tool_id) {
            return Ok(());
        }
        // Log, don't swallow, an uninstall failure (every boot would
        // silently recur); `uninstall_leased` — the lease is held above.
        let uninstall_error = crate::features::marketplace::MarketplaceManager::new()
            .uninstall_leased(tool_id)
            .err();
        // Strip only when the uninstall did NOT fail (pinned by
        // cleanup_keeps_consent_rows_when_uninstall_rolls_back): a
        // rollback leaves the rows as current consent. Persist
        // failures are logged (best-effort); removal is exact (the
        // normalized fallback could re-own a foreign pack's rows).
        if uninstall_error.is_none() {
            // A same-id import registers deny-first rows BEFORE landing
            // (the pre-land gate); a vacuous uninstall would strip them
            // as "residue". Defer while the landing mark is present —
            // covering the deletion legs below too. Pinned by
            // cleanup_defers_consent_strip_while_a_same_id_import_is_mid_landing.
            if crate::features::marketplace::plugin_import::landing_in_progress(tool_id) {
                log::warn!(
                    "[cleanup] retired tool '{tool_id}': an import for the same id is mid-landing; deferring the rest of the cleanup to the next startup"
                );
                defer("import landing mark present");
                return Ok(());
            } else if let Err(e) =
                crate::features::marketplace::scope::remove_bundle_from_disabled_scopes_exact(
                    tool_id,
                )
            {
                log::warn!(
                    "[runtime-bundle] persisting the post-retirement switch/visibility cleanup for {tool_id} failed (a stale entry would resurrect the retired tool in the scope): {e}"
                );
            }
        }
        if let Some(error) = uninstall_error {
            // 回滚说明工具仍登记在册:目录删除随之跳过,不销毁在册工具的
            // 包目录;登记与目录都是残留探测面,下次启动会重试整套清理。
            // 打包版 Windows GUI 无 stderr:timeline 是用户能看到这条
            // 推迟的唯一渠道(与 reconcile 失败的上报同一范式)。
            log::warn!(
                "[cleanup] retired tool '{tool_id}' uninstall deferred: {error}; \
                 retrying on the next startup"
            );
            defer(&error);
            return Ok(());
        }

        let _ = std::fs::remove_dir_all(paths::bundle_mcp_servers_dir().join(tool_id));
        // 按包聚合新布局的退役残留：`migrate_custom_mcp_layout` 会先把旧目录
        // 搬进 bundles/<id>/mcp/，而 uninstall 的 can_redeliver=false 规则
        // （非内嵌 id 不可重释放）保留包目录——不删则 manifest 存活、退役
        // 工具以「自定义 MCP 卡」复活（G8a）。Upload 保护已在上方判定。
        // The top probe is checked ONCE, but
        // a same-id Upload import can land in the window (the uninstall
        // above is not instantaneous) — deleting wholesale at this
        // point would destroy the user's unique uploaded copy, the
        // exact loss the guard exists to prevent. Re-probe AT the
        // deletion point, fail-closed on an unreadable store (same
        // `source_may_be_upload` direction as the top probe): keep
        // `bundles/<id>` and defer the residue sweep to the next
        // startup, the same defer-with-retry contract as the
        // uninstall-deferred arm above.
        // The re-probe alone was check-then-act, and holding the
        // import lock only here left the uninstall itself outside —
        // an Upload import completing before this point still lost
        // its just-landed pack to the uninstall above. The lock is
        // now held from the decision top; this re-probe + defer arm
        // stays as defense-in-depth for any path that ever reaches
        // the delete without the full-span lock.
        if Self::user_upload_record_exists(tool_id) {
            log::warn!(
                "[cleanup] retired tool '{tool_id}': an Upload record for the same id \
                 appeared during cleanup; keeping bundles/<id> and deferring the \
                 residue sweep to the next startup"
            );
            defer("upload-record appeared mid-cleanup");
            return Ok(());
        }
        let _ = std::fs::remove_dir_all(paths::bundles_root().join(tool_id));
        Ok(())
    }

    /// Upload-record probe (shared verdict for the retired-id protection,
    /// round-30 m5): an Upload record exists → true; the store is unreadable
    /// → true (fail-closed, same direction as the uninstall path's
    /// `source_may_be_upload`: when it cannot be read, treat it as a possible
    /// upload).
    fn user_upload_record_exists(tool_id: &str) -> bool {
        crate::features::marketplace::store::BundleStore::new()
            .records()
            .map(|records| {
                records.iter().any(|r| {
                    r.id == tool_id
                        && matches!(
                            r.source,
                            crate::features::marketplace::store::BundleSource::Upload(_)
                        )
                })
            })
            .unwrap_or(true)
    }

    /// 探测已下架 marketplace 工具是否还有任何残留清理面:安装目录、installed.json、
    /// 禁用/隐藏列表落盘、mcp.json server 条目。全干净 → false(调用方据此跳过
    /// MarketplaceManager 实例化 + uninstall)。installed.json 与禁用集落盘是
    /// marketplace 模块的私有布局,这里按其落盘路径直读做 contains 级探测——宁可
    /// 误报(多跑一次幂等清理)也不漏报(残留永驻)。
    fn marketplace_tool_residue_present(tool_id: &str) -> bool {
        if paths::bundle_mcp_servers_dir().join(tool_id).exists() {
            return true;
        }
        // 新布局包目录（含迁移搬入的 bundles/<id>/mcp/）也是残留面——否则只剩
        // 它时探测漏报，退役工具的 manifest 会以自定义 MCP 卡复活。
        if paths::bundles_root().join(tool_id).exists() {
            return true;
        }
        let home = paths::pinvou3_home();
        // installed.json = ~/.pinvou3/marketplace/installed.json(镜像 MarketplaceManager
        // 私有 installed_file 布局)。禁用/隐藏残留的落盘真相源是 scope 收敛后的单一
        // disabled_bundles.json(plain + 所有 scope 的 disabled/hidden 集,镜像
        // marketplace::scope 私有布局);漏掉它会把「仅禁用/隐藏集有残留」的退役工具
        // 误判干净、跳过清理,陈旧条目继续误隐藏未来同名重装(#522)。旧布局
        // disabled_connectors.json 不探测:首个 scope 读路径「读到即迁移」把其内容
        // 并进统一文件,此后它只剩死数据(uninstall 与 scope 写方都不再碰它),探测
        // 死数据只会对已迁移用户产生永不收敛的误报;同样的残留最晚由统一文件面在
        // 下一次启动收敛。
        for probe in ["marketplace/installed.json", "disabled_bundles.json"] {
            let path = home.join(probe);
            if !path.exists() {
                continue; // 文件不存在 = 该清理面本就干净,不算误报
            }
            // Hardened read — family rationale on `open_private_data_file_within`.
            // A rejected read errs toward "residue present", the
            // conservative direction.
            match crate::platform::filesystem::read_private_data_file(&path) {
                Ok(content) => {
                    if content.contains(tool_id) {
                        return true;
                    }
                }
                // 文件存在但读失败(权限/损坏):保守视为有残留——宁可误报(多跑
                // 一次幂等清理)也不漏报(残留永驻)。
                Err(_) => return true,
            }
        }
        // mcp.json 按结构探测:server key 存在即残留;坏 json 保守视为有残留——
        // uninstall 会在写入器处拒绝并整体回滚,清理推迟到文件修复后的下次启动。
        // Hardened read — family rationale on `open_private_data_file_within` — so
        // this probe shares the two probes' convention above and a future
        // edit cannot change only one of them.
        if !paths::mcp_config_path().is_file() {
            return false;
        }
        match crate::platform::filesystem::read_private_data_file(&paths::mcp_config_path())
            .ok()
            .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
        {
            Some(mcp) => mcp
                .get("servers")
                .and_then(|servers| servers.get(tool_id))
                .is_some(),
            None => true,
        }
    }

    /// 当前构建内嵌释放到 `bundle/skills/` 的内置技能目录集合——与
    /// [`Self::write_builtin_skills`] 的释放面保持一致。自愈对账
    /// （`self_heal_skills` 第 4 步）以此为「本构建内嵌什么」的判定基准：
    /// 不在集内且无归属证明的目录判残旧收敛；其它发行版构建内嵌更多技能
    /// 时扩充本常量即可，天然保留。
    /// Binding tests (same pattern as `wecom_skill_dirs_match_embedded_resources`):
    /// `builtin_released_skill_dirs_match_embedded_resources` and
    /// `write_builtin_skills_releases_exactly_the_listed_dirs` — a builtin
    /// skill added to `write_builtin_skills` without extending this constant
    /// would be written and self-heal-deleted in the same run.
    pub(crate) const BUILTIN_RELEASED_SKILL_DIRS: &[&str] = &["visual-design"];

    /// 解包内嵌的内置 skills 到 pinvou3 单一来源 `bundle/skills`。v0.9 clean re-fork
    /// 后 catalogue 与 `load_skill` 都只扫描此目录，不再写 `~/.agents/skills`。
    /// 每次启动防御性写出(immutable 内置资源);内容一致则跳过写——这些资源不进
    /// BUNDLE_VERSION 的 hash,升级改内容但 VERSION 不变时靠逐文件比对兜住。
    /// 当前:视觉设计。
    pub(super) fn write_builtin_skills(&self) -> std::io::Result<()> {
        let dir = self.skills_dir.join("visual-design");
        self.write_if_changed(&dir.join("SKILL.md"), VISUAL_DESIGN_SKILL_MD)?;
        Ok(())
    }

    /// 连接器包技能目录 `bundles/<id>/skills/`：各连接器门控解包/删除的落点（见 [`Self::apply_connector_skills`]）。
    fn connector_package_skills_dir(id: &str) -> std::path::PathBuf {
        paths::bundles_root().join(id).join("skills")
    }

    /// CLI 连接器技能门的共享实现：`show` 为真时把内嵌技能目录解包到
    /// `bundles/<id>/skills/`；否则移除技能目录 + NOTICE。幂等（目录本就不存在
    /// 时移除不算错误）。可见性 = 目录是否存在；引擎在下次 system-prompt
    /// 刷新时重扫。
    ///
    /// 四个 `apply_*_skills` 包装器原是近似重复（差异仅在内嵌目录、目录表和
    /// NOTICE 文件名），已折叠为这个表驱动助手。wecom 的包装器额外把
    /// legacy 0.1.9 目录清理内联保留在本助手之外。
    fn apply_connector_skills(
        connector_id: &str,
        embedded_dir: &Dir<'_>,
        skill_dirs: &[&str],
        notice_file: &str,
        show: bool,
    ) -> std::io::Result<()> {
        let target = Self::connector_package_skills_dir(connector_id);
        if show {
            Self::extract_dir(embedded_dir, &target)?;
        } else {
            for d in skill_dirs {
                let _ = std::fs::remove_dir_all(target.join(d));
            }
            let _ = std::fs::remove_file(target.join(notice_file));
        }
        Ok(())
    }

    /// 启动缓存的公共判定:启动缓存状态 + 连接器技能目录**全部完整落盘**才判
    /// visible,避免上次异常中断留下半套目录却被 SkillRegistry 当成已连接。
    /// 实时真相在首屏后的 CLI 探测中刷新。
    fn cached_connector_skills_visible(
        &self,
        connector_id: &str,
        state_fn: impl Fn() -> bool,
    ) -> bool {
        state_fn()
            // Shares the consent gate's exact-name bar so the cache and the
            // gate cannot diverge on case-variant states.
            && crate::features::marketplace::bundle::cli_connector_skills_materialized(connector_id)
    }

    /// 飞书域技能门控:`show` → 解包 9 个 lark 技能到包目录;否则**删掉**它们(+ NOTICE.md)。
    /// `LARK_SKILLS_DIR` 的根对应包内 `skills/`,内含 `lark-<域>/SKILL.md` + `references/`,
    /// 直接铺到目标——引擎 `SkillRegistry` 扫该目录的每个含 `SKILL.md` 的子目录。
    /// (顶层散落的 NOTICE.md 不含 SKILL.md,会被注册表忽略。)
    pub fn apply_feishu_skills(&self, show: bool) -> std::io::Result<()> {
        Self::apply_connector_skills(
            "feishu",
            &LARK_SKILLS_DIR,
            &LARK_SKILL_DIRS,
            &FEISHU_SKILLS_NOTICE,
            show,
        )
    }
    /// 启动缓存只在 9 个飞书域技能全部完整落盘时判 visible，避免上次异常中断留下
    /// 半套目录却被 SkillRegistry 当成已连接。实时真相在首屏后的 CLI 探测中刷新。
    pub(super) fn cached_feishu_skills_visible(&self) -> bool {
        self.cached_connector_skills_visible(
            "feishu",
            crate::platform::connector_state::feishu_skills_visible,
        )
    }

    /// 企微域技能门控:`show` → 解包 15 个 wecomcli 技能到包目录;否则**删掉**它们。
    /// 幂等。与飞书门控正交(各自的连接 / 停用状态独立)。
    /// 注:`WECOM_SKILLS_DIR` 根 = `wecom-skills/`,内含 `wecomcli-<域>/SKILL.md`;
    /// 直接铺到 `bundles/wecom/skills/`,引擎 `SkillRegistry` 扫每个含 `SKILL.md` 的子目录。
    /// 出处声明用 `NOTICE-wecom.md`(避开飞书的 `NOTICE.md`,两者解包到同一 skills_dir
    /// 不会互相覆盖)。
    pub fn apply_wecom_skills(&self, show: bool) -> std::io::Result<()> {
        // The 0.1.9-era old dirs (before the services were renamed) are
        // cleaned under the old flat layout regardless of visibility, so no
        // residual skill keeps teaching dead commands (`msg`/`schedule`).
        // Only cache dirs "confirmed without an `.installed-from` marker" are
        // cleaned (round-32 review of PR #653 P2-1): a marked dir is
        // registered content (an independent upload) and an unreadable marker
        // means classification unavailable — both are left to the layout
        // migration (the move after registration recovers preserves their
        // content). On cycles whose registration import failed the migration
        // is deferred; unconditional by-name cleanup would delete the uploads
        // deferred at their old location, and recovery could not bring them
        // back.
        for d in WECOM_LEGACY_SKILL_DIRS {
            let dir = self.skills_dir.join(d);
            if !crate::features::marketplace::skill_marketplace::flat_cache_retirement_confirmed(
                &dir,
            ) {
                continue;
            }
            let _ = std::fs::remove_dir_all(dir);
        }
        Self::apply_connector_skills(
            "wecom",
            &WECOM_SKILLS_DIR,
            &WECOM_SKILL_DIRS,
            &WECOM_SKILLS_NOTICE,
            show,
        )
    }
    /// 同 [`cached_feishu_skills_visible`]，以完整的企微技能目录作为启动缓存。
    pub(super) fn cached_wecom_skills_visible(&self) -> bool {
        self.cached_connector_skills_visible(
            "wecom",
            crate::platform::connector_state::wecom_skills_visible,
        )
    }

    /// 钉钉 mono skill 门控:`show` → 解包 `dws` 到包目录;否则删除。
    /// 出处声明用 `NOTICE-dingtalk.md`,避免覆盖飞书 / 企微的 NOTICE。
    pub fn apply_dingtalk_skills(&self, show: bool) -> std::io::Result<()> {
        Self::apply_connector_skills(
            "dingtalk",
            &DINGTALK_SKILLS_DIR,
            &DINGTALK_SKILL_DIRS,
            &DINGTALK_SKILLS_NOTICE,
            show,
        )
    }
    /// 同 [`cached_feishu_skills_visible`]，以完整的钉钉技能目录作为启动缓存。
    pub(super) fn cached_dingtalk_skills_visible(&self) -> bool {
        self.cached_connector_skills_visible(
            "dingtalk",
            crate::platform::connector_state::dingtalk_skills_visible,
        )
    }

    /// 腾讯会议 mono skill 门控:`show` → 解包 `tmeet-skill` 到包目录;否则删除。
    /// 出处声明用 `NOTICE-tmeet.md`,避免覆盖其他 CLI 连接器 NOTICE。
    pub fn apply_tmeet_skills(&self, show: bool) -> std::io::Result<()> {
        Self::apply_connector_skills(
            "tmeet",
            &TMEET_SKILLS_DIR,
            &TMEET_SKILL_DIRS,
            &TMEET_SKILLS_NOTICE,
            show,
        )
    }
    /// 同 [`cached_feishu_skills_visible`]，以完整的腾讯会议技能目录作为启动缓存。
    pub(super) fn cached_tmeet_skills_visible(&self) -> bool {
        self.cached_connector_skills_visible(
            "tmeet",
            crate::platform::connector_state::tmeet_skills_visible,
        )
    }
    /// 递归解包 `include_dir::Dir` 到磁盘目标路径。
    /// `root` 是磁盘目标根(对应 include_dir 的顶层),`dir` 可以是任意层级子目录。
    /// `Dir::files()` 返回的 `path()` 是相对于 **include_dir 根** 的完整路径
    /// (如 "roles/taizi.md"),所以一律用 `root.join(file.path())` 定位。
    /// 排除 `__pycache__/` 与 `*.pyc`(判定复用共享谓词
    /// `plugin_import::is_python_cache_rel_path`,与包导入/导出/技能指纹同一
    /// 规则):include_dir! 按文件系统内嵌(不受 .gitignore 约束),在仓库里直接
    /// 运行技能脚本产生的 Python 编译缓存若不排除,会被编进应用二进制并物化
    /// 到用户 `~/.pinvou3/bundle/`(跨平台 cpython 版本耦合)。
    fn extract_dir(dir: &Dir<'_>, root: &std::path::Path) -> std::io::Result<()> {
        for file in dir.files() {
            let rel = file.path();
            if crate::features::marketplace::plugin_import::is_python_cache_rel_path(
                &rel.to_string_lossy(),
            ) {
                continue;
            }
            let path = root.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, file.contents())?;
        }
        for sub in dir.dirs() {
            if crate::features::marketplace::plugin_import::is_python_cache_rel_path(
                &sub.path().to_string_lossy(),
            ) {
                continue;
            }
            Self::extract_dir(sub, root)?;
        }
        Ok(())
    }

    /// mcp.json merge：upsert 内置 pinvou server，保留 marketplace 已安装的条目。
    /// 每次启动都调用（不受 VERSION gate 限制）。启动维护链只会在 mcp.json 可解析
    /// （或缺失）时调用本函数——损坏文件由 reconcile 备份并整轮保持原样，repair
    /// loader 的空骨架重建因此只服务于直接调用方（测试、防御兜底），不再承担
    /// 生产链路上的坏文件自愈；那个职责已让位给数据保全（备份 + 跳过重置）。
    ///
    /// 全程持 mcp.json 的跨进程文件锁（#521）：不得在已持该锁的临界区内调用
    /// （进程内 Mutex 不可重入，自死锁）。
    pub(super) fn ensure_builtin_mcp_servers(&self) -> std::io::Result<()> {
        // mcp.json 的读-改-写自带跨进程文件锁（#521，marketplace file_lock.rs）：
        // 本函数是 boot 链的 mcp.json 写方，与 GUI/headless 并发安装/卸载的写入器
        // 互斥（mcp.lock 是叶子锁，锁内不取其他市场锁）；boot 链此处无外层持锁，
        // 函数体内也无嵌套取锁。
        // 锁等待没有超时（对端冻结时本 boot 线程无限等待的既定取舍）：前后打点
        // 圈出 mcp.lock 临界区全程——含锁等待与 upsert 本身，挂起时 startup.log
        // 可直接定位是这一段（而非维护链其余步骤）。
        crate::platform::startup::mark("bundle_extract:mcp_upsert:locked:start");
        let result = crate::features::marketplace::with_mcp_json_lock(|| {
            self.ensure_builtin_mcp_servers_locked()
                .map_err(|error| error.to_string())
        });
        crate::platform::startup::mark("bundle_extract:mcp_upsert:locked:done");
        result.map_err(std::io::Error::other)
    }

    fn ensure_builtin_mcp_servers_locked(&self) -> std::io::Result<()> {
        // mcp.json 只读 + parse 一次,upsert 与 python command 自愈共享(两段语义
        // 不同:前者修内置 server 条目,后者修 marketplace 条目的陈旧 python 路径;
        // 合并的只是 IO,不是逻辑)。本函数的 repair loader 在坏 json 上仍会重建
        // 空骨架,但唯一的生产调用方已由 `mcp_json_unparseable()` 先行门控(见
        // run_mcp_startup_maintenance),坏文件根本走不到这里——骨架重建只剩
        // 测试调用方,门控注释见本函数上方的调用点。
        let mut mcp = self.load_mcp_json_for_repair();
        let present_server = paths::bundle_present_artifact_server();
        // Both paths of load_mcp_json_for_repair return an object skeleton;
        // reaching either arm below means the user hand-edited mcp.json into
        // a valid-but-unexpected shape, so include the file path in the error.
        let Some(mcp_object) = mcp.as_object_mut() else {
            return Err(std::io::Error::other(format!(
                "mcp.json top level is not an object: {}",
                self.mcp_json.display()
            )));
        };
        if mcp_object
            .get("servers")
            .and_then(|s| s.as_object())
            .is_none()
        {
            mcp_object.insert("servers".into(), serde_json::json!({}));
        }
        let Some(servers) = mcp["servers"].as_object_mut() else {
            return Err(std::io::Error::other(format!(
                "mcp.json servers value is not an object: {}",
                self.mcp_json.display()
            )));
        };
        // 迁移:旧版 server key 是 `pinvou`(与产品名 `pinvou3` 差一个 3,模型采样必漂成
        // pinvou3 → `Failed to find MCP server: pinvou3`)。改用 `pinvou3` 对齐产品名,并删掉
        // 旧 `pinvou` 条目——upsert 不会自动删旧名,不删会留两个指向同一脚本的 server。
        servers.remove("pinvou");
        // Windows 用内置 pythonw(无窗口 + 自带依赖);其他平台系统 python3。见 paths::python_command。
        let python_cmd = paths::python_command();
        servers.insert(
            "pinvou3".to_string(),
            serde_json::json!({
                "command": python_cmd.clone(),
                "args": [present_server.to_string_lossy()]
            }),
        );
        // Browser MCP lets Work-mode Agents operate the in-app native WebView and is
        // deliberately absent from global mcp.json. Only Work-mode sessions expose it.
        // Remove only historical entries owned by this app (commands targeting
        // browser-wrapper.mjs). Preserve user-defined servers with the same name, such
        // as playwright-mcp, because unconditional removal would silently destroy user
        // configuration on every startup. `work_mode_mcp_config_path` injects Browser
        // MCP through the session-specific `~/.pinvou3/browser/mcp.work.json` file.
        let remove_browser_residue = servers
            .get("browser")
            .map(is_browser_wrapper_residue)
            .unwrap_or(false);
        if remove_browser_residue {
            servers.remove("browser");
        }
        self.refresh_mcp_python_commands(&mut mcp, &python_cmd);
        // 写回前与现有文件比对:内容一致则跳过写盘(避免每次启动重写 mcp.json)。
        // 原子落盘复用 marketplace 的共享写方(write_json_pretty → write_atomic,
        // tmp+rename):裸写被崩溃打断会制造出启动维护防御的损坏文件本身。
        let json = serde_json::to_string_pretty(&mcp).map_err(std::io::Error::other)?;
        // Hardened read — family rationale on `open_private_data_file_within`. A
        // refusal reads as "differs" and the locked atomic writer below
        // takes over.
        if crate::platform::filesystem::read_private_data_file(&self.mcp_json)
            .is_ok_and(|existing| existing == json)
        {
            return Ok(());
        }
        crate::features::marketplace::write_json_pretty(&self.mcp_json, &mcp)
            .map_err(std::io::Error::other)
    }

    /// 读 + parse mcp.json 供启动自愈路径复用:文件缺失给空骨架;坏 json 同样重建
    /// 空骨架(`{"servers":{}}`)。生产启动维护链不会在文件损坏时调用本函数
    /// (`run_mcp_startup_maintenance` 以 `mcp_json_unparseable` 把整个 upsert 挡在
    /// 备份过的坏文件之外),这条重建路径只覆盖直接调用方与防御兜底;数据保全
    /// (备份 + 整轮保持原样)优先于坏文件自动重置。
    ///
    /// 本加载器在 mcp.lock 临界区内、每次 boot 的内置
    /// upsert 都会走到。原先 `is_file()` 探针后的裸 `read_to_string` 与迁移读
    /// 此前修掉的是同一类 swap-in FIFO 楔死:探针把窗口收窄成 swap 窗口,
    /// 但一旦在 open 前被换成 FIFO,裸读会永远阻塞在持锁的 open() 上,楔死共享
    /// home 的所有 mcp.json 读写方。加固原语对非普通文件直接拒绝;任何
    /// 拒绝/缺失都与探针时代的空骨架回退语义一致。
    fn load_mcp_json_for_repair(&self) -> serde_json::Value {
        match crate::platform::filesystem::read_private_data_file(&self.mcp_json) {
            Ok(existing) => serde_json::from_str(&existing)
                .unwrap_or_else(|_| serde_json::json!({"servers": {}})),
            Err(_) => serde_json::json!({"servers": {}}),
        }
    }

    /// Builds a unified `browser` MCP server entry on Windows, Linux, and macOS. The entry
    /// is not persisted here; [`Self::work_mode_mcp_config_path`] injects it into the
    /// Work-mode session-specific mcp.json. macOS and Linux use the app-owned BrowserCore,
    /// ignore `PINVOU3_CDMCP_BIN`, and never let an external Chrome instance impersonate an
    /// embedded page. Windows requires:
    /// 1. a vendored chrome-devtools-mcp entry point (packaged or overridden by
    ///    `PINVOU3_CDMCP_BIN`);
    /// 2. a Node.js runtime (prefer bundled Node.js, then fall back to PATH);
    /// 3. an extracted wrapper under `~/.pinvou3/bundle/mcp-servers/`.
    /// Returns `None` when any prerequisite is missing, so the Work-mode session falls back
    /// to the global configuration and the model does not receive browser tools.
    pub fn browser_mcp_entry(&self) -> Option<serde_json::Value> {
        self.browser_mcp_entry_for_session(None)
    }

    /// Unreleased platforms have no Agent automation backend. Environment variables and
    /// stale local files must not bypass the capability gate and register Browser MCP.
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    fn browser_mcp_entry_for_session(
        &self,
        _session_id: Option<&str>,
    ) -> Option<serde_json::Value> {
        None
    }

    /// Linux and macOS use the same agent-facing wrapper and host-request
    /// protocol as Windows, but BrowserCore executes directly against the
    /// task-owned system WebView. Neither platform packages nor starts Chrome
    /// MCP; only Linux additionally needs WebKitWebDriver for trusted input.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn browser_mcp_entry_for_session(&self, session_id: Option<&str>) -> Option<serde_json::Value> {
        if !crate::platform::capabilities::browser_product_enabled() {
            return None;
        }
        #[cfg(target_os = "linux")]
        find_webkit_webdriver()?;
        let node = crate::platform::os::bundled_node().or_else(find_system_node)?;
        let wrapper = paths::bundle_browser_wrapper();
        if !wrapper.is_file() {
            return None;
        }
        let cdp_port_json = paths::browser_cdp_port_json();
        let mut env = serde_json::json!({ "CI": "1" });
        if let Some(session_id) = session_id {
            env["PINVOU3_BROWSER_SESSION_ID"] = serde_json::json!(session_id);
            env["PINVOU3_BROWSER_SESSION_TOKEN"] =
                serde_json::json!(paths::browser_session_token(session_id));
        }
        Some(serde_json::json!({
            "command": node,
            "args": [
                wrapper.to_string_lossy(),
                "@pinvou/browser-core",
                cdp_port_json.to_string_lossy(),
            ],
            "env": env,
        }))
    }

    /// Builds a Browser MCP entry bound to one Work-mode session. The Windows wrapper uses
    /// the injected session identity to request the corresponding WebView2 page, then pins
    /// that page after connecting to chrome-devtools-mcp. Sessions still share one WebView2
    /// profile, including cookies and sign-in state.
    #[cfg(target_os = "windows")]
    fn browser_mcp_entry_for_session(&self, session_id: Option<&str>) -> Option<serde_json::Value> {
        if !crate::platform::capabilities::browser_product_enabled() {
            return None;
        }
        let mcp_bin = std::env::var_os("PINVOU3_CDMCP_BIN")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(paths::bundled_chrome_devtools_mcp_bin)?;
        let node = crate::platform::os::bundled_node().or_else(find_system_node)?;
        // Tauri's Windows resource_dir can return a `\\?\C:\...` verbatim path. Node may
        // parse only the drive component when this form is supplied as an entry-script
        // argument and exit with EISDIR. Normalize all executable and script paths passed
        // to external processes into the platform-compatible form.
        let mcp_bin = crate::platform::os::platform_compat_path(&mcp_bin.to_string_lossy());
        let node = crate::platform::os::platform_compat_path(&node.to_string_lossy());
        let wrapper = paths::bundle_browser_wrapper();
        if !wrapper.is_file() {
            return None;
        }
        let wrapper = crate::platform::os::platform_compat_path(&wrapper.to_string_lossy());
        let cdp_port_json = crate::platform::os::platform_compat_path(
            &paths::browser_cdp_port_json().to_string_lossy(),
        );
        let mut env = serde_json::json!({
            // Defense in depth for offline operation; the wrapper also sets these values.
            "CHROME_DEVTOOLS_MCP_NO_UPDATE_CHECKS": "1",
            "CI": "1"
        });
        if let Some(session_id) = session_id {
            env["PINVOU3_BROWSER_SESSION_ID"] = serde_json::json!(session_id);
            env["PINVOU3_BROWSER_SESSION_TOKEN"] =
                serde_json::json!(paths::browser_session_token(session_id));
        }
        Some(serde_json::json!({
            "command": node,
            "args": [
                wrapper.to_string_lossy(),
                mcp_bin.to_string_lossy(),
                cdp_port_json.to_string_lossy(),
            ],
            "env": env
        }))
    }

    /// Returns the static model-visible reason that browser capabilities are unavailable.
    /// `None` means all prerequisites are present and no explanation should be injected.
    /// This checks only the vendored chrome-devtools-mcp, Node.js, and wrapper files, plus a
    /// fresh (within 24 hours) allowlisted dynamic failure code recorded by the wrapper in
    /// `last-error.json`. Dynamic failures such as an unavailable native host or CDP occur
    /// after session creation, so the current session relies on the general recovery advice
    /// in the Browser capabilities instructions. A reopened session can read the recorded
    /// failure and guide the user precisely.
    pub fn browser_unavailability_reason(&self) -> Option<String> {
        if !crate::platform::capabilities::browser_product_enabled() {
            return Some(
                "Browser tools (`mcp_browser_*`) are not enabled in this product build; do not fall back to an external browser or screenshot stream."
                    .to_string(),
            );
        }
        let mut missing: Vec<&str> = Vec::new();
        #[cfg(target_os = "windows")]
        if std::env::var_os("PINVOU3_CDMCP_BIN")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
            .is_none()
            && paths::bundled_chrome_devtools_mcp_bin().is_none()
        {
            missing.push(
                "The bundled chrome-devtools-mcp runtime is not ready (packaged builds include it; development requires running the vendor build first)",
            );
        }
        #[cfg(target_os = "linux")]
        if find_webkit_webdriver().is_none() {
            missing.push("WebKitWebDriver is unavailable (install webkit2gtk-driver)");
        }
        if crate::platform::os::bundled_node().is_none() && find_system_node().is_none() {
            missing.push("The Node.js runtime is unavailable");
        }
        if !paths::bundle_browser_wrapper().is_file() {
            missing.push("The browser wrapper script was not extracted");
        }
        // The embedded browser uses only the system WebView owned by this application.
        // No platform may silently fall back to external Chrome; unreleased platforms are
        // explicitly unavailable.
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        missing.push("The in-app native browser automation backend is not ready on this platform");
        if !missing.is_empty() {
            return Some(format!(
                "Browser tools (`mcp_browser_*`) are currently unavailable: {}. When browser access is needed, explain the reason above; do not fall back to an external browser or screenshot stream.",
                missing.join("; ")
            ));
        }
        // Report the most recent dynamic startup failure (for example, native-host or CDP
        // readiness) only while it remains fresh for 24 hours.
        // Hardened read — family rationale on `open_private_data_file_within`. A
        // refusal reads as "no report".
        let Ok(raw) =
            crate::platform::filesystem::read_private_data_file(&paths::browser_last_error_json())
        else {
            return None;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (code, hint) = browser_last_error_hint(&raw, now)?;
        Some(format!(
            "Browser tools (`mcp_browser_*`) failed during the previous startup ({code}): {hint} If browser access is needed, ask the user to open a new conversation and retry."
        ))
    }

    /// Returns the MCP configuration path for a Work-mode assistant Engine session. The
    /// global mcp.json plus Browser MCP (when available) is written atomically to
    /// `~/.pinvou3/browser/mcp.work.json`. When Browser MCP is unavailable but a user owns
    /// the reserved `browser` name, a session copy is still generated and the user server
    /// is renamed to `browser_user[_N]` so it cannot impersonate the embedded browser. The
    /// global configuration is unchanged. Concurrent Work-mode sessions rebuild the same
    /// deterministic file using an idempotent temporary-file-and-rename sequence.
    pub fn work_mode_mcp_config_path(&self) -> PathBuf {
        self.write_work_mode_mcp_config(None)
    }

    /// Returns a conversation-scoped Work-mode MCP configuration. It matches the global
    /// Work-mode configuration, but the browser wrapper carries this conversation's
    /// identity. Each Engine therefore has an isolated tool-routing context that another
    /// conversation cannot change by switching pages.
    pub fn work_mode_mcp_config_path_for_session(&self, session_id: &str) -> PathBuf {
        self.write_work_mode_mcp_config(Some(session_id))
    }

    fn write_work_mode_mcp_config(&self, session_id: Option<&str>) -> PathBuf {
        let base = self.mcp_json.clone();
        let browser_entry = self.browser_mcp_entry_for_session(session_id);
        // Fall back to the global configuration when parsing fails (for example, a manual
        // edit or a concurrent partial read) or when valid JSON is not an object (such as
        // `[]`). Fabricating an empty object would silently remove all marketplace tools
        // from this session and leave only Browser MCP; continuing with a non-object would
        // panic at `as_object_mut().unwrap()`. The fallback loses only browser tools and
        // preserves the global behavior. The read is the hardened private-data read
        // (see `open_private_data_file_within`): every spawned session reaches this path,
        // so it must not hang the spawn.
        let mcp: serde_json::Value =
            match crate::platform::filesystem::read_private_data_file(&base)
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            {
                Some(v) if v.is_object() => v,
                _ => return base,
            };
        let has_reserved_browser = mcp
            .get("servers")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|servers| servers.contains_key("browser"));
        if browser_entry.is_none() && !has_reserved_browser {
            return base;
        }
        let work_path = session_id.map_or_else(paths::browser_work_mcp_json, |session_id| {
            paths::browser_session_mcp_json(session_id)
        });
        let mut obj = mcp;
        if obj.get("servers").and_then(|s| s.as_object()).is_none() {
            // mcp was validated as a JSON object in the match above, so
            // as_object_mut always yields Some here.
            #[allow(clippy::unwrap_used)]
            obj.as_object_mut()
                .unwrap()
                .insert("servers".into(), serde_json::json!({}));
        }
        // `browser` is reserved for Pinvou's embedded browser in Work-mode sessions. A
        // user-defined server with that name (for example, playwright-mcp) is renamed only
        // in the session copy to browser_user, browser_user_2, and so on; global mcp.json is
        // untouched. Agent calls to `mcp_browser_*` therefore always route to Pinvou
        // Browser MCP, while user tools remain available as `mcp_browser_user[_N]_*`.
        // Historical wrapper residue owned by this app is removed. Preserve this namespace
        // boundary even when the built-in backend is unavailable, so a user server cannot
        // impersonate the embedded same-page browser through `mcp_browser_*`.
        // The block above guarantees `servers` exists and is an object, so
        // both indexing and as_object_mut always succeed here.
        #[allow(clippy::unwrap_used)]
        let servers = obj["servers"].as_object_mut().unwrap();
        if let Some(browser_entry) = browser_entry {
            install_work_mode_browser_server(servers, browser_entry);
        } else {
            reserve_work_mode_browser_server_name(servers);
        }
        if let Some(parent) = work_path.parent() {
            let _ = std::fs::create_dir_all(parent);
            // Work-mode session creation precedes native browser-host startup, which also
            // tightens this directory to 0700. Apply the restriction immediately so
            // browser/ does not retain default umask permissions. Files are already 0600;
            // this protects directory listings consistently across the host lifecycle.
            crate::platform::os::make_private_dir(parent);
        }
        match serde_json::to_string_pretty(&obj) {
            Ok(json) => {
                // Skip an unchanged file. Every spawned session reaches this path, including
                // Code-mode sessions that later fall back to the global configuration, so
                // atomically replacing identical content would be needless disk I/O. The
                // compare is the hardened read (see `open_private_data_file_within`); the atomic
                // private write below then replaces it.
                if crate::platform::filesystem::read_private_data_file(&work_path)
                    .map(|existing| existing == json)
                    .unwrap_or(false)
                {
                    return work_path;
                }
                // The content includes a full global mcp.json copy and may contain secrets
                // in user-defined server environments. Create it as 0600 immediately and
                // permit atomic replacement of an existing configuration on Windows.
                if crate::platform::filesystem::atomic_write_private(&work_path, json.as_bytes())
                    .is_ok()
                {
                    return work_path;
                }
                // On write failure, return the global configuration. Returning the
                // session-specific path could make the Engine load stale or missing data;
                // the global fallback degrades by omitting browser tools instead of failing.
                base
            }
            // Serialization of a Value should not fail, but use the same global fallback
            // as a write failure if it does.
            Err(_) => base,
        }
    }

    /// The aux-scoped session-reader mcp.json entry for one parent task
    /// (ADR-0024): reuses the marketplace launch resolution — the same
    /// resolved python command and released
    /// `~/.pinvou3/bundles/session-reader/mcp/server.py` path an install
    /// writes — and appends the scope pin `--only-session=<parent_id>` so
    /// the server enforces the scope process-side. The `=` form is
    /// deliberate: the session-id charset admits leading `-`, and a
    /// two-token `--only-session -x` would make argparse read the pin as an
    /// option and kill the server at boot (a dead tool declaration); the
    /// `=` form assigns any charset-valid value verbatim (review round-3).
    /// `None` when the embedded manifest is unavailable (a build/catalog
    /// invariant break) or when the released `server.py` is missing — the
    /// boot seed is skipped when the secret migration fails, seed-install
    /// failures are non-blocking, and a mid-session deletion has no in-app
    /// heal, so the writer judges the launch target itself rather than
    /// trusting the seed, matching `rebuild_local_mcp_entry`'s no-dead-entry
    /// discipline; the caller fails closed to the zero-tool aux branch. The
    /// `is_file` check is existence, not version: a stale 1.0.0 release
    /// passes the guard and pins to the old argparse for one boot cycle
    /// before the startup byte-compare heals it (round-9 minor 13, same
    /// discipline as `rebuild_local_mcp_entry`).
    fn aux_session_reader_entry(parent_id: &str) -> Option<serde_json::Value> {
        let manifest =
            crate::features::marketplace::mcp_catalog::embedded_manifest("session-reader")
                .ok()
                .flatten()?;
        let server_dir =
            crate::features::marketplace::mcp_catalog::package_mcp_dir("session-reader");
        let mut args =
            crate::features::marketplace::mcp_catalog::local_server_args(&manifest, &server_dir);
        if args
            .first()
            .map(|script| !std::path::Path::new(script).is_file())
            .unwrap_or(true)
        {
            return None;
        }
        // Round-9 minor 15: pin the sessions dir explicitly — without it the
        // server resolves its default store, which under a relocated home
        // (PINVOU3_HOME) lands elsewhere and permanently denies the pinned
        // read (fail-closed, but surprising in dev). App-anchored like the
        // scope pin itself.
        args.push(format!(
            "--sessions-dir={}",
            crate::platform::paths::sessions_root().display()
        ));
        args.push(format!("--only-session={parent_id}"));
        Some(serde_json::json!({
            "command": crate::features::marketplace::mcp_catalog::local_server_command(&manifest),
            "args": args,
        }))
    }

    /// Write one per-aux scoped MCP config (ADR-0024): `{"servers": …}`
    /// containing ONLY the given app-built entries — never a copy of the
    /// global mcp.json and never the browser wrapper (either would be a
    /// scope escape: the aux engine would boot user servers). Generic over
    /// the entry map (reserved interface R4): a future aux-scoped server
    /// joins by data, not by a new writer. Idempotent (identical content →
    /// rewrite skipped, same discipline as the work-mode config), private
    /// (dir 0700, file 0600 via `atomic_write_private`). Returns `None` on
    /// any failure so the aux spawn can fail closed to the zero-tool branch
    /// instead of pointing the engine at a missing or stale file.
    fn write_aux_mcp_config(
        &self,
        aux_session_id: &str,
        servers: &serde_json::Map<String, serde_json::Value>,
    ) -> Option<PathBuf> {
        let path = paths::aux_session_mcp_json(aux_session_id);
        let config = serde_json::json!({ "servers": servers });
        let json = serde_json::to_string_pretty(&config).ok()?;
        // The compare is the hardened read (round-5 MAJOR-1): a swap-in FIFO
        // at the token path would wedge a bare `read_to_string` forever,
        // blocking the spawn path with no demotion — this file's own
        // doctrine (`load_mcp_json_for_repair`) fixed that class repo-wide.
        // A compare miss (absent, non-regular, oversized, or simply stale
        // content) falls through to the write side, which replaces the
        // planted file atomically — the fail-closed contract is that a WRITE
        // failure yields None, not that bad on-disk state does.
        if crate::platform::filesystem::read_private_data_file(&path)
            .map(|existing| existing == json)
            .unwrap_or(false)
        {
            // Re-tighten on the skip path (round-5 minor 3): a file planted
            // by an older writer at 0644 with identical content must not be
            // served as-is — the 0600 invariant is per-state, not per-write.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            return Some(path);
        }
        let parent = path.parent()?.to_path_buf();
        std::fs::create_dir_all(&parent).ok()?;
        // A dir chmod failure must demote (round-5 minor 3): the dir may
        // stay umask-permissive otherwise while the file reports success.
        if crate::platform::os::try_make_private_dir(&parent).is_err() {
            return None;
        }
        crate::platform::filesystem::atomic_write_private(&path, json.as_bytes()).ok()?;
        Some(path)
    }

    /// The per-aux scoped session-reader MCP config path (ADR-0024): exactly
    /// one server entry — the released session-reader pinned to the parent
    /// task's session id via `--only-session`, written at spawn time from the
    /// aux branch of `build_engine_config_for_session_roots` (the same
    /// pattern as the work-mode per-session path). `None` means the scoped
    /// config could not be produced; the caller must demote the engine to
    /// the zero-tool aux branch (fail closed — the global mcp.json is never
    /// a fallback here).
    pub fn aux_mcp_config_path_for_session(
        &self,
        aux_session_id: &str,
        parent_id: &str,
    ) -> Option<PathBuf> {
        let entry = Self::aux_session_reader_entry(parent_id)?;
        let mut servers = serde_json::Map::new();
        servers.insert("session-reader".to_string(), entry);
        self.write_aux_mcp_config(aux_session_id, &servers)
    }

    /// 启动自愈:`mcp.json` 里本地 python server 的 `command` 是**安装时写死**的,老条目
    /// 常是裸 `"python"`/`"python3"` —— 在没把 python 加进 PATH 的机器(或只有 python3 的
    /// Linux)上永远拉不起来(高德天气等 marketplace 工具静默失效)。每次启动重解析:凡
    /// command 是裸 python 家族名、或指向不存在的 python 路径,统一替换成当前
    /// `paths::python_command()`。`url` 型远程 server / 非 python command 一律不动。
    /// 直接改传入的 `mcp`(调用方负责落盘),不再独立读写文件。
    fn refresh_mcp_python_commands(&self, mcp: &mut serde_json::Value, resolved: &str) {
        if let Some(servers) = mcp.get_mut("servers").and_then(|s| s.as_object_mut()) {
            for (_name, entry) in servers.iter_mut() {
                let Some(obj) = entry.as_object_mut() else {
                    continue;
                };
                let Some(cmd) = obj.get("command").and_then(|c| c.as_str()) else {
                    continue; // url 型远程 server 无 command 字段
                };
                if cmd != resolved && Self::is_stale_python_command(cmd) {
                    obj.insert(
                        "command".to_string(),
                        serde_json::Value::String(resolved.to_string()),
                    );
                }
            }
        }
    }

    /// command 是否是"需要重解析"的 python:裸解释器名(python/python3/pythonw[.exe]),
    /// 或指向一个已不存在的 python 路径。非 python command 一律 false,绝不误伤别的工具。
    fn is_stale_python_command(cmd: &str) -> bool {
        let lower = cmd.to_ascii_lowercase();
        let bare = !cmd.contains('/') && !cmd.contains('\\');
        if bare {
            return matches!(
                lower.as_str(),
                "python" | "python3" | "pythonw" | "python.exe" | "pythonw.exe" | "python3.exe"
            );
        }
        // 带路径但文件不存在、且看起来是 python → 重解析(指向已删/搬走的解释器)
        lower.contains("python") && !std::path::Path::new(cmd).exists()
    }

    /// 写出内置 MCP server 资源。present_artifact（pinvou 内置，非市场包）布局不变；
    /// 市场 MCP 包按 BundleStore 已装记录校验/补齐（§4：启动不再全量释放，
    /// 未安装包不占盘），随后做存量 mcp.json 路径迁移与旧布局工具目录清理。
    /// 每次启动跑（immutable 资源，内容一致时零写盘）。
    /// 首启导入旧布局安装态 → BundleStore（bundles.json，Phase 2 真相源）。
    /// 失败不阻塞启动（fail loud 到日志）；报告主要内容落启动标记与日志
    /// （迁移决策可观测，§10.5）。幂等由 `legacy_imported` 闸保证。
    /// 返回本周期登记是否可信：`false` = 导入失败（未登记完整镜像，闸未锁存，
    /// 下个启动周期重试）。调用方必须据此延后所有依赖登记的搬移/清扫步骤——
    /// 否则随后的无条件默认 MCP seed 会创建可读的 bundles.json（自愈的
    /// 「store 缺失」fail-closed 闸因此不再兜底），技能布局迁移把旧布局的独立
    /// 上传搬进新布局后，自愈孤儿清扫会以「无登记记录」把它当残旧删除
    /// （round-31 review of PR #653；该时序在基线同样存在）。
    fn import_legacy_bundle_store() -> bool {
        crate::platform::startup::mark("bundle_extract:bundle_store_import:start");
        match crate::features::marketplace::store::BundleStore::new().import_legacy() {
            Ok(report) => {
                crate::platform::startup::mark_with_detail(
                    "rust",
                    "bundle_extract:bundle_store_import:done",
                    &format!(
                        "already={} imported={} kept={} degraded={}",
                        report.already_imported,
                        report.imported.len(),
                        report.kept_existing.len(),
                        report.degraded.len()
                    ),
                );
                if !report.already_imported && !report.imported.is_empty() {
                    log::info!(
                        "[runtime-bundle] bundles.json 首启导入完成: imported={:?} degraded={:?}",
                        report.imported,
                        report.degraded
                    );
                }
                true
            }
            Err(e) => {
                log::warn!(
                    "[runtime-bundle] bundles.json 首启导入失败（不阻塞启动；依赖登记的技能布局迁移与自愈对账延后到下个启动周期）: {e}"
                );
                false
            }
        }
    }
    fn write_mcp_servers(&self, can_cleanup_legacy_manifests: bool) -> std::io::Result<()> {
        let dir = paths::bundle_mcp_servers_dir();
        // pinvou 内置 present_artifact server
        let server = paths::bundle_present_artifact_server();
        let server_written = self.write_if_changed(&server, PRESENT_ARTIFACT_SERVER_PY)?;
        self.write_if_changed(
            &paths::bundle_mcp_python_runner(),
            MCP_PYTHON_DEPENDENCY_RUNNER_PY,
        )?;
        if server_written {
            // 可执行位只在本次实际写出时补;内容未变时也不丢——上次写出后已设过。
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perm = std::fs::metadata(&server)?.permissions();
                perm.set_mode(0o755);
                std::fs::set_permissions(&server, perm)?;
            }
        }

        // 市场包：按已装记录校验/补齐包目录资源（内嵌目录为比对基准）。
        // store 读失败不阻塞启动（fail loud 到日志，下个启动周期自愈）。
        match crate::features::marketplace::store::BundleStore::new().records() {
            Ok(records) => {
                for record in records.iter().filter(|r| r.installed) {
                    if crate::features::marketplace::mcp_catalog::spec_for_builtin_probe(&record.id)
                        .is_none()
                    {
                        continue; // 非内嵌包（自定义/上传），无内嵌资源可校验
                    }
                    // 上传/未知来源的记录即使 id 撞内嵌目录也不得重释放：重释放
                    // 以嵌入资源为基准覆盖包目录（release_package 先删后建），对
                    // 用户内容即数据销毁。镜像卸载路径 source_may_be_upload 的
                    // fail-closed 口径（六轮评审 R1），只放行预置/内置来源。
                    if !should_ensure_embedded_release(record) {
                        log::warn!(
                            "[runtime-bundle] 跳过非预置来源记录的内嵌重释放（{}，source={:?}）",
                            record.id,
                            record.source
                        );
                        continue;
                    }
                    // ensure_package_released keys the EXACT catalog id: a
                    // legacy case-variant record (pre-canon install on a
                    // case-insensitive filesystem) would silently no-op here
                    // while its package dir never converges — canonicalize the
                    // spelling for the release check only; the record itself
                    // is left untouched (review round-6 M3b, boot lane).
                    let release_id =
                        crate::features::marketplace::mcp_catalog::canonical_catalog_id(&record.id)
                            .unwrap_or(record.id.as_str());
                    if let Err(e) =
                        crate::features::marketplace::mcp_catalog::ensure_package_released(
                            release_id,
                        )
                    {
                        log::warn!("[runtime-bundle] MCP 包资源补齐失败（{}）: {e}", record.id);
                    }
                }
            }
            Err(e) => {
                log::warn!("[runtime-bundle] BundleStore 读取失败，跳过 MCP 包资源校验: {e}")
            }
        }
        // 自定义 MCP 布局迁移（bundle/mcp-servers/<id>/ → bundles/<id>/mcp/）已提前到
        // import_legacy 之后、技能迁移之前（ensure_extracted 内，M-7 排序），此处不再
        // 重复；旧布局随后只保留 present_artifact_server.py。
        // 存量 mcp.json 条目路径迁移：旧布局前缀 → 新包目录（幂等，只改本 app 写的文件）
        if can_cleanup_legacy_manifests {
            if let Err(e) = crate::features::marketplace::migrate_mcp_json_paths() {
                log::warn!("[runtime-bundle] mcp.json path migration failed: {e}");
            }
            // Only remove embedded legacy directories after plaintext credential migration has
            // succeeded; otherwise an old manifest may still be the sole recoverable copy.
            for spec in crate::features::marketplace::mcp_catalog::MCP_PACKAGES {
                let _ = std::fs::remove_dir_all(dir.join(spec.id));
            }
        }
        // The zero-dependency Browser MCP wrapper speaks MCP over stdin/stdout. Node runs
        // it directly, so it does not require an executable bit. Avoid rewriting unchanged
        // content, and add the Unix executable bit only after an actual write.
        let wrapper = paths::bundle_browser_wrapper();
        let wrapper_written = self.write_if_changed(&wrapper, BROWSER_WRAPPER_MJS)?;
        #[cfg(not(unix))]
        let _ = wrapper_written;
        self.write_if_changed(
            &dir.join("browser-wrapper-protocol.mjs"),
            BROWSER_WRAPPER_PROTOCOL_MJS,
        )?;
        self.write_if_changed(
            &dir.join("browser-core-protocol.mjs"),
            BROWSER_CORE_PROTOCOL_MJS,
        )?;
        #[cfg(unix)]
        if wrapper_written {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&wrapper)?.permissions();
            perm.set_mode(0o755);
            std::fs::set_permissions(&wrapper, perm)?;
        }
        Ok(())
    }

    /// 内容比对写:目标已存在且逐字节一致时跳过写盘,返回是否实际写入。
    /// 调用方据此决定是否还要 chmod / 后续动作——避免每次启动无条件重写
    /// 上百 KB 的 immutable bundle 资源。
    ///
    /// Both legs go through the hardened private-data primitives: a raw
    /// `fs::read` hangs on a planted FIFO at the target, and a raw
    /// `fs::write` FOLLOWS a planted symlink, clobbering the link's victim
    /// with bundle content — the exact class the hardened primitives
    /// refuse. An abnormal target fails the extraction loudly (absent
    /// stays "write").
    pub(super) fn write_if_changed(
        &self,
        path: &std::path::Path,
        contents: &str,
    ) -> std::io::Result<bool> {
        match crate::platform::filesystem::read_private_data_file_bytes(path) {
            Ok(existing) if existing == contents.as_bytes() => return Ok(false),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::platform::filesystem::write_private_data_file(path, contents.as_bytes())?;
        Ok(true)
    }
}

/// 内嵌重释放放行判定（G1）：仅预置/内置来源。上传/未知来源即使 id 撞内嵌
/// 目录也不得重释放——重释放以嵌入资源为基准覆盖包目录（`release_package`
/// 先删后建），对用户内容即数据销毁。镜像卸载路径 `source_may_be_upload`
/// 的 fail-closed 口径（六轮评审 R1）。
fn should_ensure_embedded_release(
    record: &crate::features::marketplace::store::BundleRecord,
) -> bool {
    matches!(
        record.source,
        crate::features::marketplace::store::BundleSource::Preset
            | crate::features::marketplace::store::BundleSource::Builtin
    )
}

#[cfg(test)]
mod tests {
    // Hoisted marketplace imports for the boot-chain tests below (one
    // qualified reference for the whole module instead of one per test).
    use crate::features::marketplace::{MarketplaceManager, store::BundleStore};

    /// G1 回归：上传来源记录不得进入内嵌重释放（防用户内容被嵌入资源覆盖）。
    #[test]
    fn embedded_release_skips_non_preset_sources() {
        use crate::features::marketplace::store::{BundleRecord, BundleSource};
        let preset = BundleRecord::installed_now("weather".to_string(), BundleSource::Preset);
        let builtin = BundleRecord::installed_now("weather".to_string(), BundleSource::Builtin);
        let upload = BundleRecord::installed_now(
            "weather".to_string(),
            BundleSource::Upload("x.zip".to_string()),
        );
        assert!(super::should_ensure_embedded_release(&preset));
        assert!(super::should_ensure_embedded_release(&builtin));
        assert!(!super::should_ensure_embedded_release(&upload));
    }

    /// G1 loop wiring: `write_mcp_servers` must actually consult
    /// `should_ensure_embedded_release` — an installed Upload record whose id
    /// collides with an embedded spec keeps its on-disk package untouched.
    /// (The predicate-only test above stays green even if the loop's guard
    /// `continue` is removed; this one fails.)
    #[test]
    fn write_mcp_servers_never_releases_over_upload_records() {
        use crate::features::marketplace::store::{BundleRecord, BundleSource};
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-write_mcp_servers_never_releases_over_upload_records",
            || {
                let bundle = super::Pinvou3Bundle::paths();

                // Installed Upload record colliding with the embedded spec id "weather".
                BundleStore::new()
                    .upsert(BundleRecord::installed_now(
                        "weather".to_string(),
                        BundleSource::Upload("weather.zip".to_string()),
                    ))
                    .unwrap();
                // User content in the package dir — must survive write_mcp_servers.
                let pkg_mcp = crate::platform::paths::bundles_root()
                    .join("weather")
                    .join("mcp");
                std::fs::create_dir_all(&pkg_mcp).unwrap();
                std::fs::write(pkg_mcp.join("server.py"), "USER CODE").unwrap();
                std::fs::write(pkg_mcp.join("manifest.json"), "{}").unwrap();

                bundle.write_mcp_servers(false).unwrap();

                assert_eq!(
                    std::fs::read_to_string(pkg_mcp.join("server.py")).unwrap(),
                    "USER CODE",
                    "上传包目录不得被内嵌重释放覆盖"
                );
            },
        );
    }

    /// ADR-0024 per-aux scoped config (B2/B3): exactly one server entry —
    /// the scoped session-reader — built with the marketplace launch
    /// resolution (resolved python command + released package script) and
    /// pinned to the parent via `--only-session`; no user servers, no
    /// browser entry, no timeout drift; token filename (no raw session id);
    /// private file/dir modes; identical content skips the rewrite.
    #[test]
    fn aux_mcp_config_writes_exactly_one_scoped_session_reader_entry() {
        let _g = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-aux-mcp-config-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        let bundle = super::Pinvou3Bundle::paths();

        // The writer judges the launch target itself (round-3 MAJOR-2), so
        // the isolated home needs the released package the way the boot seed
        // would have produced it; the byte-compare release path is pinned
        // separately by the `ensure_package_released` byte-compare upgrade
        // test in `mcp_catalog.rs` (added in review round 7).
        crate::features::marketplace::mcp_catalog::ensure_package_released("session-reader")
            .expect("seed the released session-reader package");

        let aux_id = "aux-l5cz0m8xq2k1b";
        let parent_id = "l5cz0m8xq2k1b";
        let path = bundle
            .aux_mcp_config_path_for_session(aux_id, parent_id)
            .expect("the scoped config must be writable under an isolated home");

        // B3: token filename — neither the aux id nor the parent id appears
        // anywhere in the path.
        assert_eq!(
            path,
            crate::platform::paths::aux_session_mcp_json(aux_id),
            "the scoped config path is the token-named per-aux path"
        );
        let path_text = path.to_string_lossy();
        assert!(!path_text.contains(aux_id));
        assert!(!path_text.contains(parent_id));

        // B2: content — exactly one server, launch fields only.
        let raw = std::fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let servers = parsed["servers"].as_object().unwrap();
        assert_eq!(
            servers.len(),
            1,
            "no user servers and no browser entry may ride in: {servers:?}"
        );
        let entry = servers.get("session-reader").expect("the scoped entry");
        let mut keys: Vec<&str> = entry
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec!["args", "command"],
            "launch fields only (no env, no timeout drift)"
        );
        let command = entry["command"].as_str().unwrap();
        assert_eq!(
            command,
            crate::platform::paths::python_command(),
            "the entry reuses the marketplace launch resolution (the bare python family resolves to the current runtime)"
        );
        let args: Vec<String> = entry["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect();
        let script = args[0].replace('\\', "/");
        assert!(
            script.ends_with("session-reader/mcp/server.py"),
            "the first arg is the released package script, got {script:?}"
        );
        assert_eq!(
            args.last().map(String::as_str),
            Some(format!("--only-session={parent_id}").as_str()),
            "args end with the parent pin in the = form (dash-immune)"
        );

        // B3: private modes (file 0600 via atomic_write_private, dir 0700 via
        // make_private_dir) and idempotence — the skip branch performs no
        // write, so a read-only directory cannot fail the second call.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "the config file is private");
            let dir_mode = std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700, "the mcp-sessions dir is private");
            std::fs::set_permissions(
                path.parent().unwrap(),
                std::fs::Permissions::from_mode(0o500),
            )
            .unwrap();
            let again = bundle.aux_mcp_config_path_for_session(aux_id, parent_id);
            // Assert BEFORE restoring the dir (round-7 M1): the skip branch
            // touches nothing, so the dir must still be 0500 here; a mutation
            // that drops the identical-content early-return would chmod the
            // dir back to 0700 (try_make_private_dir owns the dir) and this
            // assertion turns red — the return value alone cannot see it.
            let dir_mode_after = std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                dir_mode_after, 0o500,
                "the skip branch must not touch the directory (a rewrite path would re-chmod it)"
            );
            std::fs::set_permissions(
                path.parent().unwrap(),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
            assert_eq!(
                again.as_deref(),
                Some(path.as_path()),
                "identical content must skip the rewrite (no write is attempted)"
            );
        }
        // A second call with identical content still yields the same path on
        // every platform (the unix leg above proves the skip branch).
        assert_eq!(
            bundle
                .aux_mcp_config_path_for_session(aux_id, parent_id)
                .as_deref(),
            Some(path.as_path())
        );

        // Different parents produce different files (the pin is per-aux).
        let other = bundle
            .aux_mcp_config_path_for_session("aux-other01", "other01")
            .expect("second aux config");
        assert_ne!(other, path);

        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::remove_var("PINVOU3_HOME") };
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Round-5 MAJOR-1 pin: the idempotence compare reads through the
    /// hardened primitive — a swap-in FIFO at the token path must demote
    /// (None) instead of wedging the spawn path on a bare read forever.
    /// Reverting the compare to `std::fs::read_to_string` DEADLOCKS this
    /// test (the bare read parks on the FIFO forever); the CI job timeout
    /// is what turns that into a visible failure — the in-test 500ms probe
    /// only makes the healthy path fast.
    #[cfg(unix)]
    #[test]
    fn aux_mcp_config_demotes_on_fifo_at_token_path() {
        let _g = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-aux-mcp-fifo-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        let bundle = super::Pinvou3Bundle::paths();
        crate::features::marketplace::mcp_catalog::ensure_package_released("session-reader")
            .expect("seed the released session-reader package");

        let path = crate::platform::paths::aux_session_mcp_json("aux-fifo01");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let fifo = std::ffi::CString::new(path.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: mkfifo on a fresh path inside the isolated home.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        let verdict = std::thread::scope(|scope| {
            let handle =
                scope.spawn(|| bundle.aux_mcp_config_path_for_session("aux-fifo01", "fifo01"));
            std::thread::sleep(std::time::Duration::from_millis(500));
            if handle.is_finished() {
                handle.join().expect("writer thread")
            } else {
                panic!("the compare wedged on the FIFO — the hardened read is gone")
            }
        });
        // The compare cannot prove identity on a FIFO (the hardened read
        // refuses it), so the writer falls through and atomically REPLACES
        // the planted file with the real config — the fail-closed contract
        // is "no wedge, no dead entry", not "demote on bad on-disk state".
        assert!(
            verdict.is_some(),
            "the write side must replace the planted FIFO with the real config"
        );
        let written = std::fs::metadata(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            assert!(
                !written.file_type().is_fifo(),
                "the token path must be a regular file after the write"
            );
        }

        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::remove_var("PINVOU3_HOME") };
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Round-5 minor 3 pin: the idempotent skip re-tightens a planted 0644
    /// file with identical content instead of serving it as-is, and a
    /// dir-chmod failure demotes (try_make_private_dir error → None).
    #[cfg(unix)]
    #[test]
    fn aux_mcp_config_skip_retightens_and_dir_chmod_failure_demotes() {
        let _g = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-aux-mcp-modes-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        let bundle = super::Pinvou3Bundle::paths();
        crate::features::marketplace::mcp_catalog::ensure_package_released("session-reader")
            .expect("seed the released session-reader package");

        use std::os::unix::fs::PermissionsExt;
        let path = bundle
            .aux_mcp_config_path_for_session("aux-mode01", "mode01")
            .expect("first write");
        // Plant the older-writer state: identical content, permissive mode.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let again = bundle
            .aux_mcp_config_path_for_session("aux-mode01", "mode01")
            .expect("identical content must still serve the path");
        assert_eq!(again, path);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "the skip path must re-tighten a permissive file, not serve it as-is"
        );

        // Round-8 minor 1, testable arm: the dir cannot be CREATED (its
        // parent is read-only) — `create_dir_all().ok()?` demotes before any
        // write. (The `try_make_private_dir` error arm is NOT unit-reachable
        // from the test process: as the directory's owner, a self-chmod
        // always succeeds regardless of the current mode — the same
        // mechanism round-7 M1 exposed; it is reachable only for a
        // non-owner/sandboxed process, where the demote branch is the
        // fail-closed answer.)
        // Make the per-aux dir path itself a REGULAR FILE: create_dir_all on
        // it fails (ENOTDIR on the json child), the writer demotes.
        let sessions_dir = crate::platform::paths::aux_session_mcp_json("aux-mode02")
            .parent()
            .unwrap()
            .to_path_buf();
        std::fs::create_dir_all(sessions_dir.parent().unwrap()).ok();
        // The dir may already exist from the FIRST write leg above
        // (aux-mode01 shares the parent): remove it so a regular file can
        // take its place.
        if sessions_dir.is_dir() {
            std::fs::remove_dir_all(&sessions_dir).unwrap();
        }
        std::fs::write(&sessions_dir, b"not a directory").unwrap();
        let verdict = bundle.aux_mcp_config_path_for_session("aux-mode02", "mode02");
        let _ = std::fs::remove_file(&sessions_dir);
        assert!(
            verdict.is_none(),
            "a failure to create the private dir must demote (verdict={verdict:?})"
        );
        assert!(
            !crate::platform::paths::aux_session_mcp_json("aux-mode02").exists(),
            "no config may be written behind the failed dir setup"
        );

        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::remove_var("PINVOU3_HOME") };
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Review round-3 MAJOR-2: the writer judges the launch target itself.
    /// When the released `server.py` is absent (boot seed skipped on a
    /// keyring-less machine, a log-only seed-install failure, or a
    /// mid-session deletion), the entry builder must return `None` so the
    /// caller demotes the aux spawn to the zero-tool branch instead of
    /// writing a config that declares a dead tool. Deleting the
    /// `is_file()` guard from `aux_session_reader_entry` turns this test red.
    #[test]
    fn aux_mcp_config_demotes_when_released_server_script_is_missing() {
        let _g = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-aux-mcp-missing-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        let bundle = super::Pinvou3Bundle::paths();
        // The isolated home contains no released session-reader package, so
        // the launch target cannot exist.
        assert!(
            !crate::features::marketplace::mcp_catalog::package_mcp_dir("session-reader")
                .join("server.py")
                .is_file()
        );

        assert!(
            bundle
                .aux_mcp_config_path_for_session("aux-l5cz0m8xq2k1b", "l5cz0m8xq2k1b")
                .is_none(),
            "a missing released script must demote to the zero-tool branch, never a dead entry"
        );
        assert!(
            !crate::platform::paths::aux_session_mcp_json("aux-l5cz0m8xq2k1b").exists(),
            "no config file may be written for a dead entry"
        );

        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::remove_var("PINVOU3_HOME") };
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Startup-maintenance wiring: the reconcile must actually run, and must run
    /// BEFORE the Python repair (the managed-runtime patch errors while an entry
    /// is missing entirely, so repair-before-reconcile never converges in one
    /// startup). The injected repair closure probes mcp.json at its invocation
    /// time: the entry seeded as missing must already exist by then, and the
    /// final file must contain the restored entry. Deleting the reconcile call
    /// from `run_mcp_startup_maintenance`, or moving it after the repair, turns
    /// this test red.
    #[test]
    fn startup_maintenance_restores_missing_entry_before_python_repair() {
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-startup_maintenance_restores_missing_entry_before_python_repair",
            || {
                // Seed one installed local tool (disk manifest, absolute existing command)
                // whose mcp.json entry is missing entirely.
                let marketplace_dir = crate::platform::paths::pinvou3_home().join("marketplace");
                std::fs::create_dir_all(&marketplace_dir).unwrap();
                std::fs::write(marketplace_dir.join("installed.json"), r#"["maint-x"]"#).unwrap();
                let manifest = serde_json::json!({
                    "id":"maint-x","name":"MaintX","description":"d","version":"1","icon":"x","category":"c",
                    "mcp_tools":[],"command":std::env::current_exe().unwrap().to_string_lossy(),"args":[]
                });
                std::fs::create_dir_all(
                    crate::features::marketplace::mcp_catalog::package_mcp_dir("maint-x"),
                )
                .unwrap();
                std::fs::write(
                    crate::features::marketplace::mcp_catalog::package_mcp_dir("maint-x")
                        .join("manifest.json"),
                    serde_json::to_string_pretty(&manifest).unwrap(),
                )
                .unwrap();

                let manager = crate::features::marketplace::MarketplaceManager::with_store(
                    crate::platform::credential_store::MemoryCredentialStore::default(),
                );
                let bundle = super::Pinvou3Bundle::paths();
                assert!(!bundle.mcp_json.exists(), "precondition: no mcp.json yet");

                let entry_seen_at_repair =
                    std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let repair_probe = entry_seen_at_repair.clone();
                let mcp_json = bundle.mcp_json.clone();
                let actions = bundle
                    .run_mcp_startup_maintenance(&manager, move |_manager| {
                        repair_probe.store(
                            std::fs::read_to_string(&mcp_json)
                                .map(|content| content.contains("maint-x"))
                                .unwrap_or(false),
                            std::sync::atomic::Ordering::SeqCst,
                        );
                        Ok(Vec::new())
                    })
                    .unwrap();

                assert!(
                    actions
                        .iter()
                        .any(|action| action.contains("restored missing mcp.json entry")),
                    "the reconcile call inside startup maintenance must restore the entry: {actions:?}"
                );
                assert!(
                    entry_seen_at_repair.load(std::sync::atomic::Ordering::SeqCst),
                    "the reconcile must run before the python repair sees mcp.json"
                );
                let mcp: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&bundle.mcp_json).unwrap())
                        .unwrap();
                assert_eq!(
                    mcp["servers"]["maint-x"]["command"],
                    serde_json::Value::String(
                        std::env::current_exe()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned()
                    ),
                    "the missing entry must be restored by the end of startup maintenance"
                );
            },
        );
    }

    /// The corrupt-file contract must hold across the WHOLE startup maintenance
    /// chain, not just the reconcile step: a corrupt mcp.json is backed up, the
    /// reconcile returns early, and the builtin upsert must NOT reset the live
    /// file to a builtin-only skeleton (its repair loader would, unchecked).
    /// The original bytes survive every writer, the backup stays a single
    /// byte-identical copy across repeated boots, and a healthy file still gets
    /// the upsert.
    #[test]
    fn startup_maintenance_preserves_corrupt_mcp_json_bytes() {
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-startup_maintenance_preserves_corrupt_mcp_json_bytes",
            || {
                let manager = crate::features::marketplace::MarketplaceManager::with_store(
                    crate::platform::credential_store::MemoryCredentialStore::default(),
                );
                let bundle = super::Pinvou3Bundle::paths();
                std::fs::create_dir_all(bundle.mcp_json.parent().unwrap()).unwrap();
                // Corrupt by truncation: two hand-added custom entries, no closing brace.
                let corrupt = r#"{
  "servers": {
    "my-custom-tool": {"command": "/usr/local/bin/my-tool", "args": ["--serve"]},
    "another-custom": {"command": "echo", "args": ["hi"]}"#;
                std::fs::write(&bundle.mcp_json, corrupt).unwrap();

                let run =
                    || bundle.run_mcp_startup_maintenance(&manager, |_manager| Ok(Vec::new()));
                let actions = run().unwrap();

                assert!(
                    actions.iter().any(
                        |action| action.contains("unparseable") && action.contains("backed up")
                    ),
                    "the reconcile must report the skipped boot: {actions:?}"
                );
                assert_eq!(
                    std::fs::read(&bundle.mcp_json).unwrap(),
                    corrupt.as_bytes(),
                    "the corrupt file must stay byte-identical through the whole maintenance chain"
                );
                let backups: Vec<_> = std::fs::read_dir(bundle.mcp_json.parent().unwrap())
                    .unwrap()
                    .flatten()
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("mcp.json.corrupt.")
                    })
                    .collect();
                assert_eq!(backups.len(), 1, "exactly one backup must exist");
                assert_eq!(
                    std::fs::read(backups[0].path()).unwrap(),
                    corrupt.as_bytes(),
                    "the backup must hold the original bytes"
                );

                // A persistent parse failure repeats the boot: no second backup, no rewrite.
                let actions = run().unwrap();
                assert!(actions.iter().any(|action| action.contains("unparseable")));
                assert_eq!(std::fs::read(&bundle.mcp_json).unwrap(), corrupt.as_bytes());
                let backups: Vec<_> = std::fs::read_dir(bundle.mcp_json.parent().unwrap())
                    .unwrap()
                    .flatten()
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("mcp.json.corrupt.")
                    })
                    .collect();
                assert_eq!(
                    backups.len(),
                    1,
                    "an identical corrupt file must not mint a second backup"
                );

                // Once the user repairs the file, the builtin upsert works again.
                std::fs::write(
                    &bundle.mcp_json,
                    r#"{"servers":{"my-custom-tool":{"command":"node","args":["/opt/t/run.js"]}}}"#,
                )
                .unwrap();
                run().unwrap();
                let mcp: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&bundle.mcp_json).unwrap())
                        .unwrap();
                assert!(
                    mcp["servers"].get("pinvou3").is_some(),
                    "a repaired file gets the builtin upsert again: {mcp}"
                );
                assert!(
                    mcp["servers"].get("my-custom-tool").is_some(),
                    "the upsert must keep the user's entries"
                );
            },
        );
    }

    /// Boot wiring smoke (review round-4 minor 7): the boot chain must seed
    /// the default-installed builtin and replay the feature-switch state
    /// file — deleting either wiring line at the call site turns this red.
    #[test]
    fn ensure_extracted_seeds_default_builtin_and_replays_feature_state() {
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-ensure_extracted_seeds_default_builtin_and_replays_feature_state",
            || {
                // Seed the bundle VERSION so the boot skips re-extraction and returns
                // right after the maintenance block (the code path every normal boot
                // with an unchanged bundle takes) — where the default-install seed and
                // the feature-state replay live.
                std::fs::create_dir_all(
                    super::paths::bundle_version_file()
                        .parent()
                        .expect("bundle version file parent"),
                )
                .unwrap();
                std::fs::write(super::paths::bundle_version_file(), super::BUNDLE_VERSION).unwrap();

                let bundle = super::Pinvou3Bundle::paths();
                std::fs::create_dir_all(bundle.mcp_json.parent().unwrap()).unwrap();
                let manager = crate::features::marketplace::MarketplaceManager::with_store(
                    crate::platform::credential_store::MemoryCredentialStore::default(),
                );
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();
                // Seed: the default-installed builtin has a store record.
                let store: serde_json::Value = serde_json::from_str(
                    &std::fs::read_to_string(
                        crate::platform::paths::pinvou3_home()
                            .join("marketplace")
                            .join("bundles.json"),
                    )
                    .unwrap(),
                )
                .unwrap();
                let ids: Vec<&str> = store["records"]
                    .as_array()
                    .expect("bundles.json records")
                    .iter()
                    .filter(|r| r["installed"] == true)
                    .filter_map(|r| r["id"].as_str())
                    .collect();
                assert!(
                    ids.contains(&"session-reader"),
                    "the boot seed must register the default-installed builtin: {ids:?}"
                );

                // Replay: the feature-switch state file exists after boot.
                assert!(
                    crate::platform::paths::pinvou3_home()
                        .join("marketplace")
                        .join("builtin_features.json")
                        .is_file(),
                    "the boot replay must write the feature-switch state file"
                );
            },
        );
    }

    /// The preservation contract must hold through the REAL boot chain, not
    /// just `run_mcp_startup_maintenance`: `ensure_extracted` first runs the
    /// retired-tool cleanup, whose residue probe treats a corrupt mcp.json as
    /// "residue present" and calls `uninstall` — and an uninstall that reset
    /// the file would destroy the original bytes *before* the reconcile ever
    /// got to back them up. With the refusal in `remove_from_mcp_json`, the
    /// uninstall rolls back, the corrupt file (and its single backup) survive
    /// the whole chain, and the engine builtin keys stay untouched.
    #[test]
    fn ensure_extracted_preserves_corrupt_mcp_json_bytes() {
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-ensure_extracted_preserves_corrupt_mcp_json_bytes",
            || {
                // A retired preset tool still present in the registry: the cleanup's
                // uninstall path runs against the corrupt file (probe returns true).
                let marketplace_dir = crate::platform::paths::pinvou3_home().join("marketplace");
                std::fs::create_dir_all(&marketplace_dir).unwrap();
                std::fs::write(
                    marketplace_dir.join("installed.json"),
                    r#"["data_analysis"]"#,
                )
                .unwrap();

                let bundle = super::Pinvou3Bundle::paths();
                std::fs::create_dir_all(bundle.mcp_json.parent().unwrap()).unwrap();
                let corrupt = r#"{
  "servers": {
    "my-custom-tool": {"command": "/usr/local/bin/my-tool", "args": ["--serve"], "enabled": false}
  }"#;
                std::fs::write(&bundle.mcp_json, corrupt).unwrap();
                // Seed the bundle VERSION so the boot skips re-extraction and returns
                // right after the maintenance block (the code path every normal boot
                // with an unchanged bundle takes).
                std::fs::write(super::paths::bundle_version_file(), super::BUNDLE_VERSION).unwrap();

                let manager = MarketplaceManager::with_store(
                    crate::platform::credential_store::MemoryCredentialStore::default(),
                );
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();

                assert_eq!(
                    std::fs::read(&bundle.mcp_json).unwrap(),
                    corrupt.as_bytes(),
                    "the corrupt file must stay byte-identical through the real boot chain"
                );
                let backups: Vec<_> = std::fs::read_dir(bundle.mcp_json.parent().unwrap())
                    .unwrap()
                    .flatten()
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("mcp.json.corrupt.")
                    })
                    .collect();
                assert_eq!(backups.len(), 1, "exactly one backup must exist");
                assert_eq!(
                    std::fs::read(backups[0].path()).unwrap(),
                    corrupt.as_bytes(),
                    "the backup must hold the original bytes"
                );
                let installed: serde_json::Value = serde_json::from_str(
                    &std::fs::read_to_string(marketplace_dir.join("installed.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    installed,
                    serde_json::json!(["data_analysis"]),
                    "the rolled-back uninstall must leave the registry unchanged"
                );
            },
        );
    }

    /// Round-31 review of PR #653 (pre-existing on the base): a legacy
    /// registration that aborts on one unreadable `.installed-from` marker
    /// must defer the record-dependent skill-layout legs — the flat-layout
    /// migration and the self-heal orphan sweep — to a later boot. The
    /// destructive sequence without the deferral, all within one boot of this
    /// exact chain: the import aborts (mirror incomplete, one-shot gate stays
    /// unset), the unconditional default-MCP seed then creates a READABLE
    /// bundles.json (so self-heal's missing-store fail-closed guard no longer
    /// covers the boot), the migration moves a DIFFERENT standalone upload
    /// (readable `upload:` marker) into the package layout, and the orphan
    /// sweep deletes it — no record, not a preset/CLI dir. With the deferral
    /// the upload stays put at its marked legacy location; the restart boot
    /// (marker readable again) completes the registration, performs the
    /// migration, and the heal keeps the now-registered upload. Unix-only
    /// fixture: the marker is denied with 0o000 (root probe skips loudly, the
    /// same precedent as the store's gate-latch tests).
    ///
    /// Round-32 review extension: the same failing-boot flow must also hold
    /// for the two state/path models the deferral broke, asserted on the same
    /// harness (one combined failure/retry flow with the content assertion):
    /// - P2-1 a MARKED upload that sits under a retired wecomcli name
    ///   (`wecomcli-msg`) must survive the failed-registration boot at its
    ///   legacy location — the wecom gate's legacy cleanup only retires
    ///   confirmed-unmarked cache dirs — and the recovery boot must register
    ///   and move it intact;
    /// - P2-3 the upgrade boot stamps VERSION despite the deferral, so it
    ///   must latch a pending connector-cache refresh that makes the RECOVERY
    ///   boot re-apply the gates: the moved unmarked `dws` companion then
    ///   serves the embedded bytes instead of the stale pre-upgrade content
    ///   forever (headless starts have no first-screen probe to correct the
    ///   gates).
    #[cfg(unix)]
    #[test]
    fn legacy_import_failure_defers_skill_moves_and_heal_until_recovery() {
        use std::os::unix::fs::PermissionsExt;
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-legacy_import_failure_defers_skill_moves_and_heal_until_recovery",
            || {
                let legacy = crate::platform::paths::bundle_skills_dir();
                let seed_upload = |name: &str, marker: &str| {
                    let dir = legacy.join(name);
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(
                        dir.join("SKILL.md"),
                        format!("---\nname: {name}\n---\nuser content"),
                    )
                    .unwrap();
                    std::fs::write(dir.join(super::INSTALLED_FROM_MARKER), marker).unwrap();
                    dir
                };
                // One legacy skill whose marker exists but is unreadable aborts
                // the whole import; a different standalone upload with a
                // readable marker is what the migration would move.
                let broken = seed_upload("broken-marker", "upload:broken.zip");
                let upload = seed_upload("my-upload", "upload:pkg.zip");
                // P2-1: a marked upload under a retired 0.1.9 wecomcli name —
                // registration content, not a cache dir, despite the name.
                let marked_legacy = seed_upload("wecomcli-msg", "upload:wecom.zip");
                // P2-3: an unmarked stale companion from the pre-upgrade flat
                // layout; no new-layout package exists yet.
                let stale_dws = legacy.join("dws");
                std::fs::create_dir_all(&stale_dws).unwrap();
                std::fs::write(
                    stale_dws.join("SKILL.md"),
                    "---\nname: dws\n---\nSTALE PRE-UPGRADE",
                )
                .unwrap();
                let broken_marker = broken.join(super::INSTALLED_FROM_MARKER);
                if !crate::platform::test_support::file_unreadable_or_skip(
                    &broken_marker,
                    "legacy_import_failure_defers_skill_moves_and_heal_until_recovery",
                ) {
                    return;
                }

                // Boot 1: registration aborts → the record-dependent legs are
                // deferred this boot, even though the default-MCP seed has
                // meanwhile created a readable registry. The boot is an
                // UPGRADE (VERSION still names the old bundle), so the gates
                // run and VERSION gets stamped below.
                let bundle = super::Pinvou3Bundle::paths();
                std::fs::create_dir_all(bundle.mcp_json.parent().unwrap()).unwrap();
                std::fs::create_dir_all(super::paths::bundle_version_file().parent().unwrap())
                    .unwrap();
                std::fs::write(super::paths::bundle_version_file(), "0.0.1-stale").unwrap();
                let manager = MarketplaceManager::with_store(
                    crate::platform::credential_store::MemoryCredentialStore::default(),
                );
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();

                let store = BundleStore::new();
                assert!(
                    store.file_path().is_file(),
                    "the boot seed must have created the registry — this is what \
                     defeats the self-heal missing-store fail-closed guard and \
                     makes the deferral load-bearing"
                );
                assert!(
                    upload.join("SKILL.md").is_file(),
                    "the standalone upload must stay at its marked legacy location \
                     when the registration failed"
                );
                assert!(
                    !crate::platform::paths::bundles_root()
                        .join("my-upload")
                        .exists(),
                    "the upload must not be moved into the package layout in the \
                     failed-registration boot"
                );
                assert!(
                    marked_legacy.join("SKILL.md").is_file(),
                    "P2-1: the marked upload under the retired wecomcli name must \
                     stay at its legacy location on the failed-registration boot \
                     — the gate cleanup may only retire confirmed-unmarked cache \
                     dirs, otherwise recovery cannot restore the contents"
                );
                assert!(
                    stale_dws.join("SKILL.md").is_file(),
                    "the unmarked companion must stay flat while the registration \
                     is broken (the move is record-dependent)"
                );
                let records = store.records().unwrap();
                assert!(
                    !records.iter().any(|r| r.id == "my-upload"),
                    "the aborted import must not have registered the upload"
                );
                assert_eq!(
                    std::fs::read_to_string(super::paths::bundle_version_file())
                        .unwrap()
                        .trim(),
                    super::BUNDLE_VERSION,
                    "P2-3 premise: the upgrade boot stamps VERSION despite the \
                     deferral, so the recovery boot's bundle_changed is already \
                     false"
                );

                // Restart boot (recovery): the marker is readable again — the
                // registration completes, the migration moves the upload, and
                // the self-heal keeps it (the record now exists).
                std::fs::set_permissions(&broken_marker, std::fs::Permissions::from_mode(0o644))
                    .unwrap();
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();

                let moved = crate::platform::paths::bundles_root()
                    .join("my-upload")
                    .join("skills")
                    .join("my-upload")
                    .join("SKILL.md");
                assert!(
                    moved.is_file(),
                    "the recovery boot must complete the registration and move the \
                     upload into the package layout"
                );
                let records = BundleStore::new().records().unwrap();
                assert!(
                    records.iter().any(|r| r.id == "my-upload"),
                    "the recovery boot must register the upload before the \
                     migration and heal run"
                );
                assert_eq!(
                    std::fs::read_to_string(&moved).unwrap(),
                    "---\nname: my-upload\n---\nuser content",
                    "the upload content must survive the failed-registration boot \
                     and the recovery boot byte-identically"
                );
                // P2-1 recovery: the marked legacy-named upload moves intact.
                let moved_legacy = crate::platform::paths::bundles_root()
                    .join("wecomcli-msg")
                    .join("skills")
                    .join("wecomcli-msg")
                    .join("SKILL.md");
                assert!(
                    moved_legacy.is_file(),
                    "P2-1: the recovery boot must register and move the marked \
                     legacy-named upload into the package layout"
                );
                assert_eq!(
                    std::fs::read_to_string(&moved_legacy).unwrap(),
                    "---\nname: wecomcli-msg\n---\nuser content",
                    "P2-1: the marked legacy-named upload must survive the failed \
                     boot and the recovery boot byte-identically"
                );
                // P2-3 recovery: the moved companion must serve the embedded
                // bytes — the pending refresh re-applies the dingtalk gate on
                // this boot even though bundle_changed is already false.
                let delivered = super::Pinvou3Bundle::connector_package_skills_dir("dingtalk")
                    .join("dws")
                    .join("SKILL.md");
                let embedded = super::DINGTALK_SKILLS_DIR
                    .get_file("dws/SKILL.md")
                    .expect("embedded dws SKILL.md")
                    .contents()
                    .to_vec();
                assert_eq!(
                    std::fs::read(&delivered).unwrap(),
                    embedded,
                    "P2-3: the recovery boot must re-apply the dingtalk gate so \
                     the moved flat companion serves the embedded bytes — \
                     without the carried refresh a headless start keeps serving \
                     the stale pre-upgrade content forever"
                );
                assert!(
                    super::Pinvou3Bundle::connector_package_skills_dir("dingtalk")
                        .join("dws")
                        .join("references")
                        .join("products")
                        .join("oa")
                        .join("template")
                        .join("nodes")
                        .join("condition.md")
                        .is_file(),
                    "P2-3: the carried refresh must extract the full embedded dws tree"
                );
                assert_eq!(
                    std::fs::read_to_string(super::paths::bundle_version_file())
                        .unwrap()
                        .trim(),
                    super::BUNDLE_VERSION,
                    "the recovery boot keeps the stamped bundle version"
                );
            },
        );
    }

    /// Round-38 review of PR #653 P2 (four-start staggered recovery): the
    /// round-37 forced refresh lives only in the migration boot's in-memory
    /// report, so a boot whose directory move succeeds but whose embedded
    /// rewrite fails still loses the refresh obligation. The flat cache has
    /// moved into the package (which then qualifies as fully materialized in
    /// `cli_connector_skills_materialized`), the version is already stamped,
    /// the latch was consumed two boots earlier, and nothing else forces the
    /// gates. The failing boot aborts mid-write (write-denied SKILL.md),
    /// leaving the moved pre-upgrade bytes in place; the next healthy start
    /// has no new move, no version change and no pending latch, so the gate
    /// is skipped and headless sessions keep serving the pre-upgrade skill
    /// through session skill materialization. The fix latches the refresh
    /// durably at move time and clears it only once a registration-trusted
    /// boot's gates have applied the embedded content, so the recovery start
    /// re-applies the gate and delivers the embedded bytes. Boots 1-2 keep
    /// the round-32/37 premise (the latch is consumed on registration
    /// recovery while the moves stay blocked); boots 3-4 exercise the failed
    /// rewrite and the recovery. Unix-only: the blocking fixture is a
    /// write-denied SKILL.md (0444), the `file_write_denied_or_skip`
    /// precedent.
    #[cfg(unix)]
    #[test]
    fn staggered_recovery_refreshes_connector_cache_after_a_failed_rewrite() {
        use std::os::unix::fs::PermissionsExt;
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-staggered_recovery_refreshes_connector_cache_after_a_failed_rewrite",
            || {
                let legacy = crate::platform::paths::bundle_skills_dir();
                // A different directory's unreadable marker aborts the
                // registration import for boot 1 — the pending-refresh
                // premise (the same fixture as the round-31 harness above).
                let broken = legacy.join("broken-marker");
                std::fs::create_dir_all(&broken).unwrap();
                std::fs::write(
                    broken.join("SKILL.md"),
                    "---\nname: broken-marker\n---\nuser content",
                )
                .unwrap();
                std::fs::write(
                    broken.join(super::INSTALLED_FROM_MARKER),
                    "upload:broken.zip",
                )
                .unwrap();
                // The stale unmarked dingtalk companion from the pre-upgrade
                // flat layout. Dingtalk is enabled (no disabled marker), so
                // the retirement legs keep it and only the
                // registration-trusted migration moves it; no new-layout
                // package exists yet.
                let stale_dws = legacy.join("dws");
                std::fs::create_dir_all(&stale_dws).unwrap();
                let stale_bytes = "---\nname: dws\n---\nSTALE PRE-UPGRADE";
                std::fs::write(stale_dws.join("SKILL.md"), stale_bytes).unwrap();
                let broken_marker = broken.join(super::INSTALLED_FROM_MARKER);
                if !crate::platform::test_support::file_unreadable_or_skip(
                    &broken_marker,
                    "staggered_recovery_refreshes_connector_cache_after_a_failed_rewrite",
                ) {
                    return;
                }

                let bundle = super::Pinvou3Bundle::paths();
                std::fs::create_dir_all(bundle.mcp_json.parent().unwrap()).unwrap();
                std::fs::create_dir_all(super::paths::bundle_version_file().parent().unwrap())
                    .unwrap();
                std::fs::write(super::paths::bundle_version_file(), "0.0.1-stale").unwrap();
                let manager = MarketplaceManager::with_store(
                    crate::platform::credential_store::MemoryCredentialStore::default(),
                );

                // Boot 1 (upgrade, registration fails): VERSION is stamped
                // despite the deferral and the pending refresh latches.
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();
                let latch = super::Pinvou3Bundle::skills_refresh_pending_file();
                assert!(
                    latch.is_file(),
                    "P2 premise: the failed-registration upgrade boot must \
                     latch the pending connector-cache refresh"
                );
                assert_eq!(
                    std::fs::read_to_string(stale_dws.join("SKILL.md")).unwrap(),
                    stale_bytes,
                    "the enabled connector's flat companion must survive the \
                     failed-registration boot at its legacy location"
                );

                // Boot 2 (registration recovers, migration blocked): the
                // marker is readable again, but the legacy skills dir and the
                // flat companion are read-only — every flat move fails, the
                // boot completes with the package still absent (the forced
                // gate takes the hidden branch and writes no embedded
                // content), and the latch is consumed on registration
                // success alone.
                std::fs::set_permissions(&broken_marker, std::fs::Permissions::from_mode(0o644))
                    .unwrap();
                if !crate::platform::test_support::dir_read_only_or_skip(
                    &legacy,
                    "staggered_recovery_refreshes_connector_cache_after_a_failed_rewrite",
                ) {
                    return;
                }
                std::fs::set_permissions(&stale_dws, std::fs::Permissions::from_mode(0o555))
                    .unwrap();
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();
                std::fs::set_permissions(&stale_dws, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
                std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o755)).unwrap();
                assert!(
                    !latch.is_file(),
                    "P2 premise: the consuming boot clears the latch on \
                     registration success alone, even though the migration \
                     did not complete"
                );
                assert!(
                    broken.join("SKILL.md").is_file(),
                    "the read-only legacy dir must keep the marked upload in \
                     place (its move was attempted and blocked, not skipped)"
                );
                assert_eq!(
                    std::fs::read_to_string(stale_dws.join("SKILL.md")).unwrap(),
                    stale_bytes,
                    "the read-only legacy dir must keep the flat companion's \
                     stale bytes in place"
                );
                assert!(
                    !super::Pinvou3Bundle::connector_package_skills_dir("dingtalk")
                        .join("dws")
                        .join("SKILL.md")
                        .is_file(),
                    "the blocked boot must not materialize the package — the \
                     forced gate takes the hidden branch and writes no \
                     embedded content"
                );

                // Boot 3 (migration succeeds, rewrite fails): the legacy dir
                // is writable again so the flat dws companion finally moves
                // into the package — but the moved SKILL.md itself is
                // write-denied. The migration report forces the gates on
                // this boot only (in-memory), the dingtalk gate takes the
                // visible branch and the embedded rewrite fails, aborting
                // the boot with the moved pre-upgrade bytes in place and the
                // flat source gone.
                let relocated = super::Pinvou3Bundle::connector_package_skills_dir("dingtalk")
                    .join("dws")
                    .join("SKILL.md");
                if !crate::platform::test_support::file_write_denied_or_skip(
                    &stale_dws.join("SKILL.md"),
                    "staggered_recovery_refreshes_connector_cache_after_a_failed_rewrite",
                ) {
                    return;
                }
                let boot3 =
                    bundle.ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()));
                assert!(
                    boot3.is_err(),
                    "P2 premise: the embedded rewrite of the write-denied \
                     SKILL.md must fail the migration boot"
                );
                assert!(
                    !stale_dws.exists(),
                    "the successful directory move removes the flat source \
                     even when the later rewrite fails"
                );
                assert!(
                    relocated.is_file(),
                    "the migration boot moves the flat cache into the \
                     package before the rewrite fails"
                );
                assert_eq!(
                    std::fs::read_to_string(&relocated).unwrap(),
                    stale_bytes,
                    "the failed rewrite must leave the moved pre-upgrade \
                     bytes in place"
                );
                assert!(
                    latch.is_file(),
                    "P2: the refresh obligation must outlive the failed \
                     migration boot — the move report dies with the boot, so \
                     the next healthy start would otherwise skip the gates \
                     and serve the moved pre-upgrade bytes forever"
                );
                let moved_upload = crate::platform::paths::bundles_root()
                    .join("broken-marker")
                    .join("skills")
                    .join("broken-marker")
                    .join("SKILL.md");
                assert!(
                    moved_upload.is_file(),
                    "the migration boot must also converge the registration \
                     upload the blocked boot could not move"
                );
                assert_eq!(
                    std::fs::read_to_string(&moved_upload).unwrap(),
                    "---\nname: broken-marker\n---\nuser content",
                    "the upload content must survive the staggered recovery \
                     byte-identically"
                );

                // Boot 4 (healthy): no new move, no version change and no
                // other signal — the carried latch alone must re-apply the
                // gates so the package serves the embedded version, not the
                // moved pre-upgrade content.
                std::fs::set_permissions(&relocated, std::fs::Permissions::from_mode(0o644))
                    .unwrap();
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();
                assert!(
                    !latch.is_file(),
                    "the recovery boot clears the latch only once the \
                     embedded content has been applied successfully"
                );
                let embedded = super::DINGTALK_SKILLS_DIR
                    .get_file("dws/SKILL.md")
                    .expect("embedded dws SKILL.md")
                    .contents()
                    .to_vec();
                assert_eq!(
                    std::fs::read(&relocated).unwrap(),
                    embedded,
                    "P2: a failed rewrite after the migration must not \
                     strand the moved pre-upgrade bytes — the latched \
                     recovery start re-applies the gate and delivers the \
                     embedded version"
                );
                assert!(
                    super::Pinvou3Bundle::connector_package_skills_dir("dingtalk")
                        .join("dws")
                        .join("references")
                        .join("products")
                        .join("oa")
                        .join("template")
                        .join("nodes")
                        .join("condition.md")
                        .is_file(),
                    "P2: the latched recovery start must extract the full \
                     embedded dws tree"
                );
            },
        );
    }

    /// Round-32 review of PR #653 P2-2: a disconnected connector's flat cache
    /// must be retired even on a boot whose registration import aborted on a
    /// DIFFERENT directory's unreadable marker. The record-dependent moves
    /// stay deferred (round-31), but the confirmed-unmarked retirement is
    /// registration-independent: `bundle/skills/lark-shared` left in place
    /// keeps flowing into session skill composition (`skill_source_dirs`
    /// ends with the flat dir and a merely-disconnected connector is not
    /// automatically unavailable for a session scope), so its instructions
    /// would still reach sessions after Feishu was disconnected. Marked dirs
    /// and unreadable classifications are preserved for the recovery boot.
    #[cfg(unix)]
    #[test]
    fn legacy_import_failure_still_retires_disconnected_flat_cache() {
        use std::os::unix::fs::PermissionsExt;
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-legacy_import_failure_still_retires_disconnected_flat_cache",
            || {
                let legacy = crate::platform::paths::bundle_skills_dir();
                // Feishu disconnected (the persistent gate marker).
                std::fs::write(
                    crate::platform::paths::pinvou3_home().join("feishu_disabled"),
                    b"",
                )
                .unwrap();
                // Stale unmarked flat lark cache from the pre-migration layout.
                let lark = legacy.join("lark-shared");
                std::fs::create_dir_all(&lark).unwrap();
                std::fs::write(lark.join("SKILL.md"), "STALE lark-shared instructions").unwrap();
                // A DIFFERENT directory's unreadable marker aborts the
                // registration import for this boot.
                let broken = legacy.join("broken-marker");
                std::fs::create_dir_all(&broken).unwrap();
                std::fs::write(
                    broken.join("SKILL.md"),
                    "---\nname: broken-marker\n---\nuser content",
                )
                .unwrap();
                std::fs::write(
                    broken.join(super::INSTALLED_FROM_MARKER),
                    "upload:broken.zip",
                )
                .unwrap();
                let broken_marker = broken.join(super::INSTALLED_FROM_MARKER);
                if !crate::platform::test_support::file_unreadable_or_skip(
                    &broken_marker,
                    "legacy_import_failure_still_retires_disconnected_flat_cache",
                ) {
                    return;
                }

                // Boot 1: registration aborts — the marked upload must survive
                // (classification unavailable), the confirmed-unmarked
                // disconnected cache must be retired anyway.
                let bundle = super::Pinvou3Bundle::paths();
                std::fs::create_dir_all(bundle.mcp_json.parent().unwrap()).unwrap();
                std::fs::write(super::paths::bundle_version_file(), super::BUNDLE_VERSION).unwrap();
                let manager = MarketplaceManager::with_store(
                    crate::platform::credential_store::MemoryCredentialStore::default(),
                );
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();

                assert!(
                    !lark.exists(),
                    "P2-2: the confirmed-unmarked disconnected flat cache must be \
                     retired even on the failed-registration boot — left in place \
                     it keeps reaching sessions through the flat-layout fallback"
                );
                assert!(
                    broken.join("SKILL.md").is_file(),
                    "the marked upload whose marker is unreadable must be \
                     preserved on the failed-registration boot"
                );

                // Recovery: the marker is readable again — the registration
                // completes and the preserved upload moves intact.
                std::fs::set_permissions(&broken_marker, std::fs::Permissions::from_mode(0o644))
                    .unwrap();
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();

                let moved = crate::platform::paths::bundles_root()
                    .join("broken-marker")
                    .join("skills")
                    .join("broken-marker")
                    .join("SKILL.md");
                assert!(
                    moved.is_file(),
                    "the recovery boot must register and move the preserved upload"
                );
                assert_eq!(
                    std::fs::read_to_string(&moved).unwrap(),
                    "---\nname: broken-marker\n---\nuser content",
                    "the preserved upload content must survive byte-identically"
                );
            },
        );
    }

    /// PR #808 review P2: an existing configured home upgraded across a
    /// skill-tree-only content change has a complete, visible connector cache
    /// (no `dingtalk_disabled` marker + all dws dirs materialized) AND a
    /// stale `bundle/VERSION`. The gate is `bundle_changed || !show` — the
    /// `bundle_changed` half must alone re-apply the skills, because skill
    /// trees are excluded from `BUNDLE_INSTRUCTIONS_HASH` and the semantic
    /// BUNDLE_VERSION bump is their only invalidation channel. Dropping that
    /// half would keep serving pre-upgrade reference bytes to every session
    /// composition (including the windowless CLI host), which copies this
    /// cache recursively.
    #[test]
    fn ensure_extracted_refreshes_visible_dingtalk_skills_on_version_change() {
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-refreshes_visible_dingtalk_skills_on_version_change",
            || {
                let bundle = super::Pinvou3Bundle::paths();
                // Existing home: materialize the cache so the boot-time cache
                // probe reports visible — without a version change this boot
                // would skip apply_dingtalk_skills entirely.
                bundle.apply_dingtalk_skills(true).unwrap();
                let delivered = super::Pinvou3Bundle::connector_package_skills_dir("dingtalk")
                    .join("dws")
                    .join("references")
                    .join("products")
                    .join("oa")
                    .join("template")
                    .join("nodes")
                    .join("condition.md");
                assert!(delivered.is_file(), "dws condition.md must be delivered");
                let embedded = super::DINGTALK_SKILLS_DIR
                    .get_file("dws/references/products/oa/template/nodes/condition.md")
                    .expect("embedded dws condition.md")
                    .contents()
                    .to_vec();
                // Simulate the pre-upgrade bytes the old bundle shipped.
                std::fs::write(&delivered, b"stale pre-upgrade example bytes\n").unwrap();
                // VERSION still names the old bundle: only bundle_changed can
                // drive the refresh.
                std::fs::create_dir_all(super::paths::bundle_version_file().parent().unwrap())
                    .unwrap();
                std::fs::write(super::paths::bundle_version_file(), "0.0.1-stale").unwrap();

                let manager = crate::features::marketplace::MarketplaceManager::with_store(
                    crate::platform::credential_store::MemoryCredentialStore::default(),
                );
                bundle
                    .ensure_extracted_with_marketplace(&manager, |_manager| Ok(Vec::new()))
                    .unwrap();

                assert_eq!(
                    std::fs::read(&delivered).unwrap(),
                    embedded,
                    "the version bump must refresh the delivered reference bytes \
                     even though the cache was complete and visible"
                );
                assert_eq!(
                    std::fs::read_to_string(super::paths::bundle_version_file())
                        .unwrap()
                        .trim(),
                    super::BUNDLE_VERSION,
                    "the boot must stamp the new bundle version"
                );
            },
        );
    }

    /// #522 回归:禁用/隐藏残留可能只存在于 scope 收敛后的单一 disabled_bundles.json
    /// (旧 disabled_connectors.json 只读保留、新写入不再产生)。探测漏掉该文件会把
    /// 「仅禁用/隐藏集有残留」的退役工具误判干净,启动清理被整体跳过,陈旧条目继续
    /// 误隐藏未来同名重装。
    #[test]
    fn residue_probe_covers_disabled_bundles_layout() {
        crate::platform::test_support::with_temp_home("pinvou3-residue-probe", || {
            // 前置:所有清理面干净时探测不得误报。
            assert!(!super::Pinvou3Bundle::marketplace_tool_residue_present(
                "data_analysis"
            ));
            std::fs::write(
                crate::platform::paths::pinvou3_home().join("disabled_bundles.json"),
                r#"{"scopes":{"plain":["data_analysis"]},"hidden_scopes":{"code":["data_analysis"]}}"#,
            )
            .unwrap();
            assert!(
                super::Pinvou3Bundle::marketplace_tool_residue_present("data_analysis"),
                "残留仅在 disabled_bundles.json 时探测必须报有残留"
            );
        });
    }

    /// 旧布局 disabled_connectors.json 不探测:其内容在首个 scope 读路径「读到即
    /// 迁移」并进统一 disabled_bundles.json,此后只剩死数据(uninstall 与 scope
    /// 写方都不再碰它)——探测它只会对已迁移用户产生永不收敛的误报(评审轮 #580:
    /// 每次启动白跑一遍完整 uninstall)。活残留由统一文件面覆盖。
    #[test]
    fn residue_probe_ignores_dead_legacy_disabled_file() {
        crate::platform::test_support::with_temp_home("pinvou3-residue-legacy", || {
            // 最老形态:裸数组 = plain scope(旧版真实用户落盘)。
            std::fs::write(
                crate::platform::paths::pinvou3_home().join("disabled_connectors.json"),
                r#"["data_analysis"]"#,
            )
            .unwrap();
            assert!(
                !super::Pinvou3Bundle::marketplace_tool_residue_present("data_analysis"),
                "legacy 死数据不得触发探测:其内容已由迁移并进统一文件"
            );
        });
    }

    /// 禁用落盘存在但读失败(权限/损坏)必须保守视为有残留——宁可误报(多跑一次
    /// 幂等清理)也不漏报。以同名目录制造 read_to_string 的读失败路径。
    #[test]
    fn residue_probe_treats_unreadable_disabled_file_as_residue() {
        crate::platform::test_support::with_temp_home("pinvou3-residue-unreadable", || {
            std::fs::create_dir_all(
                crate::platform::paths::pinvou3_home().join("disabled_bundles.json"),
            )
            .unwrap();
            assert!(
                super::Pinvou3Bundle::marketplace_tool_residue_present("data_analysis"),
                "禁用落盘存在但读失败时探测必须保守报有残留"
            );
        });
    }

    /// #522 端到端:退役工具的残留只落在 disabled_bundles.json 时,探测必须报有残留
    /// (否则清理被整体跳过、陈旧禁用条目永驻),且清理把 plain/code 的 disabled 与
    /// hidden 陈旧条目一并清掉,其它工具的条目与 scope 初始化登记原样保留。
    #[test]
    fn cleanup_scrubs_disabled_bundles_only_residue() {
        crate::platform::test_support::with_temp_home("pinvou3-residue-cleanup", || {
            std::fs::write(
                crate::platform::paths::pinvou3_home().join("disabled_bundles.json"),
                r#"{"scopes":{"plain":["data_analysis"],"code":["weather"]},"hidden_scopes":{"code":["data_analysis"]},"initialized":["plain","code"]}"#,
            )
            .unwrap();

            super::Pinvou3Bundle::paths()
                .cleanup_removed_marketplace_tools()
                .unwrap();

            let file: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(
                    crate::platform::paths::pinvou3_home().join("disabled_bundles.json"),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(
                file["scopes"]["plain"],
                serde_json::json!([]),
                "plain 禁用集里的退役条目必须被清掉"
            );
            assert_eq!(
                file["scopes"]["code"],
                serde_json::json!(["weather"]),
                "其它工具的禁用条目必须原样保留"
            );
            assert_eq!(
                file["hidden_scopes"]["code"],
                serde_json::json!([]),
                "code 隐藏集里的退役条目必须被清掉"
            );
            let initialized = file["initialized"].as_array().unwrap();
            assert!(
                initialized.contains(&serde_json::json!("plain"))
                    && initialized.contains(&serde_json::json!("code")),
                "清理不得改动 scope 初始化登记: {initialized:?}"
            );
        });
    }

    /// The consent rows both cleanup tests seed: the pack deny-disabled in
    /// the plain scope and hidden there too.
    const DISABLED_ROWS: &str =
        r#"{"scopes":{"plain":["data_analysis"]},"hidden_scopes":{"plain":["data_analysis"]}}"#;

    /// Parse `disabled_bundles.json` from disk and pin both consent rows —
    /// the cleanup tests' shared assertion plumbing.
    fn assert_disabled_rows(path: &std::path::Path, scopes: &[&str], hidden: &[&str], ctx: &str) {
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(file["scopes"]["plain"], serde_json::json!(scopes), "{ctx}");
        assert_eq!(
            file["hidden_scopes"]["plain"],
            serde_json::json!(hidden),
            "{ctx}"
        );
    }

    /// When the uninstall rolls back wholesale because
    /// mcp.json refuses the reset (byte-preservation contract see
    /// ensure_extracted_preserves_corrupt_mcp_json_bytes), the transaction
    /// rollback restores the record/dirs/stores wholesale — the pack is still
    /// installed and live, so its disabled/hidden rows are the user's CURRENT
    /// consent, not residue, and the outer cleanup step must keep them
    /// (stripping them would silently re-enable the still-registered pack).
    /// The residue probe keys on the record, so the next startup retries the
    /// whole sweep; the retry leg (after mcp.json is repaired) still clears
    /// the residue rows per the #522 contract. Reverting the strip to
    /// "execute regardless of the uninstall outcome" turns this case red.
    #[test]
    fn cleanup_keeps_consent_rows_when_uninstall_rolls_back() {
        crate::platform::test_support::with_temp_home("pinvou3-residue-rollback", || {
            let home = crate::platform::paths::pinvou3_home();
            let marketplace_dir = home.join("marketplace");
            std::fs::create_dir_all(&marketplace_dir).unwrap();
            std::fs::write(
                marketplace_dir.join("installed.json"),
                r#"["data_analysis"]"#,
            )
            .unwrap();
            let disabled = home.join("disabled_bundles.json");
            std::fs::write(&disabled, DISABLED_ROWS).unwrap();
            let bundle = super::Pinvou3Bundle::paths();
            std::fs::create_dir_all(bundle.mcp_json.parent().unwrap()).unwrap();
            let corrupt = r#"{"servers":{"mine":{"command":"x""#;
            std::fs::write(&bundle.mcp_json, corrupt).unwrap();

            bundle.cleanup_removed_marketplace_tools().unwrap();

            // Uninstall rollback: the record and mcp.json stay untouched (the
            // byte-preservation contract does not change for cleanup).
            let installed: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(marketplace_dir.join("installed.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(
                installed,
                serde_json::json!(["data_analysis"]),
                "the record must survive the rollback verbatim"
            );
            assert_eq!(
                std::fs::read(&bundle.mcp_json).unwrap(),
                corrupt.as_bytes(),
                "the corrupt mcp.json must stay byte-identical"
            );
            // The pack is still installed: the disabled/hidden rows are
            // current consent, the rollback path must not clear them.
            assert_disabled_rows(
                &disabled,
                &["data_analysis"],
                &["data_analysis"],
                "rollback keeps the pack installed: both consent rows must survive \
                 (clearing them silently re-enables)",
            );

            // Retry leg: with mcp.json repaired, the next cleanup completes
            // the retirement and only then clears the residue rows.
            std::fs::write(&bundle.mcp_json, r#"{"servers":{}}"#).unwrap();
            bundle.cleanup_removed_marketplace_tools().unwrap();
            assert_disabled_rows(
                &disabled,
                &[],
                &[],
                "the retired entry and its hidden residue must be cleared once \
                 the uninstall succeeds",
            );
        });
    }

    /// A same-id import in ANOTHER process registers
    /// its deny-first rows BEFORE landing (the pre-land gate), and the
    /// per-id import lock is process-local — the sweep's vacuous-uninstall
    /// retry leg would strip those fresh rows as "residue", re-enabling the
    /// pack as it lands. The landing journal mark is written before the
    /// registration and is cross-process visible: while it is present the
    /// consent-row strip defers to the next startup. The sweep holds the
    /// landing lease across the probe and the strip, so the §3.2
    /// check-then-act family does not apply here; what the probe really
    /// covers is a mark the same-boot reconcile could not yet resolve — a
    /// crashed import or a failed mark clear — whose recovery may still
    /// complete the landing, so deferring is load-bearing.
    #[test]
    fn cleanup_defers_consent_strip_while_a_same_id_import_is_mid_landing() {
        crate::platform::test_support::with_temp_home("pinvou3-residue-import-defer", || {
            let home = crate::platform::paths::pinvou3_home();
            let marketplace_dir = home.join("marketplace");
            std::fs::create_dir_all(&marketplace_dir).unwrap();
            // No install record: the concurrent import below has registered
            // rows but not landed — the exact state the probe exists for.
            let disabled = home.join("disabled_bundles.json");
            std::fs::write(&disabled, DISABLED_ROWS).unwrap();
            let bundle = super::Pinvou3Bundle::paths();
            std::fs::create_dir_all(bundle.mcp_json.parent().unwrap()).unwrap();
            std::fs::write(&bundle.mcp_json, r#"{"servers":{}}"#).unwrap();
            // Plant what mark_landing writes (the import is mid-landing).
            let mark =
                crate::features::marketplace::plugin_import::landing_mark_path("data_analysis");
            std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
            std::fs::write(&mark, "pending\n").unwrap();
            // The defer must cover the deletion legs
            // too — a same-id import in its landing→registration gap has no
            // record yet, so the record-only re-probes below the strip would
            // delete its just-landed dir. Plant both deletion targets.
            let pack_dir = crate::platform::paths::bundles_root().join("data_analysis");
            std::fs::create_dir_all(&pack_dir).unwrap();
            std::fs::write(pack_dir.join("plugin.json"), b"{}").unwrap();
            let mcp_dir = crate::platform::paths::bundle_mcp_servers_dir().join("data_analysis");
            std::fs::create_dir_all(&mcp_dir).unwrap();
            std::fs::write(mcp_dir.join("server.py"), b"pass").unwrap();

            bundle.cleanup_removed_marketplace_tools().unwrap();

            assert_disabled_rows(
                &disabled,
                &["data_analysis"],
                &["data_analysis"],
                "the consent strip (both rows) must defer while an import for \
                 the id is mid-landing",
            );
            assert!(
                pack_dir.is_dir() && mcp_dir.is_dir(),
                "the deletion legs must defer with the strip — a just-landed pack dir must not be deleted behind the record-only re-probe"
            );

            // Mark gone (the import finished, or crashed and the startup
            // reconciliation resolved it): the retry leg proceeds (#522).
            std::fs::remove_file(&mark).unwrap();
            bundle.cleanup_removed_marketplace_tools().unwrap();
            assert_disabled_rows(
                &disabled,
                &[],
                &[],
                "without the in-flight mark the retry leg strips both residue rows",
            );
            assert!(
                !pack_dir.exists() && !mcp_dir.exists(),
                "the retry leg runs the deletion legs the deferred call skipped"
            );
        });
    }

    /// #522 结构性回归:退役清理的禁用/隐藏残留必须走 scope 模块的单临界区 RMW
    /// 助手,extraction.rs 不得再内联「load → 内存 retain → 条件 save」两段独立取锁
    /// 的落盘写法(两段之间并发写方的更新会被旧快照整表覆盖)。源码钉扎与
    /// platform::filesystem 的同类测试同一风格;探测词拼接构造,避免测试源码自匹配。
    #[test]
    fn disabled_cleanup_has_no_inline_two_phase_scope_writes() {
        let source = include_str!("extraction.rs");
        let load = ["load_disabled", "_bundles_for"].concat();
        let save = ["save_disabled", "_bundles_for"].concat();
        let helper = ["remove_bundle_from", "_disabled_scopes"].concat();
        assert_eq!(
            source.matches(&load).count(),
            0,
            "退役清理不得内联 scope 禁用集读取:统一走 scope 模块单临界区 RMW 助手"
        );
        assert_eq!(
            source.matches(&save).count(),
            0,
            "退役清理不得内联 scope 禁用集写方:统一走 scope 模块单临界区 RMW 助手"
        );
        assert!(
            source.matches(&helper).count() >= 1,
            "退役清理必须调用 scope 模块的单临界区 RMW 助手清理所有 scope 残留"
        );
    }

    /// `load_mcp_json_for_repair` runs INSIDE the
    /// mcp.lock critical section on the every-boot builtin upsert. A planted
    /// FIFO at the mcp.json path must be refused by the hardened read
    /// without blocking the lock holder (the raw `read_to_string` behind the
    /// old `is_file()` probe wedged every mcp.json reader/writer sharing the
    /// home). The bounded worker makes a regression to the raw read fail the
    /// test instead of hanging the suite, mirroring the migration pin.
    #[test]
    #[cfg(unix)]
    fn mcp_repair_loader_refuses_a_planted_fifo() {
        crate::platform::test_support::with_temp_home("pinvou3-mcp-repair-fifo", || {
            let mcp_path = crate::platform::paths::bundle_mcp_json();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            crate::platform::paths::tests::plant_fifo(&mcp_path);
            let bundle = super::Pinvou3Bundle::paths();

            let value = crate::platform::test_support::run_bounded_worker_or_abort(
                "the in-lock mcp repair loader still blocks on a planted FIFO",
                move || bundle.load_mcp_json_for_repair(),
            );
            assert_eq!(
                value,
                serde_json::json!({"servers": {}}),
                "a planted FIFO must fall back to the empty skeleton, not block"
            );
        });
    }

    /// Both legs of the compare-write go through the hardened private-data
    /// primitives — a planted symlink at the target must be refused (the
    /// raw `fs::write` follows the link and clobbers its victim with bundle
    /// content), and a planted FIFO must be refused without hanging the
    /// boot thread. The FIFO leg runs in a bounded worker so a regression
    /// to the raw read fails the test instead of hanging the suite.
    #[test]
    #[cfg(unix)]
    fn write_if_changed_refuses_planted_symlink_and_fifo_targets() {
        let bundle = super::Pinvou3Bundle::paths();
        let temp = tempfile::tempdir().unwrap();

        // Symlink leg.
        let victim = temp.path().join("victim.txt");
        std::fs::write(&victim, b"do not clobber").unwrap();
        let link = temp.path().join("link.txt");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        let result = bundle.write_if_changed(&link, "bundle content");
        assert!(
            result.is_err(),
            "a planted symlink target must be refused: {result:?}"
        );
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"do not clobber".to_vec(),
            "the symlink victim must stay untouched"
        );

        // FIFO leg.
        let fifo = temp.path().join("target.fifo");
        crate::platform::paths::tests::plant_fifo(&fifo);
        crate::platform::test_support::assert_refused_without_hanging(
            "write_if_changed on a planted FIFO",
            move || bundle.write_if_changed(&fifo, "bundle content").is_err(),
        );
    }

    /// 下架技能清理的数据保底：`.installed-from` 标记读取被拒（planted symlink /
    /// FIFO）时目录必须原样保留。main 的 `read_to_string` 穿透 symlink 读到
    /// `upload:` 内容会据此保护；硬化的不穿透读把这一类变成 Err——若 fail-open
    /// 成"空标记=裸残留"口径，用户上传的同名技能连同全部内容会被误删。
    #[test]
    #[cfg(unix)]
    fn cleanup_removed_marketplace_skills_preserves_dir_when_marker_read_refused() {
        crate::platform::test_support::with_temp_home(
            "pinvou3-bundle-cleanup_removed_marketplace_skills_preserves_dir_when_marker_read_refused",
            || {
                let bundle = super::Pinvou3Bundle::paths();
                std::fs::create_dir_all(&bundle.skills_dir).unwrap();

                // Symlink 腿：marker 指向别处的 upload: 记录，目录内有用户内容。
                let uploaded = bundle.skills_dir.join("brainstorming");
                std::fs::create_dir_all(&uploaded).unwrap();
                std::fs::write(uploaded.join("SKILL.md"), "# user-uploaded skill\n").unwrap();
                let victim = crate::platform::paths::pinvou3_home().join("elsewhere-marker.txt");
                std::fs::write(&victim, "upload:my.zip").unwrap();
                std::os::unix::fs::symlink(&victim, uploaded.join(".installed-from")).unwrap();

                // FIFO 腿：非 regular 标记同样必须保留目录（硬化读无阻塞拒绝，不会挂起）。
                let fua = bundle.skills_dir.join("pua");
                std::fs::create_dir_all(&fua).unwrap();
                std::fs::write(fua.join("SKILL.md"), "# user content\n").unwrap();
                crate::platform::paths::tests::plant_fifo(&fua.join(".installed-from"));

                bundle.cleanup_removed_marketplace_skills().unwrap();

                assert!(
                    uploaded.exists(),
                    "marker 读取被拒时必须保留目录，不得误删用户内容"
                );
                assert_eq!(
                    std::fs::read_to_string(uploaded.join("SKILL.md")).unwrap(),
                    "# user-uploaded skill\n",
                    "保留的目录内容必须原样"
                );
                assert!(fua.exists(), "FIFO 标记同样必须保留目录");
            },
        );
    }
}
