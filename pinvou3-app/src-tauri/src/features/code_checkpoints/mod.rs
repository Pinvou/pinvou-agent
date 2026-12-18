// architecture-guard: allow-target-cfg -- restore 清理失败回填密钥与模板符号链接夹具的 cfg(unix) 白盒测试留在 features 层：需就地断言影子 index 的 purge/放回行为并按平台 API 构造符号链接夹具，属测试宿主选择而非平台业务差异
//! 代码会话 checkpoint：每轮用户消息（turn）开始时对执行根做快照，支持回滚。
//!
//! 移植自 fork 分支 `qiuYliangM/feat-full-code-mode` 提交 `32b5fdf9e` 的
//! `code_sessions/checkpoints.rs`（设计文档 `docs/code-mode-改动随对话回退-设计.md`
//! §3），砍掉 ACP 钩子、仅保留品悟原生 code 车道。与 feat 分支的差异：
//! - 模块落位改为 `features/code_checkpoints`（main 无 `code_sessions` 拆分）；
//! - Turn-count semantics corrected: counting by `role == "user"` on the feat
//!   branch would include tool_result entries; the counter in `turns` (a
//!   private module) instead reads the base era list
//!   `user_turn_prompt_indices` (historically matched fork `8cc61b609`'s
//!   single-message `is_user_turn_prompt` form, since retired).
//!
//! 快照策略：**每会话一个影子 git 仓库**（shadow git-dir 落账本根
//! `checkpoints/repo`，`--work-tree` 指向执行根）。
//!
//! 选型论证（对比任务书给出的两条路线）：
//! - 「git 项目记 HEAD + diff patch，非 git 项目复制被写文件」需要两条恢复路径，
//!   且非 git 分支要精确还原必须在本轮写类工具执行**前**拦截拿到原始内容——拦截
//!   点在 Engine 工具循环（CodeWhale fork）内，越出 app 侧边界；事后补复制拿不到
//!   原始内容，根本不可行。
//! - 影子仓库对 git/非 git 执行根一视同仁；所有 git 写操作都带 `--git-dir=<影子>`，
//!   **从不触碰用户项目自己的 `.git`**（不动 index/stash/ref，比 stash/apply 安全）；
//!   内容寻址天然去重；每条 checkpoint 一个 `refs/checkpoints/<id>` ref 保持对象
//!   可达，LRU 裁剪 = 删索引条目 + 删 ref + 后台 gc。
//! - 已知限制：被 gitignore（含影子 exclude 列表）排除的文件不进入快照，恢复时
//!   不会删除 turn 中新建的此类文件；`clean -fd` 不用 `-x`，避免误删 node_modules。
//!
//! 数据布局（账本根下，与审计/产物同体系；会话删除时随私有目录整体清理）：
//! ```text
//! <ledger>/checkpoints/
//!   repo/        # 影子 git-dir（objects/refs/index/info/exclude）
//!   index.json   # CheckpointIndex { version, entries }，按创建顺序，上限 100
//! ```
//!
//! 恢复语义：`read-tree <commit>` + `checkout-index -f -a` 把快照内容写回执行根，
//! `clean -fd` 删除快照后新建的文件；恢复前先自动打一个「回滚点」快照，回滚可反悔。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::sync::atomic::AtomicU64;

mod platform;
pub(crate) mod turns;

pub use platform::CheckpointWorkspaceBusy;
pub(crate) use turns::count_user_turns;
pub use turns::count_user_turns_in_json;

/// 每会话保留的 checkpoint 上限（LRU，超出裁掉最老条目）。条目数远大于旧值
/// （20）是安全的：影子仓库对象按内容寻址天然去重（未变更的树复用上一
/// 提交），提升上限的边际存储成本很小；字节总量由 [`MAX_SHADOW_REPO_BYTES`]
/// 单独把守，不会因条目上限放松而失守。
const MAX_CHECKPOINTS: usize = 100;
/// Cap on the diff preview's patch text (truncated beyond it; the `changes`
/// list is unaffected).
///
/// Module-private on purpose: the cap is applied where the patch is produced
/// and the `patchTruncated` flag travels with the data, so a patch renderer
/// never needs this constant. Keep it private unless a consumer actually
/// imports it — a speculative `pub` here is how a surface the dead-code
/// cleanups removed comes back without a reader.
const DIFF_PATCH_LIMIT: usize = 512 * 1024;
/// Bound on one `diff --cached --raw` record (including its newline) while
/// the change list is streamed out of its spill file by
/// [`read_raw_status_changes`]. The list is the rollback confirmation's
/// authoritative inventory and must be complete, so it carries no
/// aggregate byte bound at all: snapshot admission limits the entry count
/// ([`SIZE_WALK_MAX_ENTRIES`]) and the content bytes
/// ([`MAX_WORKSPACE_BYTES_FOR_SNAPSHOT`]) but not pathname bytes, and
/// `diff_checkpoint` does not re-admit the current tree, so no constant on
/// the listing's total size can be made consistent with what admission
/// lets through (a review probe measured 72.5 MB from 160,000 admitted
/// entries with 419-byte paths against the former 64 MiB). What does need
/// a bound is the single record resident in memory while it is parsed: a
/// record is the fixed fields (two modes, two object names, a status —
/// about 150 bytes even with full SHA-256 names) plus one path, or two for
/// a rename/copy, and a path is bounded by the OS, not by admission —
/// 4096 bytes on Linux, 1024 on macOS, 32767 UTF-16 units on Windows with
/// long paths (about 98 KB as UTF-8). With `core.quotepath=false` git still
/// C-quotes quotes, backslashes and control characters, each byte to at
/// most four, so the largest representable record is two fully escaped
/// Windows paths, about 786 KB. 1 MiB is above every representable record
/// on every supported platform, so no admitted inventory can reach it;
/// crossing it is corrupt or runaway git output and is reported as an
/// error rather than parsed as a path. The restore path's NUL-separated
/// `ls-files` listing reader ([`for_each_listing_record`]) shares this
/// bound for the same reason: a record is fixed fields plus one path.
const RAW_STATUS_RECORD_LIMIT: usize = 1024 * 1024;
/// 执行根体积门（对齐底座 snapshot 的 DEFAULT_MAX_WORKSPACE_BYTES_FOR_SNAPSHOT）：
/// 超过 2GB 的目录不做快照——每轮全量 `add -A` 的 IO/CPU 与影子仓库存储都不
/// 划算，该会话如实没有回退入口（设计 §5 降级语义）。
const MAX_WORKSPACE_BYTES_FOR_SNAPSHOT: u64 = 2 * 1024 * 1024 * 1024;
/// 体积估算的条目数上限（超出按超限处理，防止巨型目录树把估算本身变成负担）。
const SIZE_WALK_MAX_ENTRIES: usize = 200_000;
/// 影子仓库存储预算（对齐底座 MAX_SNAPSHOT_SIZE_MB）：LRU 裁条目不裁字节，
/// 大文件项目单靠条目数守不住体积；超出时裁到一半条目并 gc 收敛。
const MAX_SHADOW_REPO_BYTES: u64 = 500 * 1024 * 1024;

/// 影子仓库的 exclude 列表：与 workspace 浏览的忽略目录对齐，避免把依赖/构建
/// 产物纳入快照（git 项目自身的 .gitignore 会被影子仓库自然尊重，无需重复）。
/// `.Pinvou-Icase-Probe-*` 是 `fs_is_case_insensitive` 的探针文件：同根另一
/// 会话的快照可能在探针存活的毫秒窗口内 `add -A` 把它卷进快照，显式排除。
const SHADOW_EXCLUDES: &[&str] = &[
    ".git/",
    ".hg/",
    ".svn/",
    "node_modules/",
    "target/",
    "dist/",
    "build/",
    ".next/",
    ".cache/",
    "__pycache__/",
    ".venv/",
    "venv/",
    ".Pinvou-Icase-Probe-*",
];

/// 敏感文件模式：秘密实际居住的约定位置（.env.local 系、证书/私钥本体、
/// 含 token 的包管理凭据）。原文不进快照、不进 diff 预览——非 git 执行根
/// （临时会话、未初始化目录）没有 .gitignore 兜底，`add -A` 会把它们快照进
/// 影子 objects。匹配恒为大小写不敏感（exclude 用字符类、purge 用 `:(icase)`、
/// 过滤用 ASCII 折叠），`.ENV`/`ID_RSA` 等变体同样命中。收窄的取舍：
/// .env.example/.env.sample/id_rsa.pub 等常被有意提交的示例/公钥照常进快照、
/// 随回退恢复；.env.production 等约定文件仍会进快照（其内容通常可提交）。
/// 扩展名对齐 file_ingest.rs 的 secret 分类
/// （key/pem/p12/pfx/keystore/jks/gpg/pgp）与 gitleaks 的私钥约定。
/// 与 `platform/path_policy.rs` 的 `BLOCKED_COMPONENTS` 刻意不同步:那是
/// 「手机/模型上下文禁入」语义(逐组件、含 .envrc/.pgpass 等从不该出本地
/// 的文件),本清单是「gitignore 模式、允许 .env.production 等可提交约定
/// 文件」语义。新增凭据名时两侧都要评估,不要从一侧推导另一侧
/// (round-5 复审 S06:两清单已在其语义边界内各自演化)。
/// 代价是这些文件不随回退恢复，属可接受取舍（设计文档已知限制有记录）。
const SECRET_EXCLUDES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.*.local",
    ".npmrc",
    ".netrc",
    "credentials.json",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "*.pkcs12",
    "*.keystore",
    "*.jks",
    "*.kdbx",
    "*.gpg",
    "*.pgp",
    "id_rsa",
    "id_ed25519",
    "id_dsa",
    "id_ecdsa",
];

/// 把敏感模式转成大小写不敏感的 gitignore 模式：ASCII 字母逐个展开为 `[xX]`
/// 字符类，其余字符（`.`/`_`/数字/`*`）原样保留。info/exclude 的匹配大小写
/// 行为由影子仓库 core.ignorecase 决定（按执行根文件系统探测，见 ensure_repo），
/// 字符类让秘密排除在大小写敏感文件系统上同样命中 `.ENV`/`ID_RSA` 等变体，
/// 而 core.ignorecase 不被强制——`Makefile`/`makefile` alias 语义不受影响
/// （评审 B1/M1 的最终口径）。
fn icase_gitignore_pattern(pattern: &str) -> String {
    pattern
        .chars()
        .map(|character| match character.to_ascii_lowercase() {
            lower @ 'a'..='z' => format!("[{lower}{}]", lower.to_ascii_uppercase()),
            other => other.to_string(),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckpointKind {
    /// turn 开始时的自动快照。
    Turn,
    /// 恢复前自动打的「回滚点」快照（保证回滚可反悔）。
    PreRestore,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointMeta {
    /// 稳定 id（`c<序号>-<纳秒>`），前端回滚/diff 时回传。
    pub id: String,
    /// 第几个用户 turn（1-based）；计数失败时为 None，前端按顺序兜底对齐。
    pub turn: Option<u32>,
    pub kind: CheckpointKind,
    /// Display label. Always present on the wire; write-side values go
    /// through `normalize_checkpoint_label` (trim + 80-char cap counted by
    /// chars so a CJK label never splits). Reads are `serde(default)` for
    /// compatibility: main-era indexes carry no `label` key, and a missing
    /// key would fail the whole index parse into the quarantine branch,
    /// which rebuilds from an empty index — an upgrade that loses history.
    #[serde(default)]
    pub label: String,
    /// 影子仓库中的 commit sha（orphan commit，互不为父子）。
    pub commit: String,
    pub created_at: i64,
    // 注：`label` 一路经 normalize_checkpoint_label 持久化（见 create_checkpoint
    // 与 create_checkpoint_preserving）；更早的索引缺 `label` 键时由字段上的
    // serde(default) 兜底，无需迁移。
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckpointIndex {
    version: u32,
    #[serde(default)]
    entries: Vec<CheckpointMeta>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointChange {
    pub path: String,
    /// `added` / `modified` / `deleted` / `renamed` / `copied` / `other`
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointDiff {
    pub checkpoint: CheckpointMeta,
    /// 从快照到当前执行根的变更清单（即「回滚将撤销的变更」）。
    pub changes: Vec<CheckpointChange>,
    /// Unified diff text (possibly truncated; empty when the caller asked to
    /// skip patch generation).
    pub patch: String,
    pub patch_truncated: bool,
}

/// `restore_checkpoint` 的结果：回滚点快照 + 本次恢复被保留（暂存后原样放回）
/// 的敏感排除文件清单。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOutcome {
    /// 恢复前自动打的回滚点快照（可反悔），与既有返回语义一致。
    pub undo: CheckpointMeta,
    /// 恢复收尾的 clean 波及、已原样放回的工作区文件（相对执行根的路径）。
    /// 空清单表示本次恢复没有文件需要保留；调用方应把清单如实列入恢复回执。
    pub preserved_secrets: Vec<String>,
}

/// 一个待保留敏感文件的暂存条目：相对执行根的路径 + 源文件的 Unix 模式
/// （放回时还原——暂存副本统一 0600，「原样放回」不能让文件静默变 0600，
/// round-10 审）。非 Unix 平台无模式位，占位 0 且唯一读取侧本就 cfg(unix)，
/// 放回保持 0600。字段不按平台裁剪：暂存路径在 Windows 构建同样要编译。
#[derive(Debug, Clone)]
pub(crate) struct StagedSecret {
    relative: String,
    original_mode: u32,
}

impl AsRef<str> for StagedSecret {
    fn as_ref(&self) -> &str {
        &self.relative
    }
}

#[cfg(unix)]
fn original_unix_mode(metadata: &std::fs::Metadata) -> u32 {
    std::os::unix::fs::PermissionsExt::mode(&metadata.permissions())
}

#[cfg(not(unix))]
fn original_unix_mode(_metadata: &std::fs::Metadata) -> u32 {
    0
}

/// `create_dir_all` + Unix 0700 收口：账本私有树内目录统一 0700（0600 文件
/// 口径的目录侧对应）。只用于账本侧；工作区目录一律 `create_dir_all` 裸建，
/// 不能动用户项目的权限面。
fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn checkpoints_dir(ledger_root: &Path) -> PathBuf {
    ledger_root.join("checkpoints")
}

fn repo_dir(ledger_root: &Path) -> PathBuf {
    checkpoints_dir(ledger_root).join("repo")
}

fn index_path(ledger_root: &Path) -> PathBuf {
    checkpoints_dir(ledger_root).join("index.json")
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or_default()
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default()
}

/// 估算执行根体积（跳过 exclude 目录、内嵌的 checkpoint 账本目录与符号链接；
/// 条目数超 SIZE_WALK_MAX_ENTRIES 或读取失败返回 None——按「不在预算内」处理，
/// 宁可跳过快照也不低估；读取失败必须如实记日志，调用方的「超预算」文案
/// 分不清两类原因，单个不可读目录会把该会话快照永久静默禁用——评审 nit）。
/// 临时会话两根相同，影子仓库自身会被反复快照增长，必须排除，否则它会把
/// 自己顶过 2GB 门（评审 nit）。
fn estimate_workspace_bytes(execution_root: &Path, ledger_root: &Path) -> Option<u64> {
    let skip_dirs: std::collections::HashSet<&str> = SHADOW_EXCLUDES
        .iter()
        .map(|line| line.trim_end_matches('/'))
        .collect();
    let ledger_canonical =
        fs::canonicalize(ledger_root).unwrap_or_else(|_| ledger_root.to_path_buf());
    let mut total: u64 = 0;
    let mut entries: usize = 0;
    let mut stack = vec![execution_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let read = match fs::read_dir(&dir) {
            Ok(read) => read,
            Err(error) => {
                eprintln!(
                    "[checkpoints] 体积估算读取目录失败（按不在预算内处理，快照跳过）: {}: {error:#}",
                    dir.display()
                );
                return None;
            }
        };
        for entry in read {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    eprintln!(
                        "[checkpoints] 体积估算读取目录项失败（按不在预算内处理，快照跳过）: {}: {error:#}",
                        dir.display()
                    );
                    return None;
                }
            };
            entries += 1;
            if entries > SIZE_WALK_MAX_ENTRIES {
                return None;
            }
            // 不跟随符号链接（file_type 自身不触发跟随）。
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    eprintln!(
                        "[checkpoints] 体积估算读取文件类型失败（按不在预算内处理，快照跳过）: {}: {error:#}",
                        entry.path().display()
                    );
                    return None;
                }
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                let path = entry.path();
                let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if canonical == ledger_canonical {
                    continue;
                }
                if !skip_dirs.contains(entry.file_name().to_string_lossy().as_ref()) {
                    stack.push(path);
                }
            } else if let Ok(metadata) = entry.metadata() {
                total += metadata.len();
                if total > MAX_WORKSPACE_BYTES_FOR_SNAPSHOT {
                    return Some(total);
                }
            }
        }
    }
    Some(total)
}

/// 执行根是否在快照体积预算内（chat.rs 在 turn 快照前调用；超限的会话如实
/// 没有回退入口，不算错误）。
pub fn execution_root_within_snapshot_budget(execution_root: &Path, ledger_root: &Path) -> bool {
    estimate_workspace_bytes(execution_root, ledger_root)
        .is_some_and(|bytes| bytes <= MAX_WORKSPACE_BYTES_FOR_SNAPSHOT)
}

/// 探测执行根文件系统是否大小写不敏感：写入混合大小写探针文件，再以全大写
/// 形式 stat——能读到同一文件即不敏感。探测失败（目录不可写等）按「敏感」
/// 处理：探测结果只喂给 core.ignorecase（决定 Makefile/makefile alias 等
/// git 原生语义）；秘密的三层防护（exclude/purge/过滤）恒为大小写不敏感，
/// 不依赖探测结果（见 ensure_repo 的 info/exclude 注释）。
fn fs_is_case_insensitive(dir: &Path) -> bool {
    let probe = dir.join(format!(".Pinvou-Icase-Probe-{}", std::process::id()));
    let insensitive = match fs::write(&probe, b"") {
        Ok(()) => {
            let other = dir.join(format!(".PINVOU-ICASE-PROBE-{}", std::process::id()));
            fs::metadata(&other).is_ok()
        }
        Err(_) => false,
    };
    let _ = fs::remove_file(&probe);
    insensitive
}

/// 影子仓库当前体积（objects + pack 文件总和；读取失败按 0——压力裁剪是
/// best-effort，量不出来就不裁）。
fn shadow_repo_bytes(repo: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![repo.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if let Ok(metadata) = entry.metadata() {
                total += metadata.len();
            }
        }
    }
    total
}

/// checkpoint id 校验：命令入口的路径安全闸（id 会拼进 git ref/日志，不进文件路径，
/// 但仍按 SessionRoots 的 validate 惯例收紧字符集，防注入）。
fn validate_checkpoint_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        bail!("Invalid checkpoint id '{id}'");
    }
    Ok(())
}

/// 执行根必须存在且是目录；否则如实报错（项目目录被删、权限不足都走这里）。
fn canonical_execution_root(execution_root: &Path) -> Result<PathBuf> {
    let canonical = fs::canonicalize(execution_root)
        .with_context(|| format!("执行根不可用: {}", execution_root.display()))?;
    if !canonical.is_dir() {
        bail!("执行根不是目录: {}", canonical.display());
    }
    Ok(canonical)
}

/// 影子仓库专用 git 命令：剥离宿主环境的 `GIT_*` 变量——启动 shell 里的
/// `GIT_DIR`/`GIT_WORK_TREE`/`GIT_INDEX_FILE`/`GIT_OBJECT_DIRECTORY` 会把影子
/// 仓库的内部操作重定向到无关仓库，`GIT_CONFIG_*` 注入会覆盖影子仓库的精心
/// 配置；系统/全局 gitconfig 钉死为空（用户全局的 `core.fsmonitor=true` 会对
/// 执行根拉起守护进程）。`PATH`/`HOME` 等基础环境保留（定位 git 可执行文件
/// 与签名/钩子以外的正常行为需要）。
fn isolated_git_command() -> std::process::Command {
    let mut command = crate::platform::process::HiddenCommand::new("git");
    // Strip via a fixed key list (platform::process::strip_all_git_env); do
    // not scan the process env for GIT_*: in parallel tests, setenv from other
    // threads concurrent with the iteration can miss keys, making the
    // isolation fail intermittently as a whole (root cause of the 2026-09-12
    // flaky family).
    crate::platform::process::strip_all_git_env(&mut command);
    command.env("GIT_CONFIG_NOSYSTEM", "1");
    command.env("GIT_CONFIG_GLOBAL", crate::platform::os::null_device());
    command
}

// 快照 git 子进程的兜底预算：`git add -A` 在大工作区上可能确实很慢，但卡死的
// git（NFS/FUSE 停摆、挂死的 hook）不能无限阻塞回合开始前的检查点路径——
// create_checkpoint 的任何错误都会按既有语义降级为「跳过快照并告警」，
// 不会阻塞发送。注意这是**单次 git 调用**的预算，create_checkpoint 一次会
// 顺序执行多条 git 命令（add/write-tree/commit-tree/update-ref/gc），最坏
// 情况是预算的数倍；git 子进程整体有界，但同一等待路径里的普通文件系统 IO
// （目录大小走查、写 exclude 文件）在存储完全停摆时仍可能阻塞——该残余与
// git 预算正交。
const GIT_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// 超时 kill 的 git 来不及清理锁文件，之后每次调用都会「File exists」
/// 快速失败——一次超时会把这个会话的检查点能力永久打没。锁龄超过
/// GIT_COMMAND_TIMEOUT 即可断定持锁者已死（活着的 git 至多持锁一个预算周期，
/// 影子仓库为本应用私目录），清除并让调用方重试一次；更年轻的锁可能是并发
/// 活锁，不动。
///
/// 覆盖三类锁（`git()` 的重试谓词按 stderr 含 `.lock` 触发）：
/// `index.lock`（add/write-tree）、`config.lock`（ensure_repo 每次快照都
/// 幂等校正 `core.ignorecase`）、`refs/**/*.lock`（update-ref，每次内容
/// 变更的回合都会写 `refs/checkpoints/head`）。
fn clear_stale_git_locks(repo: &Path) -> bool {
    clear_stale_git_locks_older_than(repo, GIT_COMMAND_TIMEOUT)
}

/// [`clear_stale_git_locks`] 的可注入阈值变体：`min_age` 生产路径传
/// [`GIT_COMMAND_TIMEOUT`]，测试传更小/零值即可钉住阈值与覆盖面，
/// 无需回拨 mtime。
fn clear_stale_git_locks_older_than(repo: &Path, min_age: std::time::Duration) -> bool {
    let is_stale = |path: &Path| -> bool {
        std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| std::time::SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age >= min_age)
    };
    let mut cleared = false;
    for name in ["index.lock", "config.lock", "HEAD.lock", "packed-refs.lock"] {
        let lock = repo.join(name);
        if is_stale(&lock) && std::fs::remove_file(&lock).is_ok() {
            eprintln!(
                "[checkpoints] cleared stale lock left by a killed git: {}",
                lock.display()
            );
            cleared = true;
        }
    }
    // update-ref 的锁在 refs 子树里（refs/checkpoints/head.lock、按 id 的
    // 逐检查点锁）。refs 层级固定很浅，定深遍历避免意外放大。
    fn sweep_refs(dir: &Path, depth: u8, is_stale: &dyn Fn(&Path) -> bool) -> bool {
        if depth == 0 {
            return false;
        }
        let mut cleared = false;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                cleared |= sweep_refs(&path, depth - 1, is_stale);
            } else if path.extension().is_some_and(|ext| ext == "lock")
                && is_stale(&path)
                && std::fs::remove_file(&path).is_ok()
            {
                eprintln!(
                    "[checkpoints] cleared stale lock left by a killed git: {}",
                    path.display()
                );
                cleared = true;
            }
        }
        cleared
    }
    cleared |= sweep_refs(&repo.join("refs"), 4, &is_stale);
    cleared
}

/// git 因发现残留锁而拒绝执行（退出码非零、stderr 指名某个 .lock 路径）时，
/// 清掉确证为陈旧的锁重试一次。[`git`] 与 [`git_ref`] 共用：被超时 kill 的
/// git 同样会死在 update-ref / 删 ref 的路上——若只给写路径接清扫，
/// drop/invalidate 就会留下永远清不掉的 ref 锁，索引条目已删而 ref 仍在，
/// gc 永远收不回对象，影子仓库随之泄漏。
fn run_git_with_stale_lock_retry(
    run_bounded: impl Fn() -> Result<std::process::Output>,
    repo: &Path,
) -> Result<std::process::Output> {
    let output = run_bounded()?;
    if !output.status.success()
        && String::from_utf8_lossy(&output.stderr).contains(".lock")
        && clear_stale_git_locks(repo)
    {
        return run_bounded();
    }
    Ok(output)
}

/// [`git`] 与 [`git_ref`] 的公共主体：组装 `--git-dir`（及可选 `--work-tree`）
/// 的隔离 git 命令并以带超时方式执行，交 [`run_git_with_stale_lock_retry`]
/// 收尾；`run_error` 保留两条调用链各自的失败文案。
fn git_bounded(
    repo: &Path,
    work_tree: Option<&Path>,
    arguments: &[&str],
    stdin_path: Option<&Path>,
    run_error: impl Fn(&str) -> anyhow::Error,
) -> Result<std::process::Output> {
    let run_bounded = || {
        let mut command = isolated_git_command();
        command.arg(format!("--git-dir={}", repo.display()));
        if let Some(work_tree) = work_tree {
            command.arg(format!("--work-tree={}", work_tree.display()));
        }
        platform::constrain_git(&mut command);
        command.args(arguments);
        let output = match stdin_path {
            Some(path) => match std::fs::File::open(path) {
                Ok(file) => crate::platform::process::output_with_stdin_file_and_kill_tree(
                    command,
                    file,
                    GIT_COMMAND_TIMEOUT,
                ),
                Err(error) => Err(format!("open stdin spill: {error}")),
            },
            None => crate::platform::process::output_with_timeout_and_kill_tree(
                command,
                GIT_COMMAND_TIMEOUT,
            ),
        };
        output.map_err(|error| run_error(&error))
    };
    run_git_with_stale_lock_retry(run_bounded, repo)
}

fn git(repo: &Path, work_tree: &Path, arguments: &[&str]) -> Result<std::process::Output> {
    git_bounded(repo, Some(work_tree), arguments, None, |error| {
        anyhow::anyhow!("failed to run git {}: {error}", arguments.join(" "))
    })
}

fn git_ok(repo: &Path, work_tree: &Path, arguments: &[&str]) -> Result<String> {
    let output = git(repo, work_tree, arguments)?;
    if !output.status.success() {
        bail!(
            "git {} 失败: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A spill file beside the shadow repo holding a git child's raw output.
/// Created here with private permissions, removed on drop, and swept by
/// [`reap_stale_checkpoint_spills`] when a crash leaves it behind.
///
/// The spill lives beside the shadow repo, not in the shared temp
/// directory. A diff spill carries the UNFILTERED diff, so on a crash
/// or SIGKILL between the write and this guard's drop the leftover is a full
/// plaintext copy of the working tree's changes — including whatever the
/// secret filter would have dropped. A listing spill (the restore path's
/// `git ls-files` inventory) carries untracked path names. Both are
/// artifacts of the user's own execution root; under the ledger they are
/// inside the same private tree as the snapshots themselves and go away
/// with the session; in `/tmp` they would be world-visible artifacts with
/// no reaper and an unbounded lifetime.
struct CheckpointSpill {
    path: PathBuf,
}

/// Spill 名称的进程内序列号：同刻纳秒 + 同 pid 的两次创建不再同名
/// （create+truncate 语义下同名即互相截断，见 [`CheckpointSpill::create`]）。
static SPILL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

impl CheckpointSpill {
    fn create(repo: &Path) -> Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // round-12 审：纳秒时钟在并发创建时可能同刻（虚拟机/时钟回拨），
        // 而 create_secret_file 是 create+truncate 非 O_EXCL——碰撞即互相
        // 截断。进程内序列号补足唯一性（与 platform 的
        // private_atomic_temp_name 同一理由同一形状）。
        let sequence = SPILL_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let spill_dir = repo.parent().unwrap_or(repo).to_path_buf();
        let path = spill_dir.join(format!(
            ".checkpoint-spill-{}-{nanos}-{sequence}.tmp",
            std::process::id()
        ));
        let spill = CheckpointSpill { path };
        // Create the spill file ourselves with private permissions: a
        // child-created file would follow the process umask. `git diff --output`
        // truncates an existing file and keeps its mode, so pre-creating with
        // 0600 is enough (the listing runner opens it write+truncate through
        // the same private handle).
        crate::platform::filesystem::create_secret_file(&spill.path).with_context(|| {
            format!(
                "create private checkpoint spill file {}",
                spill.path.display()
            )
        })?;
        Ok(spill)
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for CheckpointSpill {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Same bounded `git` invocation as [`git`], with the diff command's output
/// redirected to a fresh [`CheckpointSpill`] via `diff --output`: git's stdout
/// stays empty, so the platform capture bound only ever meets its (small)
/// stderr, and a listing or patch of any size costs disk in the git child,
/// never RSS in this process. A non-zero exit is `failure` plus git's
/// stderr. It deliberately names no arguments: the argv carries the spill
/// path (and this error reaches the frontend via the command layer), and
/// the same privacy posture that keeps the quarantine path and serde
/// message off stderr applies here.
fn git_diff_spilled(
    repo: &Path,
    work_tree: &Path,
    arguments: &[&str],
    failure: &str,
) -> Result<CheckpointSpill> {
    let spill = CheckpointSpill::create(repo)?;
    let mut arguments: Vec<String> = arguments
        .iter()
        .map(|argument| (*argument).to_string())
        .collect();
    arguments.push(format!("--output={}", spill.path().display()));
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let output = git(repo, work_tree, &arguments)?;
    if !output.status.success() {
        bail!(
            "{failure}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(spill)
}

/// Same bounded, isolated `git` invocation as [`git_bounded`], with the
/// child's stdout redirected into `spill.path()` instead of a captured
/// stream: the restore path's `git ls-files` has no `--output` flag (unlike
/// `git diff`), so the redirect is wired through the platform runner —
/// timeout, kill-tree and the stderr capture bound are the captured
/// variant's; stdout has no bound by contract because the platform layer
/// only owns a memory bound, and this listing's aggregate size is
/// admission-unbounded (see [`RAW_STATUS_RECORD_LIMIT`]). The file is
/// reopened write+truncate per attempt so a stale-lock retry cannot append
/// a second listing behind the first. A non-zero exit is `failure` plus
/// git's stderr.
fn git_listing_spilled(
    repo: &Path,
    work_tree: &Path,
    arguments: &[&str],
    spill: &CheckpointSpill,
) -> Result<std::process::Output> {
    let run_bounded = || {
        // A fresh open of the spill path per attempt: each (retry) run
        // starts from an empty file instead of appending behind the
        // previous run's listing.
        let stdout = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(spill.path())
            .context("open private checkpoint spill")?;
        let mut command = isolated_git_command();
        command.arg(format!("--git-dir={}", repo.display()));
        command.arg(format!("--work-tree={}", work_tree.display()));
        platform::constrain_git(&mut command);
        command.args(arguments);
        crate::platform::process::output_with_stdout_redirect_and_kill_tree(
            command,
            stdout,
            GIT_COMMAND_TIMEOUT,
        )
        .map_err(|error| anyhow::anyhow!("执行 git {} 失败: {error}", arguments.join(" ")))
    };
    run_git_with_stale_lock_retry(run_bounded, repo)
}

/// The `diff --cached --raw` change list, streamed out of a [`CheckpointSpill`] by
/// [`read_raw_status_changes`]. This is the rollback confirmation's
/// authoritative inventory, so it must come back complete or not at all:
/// the spill has no aggregate bound to cross (see
/// [`RAW_STATUS_RECORD_LIMIT`] for why none could be admission-consistent),
/// the parser reads it to the end, and a read error or an oversized record
/// is the error — never a shorter list. It cannot go through [`git_ok`]: that
/// path captures stdout under the platform's memory bound and marks a clip
/// with a line the record parser would drop as noise, which is exactly how a
/// partial list would pass for a complete one.
fn git_raw_status_changes(
    repo: &Path,
    work_tree: &Path,
    arguments: &[&str],
) -> Result<Vec<CheckpointChange>> {
    let spill = git_diff_spilled(repo, work_tree, arguments, "git diff --raw 清单生成失败")?;
    let file = fs::File::open(spill.path()).context("open checkpoint raw-status spill")?;
    read_raw_status_changes(std::io::BufReader::new(file))
}

/// Streams `diff --cached --raw` records into change entries one record at a
/// time, so the listing's size never governs memory: only the record being
/// parsed and the resulting entries are resident. Reads to end of input —
/// there is no aggregate bound — and fails rather than guesses: an I/O
/// error is returned as such, and a record longer than
/// [`RAW_STATUS_RECORD_LIMIT`] is an error instead of being cut and parsed
/// as a path. Non-record lines are skipped exactly as `str::lines` would
/// yield them (a trailing `\r` is stripped, a final unterminated line
/// counts).
fn read_raw_status_changes(mut reader: impl std::io::BufRead) -> Result<Vec<CheckpointChange>> {
    use std::io::{BufRead as _, Read as _};

    let mut changes = Vec::new();
    let mut record = Vec::new();
    loop {
        record.clear();
        // `take` caps what one record may pull in; a record that fills the
        // extra byte without reaching its newline is over the bound.
        let read = (&mut reader)
            .take(RAW_STATUS_RECORD_LIMIT as u64 + 1)
            .read_until(b'\n', &mut record)
            .context("read checkpoint raw-status spill")?;
        if read == 0 {
            break;
        }
        if record.len() > RAW_STATUS_RECORD_LIMIT {
            bail!("git diff --raw 清单记录超过 {RAW_STATUS_RECORD_LIMIT} 字节");
        }
        let line = String::from_utf8_lossy(&record);
        // `str::lines` semantics: `\r` is a terminator only in front of `\n`.
        let line = match line.strip_suffix('\n') {
            Some(line) => line.strip_suffix('\r').unwrap_or(line),
            None => &line,
        };
        if let Some(change) = parse_raw_status_line(line) {
            changes.push(change);
        }
    }
    Ok(changes)
}

/// Reads a [`git_diff_spilled`] patch back capped at `cap` bytes: only the
/// first `cap` bytes (plus one probe byte) enter memory — a huge diff costs
/// disk in the git child, never RSS in this process. Returns the output
/// clamped to a `\n` boundary (a `diff --git` section header is therefore
/// either fully present or fully absent, which the secret-path filter
/// downstream relies on to drop a section wholesale) and whether the full
/// output exceeded `cap`.
fn git_diff_capped(
    repo: &Path,
    work_tree: &Path,
    arguments: &[&str],
    cap: usize,
) -> Result<(String, bool)> {
    use std::io::Read as _;
    let spill = git_diff_spilled(repo, work_tree, arguments, "git diff 预览生成失败")?;
    let output_path = spill.path();
    let file_len = fs::metadata(output_path)?.len();
    let truncated = file_len > cap as u64;
    let mut file = fs::File::open(output_path)?;
    let mut buf = Vec::new();
    if truncated {
        (&mut file).take(cap as u64 + 1).read_to_end(&mut buf)?;
        let mut end = buf.len().min(cap);
        while end > 0 && buf[end - 1] != b'\n' {
            end -= 1;
        }
        buf.truncate(end);
    } else {
        file.read_to_end(&mut buf)?;
    }
    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

/// 迁移/恢复共用的敏感文件 pathspec 全集：字面模式（无通配符，如 .env、
/// id_rsa）在 git pathspec 里只命中仓库根部，自动派生 `**/` 前缀版本覆盖任意
/// 深度；含通配符的模式（*.pem 等）本身跨 `/` 匹配，无需派生。gitignore 语义
/// 的 exclude 本就任意深度生效，此差异只影响 `rm --cached` 这类 pathspec 调用。
/// 恒带 `:(icase)`：与 info/exclude 的字符类模式同向（大小写不敏感），三层
/// 口径一致才不会出现「exclude 放行、purge 错杀」的 B1 链路（评审 M1）。
fn secret_pathspecs() -> Vec<String> {
    let mut patterns: Vec<String> = SECRET_EXCLUDES
        .iter()
        .map(|line| format!(":(icase){line}"))
        .collect();
    for line in SECRET_EXCLUDES {
        if !line.contains(['*', '?', '[']) {
            patterns.push(format!(":(icase)**/{line}"));
        }
    }
    patterns
}

/// 从影子 index 清除敏感文件条目（`rm --cached`，只动影子 index，不碰工作区
/// 文件、不碰用户项目 .git）。返回 git 进程的真实成败（非零退出 = 失败）。
///
/// 必须带 `-f`：`git rm --cached` 的 up-to-date 检查用相对路径 lstat，解析到
/// 调用进程的 cwd 而非影子 work-tree（git 2.55 实测，`--cached` 跳过
/// setup_work_tree）——cwd 恰含同名文件时检查打到无关文件上、purge 全有或全
/// 无地失败。`-f` 与 `--cached` 组合只绕过该检查，工作区文件绝不被碰。
fn purge_secret_patterns_from_index(repo: &Path, work_tree: &Path) -> Result<()> {
    let patterns = secret_pathspecs();
    let mut arguments: Vec<&str> = vec![
        "rm",
        "-r",
        "--cached",
        "--ignore-unmatch",
        "--quiet",
        "-f",
        "--",
    ];
    arguments.extend(patterns.iter().map(String::as_str));
    let output = git(repo, work_tree, &arguments)?;
    if !output.status.success() {
        bail!(
            "git rm --cached 敏感文件失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Crash-leftover reaper for checkpoint spill files:
/// `.checkpoint-spill-<pid>-<nanos>.tmp` holds raw git child output (the
/// UNFILTERED diff or the restore path's untracked listing) until
/// [`CheckpointSpill`] drops it, and a hard kill leaves it behind with no
/// in-process owner. Spills left by pre-rename versions
/// (`.checkpoint-diff-<pid>-<nanos>.tmp`) land in the same directory and are
/// reaped by the same age rule. Age-gated far past the 120 s git command
/// timeout so a concurrently running git child (this or another process) is
/// never reaped mid-flight. Best-effort: sweep failures are silent, the next
/// ensure_repo retries.
///
/// round-11 审：stale keep 目录（`restore-keeps/<undo.id>/`，崩溃滞留的
/// 敏感明文副本）不再无条件删除——崩溃可能落在 clean -fd 之后、放回之前，
/// 此刻副本是敏感文件的**仅存数据**（敏感文件从不进快照）。同一过期规则
/// 先做安全对账（[`reconcile_keep_dir`]：目的地缺失的副本放回；仍在的逐
/// 字节比对，相同才丢弃——round-12 审收窄 existence-only 启发），全部
/// 成功才删目录；任一放回/比对失败则把整个目录改名进 preserved
/// 区（[`RESTORE_KEEP_PRESERVED_DIR`]），等用户按错误回执手工取回——
/// reaper 从此没有 destroying-only-copies 的路径。
fn reap_stale_checkpoint_spills(ledger_root: &Path, execution_root: &Path) {
    const STALE_SPILL_AGE: Duration = Duration::from_secs(600);
    // 改名前（TempDiffFile 时代）的同类临时文件前缀：异常退出留下的旧前缀
    // 残留与现名同处账本 checkpoints 目录，同一过期规则一并回收，不因升级
    // 永久滞留（内含未过滤 diff 明文）。
    const STALE_SPILL_PREFIXES: [&str; 2] = [".checkpoint-spill-", ".checkpoint-diff-"];
    let checkpoints_dir = checkpoints_dir(ledger_root);
    let Ok(entries) = fs::read_dir(&checkpoints_dir) else {
        return;
    };
    let now = SystemTime::now();
    let is_stale = |path: &std::path::Path| -> bool {
        path.metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STALE_SPILL_AGE)
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if STALE_SPILL_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            if is_stale(&entry.path()) {
                let _ = fs::remove_file(entry.path());
            }
            continue;
        }
        if name == RESTORE_KEEP_DIR {
            let Ok(keeps) = fs::read_dir(entry.path()) else {
                continue;
            };
            for keep in keeps.flatten() {
                if !is_stale(&keep.path()) {
                    continue;
                }
                if reconcile_keep_dir(execution_root, &keep.path()) {
                    let _ = fs::remove_dir_all(keep.path());
                } else {
                    preserve_keep_dir(&keep.path(), ledger_root);
                }
            }
        }
    }
}

/// 对崩溃滞留的 keep 目录做安全对账：目录里的暂存副本按相对路径镜像
/// 工作区位置。round-12 审收窄 round-11 的 existence-only 启发——目的地
/// 缺失（clean 已跑、原件已不在）的副本放回工作区；目的地仍在时逐字节
/// 比对：相同 = 可证明的冗余副本，丢弃；不同 = 原件位置被重建/改写，
/// 副本可能是仅存的 pre-crash 明文，绝不可静默销毁，整目录送 preserved
/// 区供人工取回；目的地是 symlink（含悬空）一律拒绝对账写入。全部处理
/// 成功返回 true（调用方可安全删除目录）；任一放回/比对失败返回 false，
/// 调用方必须把目录改名进 preserved 区——当场删除等于静默销毁仅存数据。
/// 对账拿不到 [`StagedSecret`] 的源模式位，放回的副本按暂存口径 0600
/// 原样落位（偏严不偏宽，round-11 审）。
fn reconcile_keep_dir(execution_root: &Path, keep_dir: &Path) -> bool {
    let mut relatives = Vec::new();
    collect_keep_files(keep_dir, keep_dir, &mut relatives);
    let mut reconciled = true;
    for relative in &relatives {
        let copy = keep_dir.join(relative);
        let destination = execution_root.join(relative);
        // round-12 审：destination 只用 symlink_metadata 分类——`exists()`
        // 会跟随链接，悬空 symlink 会被误判「目的地缺失」而把明文穿链写到
        // 任意目标（暂存侧在 round-10 就跳过 symlink，写回侧必须同口径）。
        // round-13 F-29：分类还必须排除一切非普通文件——FIFO/套接字/设备
        // 落进 `files_equal` 的 `File::open` 或 `fs::copy` 的写端打开都会
        // **永久阻塞**（FIFO 无读者），把 reaper/reinstate 线程卡死（暂存
        // 侧的同型风险 round-10 已修复并钉了行为测试
        // rescue_staging_skips_fifo_candidates_without_blocking；本侧在
        // round-12 重写时脱落）。非普通文件一律「不可调和」：整目录送
        // preserved 区，绝不打开、绝不写穿。
        match destination.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                // 写回拒绝穿链：明文不得落在工作区外的任意路径。目录整体
                // 进 preserved 区供人工比对。
                reconciled = false;
                continue;
            }
            Ok(meta) if !meta.file_type().is_file() => {
                reconciled = false;
                continue;
            }
            Ok(_) => {
                // 目的地仍在：逐字节比对收窄 round-11 的 existence-only 启发。
                // 相同 = 可证明的冗余副本（原件活着、内容未变），丢弃；
                // 不同 = clean 后原件位置被重建（或原件在崩溃间隙被改写），
                // 副本可能是仅存的 pre-crash 明文，绝不可静默销毁——整目录
                // 送 preserved 区供人工取回。代价：这类目录从此无人自动
                // 清理（preserved 区 reaper 永不触碰），换取「不销毁仅存
                // 数据」这条更强的承诺；比对失败（读不动）同向处理。
                match files_equal(&copy, &destination) {
                    Ok(true) => {
                        let _ = fs::remove_file(&copy);
                        continue;
                    }
                    Ok(false) | Err(_) => {
                        reconciled = false;
                        continue;
                    }
                }
            }
            Err(_) => {}
        }
        if let Some(parent) = destination.parent() {
            // 工作区目录只建不改权（与放回路径同口径）。
            if fs::create_dir_all(parent).is_err() {
                reconciled = false;
                continue;
            }
        }
        // round-13 F-29：先写同名临时文件再原子改名——(a) 中断的
        // fs::copy（ENOSPC/EIO）不会在工作区留半截明文（此前截断文件
        // 静默顶掉原件位置）；(b) rename 是原子替换、不打开目标——分类
        // 与落盘之间目标被换成的 FIFO/套接字不会被阻塞或写穿。
        if copy_file_atomically(&copy, &destination).is_err() {
            reconciled = false;
        }
    }
    reconciled
}

/// round-13 F-29：写入侧统一走「同目录临时名 + 原子改名」。临时名带
/// 进程 id 与短随机后缀，避免并发写同一目标的互踩；失败时清理临时文件。
/// 目标存在时 rename 原子替换（Windows 为 MoveFileEx
/// REPLACE_EXISTING）——不经过目标的打开操作，FIFO 等非普通文件既不
/// 被阻塞也不被写穿。
fn copy_file_atomically(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let temp_name = destination.file_name().map_or_else(
        || {
            std::path::PathBuf::from(format!(
                ".pinvou-atomic-{}",
                SEQ.fetch_add(1, Ordering::Relaxed)
            ))
        },
        |name| {
            std::path::PathBuf::from(format!(
                ".{}.pinvou-atomic-{}",
                name.to_string_lossy(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ))
        },
    );
    let temp = destination
        .parent()
        .map_or_else(|| temp_name.clone(), |parent| parent.join(&temp_name));
    let copy_result = fs::copy(source, &temp);
    match copy_result {
        Ok(_) => match fs::rename(&temp, destination) {
            Ok(()) => Ok(()),
            Err(rename_error) => {
                let _ = fs::remove_file(&temp);
                Err(rename_error)
            }
        },
        Err(copy_error) => {
            let _ = fs::remove_file(&temp);
            Err(copy_error)
        }
    }
}

/// 流式逐字节比较（64 KiB 块，长度先行）：keep 副本与工作区原件都可能
/// 很大，整读进内存不可取。读失败按「不等」由调用方保守处理。
fn files_equal(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read as _;
    let mut left = fs::File::open(a)?;
    let mut right = fs::File::open(b)?;
    if left.metadata()?.len() != right.metadata()?.len() {
        return Ok(false);
    }
    let mut buf_a = [0u8; 64 * 1024];
    let mut buf_b = [0u8; 64 * 1024];
    loop {
        let read_a = left.read(&mut buf_a)?;
        let read_b = right.read(&mut buf_b)?;
        if read_a != read_b {
            return Ok(false);
        }
        if read_a == 0 {
            return Ok(true);
        }
        if buf_a[..read_a] != buf_b[..read_b] {
            return Ok(false);
        }
    }
}

/// 先序收集 keep 目录下的全部文件（keep 目录镜像敏感文件的相对路径，
/// 可能带子目录；本特性只暂存 regular file——symlink/FIFO 等在暂存侧
/// 已被跳过，不会出现在这里）。
fn collect_keep_files(dir: &Path, keep_dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_keep_files(&path, keep_dir, out);
        } else if let Ok(relative) = path.strip_prefix(keep_dir) {
            out.push(relative.to_path_buf());
        }
    }
}

/// 把对账失败（或放回失败）的 keep 目录改名进 reaper 与后续恢复都永不
/// 触碰的 preserved 区：错误回执承诺「副本保留」供手工取回，删除等于
/// 静默销毁仅存数据（round-11 审）。改名成功返回新位置；失败（如跨设备、
/// 占位冲突）返回 None，目录留在原地等下一轮 reaper 重试对账。
fn preserve_keep_dir(keep_dir: &Path, ledger_root: &Path) -> Option<std::path::PathBuf> {
    let name = keep_dir.file_name()?;
    let preserved_root = checkpoints_dir(ledger_root).join(RESTORE_KEEP_PRESERVED_DIR);
    // preserved 区与账本其他私有目录同口径 0700（round-12 审：此前裸
    // create_dir_all，落在 0700 的账本根下虽然被父目录挡住，仍不应偏离
    // 本模块自己的私有目录约定）。
    ensure_private_dir(&preserved_root).ok()?;
    let relocated = preserved_root.join(name);
    fs::rename(keep_dir, &relocated).ok()?;
    Some(relocated)
}

/// 初始化影子仓库（幂等）：git-dir 在账本根，work-tree 指向执行根。
/// - `core.autocrlf false`：不受用户全局行尾配置影响，快照/恢复保持原字节；
///   执行根自己的 .gitattributes 仍会被尊重（与用户在项目内看到的行尾一致）。
/// - `core.ignorecase`：按执行根文件系统语义探测设置（`fs_is_case_insensitive`），
///   每次 ensure 幂等校正。它只承载 git 原生大小写语义：无条件强制 true 会在
///   大小写敏感文件系统上触发 git alias 冲突（评审 M1）——`Makefile`/`makefile`
///   共存让 `add -A` 整体 fatal（快照静默全灭）、已跟踪别名的新文件被静默跳过、
///   仅大小写改名会记成空树——探测设置后这些都不触发（大小写不敏感系统上才
///   承受其语义，那里 alias 冲突本来就不可能同时存在两个仅大小写不同的文件）。
/// - `info/exclude`：忽略依赖/构建目录 + checkpoint 目录自身（临时会话两根相同，
///   checkpoint 数据在执行根内，必须排除，否则快照自我递归、clean 会误删账本）；
///   敏感模式写成恒大小写不敏感的字符类形式（`icase_gitignore_pattern`），使
///   exclude / purge / 预览过滤三层在任何文件系统上都命中相同的大小写变体集合，
///   闭合评审 B1 的事故链（`.ENV` 逃过 exclude 却被 icase purge 移出 index、
///   被 `clean -fd` 物理删除）。
fn ensure_repo(ledger_root: &Path, execution_root: &Path) -> Result<PathBuf> {
    reap_stale_checkpoint_spills(ledger_root, execution_root);
    let repo = repo_dir(ledger_root);
    let fresh = !repo.join("HEAD").is_file();
    if fresh {
        fs::create_dir_all(&repo)
            .with_context(|| format!("创建 checkpoint 仓库目录失败: {}", repo.display()))?;
        git_ok(&repo, execution_root, &["init"])?;
        git_ok(&repo, execution_root, &["config", "core.autocrlf", "false"])?;
    }
    // config 幂等：按执行根 fs 语义探测（存量仓库同样每次校正）。该配置只承载
    // git 原生大小写语义（Makefile/makefile alias、仅大小写改名）；秘密排除的
    // 大小写不敏感由 info/exclude 的字符类模式保证，不靠此配置（见下）。
    let ignorecase = if fs_is_case_insensitive(execution_root) {
        "true"
    } else {
        "false"
    };
    git_ok(
        &repo,
        execution_root,
        &["config", "core.ignorecase", ignorecase],
    )?;
    // 排除列表 = 忽略目录（原样）+ 敏感模式（恒大小写不敏感的字符类形式）。
    // 三层防护必须同向（评审 B1）：exclude（本文件）让 .ENV 类变体永不进
    // 快照、且因「被 ignored」不受 clean -fd 波及；purge pathspec（恒 icase）
    // 清掉存量 index 条目；预览过滤（恒 icase）挡住 legacy 快照里的原文。
    // 若 exclude 放行而 purge icase，restore 会把移出 index 的真实文件交给
    // clean 物理删除——这就是 B1 事故链，字符类模式让它在任何文件系统上闭合。
    let mut excludes: Vec<String> = SHADOW_EXCLUDES
        .iter()
        .map(|line| line.to_string())
        .chain(
            SECRET_EXCLUDES
                .iter()
                .map(|line| icase_gitignore_pattern(line)),
        )
        .collect();
    // ledger 与执行根都可能未经 canonicalize（Windows 短名/大小写），统一规范化后
    // 再判断包含关系，确保临时会话（两根相同）的排除规则一定生效。
    let checkpoint_dir = checkpoints_dir(ledger_root);
    let canonical_checkpoint_dir = fs::canonicalize(&checkpoint_dir).unwrap_or(checkpoint_dir);
    if let Ok(relative) = canonical_checkpoint_dir.strip_prefix(execution_root) {
        let mut text = relative.to_string_lossy().replace('\\', "/");
        if !text.is_empty() {
            if !text.ends_with('/') {
                text.push('/');
            }
            excludes.push(text);
        }
    }
    let info_dir = repo.join("info");
    fs::create_dir_all(&info_dir)
        .with_context(|| format!("创建 checkpoint 仓库 info 目录失败: {}", info_dir.display()))?;
    platform::constrain_attributes(&info_dir)?;
    fs::write(info_dir.join("exclude"), excludes.join("\n") + "\n")
        .with_context(|| "写入 checkpoint 仓库 exclude 失败".to_string())?;
    // 一次性迁移（存量仓库）：exclude 只挡 untracked 文件，升级前已 add -A 进
    // 影子 index 的敏感文件会继续被跟踪、被后续快照、被 checkout-index 恢复。
    // 按新模式清一次 index（幂等，marker 门控；只有 git 真实成功才写 marker，
    // 非零退出/spawn 失败都留到下次重试，不阻断快照主流程）。历史 commit
    // objects 里的原文不在清理范围，随 LRU 淘汰与 gc 回收。
    let migration_marker = info_dir.join("secret-excludes-v1");
    if !fresh && !migration_marker.exists() {
        match purge_secret_patterns_from_index(&repo, execution_root) {
            Ok(()) => {
                fs::write(&migration_marker, "1\n").ok();
            }
            Err(error) => eprintln!(
                "[checkpoints] secret-exclude migration failed (will retry next call): {error:#}"
            ),
        }
    }
    Ok(repo)
}

fn load_index(ledger_root: &Path, quarantine: bool) -> Result<CheckpointIndex> {
    let path = index_path(ledger_root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CheckpointIndex {
                version: 1,
                entries: Vec::new(),
            });
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("读取 checkpoint 索引失败: {}", path.display()));
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(index) => Ok(index),
        Err(_parse_error) => {
            // 损坏的 index 不得让该会话的 checkpoint 功能永久失效（临时会话的
            // 账本就在 agent 可见的工作目录内，agent 的工具可能写坏它）：隔离
            // 保留现场后从空索引重建——与 sidecar 的损坏处理同款，共用
            // platform 的纳秒唯一名原语（秒级后缀在同一秒内的二次损坏会覆盖
            // 首次取证）。代价：影子仓库里的历史快照失去索引（不可列不可用；
            // 注意其 refs/checkpoints/* 引用并不被本路径清扫，对象因仍可达
            // 不会被 gc 回收，属已披露的预存在限制），此后快照能力恢复。
            // Neither the quarantine path (it lives inside the session
            // directory) nor the serde message (it can quote the corrupt
            // bytes) may reach stderr — same cleartext-logging surface as the
            // sidecar persist logs. The ledger root in context already
            // identifies the write, and the evidence stays in the quarantined
            // file for inspection.
            if quarantine {
                match crate::platform::filesystem::quarantine_corrupt_file(&path) {
                    Ok(_) => eprintln!(
                        "[checkpoints] corrupt checkpoint index quarantined; rebuilt from an empty index"
                    ),
                    Err(_) => eprintln!(
                        "[checkpoints] failed to quarantine the corrupt index (scene not preserved); rebuilt from an empty index"
                    ),
                }
            }
            Ok(CheckpointIndex {
                version: 1,
                entries: Vec::new(),
            })
        }
    }
}

fn save_index(ledger_root: &Path, index: &CheckpointIndex) -> Result<()> {
    let path = index_path(ledger_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建 checkpoint 目录失败: {}", parent.display()))?;
    }
    let payload = serde_json::to_vec_pretty(index).context("序列化 checkpoint 索引失败")?;
    // The index lives next to the transcripts and its `label` field carries
    // user-message prefixes, so it must match the transcripts' privacy
    // (0600): private atomic write — a umask-default 0644 would expose every
    // turn's input prefix to other local users. Atomic replace keeps the
    // existing semantics: whatever lands on disk is always a complete index
    // (corruption goes through quarantine).
    crate::platform::filesystem::atomic_write_private(&path, &payload)
        .with_context(|| format!("保存 checkpoint 索引失败: {}", path.display()))?;
    Ok(())
}

/// Snapshot the execution root's current state and record it as a new
/// checkpoint.
///
/// `turn` is the user-turn ordinal this snapshot belongs to (1-based; the UI
/// aligns the entry to that turn boundary). When the content is identical to
/// the previous checkpoint (no changes before this turn) the previous commit
/// is reused instead of creating a redundant object. When done, the index is
/// trimmed to `MAX_CHECKPOINTS` (a private constant) LRU-style.
pub fn create_checkpoint(
    ledger_root: &Path,
    execution_root: &Path,
    turn: Option<u32>,
    kind: CheckpointKind,
    // 标签经 normalize_checkpoint_label（trim + 80 字符截断）持久化进
    // CheckpointMeta.label——与 open 快照行为一致；恢复路径
    // （create_checkpoint_preserving）持久化的也是同一规范化形态。
    label: &str,
) -> Result<CheckpointMeta> {
    let _workspace_lock = platform::lock_workspace(ledger_root)?;
    let _metadata_lock = platform::lock_metadata(ledger_root, Duration::ZERO)?;
    create_checkpoint_preserving(ledger_root, execution_root, turn, kind, label, &[])
}

/// Display-label normalization before persisting: trims and caps at 80
/// characters (by chars, never bytes — a CJK label is never split mid
/// character). An empty label persists as-is.
fn normalize_checkpoint_label(label: &str) -> String {
    label.trim().chars().take(80).collect()
}

/// `create_checkpoint` 的保留变体：LRU/存储压力淘汰跳过 `preserve` 中的条目。
/// `restore_checkpoint` 打 PreRestore 时以此保住恢复目标——否则目标恰落在被
/// 淘汰的一半里时 ref 被删、commit 被 prune，随后 read-tree 失败，用户请求
/// 的历史被销毁（评审 M2）。
fn create_checkpoint_preserving(
    ledger_root: &Path,
    execution_root: &Path,
    turn: Option<u32>,
    kind: CheckpointKind,
    label: &str,
    preserve: &[&str],
) -> Result<CheckpointMeta> {
    let execution_root = canonical_execution_root(execution_root)?;
    let repo = ensure_repo(ledger_root, &execution_root)?;
    // add -A 全量暂存（影子 index），write-tree 取内容树；与上一条 commit 的树相同
    // 则复用（空 turn 不产生冗余快照内容，但 meta 仍按新 turn 登记，保持对齐）。
    platform::stage_workspace(&repo, &execution_root)?;
    // Round-12 复审 P2:每个快照在 add -A 之后重跑一次 purge。info/exclude
    // 只挡 untracked;工作树 .gitignore(含子目录)按 gitignore(5) 优先级
    // 压过 info/exclude,`!.env` 类否定规则会在每次 add -A 把敏感文件重新
    // 收进影子 index——一次性迁移 purge(secret-excludes-v1 门控)只在
    // 升级时清一次,挡不住下一轮重入。purge 幂等(--ignore-unmatch),
    // 干净仓库上是一次廉价的空扫描。
    purge_secret_patterns_from_index(&repo, &execution_root)?;
    let tree = git_ok(&repo, &execution_root, &["write-tree"])?
        .trim()
        .to_string();
    let mut index = load_index(ledger_root, true)?;
    let previous = index.entries.last().cloned();
    let commit = match previous {
        Some(previous) => {
            let previous_tree = git_ok(
                &repo,
                &execution_root,
                &["rev-parse", &format!("{}^{{tree}}", previous.commit)],
            )?;
            if previous_tree.trim() == tree {
                previous.commit
            } else {
                commit_tree(&repo, &execution_root, &tree, kind)?
            }
        }
        None => commit_tree(&repo, &execution_root, &tree, kind)?,
    };
    let meta = CheckpointMeta {
        id: format!("c{}-{}", index.entries.len() + 1, now_nanos()),
        turn,
        kind,
        label: normalize_checkpoint_label(label),
        commit,
        created_at: now_seconds(),
    };
    // 每条 checkpoint 一个 ref：orphan commit 只有被 ref 指着才可达，否则
    // git gc（含下面的 --auto）会把未淘汰的历史快照对象当垃圾清掉。
    git_ok(
        &repo,
        &execution_root,
        &[
            "update-ref",
            &format!("refs/checkpoints/{}", meta.id),
            &meta.commit,
        ],
    )?;
    index.entries.push(meta.clone());
    // 淘汰辅助：把最老的可淘汰条目（跳过 preserve）移出 index 并删其 ref。
    // 返回实际淘汰条数。最新一条（刚登记的 meta）恒保留：压力分支名额滚存时
    // 会把 preserve 挡下的名额落到它头上——刚创建的 PreRestore 被裁掉再被
    // gc --prune=now 物理删除，undo 绑定静默断裂（评审 M3）。
    let mut preserve_with_newest: Vec<&str> = preserve.to_vec();
    preserve_with_newest.push(meta.id.as_str());
    let preserve_set = &preserve_with_newest;
    let evict_oldest = |index: &mut CheckpointIndex, count: usize| -> usize {
        let mut evicted_ids = Vec::new();
        let mut kept = Vec::with_capacity(index.entries.len());
        let mut evictable_left = count;
        for entry in index.entries.drain(..) {
            if evictable_left > 0 && !preserve_set.contains(&entry.id.as_str()) {
                evicted_ids.push(entry.id);
                evictable_left -= 1;
            } else {
                kept.push(entry);
            }
        }
        index.entries = kept;
        for id in &evicted_ids {
            let _ = git(
                &repo,
                &execution_root,
                &["update-ref", "-d", &format!("refs/checkpoints/{id}")],
            );
        }
        evicted_ids.len()
    };
    if index.entries.len() > MAX_CHECKPOINTS {
        let overflow = index.entries.len() - MAX_CHECKPOINTS;
        // 被裁掉的条目删 ref，commit 变为不可达，交给 git 后台回收；
        // 回收失败不影响裁剪语义（索引已裁，对象留到下次 gc）。
        evict_oldest(&mut index, overflow);
        let _ = git(&repo, &execution_root, &["gc", "--auto", "--quiet"]);
    }
    // 存储压力闸（对齐底座 MAX_SNAPSHOT_SIZE_MB）：LRU 裁条目不裁字节，大文件
    // 项目单靠条目数守不住体积。超预算时裁到一半条目 + 主动 gc 收敛（至少保留
    // 最新一条——刚登记的本条；被裁的 undo 绑定由可反悔判定如实收敛）。
    if shadow_repo_bytes(&repo) > MAX_SHADOW_REPO_BYTES && index.entries.len() > 1 {
        let target = (index.entries.len() / 2).max(1);
        let drain_count = index.entries.len() - target;
        let evicted = evict_oldest(&mut index, drain_count);
        let _ = git(&repo, &execution_root, &["gc", "--prune=now", "--quiet"]);
        eprintln!(
            "[checkpoints] shadow repo over {}MB budget, pruned {evicted} oldest entries",
            MAX_SHADOW_REPO_BYTES / 1024 / 1024,
        );
    }
    save_index(ledger_root, &index)?;
    Ok(meta)
}

fn commit_tree(repo: &Path, work_tree: &Path, tree: &str, kind: CheckpointKind) -> Result<String> {
    let message = match kind {
        CheckpointKind::Turn => "pinvou checkpoint",
        CheckpointKind::PreRestore => "pinvou pre-restore checkpoint",
    };
    let commit = git_ok(
        repo,
        work_tree,
        &[
            "-c",
            "user.name=Pinvou",
            "-c",
            "user.email=pinvou@localhost",
            "commit-tree",
            tree,
            "-m",
            message,
        ],
    )?
    .trim()
    .to_string();
    git_ok(
        repo,
        work_tree,
        &["update-ref", "refs/checkpoints/head", &commit],
    )?;
    Ok(commit)
}

/// 列出会话的全部 checkpoint（按创建顺序升序，turn 对齐用）。
pub fn list_checkpoints(ledger_root: &Path) -> Result<Vec<CheckpointMeta>> {
    Ok(load_index(ledger_root, platform::list_can_quarantine())?.entries)
}

fn find_checkpoint(
    ledger_root: &Path,
    checkpoint_id: &str,
    quarantine: bool,
) -> Result<CheckpointMeta> {
    validate_checkpoint_id(checkpoint_id)?;
    load_index(ledger_root, quarantine)?
        .entries
        .into_iter()
        .find(|entry| entry.id == checkpoint_id)
        .with_context(|| format!("checkpoint '{checkpoint_id}' 不存在"))
}

/// `diff --cached --raw` 单行解析（`:<srcmode> <dstmode> <srcsha> <dstsha> <status>\t<path>`，
/// rename/copy 多一个 `\t<newpath>`），非记录行返回 `None`。gitlink（嵌套仓库/
/// submodule，mode 160000）单独标注——快照不跟踪其内容、restore 不会
/// materialize 它（评审 M4）。
fn parse_raw_status_line(line: &str) -> Option<CheckpointChange> {
    let (header, paths) = line.split_once('\t')?;
    let fields: Vec<&str> = header.split_whitespace().collect();
    if fields.len() < 5 {
        return None;
    }
    let (src_mode, dst_mode, status) = (fields[0], fields[1], fields[4]);
    let label = if src_mode == "160000" || dst_mode == "160000" {
        "gitlink"
    } else {
        match status.chars().next() {
            Some('A') => "added",
            Some('M') => "modified",
            Some('D') => "deleted",
            Some('R') => "renamed",
            Some('C') => "copied",
            _ => "other",
        }
    };
    // R/C 状态是「旧路径\t新路径」，展示新路径。
    let path = paths.rsplit('\t').next()?.to_string();
    if path.is_empty() {
        return None;
    }
    Some(CheckpointChange {
        path,
        status: label.to_string(),
    })
}

/// 仅支持 `*` 的通配匹配（任意字符序列）。敏感模式均无斜杠，等价于
/// gitignore 对 basename 的匹配语义。
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t, mut star, mut mark) = (0usize, 0usize, None, 0usize);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(star_at) = star {
            p = star_at + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// path 是否命中敏感文件模式：模式均无斜杠 → 字面 = basename 精确匹配，
/// 含 `*` 的按 basename 通配（任意深度）。恒按大小写不敏感匹配（ASCII 折叠），
/// 与 info/exclude 的字符类模式、purge 的 `:(icase)` pathspec 三层同向
/// （评审 B1/M1）。
fn secret_path_matches(path: &str) -> bool {
    let basename = path.rsplit('/').next().unwrap_or(path);
    let basename = basename.to_ascii_lowercase();
    SECRET_EXCLUDES.iter().any(|pattern| {
        let pattern = pattern.to_ascii_lowercase();
        if pattern.contains('*') {
            wildcard_match(&pattern, &basename)
        } else {
            basename == pattern
        }
    })
}

/// Secret check for a `--raw` status path. `parse_raw_status_line` hands the
/// field through verbatim, and with `core.quotepath=false` git still C-quotes paths
/// containing quotes/backslashes/tabs (`"my \"key.pem"`), whose trailing
/// quote defeats a plain suffix match — while the patch filter (which parses
/// the quoted shapes) drops that section, leaving the two preview surfaces
/// inconsistent. Unquote before matching so both agree. Only the common
/// quote/backslash escapes are handled: the secret patterns are plain ASCII
/// names, so an exotic escape can at worst over-retain a list entry — never
/// leak a patch section (that filter is independent and conservative).
fn raw_status_path_is_secret(path: &str) -> bool {
    if secret_path_matches(path) {
        return true;
    }
    let unquoted = path
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(path);
    secret_path_matches(&unquoted.replace("\\\"", "\""))
}

/// Whether a `diff --git` section header points at a secret file. For the
/// C-quoted form (git emits `diff --git "a/x" "b/x"` when the path contains
/// quotes/tabs/non-ASCII) the a/ and b/ paths are extracted by quoted
/// segment; unquoted paths may contain spaces (plain spaces do not trigger
/// C-quoting), so both paths are split at the LAST ` b/` occurrence (same
/// trick git consumers use). A mis-split errs conservative — over-removing
/// rather than leaking — except for exotic quoted-binary shapes, disclosed.
/// Binary-file sections have no ---/+++ lines, so the header parse is their
/// only predicate; the token scan is the final fallback.
fn diff_section_is_secret(header: &str) -> bool {
    if let Some(rest) = header.strip_prefix("diff --git \"") {
        // C-quoted shape: extract the a/ and b/ paths by quoted segment
        // (the paths may contain spaces).
        if let Some(path) = rest.strip_prefix("a/").and_then(|s| s.split('"').next()) {
            if secret_path_matches(path) {
                return true;
            }
        }
        if let Some(path) = rest
            .split("\" \"")
            .nth(1)
            .and_then(|s| s.strip_prefix("b/"))
            .and_then(|s| s.split('"').next())
        {
            if secret_path_matches(path) {
                return true;
            }
        }
    }
    if let Some(rest) = header.strip_prefix("diff --git a/") {
        if let Some(split) = rest.rfind(" b/") {
            let old_path = &rest[..split];
            let new_path = &rest[split + " b/".len()..];
            if secret_path_matches(old_path) || secret_path_matches(new_path) {
                return true;
            }
        }
    }
    header
        .split_whitespace()
        .map(|token| token.trim_matches('"'))
        .filter_map(|token| {
            token
                .strip_prefix("a/")
                .or_else(|| token.strip_prefix("b/"))
        })
        .any(|token| secret_path_matches(token))
}

/// Path predicate for `--- a/<path>` / `+++ b/<path>` marker lines (the
/// rest of the line IS the path, spaces tolerated; a deleted file's marker
/// line carries a trailing tab pad, stripped first; when the path contains
/// tabs/quotes git C-quotes it as `--- "a/x"` — strip the outer quotes
/// before matching; /dev/null honestly never matches).
fn marker_line_is_secret(line: &str) -> bool {
    let path = line
        .strip_prefix("--- a/")
        .or_else(|| line.strip_prefix("+++ b/"))
        .or_else(|| line.strip_prefix("--- \"a/"))
        .or_else(|| line.strip_prefix("+++ \"b/"));
    match path {
        Some(path) => secret_path_matches(path.trim_end().trim_matches('"')),
        None => false,
    }
}

/// Drops every whole per-file diff section whose path matches a secret
/// pattern from a unified-diff text: old snapshots taken before a purge may
/// still carry secret plaintext in their trees (the purge only clears the
/// index), and the preview must not carry the plaintext into the UI.
/// Sections are buffered then judged (a header OR marker-line match drops
/// the whole section; binary sections rely purely on the header parse).
/// Lines are kept verbatim, terminators included: `str::lines` would strip a
/// trailing `\r`, silently turning a CRLF project's diff into an LF one that
/// no longer applies, and would append a newline to a patch that ended
/// without one.
fn filter_secret_paths_from_patch(patch: &str) -> String {
    let mut out = String::with_capacity(patch.len());
    let mut section: Vec<&str> = Vec::new();
    let mut section_secret = false;
    let flush = |out: &mut String, section: &mut Vec<&str>, secret: &mut bool| {
        if !*secret {
            for line in section.drain(..) {
                out.push_str(line);
            }
        } else {
            section.clear();
        }
        *secret = false;
    };
    for raw_line in patch.split_inclusive('\n') {
        // Judge on the content, emit the bytes: the predicates below match
        // path prefixes and would not see through a trailing `\r\n`.
        let line = raw_line.trim_end_matches('\n').trim_end_matches('\r');
        if line.starts_with("diff --git ") {
            flush(&mut out, &mut section, &mut section_secret);
            section_secret = diff_section_is_secret(line);
        } else if marker_line_is_secret(line) {
            section_secret = true;
        }
        section.push(raw_line);
    }
    flush(&mut out, &mut section, &mut section_secret);
    out
}

/// 快照与当前执行根的差异预览（即「回滚将撤销的变更」），供 UI 确认前展示。
///
/// `include_patch` gates the unified diff: the `changes` list is always
/// computed, but the patch costs a full `git diff` whose generation is
/// unbounded (only the read-back is capped), and the desktop preview renders
/// only the list — it must pass `false`. The patch surface exists for the
/// CLI. When `false`, `patch` is empty and `patch_truncated` is `false`.
/// The list is the rollback confirmation's authoritative inventory, so it
/// is streamed out of a private `git diff --output` spill to the end
/// (`git_raw_status_changes`) rather than captured under a byte bound:
/// snapshot admission bounds entries and content bytes, not pathname bytes,
/// so no in-memory capture bound can cover every admitted workspace, and
/// this list either comes back complete or the call fails — never clipped.
pub fn diff_checkpoint(
    ledger_root: &Path,
    execution_root: &Path,
    checkpoint_id: &str,
    include_patch: bool,
) -> Result<CheckpointDiff> {
    let _workspace_lock = platform::lock_workspace(ledger_root)?;
    let meta = find_checkpoint(ledger_root, checkpoint_id, platform::list_can_quarantine())?;
    let execution_root = canonical_execution_root(execution_root)?;
    let repo = ensure_repo(ledger_root, &execution_root)?;
    // add -A 让影子 index 反映当前执行根，diff --cached <commit> 即「快照→现在」。
    platform::stage_workspace(&repo, &execution_root)?;
    let listed = git_raw_status_changes(
        &repo,
        &execution_root,
        // --raw 带文件模式（gitlink 160000 = 嵌套仓库/submodule，清单中如实
        // 标注）；-M 开启 rename 检测；core.quotepath=false：非 ASCII 文件名
        // 原样输出（默认会把中文路径转成八进制转义，确认弹窗不可读）。
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--cached",
            "--raw",
            "-M",
            "--no-color",
            &meta.commit,
        ],
    )?;
    // legacy 快照（迁移前打的）tree 里可能仍含秘密原文：清单剔除命中敏感模式
    // 的条目，预览不谎称「回滚将删除 .env」（restore 实际保留工作区现有同名
    // 文件）。过滤恒大小写不敏感，与 exclude/purge 三层同向。
    let changes: Vec<CheckpointChange> = listed
        .into_iter()
        .filter(|change| !raw_status_path_is_secret(&change.path))
        .collect();
    let (patch, patch_truncated) = if !include_patch {
        // The desktop preview renders only the `changes` list. Generating the
        // unified diff here cost a full `git diff` per preview open — main
        // carried an explicit 「unified diff 不再生成」 decision for exactly
        // that reason — and nothing in the webview reads `patch`.
        (String::new(), false)
    } else {
        let (raw_patch, mut patch_truncated) = git_diff_capped(
            &repo,
            &execution_root,
            // 与 --raw 同开 -M + quotepath：changes 清单标 renamed 时 patch
            // 也是 rename 形态，中文路径在两处都是原文。
            &[
                "-c",
                "core.quotepath=false",
                "-c",
                "diff.noprefix=false",
                "-c",
                "diff.mnemonicPrefix=false",
                // The secret-path filter parses `diff --git a/<p> b/<p>` and the
                // `--- a/` / `+++ b/` markers, so the prefixes are part of its
                // contract, not cosmetics. They are configurable
                // (diff.noprefix, diff.srcPrefix, diff.dstPrefix,
                // diff.mnemonicPrefix), and `isolated_git_command` only
                // neutralizes the system and global config — the shadow repo's
                // OWN config still applies, and for an unbound session that repo
                // sits inside the directory the agent's own tools can write
                // (see the ledger note on `restore_checkpoint`). A single
                // `diff.noprefix = true` line there makes every section
                // unparseable to the filter and passes `.env` plaintext straight
                // into the preview. Pin them on the command line, where repo
                // config cannot reach.
                "diff",
                "--cached",
                "-M",
                "--no-color",
                // Same threat model, second escape hatch: `--no-ext-diff` closes
                // `diff.external` / `GIT_EXTERNAL_DIFF`, but textconv is a
                // separate switch and defaults to ON. `[diff "x"] textconv = <cmd>`
                // in the shadow repo's own config plus one `.gitattributes` line
                // makes git run an arbitrary command per file and substitute its
                // stdout as the diff body — arbitrary content reaching the preview
                // under a path the filter permits, and arbitrary execution in this
                // process's group.
                "--no-textconv",
                "--no-ext-diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                &meta.commit,
            ],
            DIFF_PATCH_LIMIT,
        )?;
        // Legacy snapshots (taken before the purge) may still carry secret
        // plaintext in their trees: whole sections matching a secret pattern
        // are dropped so the preview cannot leak it. The filter is always
        // case-insensitive, aligned with the exclude/purge layers. raw_patch
        // is already clamped to a line boundary, so a section header either
        // fully participates in the filter's judgment or is absent entirely —
        // truncation cannot leave half a secret-path header behind.
        let mut patch = filter_secret_paths_from_patch(&raw_patch);
        // Truncation signals through `patch_truncated` alone: consumers pin the
        // flag (and the byte cap), not a locale-specific tail appended to the
        // data — an embedded CJK string here would leak into CLI output and
        // bypass the trilingual i18n surface. The flag reports the raw `git diff`
        // output exceeding the cap (the filter only removes content, so a capped
        // read implies the caller is not seeing the full diff). The clamp is a
        // belt-and-braces for `from_utf8_lossy` expansion (one invalid byte
        // becomes three replacement bytes): it can only move the end backwards
        // to the previous line boundary, so a section header stays whole — and
        // when it does fire, content was dropped without the raw read ever
        // crossing the cap, so the flag must flip too.
        if patch.len() > DIFF_PATCH_LIMIT {
            let bytes = patch.as_bytes();
            let mut end = DIFF_PATCH_LIMIT;
            while end > 0 && bytes[end - 1] != b'\n' {
                end -= 1;
            }
            patch.truncate(end);
            patch_truncated = true;
        }
        (patch, patch_truncated)
    };
    Ok(CheckpointDiff {
        checkpoint: meta,
        changes,
        patch,
        patch_truncated,
    })
}

/// 回滚执行根到指定 checkpoint。恢复前先自动打一个「回滚点」快照（失败则中止，
/// 保证回滚永远可反悔），返回恢复结果（回滚点 + 被保留文件清单）供前端提示。
///
/// 写操作只落在执行根内：read-tree/checkout-index/clean 都以执行根为 work-tree，
/// 且不删 ignored 文件（不用 -x，node_modules 等不受波及）。敏感排除文件
/// （.env 等）不在 ignored 覆盖内时（如 .gitignore 用 `!.env` 显式放行）会被
/// `clean -fd` 波及，恢复流程在 clean 前后对其暂存/放回（见 [`RestoreOutcome`]）。
pub fn restore_checkpoint(
    ledger_root: &Path,
    execution_root: &Path,
    checkpoint_id: &str,
) -> Result<RestoreOutcome> {
    let _workspace_lock = platform::lock_workspace(ledger_root)?;
    let _metadata_lock = platform::lock_metadata(ledger_root, Duration::ZERO)?;
    let meta = find_checkpoint(ledger_root, checkpoint_id, true)?;
    let execution_root = canonical_execution_root(execution_root)?;
    // 回滚点快照失败必须中止：没有可反悔的兜底就不能动用户文件。
    // preserve 传入恢复目标：PreRestore 触发的 LRU/存储压力淘汰不得把目标
    // 本身裁掉（ref 删除 + commit prune 会让随后的 read-tree 失败，用户请求
    // 的历史被销毁，评审 M2）。
    let undo = create_checkpoint_preserving(
        ledger_root,
        &execution_root,
        None,
        CheckpointKind::PreRestore,
        // Fixed zh label persisted as ledger fidelity data (byte-identical
        // with the pre-cleanup surface) and printed verbatim by the CLI;
        // localizing it is a consumer-side decision (PR #602).
        &format!("回滚到 {} 前的自动快照", meta.id),
        &[&meta.id],
    )
    .context("回滚前自动快照失败，已中止回滚")?;
    let repo = repo_dir(ledger_root);
    git_ok(&repo, &execution_root, &["read-tree", &meta.commit])
        .context("读取 checkpoint 快照失败")?;
    // read-tree 整体替换 index：迁移前打的旧快照 tree 里可能仍含敏感文件，
    // 不清理就会被 checkout-index 写回工作区并被后续 add -A 重新跟踪（一次性
    // 迁移的效果被一次回滚复活）。恢复前按同一模式清影子 index（只动 index）。
    purge_secret_patterns_from_index(&repo, &execution_root)
        .context("清理快照中的敏感文件条目失败")?;
    // 敏感排除文件不属于「快照往返」语义（从不进快照），但 clean -fd 会物理
    // 删除它们中被 git 视为未 ignored 的那部分（.gitignore 的 `!.env` 否定规则
    // 优先级高于 info/exclude 的敏感模式，check-ignore 据此判非 ignored）——
    // CR 指控 A：一次回退把用户最新的 .env 连带清掉。clean 前择出暂存到
    // ledger（命名带本次恢复回合的回滚点 id，与快照同处私有树），clean 后
    // 原样放回，清单随结果返回供回执列出。
    // 2026-11-27 评审 P2：暂存必须在 checkout-index **之前**完成——旧顺序先
    // 改写工作区再暂存，大工作区的保留清单生成一旦失败（如进程输出上限），
    // 回退已实际发生而调用方拿到的是错误（对话与撤销记录不更新），状态自相
    // 矛盾。checkout-index 只改写已跟踪文件，暂存读到的未跟踪集合不受其影
    // 响，前置等价；改写前的任何失败都保持「回退未发生」的语义。
    let keep_dir = checkpoints_dir(ledger_root)
        .join(RESTORE_KEEP_DIR)
        .join(&undo.id);
    ensure_private_dir(&keep_dir).context("创建恢复暂存目录失败（回退已中止，工作区未动）")?;
    let staged_secrets =
        stage_rescue_candidates(&repo, &execution_root, &keep_dir).map_err(|error| {
            // 暂存中途失败：已落账本的明文副本此刻全是冗余（原件都还活着），
            // 与 checkout 失败分支同向清理；清不掉就把目录位置写进错误
            // （round-10 审：此前静默滞留到 600s reaper）。
            let cleanup = fs::remove_dir_all(&keep_dir);
            error.context(format!(
                "暂存待保留的敏感文件失败（回退已中止，工作区未动；副本{}）",
                if cleanup.is_ok() {
                    "已清理"
                } else {
                    "清理失败，明文副本滞留"
                }
            ))
        })?;
    if let Err(checkout_error) = git_ok(&repo, &execution_root, &["checkout-index", "-f", "-a"]) {
        // 原件仍在（clean 未执行），暂存副本是冗余明文：先尝试清理账本里的
        // 副本；清不掉就把目录位置写进错误——绝不让明文副本无披露地滞留
        // （round-9 审：此前的 `?` 直接返回，副本静默滞留到 600s reaper）。
        // round-12 审：目录位置只在副本真的滞留时披露（round-10/11 的
        // 「清不掉才写位置」设计意图在此落地——清理成功仍写路径，等于把
        // 私有树布局无谓地交给 UI 气泡/日志）。checkout-index -f -a 不是
        // 原子操作（实测会在部分文件已写回后才失败），错误措辞必须如实
        // 说明「可能已部分写回」并指路撤销恢复，而不是声称「回退已中止」。
        let cleanup = fs::remove_dir_all(&keep_dir);
        let stranded = cleanup.is_err().then(|| keep_dir.display().to_string());
        bail!(
            "写回 checkpoint 文件失败（回退未完成，工作区可能已部分写回，可用撤销恢复回退前状态；敏感文件副本{}{}）: {checkout_error:#}{}",
            if cleanup.is_ok() {
                "已清理"
            } else {
                "清理失败，副本保留"
            },
            stranded
                .map(|location| format!("，暂存目录 {location}"))
                .unwrap_or_default(),
            cleanup
                .err()
                .map(|error| format!("；清理错误 {error:#}"))
                .unwrap_or_default(),
        );
    }
    // 2026-11-27 评审 P2（保留判断两阶段统一）：checkout-index 会把快照跟踪
    // 的 .gitignore 写回工作区，可能翻转未跟踪敏感文件的 ignored 状态——
    // 写回前判「ignored」（clean 不波及、无需暂存）的文件，clean 眼里可能
    // 已是非 ignored（曾被误删并报成功）。旧顺序的保留清单在写回前定死，
    // 同一文件可能「未被暂存却被清理」。因此最终保留判断必须在 clean 所见
    // 的同一状态（写回后、清理前）做出：check-ignore 与 clean 同引擎同时点，
    // 判非 ignored 的进入放回清单，仍 ignored 的就地丢弃明文副本。本步不
    // 引入新的可失败分支（check-ignore 失败按「会被清理」的保守方向处理），
    // 「改写前失败 = 工作区不动」的语义保持不变。
    let preserved = partition_staged_secrets(&repo, &execution_root, &staged_secrets, &keep_dir);
    // 2026-11-27 评审 P2：清理成败都进恢复处置——clean 失败不再跳过放回。
    // 暂存副本可能是仅存数据；失败路径仍尝试放回，并如实报告已完成的阶段
    // （checkpoint 已写回、新建文件未清理、敏感文件去向）与暂存目录位置。
    if let Err(clean_error) = git_ok(&repo, &execution_root, RESTORE_CLEAN_ARGS) {
        let reinstated = reinstate_rescued_secret_files(&execution_root, &keep_dir, &preserved);
        let kept = if preserved.is_empty() {
            "无待放回文件"
        } else if reinstated.is_ok() {
            "已放回"
        } else {
            "放回失败，副本保留"
        };
        // round-11 审：放回失败时副本是仅存数据——目录必须改名进 preserved
        // 区（reaper 的 600s 规则不再触碰），回执指向新位置；放回成功才删目录。
        // round-12 审：目录位置只在副本真的滞留（放回失败且改名失败留原地）
        // 时披露——放回成功后目录已删除，错误里再写位置等于指向一个不存在
        // 的目录，也把私有树布局无谓地交给 UI/日志。
        let relocated = if reinstated.is_ok() {
            let _ = fs::remove_dir_all(&keep_dir);
            None
        } else {
            preserve_keep_dir(&keep_dir, ledger_root)
        };
        let stranded_location =
            (reinstated.is_err()).then(|| relocated.unwrap_or(keep_dir).display().to_string());
        bail!(
            "清理快照后新建文件失败（checkpoint 写回已完成，新建文件未清理；敏感文件{kept}{}）: {clean_error:#}{}",
            stranded_location
                .map(|location| format!("，暂存目录 {location}"))
                .unwrap_or_default(),
            reinstated
                .err()
                .map(|error| format!("；放回错误 {error:#}"))
                .unwrap_or_default()
        );
    }
    if let Err(error) = reinstate_rescued_secret_files(&execution_root, &keep_dir, &preserved) {
        // clean 已执行：原件已不在，暂存副本是唯一数据。如实报错并保留暂存
        // 目录供手工取回——静默吞掉等于数据丢失。目录改名进 preserved 区，
        // reaper 的 600s 规则不再触碰（round-11 审：改名前的承诺会在用户
        // 行动前被过期清扫无声撕毁）；改名失败目录留在原地等 reaper 重试。
        let relocated = preserve_keep_dir(&keep_dir, ledger_root);
        let keep_location = relocated.unwrap_or(keep_dir).display().to_string();
        bail!("被保留的敏感文件放回失败（原件已被清理，副本保留在 {keep_location}）: {error:#}");
    }
    // 放回成功即不再保留明文副本；清理失败仅留冗余（私有树内，reaper 会在
    // 过期后对账消化），不阻塞回执。
    if let Err(error) = fs::remove_dir_all(&keep_dir) {
        eprintln!("[checkpoints] 恢复暂存目录清理失败（留待随账本生命周期处理）: {error:#}");
    }
    Ok(RestoreOutcome {
        undo,
        preserved_secrets: preserved
            .iter()
            .map(|entry| entry.relative.clone())
            .collect(),
    })
}

/// 恢复收尾的 clean 参数。`-q` 是正确性而不是美观：clean 默认逐文件打印
/// 「Removing <path>」，一次恢复删掉几万个普通小文件（工作区准入允许
/// 20 万条目）时列表会越过平台层 4 MiB 捕获上限，而清理发生在
/// checkout-index 已经重写工作区**之后**——恢复实际完成却报错回滚收据，
/// 后续调度还可能把半程终止。静默后该站点对捕获上限免疫；`-fd` 的语义
/// （含目录、不动 ignored）不变。
const RESTORE_CLEAN_ARGS: &[&str] = &["clean", "-fd", "-q"];

/// 恢复期间暂存「被 clean 波及的敏感排除文件」的目录名（ledger 下，按恢复
/// 回合的回滚点 id 再分目录）。与影子仓库同处账本私有树——暂存副本是秘密
/// 明文，不能落到 /tmp 等世界可读位置（与 [`CheckpointSpill`] 的选址理由
/// 相同）。
const RESTORE_KEEP_DIR: &str = "restore-keeps";

/// 对账失败 / 放回失败时 keep 目录的改名去处（ledger 下，与
/// [`RESTORE_KEEP_DIR`] 同级）：reaper 与恢复流程都不触碰这里，滞留的
/// 明文副本等待用户按错误回执手工取回（round-11 审——错误回执承诺
/// 「副本保留」，改名前 reaper 的 600s 规则会在用户行动前销毁它们，
/// 而副本此刻是敏感文件的仅存数据）。
const RESTORE_KEEP_PRESERVED_DIR: &str = "restore-keeps-kept";

/// 恢复改写前，把「可能被 clean -fd 波及的敏感排除文件」择出暂存到
/// `keep_dir`，返回已暂存候选的相对路径清单（最终保留判断在写回后由
/// [`partition_staged_secrets`] 完成）。
///
/// 枚举用 `ls-files --others -z`（不带 `--exclude-standard`）：影子仓库的
/// info/exclude 本身就命中全部敏感模式，`--exclude-standard` 会把它们全部
/// 当成 ignored 漏掉，而这里要的正是 clean -fd 的删除全集。清单经
/// [`git_listing_spilled`] 流出账本私有 spill 文件、由
/// [`for_each_listing_record`] 逐记录读回：`ls-files` 没有 `diff --output`
/// 那样的输出重定向旗标，而快照准入只限条目数与内容字节、不限路径总字节
/// （见 [`RAW_STATUS_RECORD_LIMIT`]）——一次性捕获会在平台层 4 MiB 捕获
/// 上限处把 git 连树杀掉，合法大工作区（准入 20 万条目、419 字节路径的
/// 评审实锤约 72 MB 清单）从此无法回退或撤销。流读后清单规模只花 git
/// 子进程的磁盘，不占本进程 RSS。
///
/// 「非 ignored」初判交给 `check-ignore`（clean 的同一套规则引擎）：
/// .gitignore 的否定规则（`!.env`）优先级高于 info/exclude，被放行的
/// `.env` 据此判非 ignored——这正是曾被误删的危险形态。初判 ignored 的
/// 候选默认无需暂存（clean 不波及 ignored 文件），但若其所在目录链上有
/// 快照跟踪的 `.gitignore` 与盘上内容不一致（[`snapshot_ignore_flip_dirs`]），
/// 写回可能把它的 ignored 状态翻转为非 ignored——这类候选无论初判如何
/// 一律暂存，交由写回后的最终判断裁决；check-ignore 自身失败按「需要
/// 暂存」的保守方向处理（多暂存一份副本无害，漏暂存会丢数据）。
/// 翻转集按需计算：只有初判 ignored 的候选会消费它——判非 ignored 的候选
/// 无条件暂存，与翻转集无关，没有（ignored）候选时不为无影响的比较付恢复
/// 路径的失败面（2026-11-28 评审 P2：无条件执行曾让没有任何待保留文件的
/// 工作区也中止在规则对象比较上）。
///
/// 路径含非 UTF-8 字节的敏感文件（unpaired-surrogate 名称等）无法经
/// String 寻址暂存——记录命中敏感模式时回退在改写工作区之前响亮中止
/// （round-10 审 M-1：静默跳过会让 `clean -fd` 把原件连副本一起毁掉）。
///
/// 本函数的任何失败都发生在 checkout-index 之前，回退整体中止、工作区
/// 未动（调用方给错误加上「工作区文件未动」语境）。
fn stage_rescue_candidates(
    repo: &Path,
    execution_root: &Path,
    keep_dir: &Path,
) -> Result<Vec<StagedSecret>> {
    // 翻转集惰性到「首个初判 ignored 的候选」才计算（见函数 doc）。
    let mut flip_dirs: Option<Vec<String>> = None;
    let spill = CheckpointSpill::create(repo)?;
    let output = git_listing_spilled(
        repo,
        execution_root,
        &["ls-files", "--others", "-z"],
        &spill,
    )?;
    if !output.status.success() {
        bail!(
            "git ls-files --others 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let file = fs::File::open(spill.path()).context("open checkpoint untracked listing spill")?;
    // 第一遍（round-7 审 P-2）：先收集全部通过过滤的候选（敏感匹配、存在、
    // 非符号链接），再用一次 `git check-ignore --pathspec-from-file` 批量判
    // ignored——旧实现每候选起一个 git 进程（每个 5-15ms），大候选集上一
    // 次回退要付 O(N) 次进程启动。
    let mut candidates: Vec<StagedSecret> = Vec::new();
    for_each_listing_record(std::io::BufReader::new(file), |record| {
        // 敏感模式匹配对 lossy 形态做（invalid 字节只影响名称中段，`.pem`
        // 类通配后缀匹配不受影响）；随后 raw 记录必须可解码，否则按上面
        // 的函数级契约中止回退。
        let lossy_path = String::from_utf8_lossy(record);
        if lossy_path.is_empty() || !secret_path_matches(&lossy_path) {
            return Ok(());
        }
        let Ok(path) = std::str::from_utf8(record) else {
            bail!(
                "待保留的敏感文件路径含非 UTF-8 字节；回退已在改写工作区前中止，原文件不会被波及"
            );
        };
        let absolute = execution_root.join(path);
        // 符号链接不暂存：fs::copy 会跟随链接，把目标（工作区外的任意文件）
        // 的内容拷进账本反而扩大秘密暴露面；丢一个链接的代价远小于此
        // （快照侧对符号链接同样按保守方向处理）。FIFO/套接字/设备文件
        // 同样跳过：open() 会在 FIFO 上阻塞到有写入方出现，把整次回退
        // 卡死在工作区锁内（round-10 审），且这类路径不在快照域内。枚举后
        // 已消失的路径（并发删除竞态）按无需保留跳过；其余 lstat 失败如实
        // 失败——clean 尚未执行，中止回退不丢任何文件。错误不携带路径：
        // 敏感文件的位置不进错误链，与 count-only 披露同口径。
        let metadata = match fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("读取待保留文件元数据失败"),
        };
        if !metadata.is_file() {
            return Ok(());
        }
        candidates.push(StagedSecret {
            relative: path.to_string(),
            original_mode: original_unix_mode(&metadata),
        });
        Ok(())
    })?;
    let ignored_set = batch_check_ignored(repo, execution_root, &candidates);
    let mut staged = Vec::new();
    for entry in &candidates {
        let path = entry.relative.as_str();
        let ignored = ignored_set.contains(path);
        if ignored {
            if flip_dirs.is_none() {
                flip_dirs = Some(snapshot_ignore_flip_dirs(repo, execution_root)?);
            }
            // flip_dirs 刚在上方补齐，必然 Some；unwrap 是 clippy::unwrap_used
            // 硬门（unwrap_used=warn + CI -D warnings），改 if let 收敛。不可达
            // 的 None 分支跳过忽略恢复检查，与「不阻断回退」的函数主旨一致。
            if let Some(flip_dirs) = flip_dirs.as_deref() {
                if !ignore_flip_possible(path, flip_dirs) {
                    continue;
                }
            }
        }
        let absolute = execution_root.join(path);
        let destination = keep_dir.join(path);
        if let Some(parent) = destination.parent() {
            // 账本私有树内的暂存目录统一 0700（0600 文件口径的目录侧）。
            // 错误同样不携带路径（round-11 审）：parent 里含敏感文件相对
            // 目录结构，与下方同函数的 count-only 口径一致。
            ensure_private_dir(parent).context("创建恢复暂存目录失败")?;
        }
        // fs::copy 会沿用源文件权限（工作区明文通常 0644）；账本里的副本与
        // 其余明文暂存物统一 0600 口径——先建 0600 目标文件再流式拷内容
        // （create_secret_file 的 cfg(unix) 留在 platform 层）。错误不携带
        // 路径：敏感文件的位置不进错误链，与 count-only 披露同口径
        // （round-10 审 M-12）。
        let mut source = fs::File::open(&absolute).context("打开待保留的敏感文件失败")?;
        let mut destination_file = crate::platform::filesystem::create_secret_file(&destination)
            .context("创建待保留的敏感文件副本失败")?;
        std::io::copy(&mut source, &mut destination_file).context("暂存待保留的敏感文件失败")?;
        staged.push(entry.clone());
    }
    Ok(staged)
}

/// One-shot ignored set for the rescue candidates (round-7 review P-2): a
/// single `git check-ignore -z --stdin` replaces one process spawn per
/// candidate. Failure keeps the set empty — the conservative direction,
/// identical to how the per-path probe treated a spawn failure (every
/// candidate counts as not-ignored and gets staged for rescue).
///
/// `--stdin` 是 check-ignore 唯一支持的批量形态：`--pathspec-from-file`
/// 旗标只属于 add/mv/rm/commit/reset/status，check-ignore 会以 exit 129
/// 拒绝它们，本批量探针曾因此在所有 git 版本上退化为恒空集（每个候选被
/// 当作未忽略而整体暂存，2026-12-09 评审亲证）。候选仍写 0600 暂存文件
/// 作为子进程标准输入源（`Stdio::from(File)`，见 [`git_bounded`]），避
/// 免管道写入与超时守护互锁。
fn batch_check_ignored(
    repo: &Path,
    execution_root: &Path,
    candidates: &[impl AsRef<str>],
) -> std::collections::HashSet<String> {
    if candidates.is_empty() {
        return std::collections::HashSet::new();
    }
    // 暂存/子进程的任何失败都按契约降级为空集（doc：「失败保持空集——
    // 保守方向」，每个候选按未 ignored 处理：暂存侧全量暂存、partition
    // 侧全量放回，多暂存/多放回无害，漏暂存会丢数据）。
    let spill = match CheckpointSpill::create(repo) {
        Ok(spill) => spill,
        Err(error) => {
            log::warn!("check-ignore pathspec 暂存创建失败，按空集处理: {error:#}");
            return std::collections::HashSet::new();
        }
    };
    let mut pathspec = candidates
        .iter()
        .map(|candidate| candidate.as_ref())
        .collect::<Vec<_>>()
        .join("\0");
    pathspec.push('\0');
    if let Err(error) = fs::write(spill.path(), pathspec.as_bytes()) {
        log::warn!("check-ignore pathspec 暂存写入失败，按空集处理: {error:#}");
        return std::collections::HashSet::new();
    }
    let output = match git_bounded(
        repo,
        Some(execution_root),
        &["check-ignore", "-z", "--stdin"],
        Some(spill.path()),
        |error| anyhow::anyhow!("failed to run git check-ignore: {error}"),
    ) {
        Ok(output) => output,
        Err(error) => {
            log::warn!("git check-ignore 探针失败，按空集处理: {error:#}");
            return std::collections::HashSet::new();
        }
    };
    let mut ignored = std::collections::HashSet::new();
    // git 语义：0 = 有 ignored 命中（stdout 列出），1 = 无一命中（空集）。
    // round-13 F-82e：只有 0/1 两种出口码可信——其余一切（>1 的真实
    // 失败、code()==None 的信号杀死，如被超时 kill 打断在 stdout 写入
    // 中途）都按保守空集处理，绝不解析不完整输出：截断记录可能恰好是
    // 某候选名的真前缀（规则匹配 .env.local 而非 .env），把未忽略文件
    // 误判成 ignored 会让 rescue 跳过暂存、clean -fd 销毁明文。
    match output.status.code() {
        Some(0) | Some(1) => {}
        _ => {
            log::warn!(
                "git check-ignore 探针异常退出（{:?}），按空集处理",
                output.status.code()
            );
            return ignored;
        }
    }
    for record in output.stdout.split(|byte| *byte == 0u8) {
        if record.is_empty() {
            continue;
        }
        ignored.insert(String::from_utf8_lossy(record).into_owned());
    }
    ignored
}

/// 快照跟踪的 `.gitignore` 中，与其写回前生效内容不一致的目录前缀集。这些
/// 目录（含子树）的规则集在 checkout-index 写回后会变化，写回前的 ignore
/// 初判对它们不再可靠。
///
/// 只检查 git 忽略引擎真正读取的规则文件：条目 basename 必须恰为
/// `.gitignore`（恒大小写不敏感——大小写变体在大小写不敏感文件系统上同样
/// 被读取；`templates.gitignore` 之类非规则命名的跟踪条目 git 从不打开，
/// 参与判定只会虚增翻转面）。翻转源只有快照跟踪的 .gitignore：checkout-index
/// 只写 index 条目，未跟踪的盘上 .gitignore 原样保留，影子仓库的
/// info/exclude 与 core.excludesFile 不随写回变化。判定在读任何内容之前
/// 先区分索引与工作区的文件类型（模板项目常把 `.gitignore` 做成指向目录
/// 的符号链接——读目录必败，一律 `fs::read` 曾让整个回退在改写工作区前
/// 被阻断，桌面与 CLI 同时不可回退）：
///
/// - 索引条目是常规 blob（100644/100755）：写回后规则 = blob 内容。盘上
///   常规文件与 blob 按原始字节比较——经 `git hash-object --no-filters`
///   有界指纹进行（git 流式读盘，blob/盘上内容均不进入本进程内存，>4 MiB
///   的合法规则对象不再触碰共享捕获上限），读取失败（如权限）如实失败——
///   clean 尚未执行，中止回退不丢任何文件；盘上是符号链接时 git 不读取
///   链接形态的忽略规则（对链接字面 O_NOFOLLOW，check-ignore/status 均不
///   读取其目标），写回的却是常规文件——「链接→常规文件」的转换必然让
///   规则生效，与链接目标字节无关，保守按翻转，不阻断；盘上是目录、缺失，
///   或目录位置被普通文件占住（NotADirectory，写回会按 leading path 规则
///   清掉占位文件再建目录）同属「写回前无规则」，保守按翻转。
/// - 索引条目是符号链接（120000）：写回内容是链接目标路径而非规则文本。
///   盘上是同一目标路径的符号链接时写回前后形态完全一致，恒无翻转（模板
///   链接的主路径）；其余形态（缺失、常规文件、目录、目标不同的链接）
///   保守按翻转。
/// - 其余索引形态（gitlink 等）不读盘，保守按翻转。
fn snapshot_ignore_flip_dirs(repo: &Path, execution_root: &Path) -> Result<Vec<String>> {
    let spill = CheckpointSpill::create(repo)?;
    let output = git_listing_spilled(
        repo,
        execution_root,
        &[
            "ls-files",
            "--cached",
            "-s",
            "-z",
            "--",
            ":(icase)*.gitignore",
        ],
        &spill,
    )?;
    if !output.status.success() {
        bail!(
            "git ls-files --cached 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let file = fs::File::open(spill.path()).context("open checkpoint gitignore listing spill")?;
    let mut flip_dirs: Vec<String> = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for_each_listing_record(std::io::BufReader::new(file), |raw_record| {
        // lossy 解码即可：`.gitignore` 后缀是 ASCII，invalid 字节只出现在
        // 名称中段（mangled 名与真实候选的 lossy 前缀比对只会多暂存，
        // 保守方向）。
        let record = String::from_utf8_lossy(raw_record);
        let record = record.as_ref();
        // `ls-files -s -z` 记录形如「<mode> <oid> <stage>\t<path>\0」；
        // 无制表符的行按噪音跳过（读侧契约：坏记录报错而非猜）。
        let Some((meta, path)) = record.split_once('\t') else {
            return Ok(());
        };
        let mut meta_fields = meta.split(' ');
        let Some(mode) = meta_fields.next() else {
            return Ok(());
        };
        let Some(oid) = meta_fields.next() else {
            return Ok(());
        };
        if path.is_empty() {
            return Ok(());
        }
        // 只检查 git 忽略引擎真正读取的规则文件：basename 恰为 `.gitignore`。
        let basename = path.rsplit_once('/').map(|(_, base)| base).unwrap_or(path);
        if !basename.eq_ignore_ascii_case(".gitignore") {
            return Ok(());
        }
        let path = path.to_string();
        let oid = oid.to_string();
        if seen.iter().any(|entry| entry.0 == oid && entry.1 == path) {
            return Ok(());
        }
        seen.push((oid.clone(), path.clone()));
        let on_disk = execution_root.join(&path);
        // blob 字节只在符号链接分支读取：链接目标受 OS 路径长度限制（远小于
        // 捕获上限），一次性捕获不会越界；常规 blob 的内容比较在下方走
        // hash-object 有界指纹，不把内容拉进本进程（保守翻转分支无需读）。
        let blob_bytes = || -> Result<Vec<u8>> {
            let blob = git(repo, execution_root, &["cat-file", "blob", &oid])?;
            if !blob.status.success() {
                bail!(
                    "git cat-file blob 失败: {}",
                    String::from_utf8_lossy(&blob.stderr).trim()
                );
            }
            Ok(blob.stdout)
        };
        let differs = if mode == "120000" {
            // 索引是符号链接：写回的是链接目标路径本身而非规则文本。盘上
            // 同一目标路径的符号链接写回前后形态一致，恒无翻转；其余形态
            // 保守按翻转。
            match fs::symlink_metadata(&on_disk) {
                Ok(disk) if disk.is_symlink() => {
                    let target = fs::read_link(&on_disk)
                        .with_context(|| format!("读取工作区 .gitignore 链接目标失败: {path}"))?;
                    target.as_os_str().as_encoded_bytes() != blob_bytes()?.as_slice()
                }
                _ => true,
            }
        } else if mode == "100644" || mode == "100755" {
            // 索引是常规 blob：写回后规则 = blob 内容，按盘上生效形态分类。
            match fs::symlink_metadata(&on_disk) {
                // 盘上缺失：写回后规则凭空出现。路径形态导致的缺席（规则
                // 目录的位置被普通文件占住，POSIX 报 NotADirectory）同属
                // 「写回前读不到规则」——写回会按 leading path 规则清掉
                // 占位文件再建目录，保守按翻转；权限等真实读取故障仍如实
                // 失败。
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    true
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("读取工作区 .gitignore 元数据失败: {path}"));
                }
                // 目录：写回前 git 读不到规则（读目录必败），写回后规则出现。
                Ok(disk) if disk.is_dir() => true,
                // 符号链接：git 不读取链接形态的忽略规则（对链接字面
                // O_NOFOLLOW，目标字节永远进不了规则引擎），写回的却是常规
                // 文件——「链接→常规文件」的转换必然让规则生效，与链接目标
                // 字节是否一致无关，恒按翻转且不读目标内容。
                Ok(disk) if disk.is_symlink() => true,
                // 常规文件：按原始字节与 blob 比较。比较必须有界——旧实现
                // `cat-file blob` 一次性捕获再 `fs::read` 整读盘上文件，而
                // 快照准入只限总字节：>4 MiB 的合法规则对象会在共享捕获
                // 上限处报错，回退与绑定反悔在改写工作区前整体中止（2026-11-28
                // 评审 P2）。改为 `git hash-object --no-filters` 有界指纹：
                // git 流式读盘、只落 OID 不落内容，指纹与索引 OID 一致当且
                // 仅当原始字节一致（同一影子仓库同一对象格式）；--no-filters
                // 与「git 从盘上读规则」同用原始字节，不引入属性/CRLF 转换
                // 差值。git 读不到盘上文件（权限等真实读取故障）仍如实报错；
                // 指纹与索引 OID 不一致时写回内容必然不同，与逐字节比较同向。
                Ok(_) => match on_disk.to_str() {
                    Some(disk_path) => {
                        let disk_oid = git_ok(
                            repo,
                            execution_root,
                            &["hash-object", "--no-filters", "--", disk_path],
                        )
                        .with_context(|| format!("计算工作区 .gitignore 指纹失败: {path}"))?;
                        disk_oid.trim() != oid
                    }
                    // 无损 UTF-8 才能到达本分支（元数据已按该路径 stat 成功）；
                    // 极端环境下仍无法交给 git 时按「写回前规则不同」保守翻转。
                    None => true,
                },
            }
        } else {
            // 其余索引形态（gitlink 等）不读盘，保守按翻转。
            true
        };
        if differs {
            let dir = match path.rsplit_once('/') {
                Some((dir, _)) => dir.to_string(),
                None => String::new(),
            };
            if !flip_dirs.contains(&dir) {
                flip_dirs.push(dir);
            }
        }
        Ok(())
    })?;
    Ok(flip_dirs)
}

/// 候选路径是否落在会翻转 ignore 状态的目录链上（[`snapshot_ignore_flip_dirs`]
/// 结果的命中判定）：目录前缀按 ASCII 折叠大小写比较，根目录差异（空串）
/// 命中一切。折叠只在大小写敏感文件系统上对「仅大小写不同的同名目录」
/// 多暂存副本——保守方向；大小写不敏感文件系统上大小写不同的目录名本就
/// 共享同一物理目录，折叠是精确匹配。
fn ignore_flip_possible(path: &str, flip_dirs: &[String]) -> bool {
    let path = path.to_ascii_lowercase();
    flip_dirs
        .iter()
        .any(|dir| dir.is_empty() || path.starts_with(&format!("{}/", dir.to_ascii_lowercase())))
}

/// 写回后、clean 前的最终保留判断：对每个已暂存候选询问 clean 的同一套
/// 规则引擎（`check-ignore`，clean 起步时的同一工作区状态）——非 ignored
/// 的必被 clean 物理删除，进入放回清单；仍 ignored 的不被 clean 波及，
/// 其明文副本就地丢弃（原件持续存活，不制造多余副本）。check-ignore 自身
/// 失败按「会被清理」的保守方向处理：多放回一次无害，漏放回丢数据。
///
/// 本步没有可失败分支：改写后的失败面保持在既有「如实报告已完成阶段」的
/// 清理/放回路径内，不会制造「报错但回退已发生」的新状态。
fn partition_staged_secrets(
    repo: &Path,
    execution_root: &Path,
    staged: &[StagedSecret],
    keep_dir: &Path,
) -> Vec<StagedSecret> {
    // 一次批量判链取代每候选一个 git 进程（与暂存侧同一引擎、同一工作区
    // 状态，语义逐字节相同）；失败按「会被清理」的保守方向处理：多放回
    // 一次无害，漏放回丢数据。
    let ignored_set = batch_check_ignored(repo, execution_root, staged);
    staged
        .iter()
        .filter(|entry| {
            let ignored = ignored_set.contains(entry.relative.as_str());
            if ignored {
                // clean 不波及 ignored 文件，明文副本的使命在判断成立的
                // 瞬间结束——立即丢弃，明文只在必要时进账本（尽力而为；
                // 残留由 keep_dir 收尾统一清理）。
                let _ = fs::remove_file(keep_dir.join(&entry.relative));
            }
            !ignored
        })
        .cloned()
        .collect()
}

/// 逐记录流读 NUL 分隔的 `git ls-files -z` 清单 spill，对每条记录调用
/// `visit`；任何一条失败即整体失败——清单必须完整读出或不出（与
/// [`read_raw_status_changes`] 同一契约）。聚合规模无上界（与快照准入
/// 一致：准入限条目数与内容字节、不限路径字节），只有单条记录驻留内存；
/// 记录 = 一个路径（`-s` 变体另含固定字段），路径上限由操作系统给出
/// （[`RAW_STATUS_RECORD_LIMIT`] 的同一论证），越界是报错而不是截断解析。
fn for_each_listing_record(
    mut reader: impl std::io::BufRead,
    mut visit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    use std::io::{BufRead as _, Read as _};

    let mut record = Vec::new();
    loop {
        record.clear();
        // `take` 限单条记录可拉入的字节；填满额度仍没读到分隔符即越界。
        let read = (&mut reader)
            .take(RAW_STATUS_RECORD_LIMIT as u64 + 1)
            .read_until(0, &mut record)
            .context("read checkpoint listing spill")?;
        if read == 0 {
            break;
        }
        if record.len() > RAW_STATUS_RECORD_LIMIT {
            bail!("git 清单记录超过 {RAW_STATUS_RECORD_LIMIT} 字节");
        }
        // 记录以 NUL 结尾（read_until 连分隔符一起计入）；空记录按噪音跳过。
        if record.last() == Some(&0) {
            record.pop();
        }
        // raw 字节交回调用方：敏感路径过滤需要区分「可解码路径」与
        // 「仅 lossy 可匹配的非 UTF-8 记录」（round-10 审 M-1）。
        visit(&record)?;
    }
    Ok(())
}

/// clean 收尾后，把暂存的敏感文件原样放回执行根（clean 可能删掉了空目录，
/// 放回前重建父目录）。
fn reinstate_rescued_secret_files(
    execution_root: &Path,
    keep_dir: &Path,
    preserved: &[StagedSecret],
) -> Result<()> {
    for entry in preserved {
        let destination = execution_root.join(&entry.relative);
        if let Some(parent) = destination.parent() {
            // 工作区内的目标目录只建不改权——这些目录可能是用户项目的
            // 既有目录（如 src/），0700 会破坏工作区权限面。错误同样不
            // 携带路径：parent 就是敏感文件所在的工作区目录，位置不进
            // 错误链（round-11 审，与 M-12 同口径）。
            fs::create_dir_all(parent).context("重建目标目录失败")?;
        }
        // round-12 审：写回侧防穿链——destination 若是 symlink（含悬空，
        // `exists()` 会误判缺失），fs::copy 会穿链把明文写进任意目标；
        // 拒绝后走既有放回失败路径（目录进 preserved 区），明文绝不落到
        // 工作区外的任意位置。错误不携带路径（round-10 审 M-12）。
        // round-13 F-29：非普通文件同样拒绝——FIFO/套接字占位时
        // fs::copy 的写端打开会永久阻塞（reaper/放回线程卡死）；与
        // reconcile 侧同口径（暂存侧 round-10 已钉）。
        match destination.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                bail!("放回目标位置被符号链接占用，拒绝穿链写入");
            }
            Ok(meta) if !meta.file_type().is_file() => {
                bail!("放回目标位置被非普通文件占用，拒绝写入");
            }
            _ => {}
        }
        // 错误不携带路径：敏感文件的位置不进错误链（round-10 审 M-12）。
        // round-13 F-29：先写同名临时文件再原子改名——中断的拷贝不再在
        // 工作区留半截明文，分类与落盘之间目标被换成 FIFO 也不会被阻塞
        // 或写穿（rename 不打开目标）。
        copy_file_atomically(&keep_dir.join(&entry.relative), &destination)
            .context("放回被保留的敏感文件失败")?;
        // 暂存副本统一 0600；「原样放回」要把源文件的 Unix 模式一并还原
        // （round-10 审：fs::copy 沿副本权限，会让放回后的文件静默变
        // 0600）。还原失败不致命——内容已归位，尽力而为。
        #[cfg(unix)]
        {
            let _ = std::fs::set_permissions(
                &destination,
                std::os::unix::fs::PermissionsExt::from_mode(entry.original_mode),
            );
        }
    }
    Ok(())
}

/// 只操作 refs 的 git 调用（update-ref/gc 不需要 work-tree）。
/// 与写路径共用陈旧锁清扫重试：被超时 kill 的 git 会留下
/// `refs/checkpoints/*.lock`，无清扫时删 ref 永久失败，ref 与其对象泄漏。
fn git_ref(repo: &Path, arguments: &[&str]) -> Result<std::process::Output> {
    git_bounded(repo, None, arguments, None, |error| {
        anyhow::anyhow!("执行 git {} 失败: {error}", arguments.join(" "))
    })
}

/// 回退后作废被截对话分支的 Turn checkpoint（设计审阅 P0 修复）。
///
/// turn 序号是消息序列里的相对位置：`rewind_to_turn` 恢复 + 截断后，用户重新
/// 创作的新一轮会复用 turn 编号；若 index 里仍留着被截分支 `turn > keep_turns`
/// 的旧 Turn 快照，对齐规则（`resolve_rewind_plan` 与前端 first-wins）会把新
/// 分支的对齐锚到旧快照上，再次回退恢复出被遗弃分支的代码状态，历史错乱。
///
/// 本函数从 index 移除 `kind == Turn && turn > keep_turns` 的条目并删其
/// `refs/checkpoints/<id>` ref（照抄 LRU 淘汰段的 `update-ref -d` + 末尾
/// `gc --auto` 模式），保留原有条目顺序；PreRestore 条目（turn=None）不动——
/// 被截分支的代码状态已由本次 rewind 强制的 PreRestore 快照兜底，不丢反悔能力。
/// 返回作废条数；无符合条件条目时幂等返回 0（不触碰磁盘）。
pub fn invalidate_turn_checkpoints_after(ledger_root: &Path, keep_turns: u32) -> Result<usize> {
    invalidate_entries_if(ledger_root, |entry| {
        entry.kind == CheckpointKind::Turn && entry.turn.is_some_and(|turn| turn > keep_turns)
    })
}

/// 陈旧快照和解（评审 finding：作废失败/崩溃残留）。`invalidate_turn_checkpoints_after`
/// 是清理性质，失败只记日志；残留的旧分支快照随后会在 first-wins 下抢占同号
/// turn 的对齐锚。sidecar 回退备份先于截断落盘，是可靠的和解凭据：对某次回退
/// （keep_turns，截断时刻），`turn > keep_turns` 且**创建于截断时刻之前**的
/// Turn 快照必属被截分支——回退后新分支的同号快照创建于截断之后，不受波及。
/// created_at 与截断时刻同为秒级：同秒创建的条目无法区分归属，按被截分支
/// 处理（安全方向，见谓词处注释）。rewind 预检按备份记录逐条调用本函数，
/// 让作废最终一致、自愈。
///
/// `created_before` 为秒级时间戳（备份记录 `rewound_at` 的解析结果）。
pub fn invalidate_stale_turn_checkpoints(
    ledger_root: &Path,
    keep_turns: u32,
    created_before: i64,
) -> Result<usize> {
    invalidate_entries_if(ledger_root, |entry| {
        entry.kind == CheckpointKind::Turn
            && entry.turn.is_some_and(|turn| turn > keep_turns)
            // <= 故意不收紧为 <：秒级精度下同秒条目无法区分归属，按被截分支
            // 处理是安全方向——误删新分支锚点只让后续回退到该轮降级为仅对话，
            // 漏删被截锚点会重新引入 first-wins 劫持，且该截止随记录固定、
            // 不会被后续和解自动修正。
            && entry.created_at <= created_before
    })
}

/// 按谓词作废条目：从 index 移除命中项并删其 `refs/checkpoints/<id>` ref
/// （照抄 LRU 淘汰段的 `update-ref -d` + 末尾 `gc --auto` 模式），保留原有
/// 条目顺序。返回作废条数；无命中时幂等返回 0（不触碰磁盘）。
fn invalidate_entries_if(
    ledger_root: &Path,
    matches: impl Fn(&CheckpointMeta) -> bool,
) -> Result<usize> {
    let mut index = load_index(ledger_root, platform::list_can_quarantine())?;
    let _lock = if !platform::list_can_quarantine() && index.entries.iter().any(&matches) {
        let lock = platform::lock_metadata(ledger_root, Duration::from_secs(2))?;
        index = load_index(ledger_root, true)?;
        lock
    } else {
        None
    };
    // partition 稳定保序：kept 即「原顺序去掉被作废条目」。
    let (kept, invalidated): (Vec<CheckpointMeta>, Vec<CheckpointMeta>) =
        index.entries.into_iter().partition(|entry| !matches(entry));
    if invalidated.is_empty() {
        return Ok(0);
    }
    // 影子仓库不存在（如从未成功快照却有残留索引）时 refs 无从删起，索引照裁。
    let repo = repo_dir(ledger_root);
    if repo.join("HEAD").is_file() {
        for entry in &invalidated {
            let _ = git_ref(
                &repo,
                &[
                    "update-ref",
                    "-d",
                    &format!("refs/checkpoints/{}", entry.id),
                ],
            );
        }
        let _ = git_ref(&repo, &["gc", "--auto", "--quiet"]);
    }
    index.entries = kept;
    save_index(ledger_root, &index)?;
    Ok(invalidated.len())
}

/// 按 id 移除单条 checkpoint（index 条目 + ref），返回是否真的移除了一条。
/// 用于发送失败后作废「未成活」的 Turn 快照（chat.rs send_error 路径）——按 id
/// 精确删除，覆盖 turn 序号为 None（计数失败兜底）的情形；幂等，不存在即 false。
pub fn drop_checkpoint(ledger_root: &Path, checkpoint_id: &str) -> Result<bool> {
    validate_checkpoint_id(checkpoint_id)?;
    Ok(invalidate_entries_if(ledger_root, |e| e.id == checkpoint_id)? > 0)
}

/// 测试专用 git 可用性探测，供本模块测试与命令层测试
/// （`app/commands/checkpoints.rs`）共用：无 git 的环境里相关用例跳过而非报错。
#[cfg(test)]
pub(crate) fn git_available() -> bool {
    let available = crate::platform::process::HiddenCommand::new("git")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    // A silent skip would let security/parity regressions pass a git-less CI
    // lane invisibly; say so when the coverage is skipped.
    if !available {
        eprintln!("[checkpoints] skipping git-dependent test coverage: git is unavailable");
    }
    available
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The checkpoint trim seeds/asserts are cap-relative (they read the
    /// constant), so the 20→100 raise shipped without anything holding the
    /// VALUE — pin the shipped literal (r6 review, same rationale as the
    /// rewind 100 pin).
    #[test]
    fn checkpoint_lru_cap_stays_at_100() {
        assert_eq!(MAX_CHECKPOINTS, 100);
    }

    /// round-12 审（B-2 回归修复）：回拨 mtime 的测试助手统一走
    /// filetime——keep **目录**在 Windows 上无法用 std `File::open` 打开
    /// （CreateFile 需要 FILE_FLAG_BACKUP_SEMANTICS，std 句柄也没有
    /// FILE_WRITE_ATTRIBUTES 访问位；此前 Unix-only 写法让
    /// stale_keep_dir_reconcile_failure_is_preserved_not_destroyed 在
    /// windows-rust-test (regression) 上确定性崩溃）。文件与目录同入口，
    /// 消灭「测试只在 Linux 跑得动」的写法漂移。
    fn backdate_mtime(path: &Path, modified: SystemTime) {
        // filetime 的 deprecation 指向 std 的 `File::set_times`——那正是
        // Windows 上打不开目录的那条路（std `File::open` 目录需要
        // FILE_FLAG_BACKUP_SEMANTICS，本仓库不该为测试手写裸 CreateFileW）。
        // filetime 内部就是正确的跨平台实现，此处的 deprecated 噪声按
        // 已证实的理由静默。
        #[allow(deprecated)]
        filetime::set_file_mtime(path, filetime::FileTime::from_system_time(modified)).unwrap();
    }

    /// Round-12 复审 P2:快照路径的 add -A 之后必须紧跟 purge。工作树
    /// `.gitignore` 的否定规则(`!.env`)按 gitignore(5) 优先级压过
    /// info/exclude,会在每个快照把敏感文件重新收进影子 index——一次性
    /// 迁移 purge 只在升级时清一次,挡不住下一轮重入。源码契约钉:删掉
    /// 快照流程里的 purge 调用必须在此变红(restore 路径的 read-tree 后
    /// purge 与 ensure_repo 的迁移 purge 是另两处独立防线,不受影响)。
    /// 钉在 `platform::stage_workspace` 调用上:该封装在所有平台都以
    /// add -A 收尾(Windows 仅在其前补 write-tree/read-tree 重哈希),
    /// purge 紧跟它即紧跟 add -A。
    #[test]
    fn snapshot_purge_follows_the_add_in_the_capture_flow() {
        let source = include_str!("mod.rs");
        let capture = source
            .split("fn create_checkpoint_preserving(")
            .nth(1)
            .expect("create_checkpoint_preserving must exist");
        let capture_body = capture
            .split("\nfn ")
            .next()
            .expect("capture body must be extractable");
        let add = capture_body
            .find("platform::stage_workspace(&repo, &execution_root)")
            .expect(
                "capture must stage through platform::stage_workspace (add -A on every platform)",
            );
        let purge = capture_body
            .find("purge_secret_patterns_from_index(&repo, &execution_root)")
            .expect("the snapshot-path purge must follow the add -A");
        assert!(
            purge > add,
            "the snapshot-path purge must run after the add -A to re-close the gitignore-negation hole"
        );
    }

    /// Upgrade regression: index entries written before `CheckpointMeta.label`
    /// was restored carry no `label` key. The field must deserialize with its
    /// default instead of failing the whole index parse — a failed parse hits
    /// the quarantine branch, which rebuilds from an empty index and leaves
    /// every shadow-repo snapshot unlistable (user-visible history loss on
    /// upgrade). Pure JSON: no git fixture needed.
    #[test]
    fn main_era_index_without_label_key_still_loads() {
        let dir = TestDir::new("label-upgrade");
        let path = index_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{
  "version": 1,
  "entries": [
    {"id": "c1-1758000000000000000", "turn": 1, "kind": "turn",
     "commit": "0123456789abcdef0123456789abcdef01234567", "createdAt": 1758000000},
    {"id": "c2-1758000000000000001", "turn": 2, "kind": "preRestore",
     "label": "legacy value", "commit": "fedcba9876543210fedcba9876543210fedcba98",
     "createdAt": 1758000060}
  ]
}"#,
        )
        .unwrap();
        let index = load_index(dir.path(), true).expect("a main-era index must deserialize");
        assert_eq!(index.entries.len(), 2, "both entries must survive the load");
        assert_eq!(
            index.entries[0].label, "",
            "a missing label defaults to empty"
        );
        assert_eq!(
            index.entries[1].label, "legacy value",
            "a present label must still be read"
        );
        // No quarantine file may appear next to the index.
        let corrupt: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter_map(|entry| {
                let p = entry.path();
                p.to_str()
                    .is_some_and(|s| s.contains(".corrupt-"))
                    .then_some(p)
            })
            .collect();
        assert!(
            corrupt.is_empty(),
            "the index must not be quarantined: {corrupt:?}"
        );
    }

    /// Round-12 review: the label chain has no end-to-end pin — nothing
    /// asserted that a caller-supplied label actually reaches the ledger
    /// through normalize. The expected value is computed inline (trim +
    /// first 80 chars) instead of via `normalize_checkpoint_label`, so a
    /// silently dropped or un-normalized label both go red.
    #[test]
    fn checkpoint_label_lands_in_the_ledger_normalized() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("label-e2e-ledger");
        let exec = TestDir::new("label-e2e-exec");
        exec.write("a.txt", "v1\n");
        let raw = format!("  {} tail", "深".repeat(100));
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            &raw,
        )
        .expect("checkpoint");
        let listed = list_checkpoints(ledger.path()).expect("list");
        assert_eq!(listed.len(), 1);
        let expected: String = raw.trim().chars().take(80).collect();
        assert_eq!(
            listed[0].label, expected,
            "label must be trimmed and capped at 80 chars"
        );
        assert_eq!(listed[0].label.chars().count(), 80);
        assert!(
            listed[0].label.ends_with('深'),
            "CJK must not be split mid-character"
        );
    }

    #[test]
    fn normalize_checkpoint_label_trims_and_caps_by_chars() {
        assert_eq!(normalize_checkpoint_label("  x  "), "x");
        assert_eq!(normalize_checkpoint_label(""), "");
        let cjk: String = "深".repeat(120);
        let normalized = normalize_checkpoint_label(&cjk);
        assert_eq!(normalized.chars().count(), 80);
        assert!(
            normalized.ends_with('深'),
            "truncation must not split a character"
        );
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "pinvou3-checkpoint-{label}-{}-{}",
                std::process::id(),
                now_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, relative: &str, content: &str) {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            // 先写暂存文件再 rename 覆盖目标：暂存文件创建时目标仍存在，其
            // inode 必然不同于目标——也就是不同于 git 上次 `add` 缓存的索引
            // 条目（前提：每条路径在两次索引刷新之间至多写一次，本模块各测试
            // 均如此）。原地重写与「先删后写」都不安全：ext4 会把刚释放的
            // inode 立刻发回，等长重写落进同一时间戳粒度时 stat（ino/mtime/
            // size）可能与缓存条目完全一致，git 信任索引跳过内容重读——
            // `add -A` 保留陈旧 blob，diff/restore 断言随机失败（2026-09-18
            // `rust-test` flake 的根因，#576 的 CI 在 Linux 上复发过）。
            let mut staging = path.clone().into_os_string();
            staging.push(format!(".pinvou3-new-{}", now_nanos()));
            let staging = PathBuf::from(staging);
            fs::write(&staging, content).unwrap();
            fs::rename(&staging, &path).unwrap();
        }

        fn read(&self, relative: &str) -> Option<String> {
            fs::read_to_string(self.0.join(relative)).ok()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git_available() -> bool {
        let available = crate::platform::process::HiddenCommand::new("git")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        // A silent skip would let security/parity regressions pass a git-less CI
        // lane invisibly; say so when the coverage is skipped.
        if !available {
            eprintln!("[checkpoints] skipping git-dependent test coverage: git is unavailable");
        }
        available
    }

    /// 敏感文件 exclude 语义：.env（任意深度，gitignore 语义的 exclude 文件
    /// 本就在任意深度生效）/私钥本体不进快照；.env.example、id_rsa.pub 等
    /// 示例/公钥照常进快照。匹配恒大小写不敏感（info/exclude 字符类模式），
    /// 大小写敏感文件系统上 `.ENV`/`ID_RSA`/`SERVER.KEY` 等变体同样命中。
    /// 本测试锚定 exclude 集合的回归。
    #[test]
    fn secret_files_are_excluded_but_examples_and_public_keys_are_tracked() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("secret-ledger");
        let exec = TestDir::new("secret-exec");
        exec.write(".env", "SECRET=1\n");
        exec.write("sub/.env", "SECRET=2\n");
        exec.write(".env.local", "SECRET=3\n");
        exec.write(".env.example", "EXAMPLE=\n");
        exec.write("id_rsa", "PRIVATE\n");
        exec.write("id_rsa.pub", "PUBLIC\n");
        exec.write("SERVER.KEY", "SECRET=4\n");
        exec.write("src/a.rs", "a\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        let repo = repo_dir(ledger.path());
        let tracked = git_ok(&repo, exec.path(), &["ls-files"]).unwrap();
        let is_tracked = |path: &str| tracked.lines().any(|line| line == path);
        assert!(is_tracked(".env.example"), "示例文件应照常进快照");
        assert!(is_tracked("id_rsa.pub"), "公钥应照常进快照");
        assert!(is_tracked("src/a.rs"));
        assert!(!is_tracked(".env"), ".env 不得进快照");
        assert!(!is_tracked("sub/.env"), "任意深度的 .env 不得进快照");
        assert!(!is_tracked(".env.local"));
        assert!(!is_tracked("id_rsa"), "私钥本体不得进快照");
        assert!(
            !tracked.lines().any(|line| line.eq_ignore_ascii_case(".env")
                || line.eq_ignore_ascii_case("server.key")
                || line.eq_ignore_ascii_case("id_rsa")),
            "大小写变体的秘密文件不得进快照: {tracked}"
        );
    }

    /// 残留锁清扫必须覆盖三类锁（index/config/refs 子树），且只删 `.lock`：
    /// config 与 refs 本体是仓库数据，绝不能被清扫误伤。零阈值变体用于钉住
    /// 覆盖面，无需回拨 mtime。
    #[test]
    fn stale_lock_sweep_covers_index_config_and_refs_locks() {
        let ledger = TestDir::new("lock-sweep-ledger");
        let repo = ledger.path().join("checkpoints");
        for rel in [
            "index.lock",
            "config.lock",
            "refs/checkpoints/head.lock",
            "refs/checkpoints/deadbeef.lock",
        ] {
            let path = repo.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"stale").unwrap();
        }
        // 仓库本体数据，清扫不得触碰。
        for rel in ["config", "index", "refs/checkpoints/head"] {
            let path = repo.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"data").unwrap();
        }

        assert!(clear_stale_git_locks_older_than(
            &repo,
            std::time::Duration::ZERO
        ));
        for rel in [
            "index.lock",
            "config.lock",
            "refs/checkpoints/head.lock",
            "refs/checkpoints/deadbeef.lock",
        ] {
            assert!(!repo.join(rel).exists(), "{rel} 应被清扫");
        }
        for rel in ["config", "index", "refs/checkpoints/head"] {
            assert!(repo.join(rel).exists(), "{rel} 是仓库数据，不得被清扫");
        }
        // 再跑一遍：无可清锁，返回 false 且不误删数据。
        assert!(!clear_stale_git_locks_older_than(
            &repo,
            std::time::Duration::ZERO
        ));
        assert!(repo.join("refs/checkpoints/head").exists());
    }

    /// 安全方向：年轻的锁（可能是并发活锁或刚启动的 git）即使让 git 调用
    /// 失败，也绝不能被清除——`git()` 的重试只在锁被确证陈旧时发生。
    #[test]
    fn young_lock_is_never_cleared_and_retry_is_declined() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("young-lock-ledger");
        let exec = TestDir::new("young-lock-exec");
        exec.write("a.rs", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        let repo = repo_dir(ledger.path());
        let lock = repo.join("index.lock");
        fs::write(&lock, b"held by a live git").unwrap();

        let error = git_ok(&repo, exec.path(), &["add", "-A"]).unwrap_err();
        assert!(
            format!("{error:#}").contains("失败"),
            "持锁时 git 调用必须失败: {error:#}"
        );
        assert!(lock.exists(), "年轻锁不得被清除");
    }

    /// `git_ref`（drop/invalidate 路径）与写路径同样享有陈旧锁清扫：
    /// 被超时 kill 的 update-ref 会留下 `refs/checkpoints/<id>.lock`，
    /// 无清扫时删 ref 永久失败而索引条目已删，ref 与对象随之泄漏。
    /// 锁龄用 `File::set_times` 回拨，不依赖 sleep。
    #[test]
    fn git_ref_clears_stale_ref_lock_and_retries() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("ref-lock-ledger");
        let exec = TestDir::new("ref-lock-exec");
        exec.write("a.rs", "v1\n");
        let checkpoint = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        let repo = repo_dir(ledger.path());
        let ref_name = format!("refs/checkpoints/{}", checkpoint.id);
        let lock = repo.join(format!("{ref_name}.lock"));
        fs::create_dir_all(lock.parent().unwrap()).unwrap();
        fs::write(&lock, b"left by a killed git").unwrap();
        // 锁龄回拨到两个预算之外，跨过「确证陈旧」阈值。
        let stale = std::time::SystemTime::now() - 2 * GIT_COMMAND_TIMEOUT;
        backdate_mtime(&lock, stale);

        git_ref(&repo, &["update-ref", "-d", &ref_name]).expect("陈旧 ref 锁应被清扫并重试成功");
        assert!(!lock.exists(), "陈旧 ref 锁应被清扫");
        // ref 确实已删：loose ref 文件随 update-ref -d 消失。
        assert!(
            !repo.join(&ref_name).exists(),
            "ref 文件应已随成功的 update-ref -d 删除"
        );
    }

    /// M3 回归：中文（非 ASCII）文件名在 diff 预览中原样上屏，不被
    /// core.quotepath 转成八进制转义。
    #[test]
    fn diff_preview_shows_non_ascii_paths_verbatim() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("quotepath-ledger");
        let exec = TestDir::new("quotepath-exec");
        exec.write("文档/需求.md", "v1\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write("文档/需求.md", "v2\n");
        exec.write("新建文件.rs", "fn main() {}\n");

        let diff = diff_checkpoint(ledger.path(), exec.path(), &first.id, true).unwrap();
        assert!(
            diff.changes
                .iter()
                .any(|change| change.path == "文档/需求.md"),
            "中文路径必须原样出现在清单: {:?}",
            diff.changes
        );
        assert!(
            diff.changes
                .iter()
                .any(|change| change.path == "新建文件.rs")
        );
        // The patch side carries the same pin: without the patch call's own
        // `-c core.quotepath=false`, the header would render octal escapes,
        // which both garbles the preview and blinds the secret filter's
        // section-header parse.
        assert!(
            diff.patch.contains("文档/需求.md"),
            "non-ASCII paths must reach the patch verbatim: {:?}",
            &diff.patch[..diff.patch.len().min(400)]
        );
        assert!(
            !diff.patch.contains("\\346"),
            "the patch must not carry octal-escaped paths: {:?}",
            &diff.patch[..diff.patch.len().min(400)]
        );
    }

    /// B1 回归（评审 Blocker）：大写命名的秘密文件（`.ENV`）在大小写敏感
    /// 文件系统上曾逃过 exclude 被快照跟踪，restore 的 icase purge 把它移出
    /// index 后被 `clean -fd` 物理删除。info/exclude 改用恒大小写不敏感的
    /// 字符类模式后（core.ignorecase 仍按文件系统探测，不强制 true）：`.ENV`
    /// 永不进快照、被 ignored 而不受 clean 波及——用户在 turn 间对它的修改
    /// 原样保留，restore 后仍然存在且内容不变。
    #[test]
    fn uppercase_secret_survives_restore_untouched() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("icase-ledger");
        let exec = TestDir::new("icase-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".ENV", "SECRET=before\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        // turn 1 同时改了普通文件和大写秘密文件。
        exec.write("ok.txt", "v2\n");
        exec.write(".ENV", "SECRET=after\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        // 大写秘密从未进快照（exclude 的字符类模式恒大小写不敏感）。
        let repo = repo_dir(ledger.path());
        let tracked = git_ok(&repo, exec.path(), &["ls-files"]).unwrap();
        assert!(
            !tracked
                .lines()
                .any(|line| line.eq_ignore_ascii_case(".env"))
        );

        // 回退到 turn 1：普通文件恢复，.ENV 存活且保持用户最新内容（未被
        // checkout-index 覆盖、未被 clean 删除）。
        restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            exec.read(".ENV").as_deref(),
            Some("SECRET=after\n"),
            "大写秘密文件必须在 restore 后存活且内容不变"
        );
    }

    /// CR 指控 A 回归：工作区 .gitignore 用 `!.env` 否定规则放行敏感文件时，
    /// .env 因 gitignore 优先级压过 info/exclude 而成为「untracked 且非
    /// ignored」——restore 收尾的 clean -fd 曾把它物理删除（快照侧 per-snapshot
    /// purge 保证它不进快照，但 clean 只看 ignored 与否）。修复后：clean 前
    /// 择出暂存到 ledger、clean 后原样放回，回执（RestoreOutcome）列出被保留
    /// 的文件清单；文件本身仍不进快照、暂存副本不残留明文。
    #[test]
    fn restore_preserves_gitignore_negated_secret_file() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-ledger");
        let exec = TestDir::new("keep-exec");
        exec.write("ok.txt", "v1\n");
        // `!.env` 否定 info/exclude 的敏感模式：.env 落入 clean -fd 的删除射程。
        exec.write(".gitignore", "!.env\n");
        exec.write(".env", "TOKEN=before\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        // turn 1 同时改了普通文件和敏感文件。
        exec.write("ok.txt", "v2\n");
        exec.write(".env", "TOKEN=after\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        // 敏感文件从未进快照（per-snapshot purge 把 add -A 的重入清掉）。
        let repo = repo_dir(ledger.path());
        let tracked = git_ok(&repo, exec.path(), &["ls-files"]).unwrap();
        assert!(
            !tracked.lines().any(|line| line == ".env"),
            ".env 不得进快照: {tracked}"
        );

        // 回退到 turn 1：普通文件恢复，.env 存活且保持用户最新内容，回执
        // 列出被保留清单，暂存目录不残留明文副本。
        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=after\n"),
            "被 .gitignore 否定规则放行的敏感文件必须在 restore 后存活且内容不变"
        );
        assert_eq!(
            outcome.undo.kind,
            CheckpointKind::PreRestore,
            "返回值仍携带回滚点（可反悔语义不变）"
        );
        assert_eq!(
            outcome.preserved_secrets,
            vec![".env".to_string()],
            "回执必须列出被保留的文件清单"
        );
        let keeps = checkpoints_dir(ledger.path()).join("restore-keeps");
        let leftovers: Vec<String> = fs::read_dir(&keeps)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            leftovers.is_empty(),
            "放回成功后不得残留明文暂存副本: {leftovers:?}"
        );
    }

    /// 非 UTF-8 字节命名的敏感文件（unpaired surrogate、二进制杂散字节）：
    /// `ls-files -z` 的 raw 记录命中敏感模式却无法经 String 寻址暂存——
    /// 静默跳过会让 `clean -fd` 毁掉原件（copy 阶段的 mangled NotFound
    /// 跳过），restore 仍报成功（round-10 审 M-1）。修复后回退在改写
    /// 工作区之前响亮中止：原文件与普通文件都保持回退前状态。把中止退回
    /// 「按 mangled NotFound 跳过」本钉红（.env 消失且回退成功）。
    #[test]
    #[cfg(unix)]
    fn non_utf8_secret_name_aborts_restore_before_rewrite() {
        use std::os::unix::ffi::OsStrExt as _;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("nonutf8-ledger");
        let exec = TestDir::new("nonutf8-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "!*.pem\n");
        let secret_name = std::path::PathBuf::from(std::ffi::OsStr::from_bytes(b"na\xffve.pem"));
        if let Err(error) = std::fs::write(exec.path().join(&secret_name), b"TOKEN=before\n") {
            // Some host filesystems cannot host the fixture at all: macOS APFS
            // rejects non-UTF-8 file names outright (EILSEQ "Illegal byte
            // sequence"). The pinned behavior is still exercised wherever such
            // names exist (Linux CI / ext4) — skip this leg loudly instead of
            // dying on fixture setup.
            eprintln!(
                "[checkpoints] skipping non_utf8_secret_name coverage: the \
                 local filesystem rejected the non-UTF-8 fixture name ({error})"
            );
            return;
        }
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write("ok.txt", "v2\n");
        std::fs::write(exec.path().join(&secret_name), b"TOKEN=after\n").unwrap();
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("非 UTF-8"),
            "错误必须如实说明中止原因: {rendered}"
        );
        // 中止发生在 checkout-index 之前：普通文件保持回退前状态。
        assert_eq!(
            exec.read("ok.txt").as_deref(),
            Some("v2\n"),
            "改写前的中止必须保持工作区未动"
        );
        // 敏感文件原件完好。
        let after = std::fs::read(exec.path().join(&secret_name)).unwrap();
        assert_eq!(
            after, b"TOKEN=after\n",
            "非 UTF-8 敏感文件必须在改写前中止的回退中原样存活"
        );
    }

    /// 「原样放回」包括权限位：暂存副本统一 0600，fs::copy 会沿副本权限
    /// ——放回后的文件曾静默从 0644 变 0600（round-10 审）。修复后暂存
    /// 期捕获源模式、放回时还原。删除模式还原本钉红（.env 放回后 0600）。
    #[test]
    #[cfg(unix)]
    fn reinstated_secret_keeps_its_original_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("mode-ledger");
        let exec = TestDir::new("mode-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "!.env\n");
        exec.write(".env", "TOKEN=before\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write("ok.txt", "v2\n");
        exec.write(".env", "TOKEN=after\n");
        // 显式钉 0644：umask 变体下 TestDir 默认写入可能是 0600/0660，
        // 固定成「非 0600」才有判别力。
        std::fs::set_permissions(
            exec.path().join(".env"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(outcome.preserved_secrets, vec![".env".to_string()]);
        let mode = std::fs::metadata(exec.path().join(".env"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o644,
            "放回的敏感文件必须还原源文件的 0644，而不是暂存副本的 0600"
        );
    }

    /// 2026-11-27 评审 P2（保留判断两阶段统一）：checkout-index 写回快照跟踪
    /// 的 .gitignore 会翻转未跟踪敏感文件的 ignored 状态。旧顺序在写回前定死
    /// 保留清单——写回前判 ignored（无需暂存）的 .env，被快照里的 `!.env`
    /// 否定规则翻转为非 ignored 后遭 clean -fd 物理删除，回退仍返回成功。
    /// 修复后：写回前判 ignored、但所在目录链上有「快照 .gitignore ≠ 盘上
    /// 内容」差异的候选一律预暂存，最终保留判断在 clean 所见的同一状态
    /// （写回后、清理前）做出。把预暂存条件退回「仅非 ignored」（即删除
    /// 翻转判定）本钉红——.env 消失且回退报成功。
    #[test]
    fn restore_rescues_secret_when_write_back_flips_ignore_state() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("flip-ledger");
        let exec = TestDir::new("flip-exec");
        // turn 1：.gitignore 带 `!.env` 否定规则——该快照稍后写回时会翻转
        // .env 的 ignored 状态。
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "!.env\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // turn 2：否定规则被移除，.env 落回 info/exclude 的敏感覆盖——
        // 写回前初判 ignored（旧顺序不暂存）。
        exec.write("ok.txt", "v2\n");
        exec.write(".gitignore", "build/\n");
        exec.write(".env", "TOKEN=latest\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        // .env 从不进快照（per-snapshot purge）。
        let repo = repo_dir(ledger.path());
        let tracked = git_ok(&repo, exec.path(), &["ls-files"]).unwrap();
        assert!(
            !tracked
                .lines()
                .any(|line| line.eq_ignore_ascii_case(".env")),
            ".env 不得进快照: {tracked}"
        );

        // 回退到 turn 1：写回的 .gitignore 带 `!.env` → .env 变非 ignored →
        // clean 的删除射程内；必须经写回后的分区保留并如实列入回执。
        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some("!.env\n"),
            "写回本身必须完成（快照的 .gitignore 落盘）"
        );
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=latest\n"),
            "写回翻转 ignore 状态的敏感文件必须在回退后存活"
        );
        assert_eq!(
            outcome.preserved_secrets,
            vec![".env".to_string()],
            "回执必须列出被放回的文件清单"
        );
    }

    /// 2026-11-28 评审 P2（模板链接不阻断回退）：普通项目会把 `.gitignore`
    /// 做成指向目录的符号链接（模板链接），索引条目是 120000。旧实现把所有
    /// `.gitignore` 结尾条目当规则文本 `fs::read`——读目录必败（EISDIR），
    /// 整个回退在改写工作区、更新对话前被阻断，即使没有任何待保留文件。
    /// 修复后按索引与工作区两种文件类型分别判定：盘上与索引同一目标路径的
    /// 符号链接写回前后形态一致，恒无翻转。回退完成：普通文件恢复、模板
    /// 链接原样保留、回执无保留清单。回到「一律 `fs::read`」的旧实现本钉
    /// 红——restore 报「读取工作区 .gitignore 失败」，回退中止。
    #[test]
    fn restore_survives_gitignore_symlinked_to_directory() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("link-ledger");
        let exec = TestDir::new("link-exec");
        // 模板链接形态：.gitignore → 目录。git add 按符号链接（120000）跟踪。
        fs::create_dir_all(exec.path().join("templates")).unwrap();
        let linked = {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink("templates", exec.path().join(".gitignore"))
            }
            #[cfg(not(unix))]
            {
                std::os::windows::fs::symlink_dir("templates", exec.path().join(".gitignore"))
            }
        };
        if let Err(error) = linked {
            // 平台不支持符号链接（无开发者模式的 Windows）：显式说明后跳过，
            // 不让覆盖静默蒸发。
            eprintln!(
                "[checkpoints] skipping symlinked-gitignore coverage: symlink unavailable: {error}"
            );
            return;
        }
        exec.write("ok.txt", "v1\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        // 夹具锚定：`.gitignore` 以符号链接条目进快照。
        let repo = repo_dir(ledger.path());
        let tracked = git_ok(&repo, exec.path(), &["ls-files", "-s", ".gitignore"]).unwrap();
        assert!(
            tracked.starts_with("120000 "),
            "fixture: .gitignore must be tracked as a symlink entry: {tracked:?}"
        );

        // turn 2：普通文件变化；工作区无任何敏感候选（评审场景的最小形）。
        exec.write("ok.txt", "v2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert!(
            fs::symlink_metadata(exec.path().join(".gitignore"))
                .expect("模板链接必须在回退后存活")
                .is_symlink(),
            "模板链接不得被写回替换成常规文件或删除"
        );
        assert_eq!(
            fs::read_link(exec.path().join(".gitignore"))
                .unwrap()
                .to_string_lossy(),
            "templates",
            "链接目标必须原样保留"
        );
        assert!(
            outcome.preserved_secrets.is_empty(),
            "无敏感候选时回执不得虚报保留清单: {:?}",
            outcome.preserved_secrets
        );
    }

    /// 2026-11-28 评审 P2（文件占据目标目录时，回退在写回前中止）：快照跟踪
    /// `sub/.gitignore`（常规 blob），当前工作区 `sub` 的位置是普通文件——
    /// `lstat(sub/.gitignore)` 报 `NotADirectory`（POSIX ENOTDIR），不是
    /// `NotFound`。旧实现只把 `NotFound` 当规则缺席、其余元数据失败一律
    /// 中止回退（「读取工作区 .gitignore 元数据失败」），发生在
    /// checkout-index 之前，桌面与 CLI 同时不可回退。修复后路径形态导致的
    /// 缺席按「写回前无规则」保守处理；git 写回本就按 leading path 规则清掉
    /// 占位文件再建目录落盘，回退完成。回到只认 `NotFound` 的判断本钉红——
    /// restore 报元数据读取失败，回退中止。
    #[test]
    fn restore_survives_rule_directory_occupied_by_a_plain_file() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("occupied-ledger");
        let exec = TestDir::new("occupied-exec");
        // turn 1：sub/.gitignore 以常规 blob 进快照。
        exec.write("ok.txt", "v1\n");
        exec.write("sub/.gitignore", "x\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // turn 2：目录位置被普通文件占住（sub 从目录变成同名普通文件）。
        fs::remove_dir_all(exec.path().join("sub")).unwrap();
        exec.write("sub", "now a plain file\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert!(
            exec.path().join("sub").is_dir(),
            "占位文件必须让位给恢复出的规则目录"
        );
        assert_eq!(
            exec.read("sub/.gitignore").as_deref(),
            Some("x\n"),
            "占位形态下的规则写回必须完成"
        );
        assert!(
            outcome.preserved_secrets.is_empty(),
            "无敏感候选时回执不得虚报保留清单: {:?}",
            outcome.preserved_secrets
        );
    }

    /// 生成超过平台层捕获上限（[`MAX_CAPTURE_BYTES`]，4 MiB 一次性输出即
    /// 杀树报错）的合法 `.gitignore` 内容：行式窄模式，git 忽略引擎可正常
    /// 解析，快照准入只限总字节（2 GiB），创建不受影响。
    fn large_rules_over_capture_limit() -> String {
        let mut rules = String::new();
        let mut i = 0usize;
        while rules.len() <= crate::platform::process::MAX_CAPTURE_BYTES as usize {
            rules.push_str("build/generated/pattern-of-a-reasonable-length-");
            rules.push_str(&i.to_string());
            rules.push_str("/**\n");
            i += 1;
        }
        rules
    }

    /// 2026-11-28 评审 P2（超捕获上限的常规规则对象不中止回退）：合法工作区
    /// 能成功创建含 >4 MiB 常规 `.gitignore` 的检查点（规则内容不经一次性
    /// 捕获），但恢复扫描曾用共享 git 捕获接口 `cat-file blob` 读取目标规则
    /// 对象——越过平台层捕获上限即报错，回退在改写工作区前整体中止，且没有
    /// 待保留文件时也无谓执行这项比较。桌面与 CLI 的回退及绑定反悔同时不可用。
    /// 修复后回退与绑定反悔都必须完成；回到一次性捕获 `cat-file blob` 的旧
    /// 链路本钉红——restore 报「output exceeded」捕获溢出，回退中止。
    #[test]
    fn restore_survives_gitignore_blob_over_capture_limit() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("big-rules-ledger");
        let exec = TestDir::new("big-rules-exec");
        let big_rules = large_rules_over_capture_limit();
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", &big_rules);
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .expect("含超限规则对象的合法工作区必须能创建检查点");
        // 夹具锚定：规则对象以常规 blob 进快照（比较分支读取的正是它）。
        let repo = repo_dir(ledger.path());
        let tracked = git_ok(&repo, exec.path(), &["ls-files", "-s", ".gitignore"]).unwrap();
        assert!(
            tracked.starts_with("100644 "),
            "fixture: .gitignore must be tracked as a regular blob: {tracked:?}"
        );
        // turn 2：工作区无任何敏感候选——CR 场景最小形，比较结果不影响任何
        // 动作也曾在旧链路执行并中止回退。
        exec.write("ok.txt", "v2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect("超捕获上限的常规规则对象不得中止回退");
        assert_eq!(outcome.undo.kind, CheckpointKind::PreRestore);
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some(big_rules.as_str()),
            "写回本身必须完成（超限规则对象原样落盘）"
        );
        assert!(
            outcome.preserved_secrets.is_empty(),
            "无敏感候选时回执不得虚报保留清单: {:?}",
            outcome.preserved_secrets
        );

        // 绑定反悔：回到回退前状态，同一超限规则对象再次经过恢复扫描。
        restore_checkpoint(ledger.path(), exec.path(), &outcome.undo.id)
            .expect("绑定反悔不得被超捕获上限的规则对象中止");
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v2\n"));
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some(big_rules.as_str()),
            "绑定反悔必须把规则对象一并还原"
        );
    }

    /// 同上（超捕获上限的常规规则对象），但工作区有待保留候选且规则内容在
    /// 两个快照间不同：写回会翻转 `.env` 的 ignored 状态（`!.env` 否定规则
    /// 从无到有），恢复扫描必须完成「快照 blob vs 盘上文件」的有界比较并把
    /// 候选交写回后的分区裁决；绑定反悔回到 turn 2 后 `.env` 原样存活。
    /// 回到一次性捕获 `cat-file blob` 的旧链路本钉红——翻转判定读目标 blob
    /// 即捕获溢出，回退在暂存/写回前中止。
    #[test]
    fn restore_rescues_secret_with_large_rules_object_flip() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("big-flip-ledger");
        let exec = TestDir::new("big-flip-exec");
        // turn 1：`!.env` 否定规则 + 超捕获上限的规则体，以常规 blob 进快照。
        let negated_rules = format!("!.env\n{}", large_rules_over_capture_limit());
        let plain_rules = large_rules_over_capture_limit();
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", &negated_rules);
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // turn 2：否定规则移除，.env 落回 info/exclude 的敏感覆盖——写回前
        // 初判 ignored，正是旧链路读 blob 做翻转比较的分支。
        exec.write("ok.txt", "v2\n");
        exec.write(".gitignore", &plain_rules);
        exec.write(".env", "TOKEN=latest\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect("超捕获上限的规则对象翻转不得中止回退");
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some(negated_rules.as_str()),
            "写回本身必须完成（超限规则对象落盘）"
        );
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=latest\n"),
            "写回翻转 ignore 状态的敏感文件必须在回退后存活"
        );
        assert_eq!(
            outcome.preserved_secrets,
            vec![".env".to_string()],
            "回执必须列出被放回的文件清单"
        );

        // 绑定反悔：回到 turn 2，否定规则移除，.env 已被放回、必须原样存活。
        restore_checkpoint(ledger.path(), exec.path(), &outcome.undo.id)
            .expect("绑定反悔不得被超捕获上限的规则对象中止");
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v2\n"));
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some(plain_rules.as_str()),
            "绑定反悔必须把规则对象一并还原"
        );
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=latest\n"),
            "绑定反悔不得丢掉已放回的敏感文件"
        );
    }

    /// 2026-11-28 评审 P2（按 Git 的实际规则来源判断是否保留用户文件）：
    /// 快照把 `.gitignore` 跟踪为常规 blob，当前工作区同一路径是指向普通
    /// 文件的符号链接且目标字节与 blob 完全相同。git 不读取链接形态的忽略
    /// 规则（对链接字面 O_NOFOLLOW，check-ignore/status 均不生效），写回的
    /// 却是常规文件——「链接→常规文件」让 `!.env` 否定规则从无效变有效，
    /// 字节相同也构成规则生效性翻转。旧实现按链接目标字节比较、字节相同判
    /// 「无翻转」，敏感候选不被暂存：checkout 写回后 clean 眼里 `.env` 已是
    /// 非 ignored，物理删除且回执报成功——数据静默丢失。修复后链接形态恒按
    /// 翻转：候选先暂存、写回后分区保留并放回。回到字节比较的旧判断本钉红——
    /// .env 消失。
    #[test]
    fn restore_rescues_secret_when_gitignore_link_becomes_plain_file() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("link-blob-ledger");
        let exec = TestDir::new("link-blob-exec");
        // turn 1：.gitignore 以常规 blob（含 `!.env` 否定规则）进快照。
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "!.env\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // turn 2：.gitignore 换成指向同字节普通文件的符号链接（此时尚未重新
        // add，索引条目仍是 t1 的 100644 blob，内容与链接目标逐字节相同）；
        // .env 落回 info/exclude 的敏感覆盖——写回前初判 ignored（链接形态下
        // 否定规则对 git 不生效）。
        fs::remove_file(exec.path().join(".gitignore")).unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink("rules", exec.path().join(".gitignore"));
        #[cfg(not(unix))]
        let linked = std::os::windows::fs::symlink_file("rules", exec.path().join(".gitignore"));
        if let Err(error) = linked {
            // 平台不支持符号链接（无开发者模式的 Windows）：显式说明后跳过，
            // 不让覆盖静默蒸发。
            eprintln!(
                "[checkpoints] skipping gitignore-link coverage: symlink unavailable: {error}"
            );
            return;
        }
        exec.write("rules", "!.env\n");
        exec.write(".env", "TOKEN=latest\n");

        // 夹具锚定（必须在 t2 add 之前：add -A 会把链接按 120000 重新暂存，
        // 而恢复目标 read-tree 回 t1 后扫描面对的正是这里的 100644 blob）。
        let repo = repo_dir(ledger.path());
        let tracked = git_ok(&repo, exec.path(), &["ls-files", "-s", ".gitignore"]).unwrap();
        assert!(
            tracked.starts_with("100644 "),
            "fixture: .gitignore must stay a regular blob: {tracked:?}"
        );
        assert_eq!(
            fs::read(exec.path().join(".gitignore")).unwrap(),
            b"!.env\n".to_vec(),
            "fixture: link target bytes must equal the tracked blob"
        );

        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        // 回退到 turn 1：写回把链接替换成同字节的常规规则文件，`!.env` 开始
        // 对 git 生效——clean 的删除射程内，必须经写回后的分区保留并放回。
        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=latest\n"),
            "链接→常规文件的规则生效性翻转必须在回退后保住 .env"
        );
        assert_eq!(
            outcome.preserved_secrets,
            vec![".env".to_string()],
            "回执必须列出被放回的文件清单"
        );
    }

    /// 2026-11-27 评审 P2（恢复清单与快照准入范围一致）：快照准入只限条目数
    /// 与内容字节、不限路径总字节；恢复路径的未跟踪清单曾一次性捕获，越过
    /// 平台层 4 MiB 上限即整树被杀——准入允许的合法大工作区从此无法回退或
    /// 撤销（与 raw_status_admitted_long_path_inventory 同一论证的 ls-files
    /// 面）。清单现在流出账本私有 spill、逐记录读回：聚合规模无上界，只有
    /// 单条记录驻留内存。夹具用 3 万个 ~172 字节路径（≈5 MiB 清单，显著
    /// 越过 4 MiB 捕获上限），其中一枚被 `!.env` 放行的敏感文件必须随回退
    /// 完整存活；回到旧的一次性捕获（例如给 ls-files 恢复 capture 路径）
    /// 本钉红——restore 报捕获上限错误，回退中止。
    #[test]
    fn restore_untracked_listing_survives_past_any_capture_bound() {
        if !git_available() {
            return;
        }
        let entries = 30_000;
        let ledger = TestDir::new("wide-restore-ledger");
        let exec = TestDir::new("wide-restore-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "!.env\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // 两个 75 字节目录分量 + 19 字节文件名 ≈ 172 字节路径（评审反例的
        // 长路径形状）；快照后新建，restore 收尾的 clean 会逐个删除。
        let dir_a = "a".repeat(75);
        let dir_b = "b".repeat(75);
        for index in 0..entries {
            exec.write(&format!("{dir_a}/{dir_b}/generated-{index:06}.bin"), "n\n");
        }
        exec.write("ok.txt", "v2\n");
        exec.write(".gitignore", "build/\n");
        exec.write(".env", "TOKEN=latest\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        // 清单地板：每条记录至少 路径+1 NUL ≈ 172 字节 → 3 万条 ≈ 5 MiB，
        // 必须越过 4 MiB 捕获上限，夹具才对「一次性捕获」有区分度。
        let listed_floor = entries * (dir_a.len() + dir_b.len() + "generated-000000.bin".len() + 3);
        assert!(
            listed_floor > 4 * 1024 * 1024,
            "fixture must exceed the 4 MiB capture bound to prove anything: {listed_floor}"
        );

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=latest\n"),
            "大清单中的敏感文件必须随回退完整存活"
        );
        assert_eq!(
            outcome.preserved_secrets,
            vec![".env".to_string()],
            "回执必须列出被放回的文件清单"
        );
        assert!(
            !exec.path().join(&dir_a).exists(),
            "快照后新建的普通文件必须被 clean 收尾清掉"
        );
    }

    /// 2026-11-27 评审 P2（①改写前中止）：暂存准备失败时回退必须尚未发生。
    /// 旧顺序先 checkout-index 改写工作区再暂存，暂存失败会让调用方拿到错误
    /// 而工作区已被改写（对话/撤销记录不更新）。负控：故意让恢复暂存目录的
    /// 父路径被文件占位，create_dir_all 失败必须中止在改写之前——工作区保持
    /// 用户当前内容（而非快照内容）。
    #[test]
    fn restore_aborts_before_workspace_rewrite_when_rescue_setup_fails() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("abort-ledger");
        let exec = TestDir::new("abort-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".env", "TOKEN=before\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write("ok.txt", "v2\n");
        exec.write(".env", "TOKEN=after\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        // 注入：restore-keeps 路径被文件占位 → keep_dir 的 create_dir_all 必败。
        let keeps = checkpoints_dir(ledger.path()).join("restore-keeps");
        fs::create_dir_all(keeps.parent().unwrap()).unwrap();
        fs::write(&keeps, "not a directory").unwrap();

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect_err("暂存准备失败必须中止回退");
        let message = format!("{error:#}");
        assert!(
            message.contains("创建恢复暂存目录失败") && message.contains("工作区未动"),
            "错误必须说明中止阶段与工作区未动: {message}"
        );
        // 变异检测断言：旧顺序（先 checkout 后暂存）会让 ok.txt 变成快照的
        // v1；新顺序中止在改写前，用户当前内容 v2 原样保留。
        assert_eq!(
            exec.read("ok.txt").as_deref(),
            Some("v2\n"),
            "暂存准备失败时工作区必须保持回退前的用户内容"
        );
    }

    /// round-11 审（M-12 回归钉）：暂存与放回两侧「目录创建失败」的错误
    /// 上下文不得携带路径——暂存侧 parent 含敏感文件相对目录结构，放回侧
    /// parent 是敏感文件所在的工作区目录；位置一旦进错误链就会被前端
    /// 「回滚检查点失败」气泡、会话日志与 CLI stderr 一起带走。源码契约
    /// 钉：把 `parent.display()` 写回任一上下文必须在此变红。
    #[test]
    fn rescue_dir_error_contexts_are_path_free() {
        let source = include_str!("mod.rs");
        // concat! 分段拼针：needle 不能以完整形态出现在本文件源码里，
        // 否则 contains 会钉到测试自身。
        let leaked_staged = concat!("创建恢复暂存目录失败", ": {}");
        let leaked_rebuilt = concat!("重建目标目录失败", ": {}");
        assert!(
            !source.contains(leaked_staged) && !source.contains(leaked_rebuilt),
            "目录创建失败的错误上下文不得嵌入 parent 路径"
        );
        assert!(
            source.contains("ensure_private_dir(parent).context(\"创建恢复暂存目录失败\")?"),
            "暂存侧目录创建失败必须走无路径的 context 形态"
        );
        assert!(
            source.contains("fs::create_dir_all(parent).context(\"重建目标目录失败\")?"),
            "放回侧目录创建失败必须走无路径的 context 形态"
        );
    }

    /// round-11 审：崩溃滞留的过期 keep 目录在 reaper 处必须做安全对账而
    /// 不是删除——「暂存后 clean 已跑、放回前进程被杀」的窗口里副本是
    /// 敏感文件的仅存数据（敏感文件从不进快照），对账把它放回工作区，
    /// 目录随后删除。变异检测：reaper 回到无条件 `remove_dir_all` 时本钉
    /// 变红（副本被销毁、工作区缺文件）。
    #[test]
    fn stale_keep_dir_with_missing_original_is_reinstated() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-reinstate-ledger");
        let exec = TestDir::new("keep-reinstate-exec");
        exec.write("ok.txt", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // 模拟崩溃：keep 目录滞留副本，原件已被 clean 删除。
        let keep = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_DIR)
            .join("crash-undo");
        fs::create_dir_all(&keep).unwrap();
        fs::write(keep.join(".env"), b"TOKEN=staged\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&keep, old);
        let _ = fs::remove_file(exec.path().join(".env"));
        // 任一快照操作触发 ensure_repo → reaper 过期对账。
        exec.write("ok.txt", "v2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=staged\n"),
            "仅存副本必须被对账放回而不是被清扫销毁"
        );
        assert!(!keep.exists(), "对账成功后 keep 目录必须删除");
    }

    /// round-13 F-29：对账目的地被 FIFO 占用时必须按「不可调和」处理
    /// （整目录进 preserved 区），绝不打开或写穿——旧实现把 FIFO 落进
    /// `files_equal` 的 `File::open`/`fs::copy` 写端打开，无读者时永久
    /// 阻塞（暂存侧同型风险 round-10 已修并钉：本测试删除该分类即红）。
    /// FIFO 用 `File::open` 探测会阻塞，这里只用 `symlink_metadata` 断言
    /// 分类结果，不验证阻塞本身。
    #[test]
    #[cfg(unix)]
    fn stale_keep_dir_with_fifo_destination_is_preserved_not_opened() {
        use std::os::unix::fs::FileTypeExt;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-fifo-ledger");
        let exec = TestDir::new("keep-fifo-exec");
        exec.write("ok.txt", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let keep = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_DIR)
            .join("crash-undo");
        fs::create_dir_all(&keep).unwrap();
        fs::write(keep.join(".env"), b"TOKEN=staged\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&keep, old);
        let _ = fs::remove_file(exec.path().join(".env"));
        // 原件位置被重建为 FIFO（用户工具/脚本占位）。
        let fifo = exec.path().join(".env");
        nix_stub_create_fifo(&fifo);
        // 任一快照操作触发 ensure_repo → reaper 对账。修复前此调用在
        // reconcile 的 File::open(FIFO) 上永久阻塞；修复后立即返回。
        exec.write("ok.txt", "v2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        // FIFO 原样保留（未被写穿/删除），副本目录进 preserved 区。
        let meta = fs::symlink_metadata(&fifo).unwrap();
        assert!(meta.file_type().is_fifo(), "FIFO 占位必须原样保留");
        let _ = fs::remove_file(&fifo);
        let preserved_root = checkpoints_dir(ledger.path()).join("restore-keeps-kept");
        assert!(
            preserved_root.exists(),
            "不可调和的 keep 目录必须送 preserved 区"
        );
        assert!(!keep.exists(), "滞留目录不得留在原位");
    }

    /// unix 测试辅助：`mkfifo` 的最小封装（nix 不在依赖树内，直接调
    /// libc 同语义的 `mkfifo(1)` 进程——测试专用，忽略退出码由后续
    /// symlink_metadata 断言接手）。
    #[cfg(unix)]
    fn nix_stub_create_fifo(path: &Path) {
        let _ = std::process::Command::new("mkfifo").arg(path).status();
    }

    /// round-12 审：clean 未跑但原件在崩溃间隙被改写（副本与目的地内容
    /// 不同）时，滞留副本可能是仅存的 pre-crash 明文——绝不可静默销毁，
    /// 整目录送 preserved 区；工作区原件不受任何影响。
    #[test]
    fn stale_keep_dir_with_rebuilt_destination_preserves_the_copy() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-preserve-ledger");
        let exec = TestDir::new("keep-preserve-exec");
        exec.write("ok.txt", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let keep = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_DIR)
            .join("crash-undo");
        fs::create_dir_all(&keep).unwrap();
        fs::write(keep.join(".env"), b"TOKEN=stale\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&keep, old);
        // 原件活着（clean 未跑），且在崩溃间隙被用户更新。
        exec.write(".env", "TOKEN=live\n");
        exec.write("ok.txt", "v2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=live\n"),
            "对账绝不能用陈旧副本覆盖活着的原件"
        );
        assert!(
            !keep.exists(),
            "差异副本必须整体改名进 preserved 区，原位置必须消失"
        );
        let relocated = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_PRESERVED_DIR)
            .join("crash-undo");
        assert_eq!(
            fs::read(relocated.join(".env")).unwrap(),
            b"TOKEN=stale\n".to_vec(),
            "差异副本必须原样进入 preserved 区供人工比对"
        );
    }

    /// round-12 审：目的地仍在且副本逐字节相同 = 可证明的冗余（原件活着、
    /// 内容未变），对账丢弃副本并删除 keep 目录——existence-only 启发在
    /// 「相同」分支上保持 round-11 行为。
    #[test]
    fn stale_keep_dir_with_identical_destination_discards_redundant_copy() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-identical-ledger");
        let exec = TestDir::new("keep-identical-exec");
        exec.write("ok.txt", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let keep = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_DIR)
            .join("crash-undo");
        fs::create_dir_all(&keep).unwrap();
        fs::write(keep.join(".env"), b"TOKEN=same\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&keep, old);
        // 原件活着，且内容与滞留副本逐字节相同。
        exec.write(".env", "TOKEN=same\n");
        exec.write("ok.txt", "v2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=same\n"),
            "原件内容必须保持不变"
        );
        assert!(
            !keep.exists(),
            "冗余副本（逐字节相同）丢弃后 keep 目录必须删除"
        );
        assert!(
            !checkpoints_dir(ledger.path())
                .join(RESTORE_KEEP_PRESERVED_DIR)
                .join("crash-undo")
                .exists(),
            "冗余副本不得进入 preserved 区"
        );
    }

    /// round-12 审：destination 是 symlink（fs::copy 会穿链写入任意目标）
    /// 时对账必须拒绝写入——整目录送 preserved 区，链接目标不被创建。
    #[test]
    fn stale_keep_dir_symlink_destination_is_preserved_not_written_through() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-symlink-ledger");
        let exec = TestDir::new("keep-symlink-exec");
        exec.write("ok.txt", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let keep = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_DIR)
            .join("crash-undo");
        fs::create_dir_all(&keep).unwrap();
        fs::write(keep.join(".env"), b"TOKEN=staged\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&keep, old);
        // 目的地是悬空 symlink：exists() 会误判「缺失」，只有
        // symlink_metadata 能拦住穿链写入。
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            exec.path().join("escaped-target").join("inside.env"),
            exec.path().join(".env"),
        )
        .unwrap();
        #[cfg(not(unix))]
        exec.write(".env", "TOKEN=live\n");
        exec.write("ok.txt", "v2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        #[cfg(unix)]
        {
            assert!(
                !exec
                    .path()
                    .join("escaped-target")
                    .join("inside.env")
                    .exists(),
                "明文不得穿链写入 symlink 目标"
            );
            assert!(
                !exec.path().join(".env").exists(),
                "悬空 symlink 必须原样保留"
            );
        }
        assert!(!keep.exists(), "symlink 目的地必须触发整目录保护性改名");
        assert!(
            checkpoints_dir(ledger.path())
                .join(RESTORE_KEEP_PRESERVED_DIR)
                .join("crash-undo")
                .join(".env")
                .exists(),
            "滞留副本必须进入 preserved 区"
        );
    }

    /// 对账失败（目的地父路径被文件占位，放回无法落位）时目录必须改名进
    /// preserved 区而不是删除——当场删除等于静默销毁仅存数据；preserved
    /// 区在后续 reaper 与恢复流程中都永不触碰。
    #[test]
    fn stale_keep_dir_reconcile_failure_is_preserved_not_destroyed() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-preserve-ledger");
        let exec = TestDir::new("keep-preserve-exec");
        exec.write("ok.txt", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let keep = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_DIR)
            .join("crash-undo");
        fs::create_dir_all(keep.join("subdir")).unwrap();
        fs::write(keep.join("subdir/secrets.key"), b"KEY=staged\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&keep, old);
        // 目的地父路径被普通文件占位 → create_dir_all 必败 → 对账失败。
        exec.write("subdir", "occupied\n");
        exec.write("ok.txt", "v2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        let relocated = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_PRESERVED_DIR)
            .join("crash-undo");
        assert!(
            relocated.join("subdir/secrets.key").exists(),
            "对账失败的副本必须整体改名进 preserved 区"
        );
        assert!(!keep.exists(), "原 keep 目录必须已被改名挪走");
        assert!(
            !exec.path().join("subdir/secrets.key").exists(),
            "放回失败的副本不得半途落位（要么完整放回要么整体保留）"
        );
    }

    /// 放回失败（clean 已执行、原件已不在）的回执承诺「副本保留」：keep
    /// 目录必须整体改名进 preserved 区——改名前 reaper 的 600s 规则会在
    /// 用户行动前销毁仅存副本（round-11 审）。`preserve_keep_dir` 的端到
    /// 端行为已由 reaper 侧的对账失败用例覆盖；这里钉改名语义本身。
    #[test]
    fn preserve_keep_dir_relocates_and_reports_new_location() {
        let ledger = TestDir::new("preserve-ledger");
        let keep = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_DIR)
            .join("undo-1");
        fs::create_dir_all(keep.join("sub")).unwrap();
        fs::write(keep.join("sub/.env"), b"TOKEN=1\n").unwrap();
        let relocated = preserve_keep_dir(&keep, ledger.path()).expect("改名必须成功");
        assert_eq!(
            relocated.file_name().unwrap(),
            "undo-1",
            "preserved 区内的目录名必须保留 undo id"
        );
        assert!(
            relocated.join("sub").join(".env").exists(),
            "副本必须原样随目录整体迁移"
        );
        assert!(!keep.exists(), "原 keep 目录必须已被挪走");
    }

    /// 接线钉：clean 失败分支与 clean 后放回失败分支两个 bail 点都必须
    /// 先把 keep 目录改名进 preserved 区再报错——漏掉任意一个，该路径的
    /// 「副本保留」承诺就会被 600s 过期清扫无声撕毁。
    #[test]
    fn reinstate_failure_bails_relocate_the_keep_dir() {
        let source = include_str!("mod.rs");
        let call = concat!("preserve_keep_dir(&keep_dir, ledger_root)");
        assert!(
            source.matches(call).count() >= 2,
            "两个放回失败 bail 点都必须调用 preserve_keep_dir 改名进 preserved 区"
        );
    }

    /// 2026-11-27 评审 P2（②清理成败都进恢复处置）：clean 失败不再跳过放回
    /// ——暂存副本可能是仅存数据。失败回执必须如实报告已完成阶段（checkpoint
    /// 已写回、新建文件未清理、敏感文件已放回）。
    #[cfg(unix)]
    #[test]
    fn restore_clean_failure_reports_stage_and_reinstates_secrets() {
        use std::os::unix::fs::PermissionsExt;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("cleanfail-ledger");
        let exec = TestDir::new("cleanfail-exec");
        exec.write("ok.txt", "v1\n");
        // `!.env` 否定 info/exclude 的敏感模式：.env 落入 clean -fd 的删除射程
        // （必须经暂存+放回），与 preserve_gitignore_negated 用例同一夹具口径。
        exec.write(".gitignore", "!.env\n");
        exec.write(".env", "TOKEN=before\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write("ok.txt", "v2\n");
        exec.write(".env", "TOKEN=after\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        // 注入：回退后产生的非敏感未跟踪文件放进只读目录，clean -fd 无法
        // 删除其中内容 → clean 必败（Unix 目录写位）。
        let sticky = exec.path().join("build-output");
        std::fs::create_dir_all(sticky.join("nested")).unwrap();
        std::fs::write(sticky.join("nested/artifact.o"), "object").unwrap();
        std::fs::set_permissions(&sticky, std::fs::Permissions::from_mode(0o555)).unwrap();

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect_err("clean 失败必须如实报错");
        let message = format!("{error:#}");
        assert!(
            message.contains("清理快照后新建文件失败")
                && message.contains("checkpoint 写回已完成")
                && message.contains("敏感文件已放回"),
            "错误必须说明已完成阶段与敏感文件去向: {message}"
        );
        // 阶段事实：checkout 已写回（v1），clean 未完成（git 能删的先删、在
        // 只读目录的移除上失败退出——目录本体仍在），敏感文件已放回（保持
        // 用户最新内容）。
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert!(
            sticky.exists(),
            "clean 失败时只读目录必须仍在（清理未完成如实上报）"
        );
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=after\n"),
            "clean 失败路径仍必须完成敏感文件放回"
        );
        // 恢复目录写位，让 TestDir 清理可用。
        std::fs::set_permissions(&sticky, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// 保留边的对照腿：真正 ignored 的敏感文件（无否定规则、靠 info/exclude）
    /// 不受 clean -fd（无 -x）波及，不需要暂存，回执清单为空——保留逻辑不得
    /// 为安全文件制造多余副本。
    #[test]
    fn restore_does_not_stash_git_ignored_secret_files() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("ignored-ledger");
        let exec = TestDir::new("ignored-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".env", "TOKEN=1\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write("ok.txt", "v2\n");
        exec.write(".env", "TOKEN=2\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("TOKEN=2\n"),
            "ignored 敏感文件不受 clean 波及，原样存活"
        );
        assert!(
            outcome.preserved_secrets.is_empty(),
            "ignored 文件无需暂存，回执清单应为空: {:?}",
            outcome.preserved_secrets
        );
    }

    /// 暂存批处理探针的直接钉：被 git 忽略的候选（无翻转场景）不得进入
    /// 暂存。批次探针失效（如 `git check-ignore` 不支持的批量旗标导致恒
    /// 空集）时，ignored 候选会被当作未忽略而整体暂存——端到端测试看不
    /// 出来（下游 per-path 分区会在放回前丢弃仍 ignored 的副本），只有
    /// 本函数的返回值与明文副本的落盘能区分两种实现。
    #[test]
    fn rescue_staging_skips_ignored_candidates_without_a_flip() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("rescue-batch-ledger");
        let exec = TestDir::new("rescue-batch-exec");
        // 工作区 `.gitignore` 的 `!.env` 否定规则覆盖 info/exclude 的敏感
        // 模式：`.env` 命中敏感匹配但 git 视角**未忽略**（clean 会波及，
        // 必须暂存）；`server.pem` 命中 `*.pem` 且仍被忽略（无需暂存）。
        exec.write(".gitignore", "!.env\n");
        exec.write(".env", "TOKEN=1\n");
        exec.write("server.pem", "-----BEGIN CERTIFICATE-----\n");
        let _first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        let repo = repo_dir(ledger.path());
        let keep = TestDir::new("rescue-batch-keep");
        let staged = stage_rescue_candidates(&repo, exec.path(), keep.path()).unwrap();
        let staged_paths: Vec<&str> = staged.iter().map(|entry| entry.relative.as_str()).collect();
        assert_eq!(staged_paths, vec![".env"], "ignored 候选不得进入暂存清单");
        assert!(keep.path().join(".env").is_file(), "未忽略候选应已落盘");
        assert!(
            !keep.path().join("server.pem").exists(),
            "ignored 候选的明文副本不得落盘"
        );
    }

    /// round-12 L3-5：非普通文件候选（FIFO/socket/device）必须在暂存侧
    /// 被跳过——read_to_end/open 一个 FIFO 会阻塞在工作区锁内（round-10
    /// 修复的行为），此前的跳过分支没有任何行为钉，改回 `is_file() ||
    /// is_fifo()` 这类「宽放」不会红。变异检测：跳过分支删除后 open(FIFO)
    /// 阻塞（测试超时自杀）或把 FIFO 内容当明文暂存。unix-gated：mkfifo
    /// 是 POSIX 语义。
    #[cfg(unix)]
    #[test]
    fn rescue_staging_skips_fifo_candidates_without_blocking() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("rescue-fifo-ledger");
        let exec = TestDir::new("rescue-fifo-exec");
        exec.write(".gitignore", "!.env\n");
        exec.write(".env", "TOKEN=1\n");
        // FIFO 命中敏感模式（.env 系）且被否定规则豁免——走到暂存判定。
        let fifo = exec.path().join("payload.env");
        libc_mknod_fifo(&fifo);
        let _first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        let repo = repo_dir(ledger.path());
        let keep = TestDir::new("rescue-fifo-keep");
        let staged = stage_rescue_candidates(&repo, exec.path(), keep.path()).unwrap();
        let staged_paths: Vec<&str> = staged.iter().map(|entry| entry.relative.as_str()).collect();
        assert_eq!(
            staged_paths,
            vec![".env"],
            "FIFO 候选必须被跳过（既不阻塞也不入清单）"
        );
        assert!(
            !keep.path().join("payload.env").exists(),
            "FIFO 不得落盘暂存"
        );
        // FIFO 原样保留（未被消费/删除）。
        assert!(
            exec.path().join("payload.env").symlink_metadata().is_ok(),
            "FIFO 本身不得被改动"
        );
    }

    /// mkfifo 的 libc 细节收进一个小助手（tests 模块内）。
    #[cfg(unix)]
    fn libc_mknod_fifo(path: &std::path::Path) {
        use std::os::unix::ffi::OsStrExt as _;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` owns a valid NUL-terminated allocation for the duration
        // of the call; mknod's mode/dev arguments are plain values.
        let created = unsafe { libc::mknod(c.as_ptr(), libc::S_IFIFO | 0o600, 0) };
        assert_eq!(created, 0);
    }

    /// 恢复收尾的 `clean` 必须静默（RESTORE_CLEAN_ARGS 带 -q）：clean 默认
    /// 逐文件打印「Removing <path>」，大工作区（准入允许 20 万条目；评审
    /// 实锤 2.7 万个 ~160 字符文件名 ≈ 4.4 MiB 列表）会越过平台层 4 MiB
    /// 捕获上限，而清理发生在 checkout-index 已重写工作区**之后**——恢复
    /// 实际完成却报错。-q 让该站点对捕获上限免疫；丢掉 -q 会在这里以非空
    /// stdout 红灯。（4 MiB 规模的夹具对 CI 太重，这里钉 -q 在场与
    /// stdout 为空。）
    #[test]
    fn restore_clean_runs_quiet_so_the_listing_cannot_hit_the_capture_cap() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("quiet-clean-ledger");
        let exec = TestDir::new("quiet-clean-exec");
        exec.write("kept.txt", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // 快照后新建的普通文件：restore 收尾的 clean 会逐个删除它们。
        exec.write("new-1.txt", "n\n");
        exec.write("new-2.txt", "n\n");
        exec.write("new-3.txt", "n\n");

        let repo = repo_dir(ledger.path());
        let listing = git_ok(&repo, exec.path(), RESTORE_CLEAN_ARGS).unwrap();

        assert!(
            listing.is_empty(),
            "quiet clean must print nothing; a per-file listing here overflows \
             the 4 MiB capture cap on large workspaces: {listing}"
        );
        assert!(
            exec.read("new-1.txt").is_none(),
            "untracked post-snapshot files must still be removed"
        );
        assert!(
            exec.read("kept.txt").is_some(),
            "tracked files must survive the clean"
        );
    }

    /// The rollback confirmation's list must not be cut by any capture
    /// bound: snapshot admission limits entries and content bytes, not
    /// pathname bytes, and the review's real-index counterexample (160,000
    /// entries with 419-byte paths, a 72,480,000-byte listing) was rejected
    /// by the former 64 MiB aggregate bound. The fixture is index-only
    /// (`update-index --index-info`, no physical files) at that exact scale:
    /// every entry must stream out, and no spill may outlive the call.
    #[test]
    fn raw_status_admitted_long_path_inventory_lists_complete_past_any_capture_bound() {
        if !git_available() {
            return;
        }
        let entries = 160_000;
        let ledger = TestDir::new("raw-status-wide-ledger");
        let exec = TestDir::new("raw-status-wide-exec");
        exec.write("kept.txt", "v1\n");
        let meta = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // One blob for every entry to reference.
        exec.write("one.txt", "n\n");
        let one = exec.path().join("one.txt");
        let repo = repo_dir(ledger.path());
        let blob = git(
            &repo,
            exec.path(),
            &["hash-object", "-w", one.to_str().unwrap()],
        )
        .unwrap();
        assert!(blob.status.success());
        let blob = String::from_utf8_lossy(&blob.stdout).trim().to_string();
        // Four 100-byte directory components plus a file name: a 419-byte
        // relative path, the review counterexample's shape.
        let file_name_len = "file-000000.txt".len();
        let mut index_info = String::new();
        for index in 0..entries {
            let path = format!(
                "{}/{}/{}/{}/file-{index:06}.txt",
                "a".repeat(100),
                "b".repeat(100),
                "c".repeat(100),
                "d".repeat(100),
            );
            index_info.push_str(&format!("100644 {blob} 0\t{path}\n"));
        }
        let mut feeder = isolated_git_command();
        feeder.arg(format!("--git-dir={}", repo.display()));
        feeder.args(["update-index", "--index-info"]);
        feeder.stdin(std::process::Stdio::piped());
        feeder.stdout(std::process::Stdio::null());
        feeder.stderr(std::process::Stdio::null());
        let mut feeder = feeder.spawn().unwrap();
        let mut stdin = feeder.stdin.take().unwrap();
        let writer = std::thread::spawn(move || {
            use std::io::Write as _;
            stdin.write_all(index_info.as_bytes())
        });
        writer.join().unwrap().unwrap();
        assert!(
            feeder.wait().unwrap().success(),
            "update-index --index-info must accept the fixture"
        );

        let arguments = [
            "-c",
            "core.quotepath=false",
            "diff",
            "--cached",
            "--raw",
            "-M",
            "--no-color",
            meta.commit.as_str(),
        ];
        let changes = git_raw_status_changes(&repo, exec.path(), &arguments).unwrap();
        assert_eq!(changes.len(), entries, "every entry must be listed");
        assert!(
            changes.iter().all(|change| change.status == "added"),
            "index-only entries are additions to the checkpoint tree"
        );
        assert!(
            changes
                .iter()
                .all(|change| change.path.len() == 100 * 4 + 4 + file_name_len),
            "the fixture's paths are the 419-byte review shape"
        );
        // A floor on the listing's size (each record is its path plus at
        // least 33 bytes of fixed fields, a tab and a newline) must clear
        // both the platform's 4 MiB capture bound and the former 64 MiB
        // list bound: both constants sit below this fixture, and the
        // streamed path returns every entry regardless.
        let listed_floor: usize = changes.iter().map(|c| c.path.len() + 35).sum();
        assert!(
            listed_floor > 64 * 1024 * 1024,
            "fixture must exceed the former 64 MiB bound to prove anything: {listed_floor}"
        );
        let spills: Vec<String> = fs::read_dir(ledger.path().join("checkpoints"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".checkpoint-spill-"))
            .collect();
        assert!(
            spills.is_empty(),
            "the raw-status spill must not outlive the call: {spills:?}"
        );
    }

    /// The streamed parse keeps `str::lines` semantics: A/M/D/R/C, gitlink,
    /// a C-quoted path, a noise line, an empty line, CRLF and a final
    /// unterminated line, each asserted. This pins that
    /// [`read_raw_status_changes`] and [`parse_raw_status_line`] share one
    /// parse path — a divergence in shape turns red here first.
    #[test]
    fn raw_status_stream_parses_every_record_shape_and_skips_noise() {
        let listing = concat!(
            ":100644 100644 abc1234 def5678 M\tsrc/main.rs\n",
            ":000000 100644 0000000 1111111 A\tadded.txt\n",
            ":100644 000000 2222222 0000000 D\tgone.txt\n",
            ":100644 100644 3333333 3333333 R100\told name.txt\tnew name.txt\n",
            ":100644 100644 4444444 4444444 C075\tsrc.txt\tcopy.txt\n",
            ":160000 160000 5555555 6666666 M\tvendor/sub\n",
            ":100644 100644 7777777 8888888 M\t\"quoted\\ttab.txt\"\n",
            "warning: not a record, no tab field\n",
            "\n",
            ":100644 100644 9999999 aaaaaaa M\tcrlf.txt\r\n",
            ":100644 100644 bbbbbbb ccccccc M\tlast-without-newline.txt",
        );
        let changes = read_raw_status_changes(std::io::Cursor::new(listing)).unwrap();
        let listed: Vec<(&str, &str)> = changes
            .iter()
            .map(|change| (change.path.as_str(), change.status.as_str()))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("src/main.rs", "modified"),
                ("added.txt", "added"),
                ("gone.txt", "deleted"),
                ("new name.txt", "renamed"),
                ("copy.txt", "copied"),
                ("vendor/sub", "gitlink"),
                ("\"quoted\\ttab.txt\"", "modified"),
                ("crlf.txt", "modified"),
                ("last-without-newline.txt", "modified"),
            ]
        );

        // A bare `\r` is not a terminator for `str::lines` unless it precedes
        // `\n`: on a final unterminated line it stays part of the path.
        let bare_cr = ":100644 100644 bbbbbbb ccccccc M\tbare-cr.txt\r";
        let changes = read_raw_status_changes(std::io::Cursor::new(bare_cr)).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "bare-cr.txt\r");
        assert_eq!(
            bare_cr.lines().collect::<Vec<_>>(),
            vec![bare_cr],
            "the fixture's premise about std must hold"
        );
    }

    /// The per-record bound caps resident memory without eating record
    /// content: a record exactly at the bound parses as usual, one byte
    /// over is an explicit error — never cut and parsed as a path with the
    /// remainder resumed as a fresh record (that would be a silently
    /// corrupted list).
    #[test]
    fn raw_status_record_past_the_bound_is_an_error_not_a_path() {
        let header = ":100644 100644 abc1234 def5678 M\t";
        let at_limit = format!(
            "{header}{}\n",
            "p".repeat(RAW_STATUS_RECORD_LIMIT - header.len() - 1)
        );
        let changes = read_raw_status_changes(std::io::Cursor::new(&at_limit)).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].status, "modified");
        assert_eq!(
            changes[0].path.len(),
            RAW_STATUS_RECORD_LIMIT - header.len() - 1
        );

        let over_limit = format!(
            "{header}{}\n:100644 100644 abc1234 def5678 M\tsmall.txt\n",
            "p".repeat(RAW_STATUS_RECORD_LIMIT - header.len()),
        );
        let error = read_raw_status_changes(std::io::Cursor::new(&over_limit))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&RAW_STATUS_RECORD_LIMIT.to_string()),
            "the error must name the record bound, got: {error}"
        );
    }

    /// An I/O failure while reading the spill back must be an error, not a
    /// shorter list: the entries read before the break, like an empty list,
    /// would pass in the dialog for "nothing (or less) to roll back".
    #[test]
    fn raw_status_read_error_is_an_error_not_a_shorter_list() {
        struct BreaksMidway {
            data: Vec<u8>,
            done: bool,
        }
        impl std::io::Read for BreaksMidway {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.done {
                    return Err(std::io::Error::other("spill vanished mid-read"));
                }
                self.done = true;
                let n = self.data.len().min(buf.len());
                buf[..n].copy_from_slice(&self.data[..n]);
                Ok(n)
            }
        }
        let listing = b":100644 100644 abc1234 def5678 M\tfirst.txt\n".to_vec();
        let error = read_raw_status_changes(std::io::BufReader::new(BreaksMidway {
            data: listing,
            done: false,
        }))
        .unwrap_err();
        // `{:#}` renders the anyhow context chain; the cause is what proves
        // the break surfaced rather than some unrelated failure.
        let error = format!("{error:#}");
        assert!(
            error.contains("spill vanished mid-read"),
            "the underlying read error must surface, got: {error}"
        );
    }

    /// A git failure (an unknown commit) must be an error rather than an
    /// empty list, and the error must not carry the argv: it names the
    /// spill path, and this error reaches the frontend via the command
    /// layer.
    #[test]
    fn raw_status_git_failure_errors_without_naming_the_spill() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("raw-status-fail-ledger");
        let exec = TestDir::new("raw-status-fail-exec");
        exec.write("kept.txt", "v1\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let arguments = [
            "-c",
            "core.quotepath=false",
            "diff",
            "--cached",
            "--raw",
            "-M",
            "--no-color",
            // A well-formed but unknown object: git exits non-zero.
            "0123456789abcdef0123456789abcdef01234567",
        ];
        let error = git_raw_status_changes(&repo_dir(ledger.path()), exec.path(), &arguments)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("清单生成失败"),
            "a git failure must surface as the list error, got: {error}"
        );
        assert!(
            !error.contains(".checkpoint-spill-") && !error.contains("--output"),
            "the error must not name the spill path or argv, got: {error}"
        );
    }

    /// 存量仓库一次性迁移：升级前被强制跟踪的敏感文件（含子目录深度）被
    /// 清出影子 index，普通文件不受影响，迁移成功后写 marker。
    /// 覆盖迁移主战场：index 里的秘密是旧内容、磁盘上是新内容（用户上次
    /// 快照后改过）——带 -f 的 rm --cached 必须照样成功（其 up-to-date 检查
    /// 不带 -f 时会把 lstat 打到进程 cwd 上，成败取决于启动目录）。
    #[test]
    fn migration_purges_previously_tracked_secrets_at_any_depth() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("migrate-ledger");
        let exec = TestDir::new("migrate-exec");
        exec.write(".env", "SECRET=1\n");
        exec.write("sub/.env", "SECRET=2\n");
        exec.write("ok.txt", "ok\n");
        // 模拟升级前的存量仓库：手工 init + 强制跟踪敏感文件（绕过 exclude）。
        let repo = repo_dir(ledger.path());
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, exec.path(), &["init"]).unwrap();
        git_ok(
            &repo,
            exec.path(),
            &["add", "-f", ".env", "sub/.env", "ok.txt"],
        )
        .unwrap();
        // 迁移主战场：快照后用户改了秘密文件，index 与工作区内容不同。
        exec.write(".env", "SECRET=changed\n");
        exec.write("sub/.env", "SECRET=changed-too\n");

        ensure_repo(ledger.path(), exec.path()).unwrap();
        let tracked = git_ok(&repo, exec.path(), &["ls-files"]).unwrap();
        assert!(
            !tracked
                .lines()
                .any(|line| line == ".env" || line == "sub/.env")
        );
        assert!(tracked.lines().any(|line| line == "ok.txt"));
        assert!(repo.join("info").join("secret-excludes-v1").is_file());
        // 工作区文件绝不被迁移触碰。
        assert_eq!(exec.read(".env").as_deref(), Some("SECRET=changed\n"));
    }

    /// 迁移前打的旧快照 tree 里含 .env：read-tree 会把它装回 index（复活），
    /// restore 必须在写回工作区前清掉——影子 index 无 .env，工作区现有 .env
    /// 不被删除/覆盖，普通文件正常恢复。
    #[test]
    fn restore_does_not_resurrect_secret_entries_from_old_snapshot() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("resurrect-ledger");
        let exec = TestDir::new("resurrect-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".env", "SECRET=old\n");
        // 手工构造「迁移前」的快照 commit（强制跟踪 .env）并登记进 checkpoint 索引。
        let repo = repo_dir(ledger.path());
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, exec.path(), &["init"]).unwrap();
        git_ok(&repo, exec.path(), &["config", "core.autocrlf", "false"]).unwrap();
        git_ok(&repo, exec.path(), &["add", "-f", "ok.txt", ".env"]).unwrap();
        let tree = git_ok(&repo, exec.path(), &["write-tree"])
            .unwrap()
            .trim()
            .to_string();
        let commit = git_ok(
            &repo,
            exec.path(),
            &[
                "-c",
                "user.name=Pinvou",
                "-c",
                "user.email=pinvou@localhost",
                "commit-tree",
                &tree,
                "-m",
                "legacy snapshot",
            ],
        )
        .unwrap()
        .trim()
        .to_string();
        let meta = CheckpointMeta {
            id: "c1-1".into(),
            turn: Some(1),
            kind: CheckpointKind::Turn,
            label: String::new(),
            commit: commit.clone(),
            created_at: 0,
        };
        git_ok(
            &repo,
            exec.path(),
            &[
                "update-ref",
                &format!("refs/checkpoints/{}", meta.id),
                &commit,
            ],
        )
        .unwrap();
        save_index(
            ledger.path(),
            &CheckpointIndex {
                version: 1,
                entries: vec![meta],
            },
        )
        .unwrap();

        // 用户当前的 .env（与快照内容不同）：restore 不得删除/覆盖它。
        exec.write(".env", "SECRET=current\n");
        restore_checkpoint(ledger.path(), exec.path(), "c1-1").unwrap();
        let tracked = git_ok(&repo, exec.path(), &["ls-files"]).unwrap();
        assert!(
            !tracked.lines().any(|line| line == ".env"),
            "复活进 index 的 .env 必须被清除"
        );
        assert_eq!(
            exec.read(".env").as_deref(),
            Some("SECRET=current\n"),
            "工作区现有 .env 不得被恢复流程触碰"
        );
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
    }

    /// 评审 M1 回归：含空格路径的秘密文件（`my dir/.env`）——git 原样输出
    /// 不引号包裹，段头 token 解析不到它，必须由 ---/+++ 行兜底整段剔除。
    #[test]
    fn diff_preview_filters_secret_paths_with_spaces() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("spacefilter-ledger");
        let exec = TestDir::new("spacefilter-exec");
        exec.write("ok.txt", "v1\n");
        exec.write("my dir/.env", "SECRET=old\n");
        let repo = repo_dir(ledger.path());
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, exec.path(), &["init"]).unwrap();
        git_ok(&repo, exec.path(), &["config", "core.autocrlf", "false"]).unwrap();
        git_ok(&repo, exec.path(), &["add", "-f", "ok.txt", "my dir/.env"]).unwrap();
        let tree = git_ok(&repo, exec.path(), &["write-tree"])
            .unwrap()
            .trim()
            .to_string();
        let commit = git_ok(
            &repo,
            exec.path(),
            &[
                "-c",
                "user.name=Pinvou",
                "-c",
                "user.email=pinvou@localhost",
                "commit-tree",
                &tree,
                "-m",
                "legacy snapshot",
            ],
        )
        .unwrap()
        .trim()
        .to_string();
        git_ok(
            &repo,
            exec.path(),
            &["update-ref", "refs/checkpoints/c1-1", &commit],
        )
        .unwrap();
        save_index(
            ledger.path(),
            &CheckpointIndex {
                version: 1,
                entries: vec![CheckpointMeta {
                    id: "c1-1".into(),
                    turn: Some(1),
                    kind: CheckpointKind::Turn,
                    label: String::new(),
                    commit,
                    created_at: 0,
                }],
            },
        )
        .unwrap();

        // Keep the ordinary-file change visible to Git on Windows as well.
        let current_normal_file = "v2 changed\n";
        assert_ne!(current_normal_file.len(), "v1\n".len());
        exec.write("ok.txt", current_normal_file);
        assert_eq!(exec.read("ok.txt").as_deref(), Some(current_normal_file));
        exec.write("my dir/.env", "SECRET=current\n");
        let diff = diff_checkpoint(ledger.path(), exec.path(), "c1-1", true).unwrap();
        assert!(
            diff.changes
                .iter()
                .all(|change| !change.path.ends_with(".env")),
            "含空格的秘密路径不得出现在清单: {:?}",
            diff.changes
        );
        // The patch must not carry the secret section either (the ---/+++
        // strip covers paths containing spaces).
        assert!(
            !diff.patch.contains("SECRET") && !diff.patch.contains(".env"),
            "secret section with spaces must not enter the patch: {:?}",
            diff.patch
        );
        assert!(diff.patch.contains("ok.txt"));
    }

    /// A binary file's diff section has no ---/+++ marker lines, so the
    /// header parse is its only predicate; and a pure-space path does not
    /// trigger git's C-quoting (`diff --git a/my key.pem b/my key.pem` is
    /// emitted verbatim), so the header must split at the LAST ` b/` to
    /// recover both full paths for `*.pem`-style patterns — a whitespace
    /// token scan would sever `key.pem` from its prefix and miss, leaking
    /// the secret path into the patch via the Binary line.
    #[test]
    fn binary_secret_section_with_spaced_path_is_dropped() {
        let patch = concat!(
            "diff --git a/ok.txt b/ok.txt\n",
            "index 1111111..2222222 100644\n",
            "--- a/ok.txt\n",
            "+++ b/ok.txt\n",
            "@@ -1 +1 @@\n",
            "-a\n",
            "+b\n",
            "diff --git a/my key.pem b/my key.pem\n",
            "Binary files a/my key.pem and b/my key.pem differ\n",
        );
        let filtered = filter_secret_paths_from_patch(patch);
        assert!(
            filtered.contains("diff --git a/ok.txt b/ok.txt"),
            "the non-secret section must survive: {filtered:?}"
        );
        assert!(
            !filtered.contains("key.pem"),
            "the binary secret section must be dropped wholesale: {filtered:?}"
        );
    }

    /// The C-quoted header shape (`diff --git "a/x" "b/x"`, emitted when a
    /// path contains quotes or tabs — plain spaces do NOT trigger quoting) is
    /// the only predicate a binary section has, and the first line of defense
    /// for text sections. The quoted branch must extract whole path segments,
    /// not split on whitespace.
    #[test]
    fn cquoted_secret_sections_are_dropped() {
        let quoted = "diff --git \"a/.env\" \"b/.env\"\n-SECRET=1\n";
        assert_eq!(
            filter_secret_paths_from_patch(quoted),
            "",
            "a C-quoted secret section with content must be dropped"
        );
        // Spaces inside a quoted path.
        let spaced = concat!(
            "diff --git \"a/my key.pem\" \"b/my key.pem\"\n",
            "Binary files a/my key.pem and b/my key.pem differ\n",
        );
        assert_eq!(
            filter_secret_paths_from_patch(spaced),
            "",
            "a C-quoted binary secret section must be dropped"
        );
        // A non-secret section around it must survive untouched.
        let mut mixed = String::from(
            "diff --git a/ok.txt b/ok.txt\n--- a/ok.txt\n+++ b/ok.txt\n@@ -1 +1 @@\n-a\n+b\n",
        );
        mixed.push_str("diff --git \"a/.env\" \"b/.env\"\n-SECRET=1\n");
        let filtered = filter_secret_paths_from_patch(&mixed);
        assert!(
            filtered.contains("ok.txt"),
            "clean section lost: {filtered:?}"
        );
        assert!(
            !filtered.contains(".env") && !filtered.contains("SECRET"),
            "quoted secret section survived: {filtered:?}"
        );
    }

    /// The marker predicates must stand alone. Synthetic shape (git would not
    /// emit a clean header with quoted markers): pins that the
    /// `--- "a/` / `+++ "b/` strips work without any help from the header
    /// parse, and that a space-bearing secret path matches through the
    /// unquoted marker form too.
    #[test]
    fn marker_lines_drop_the_section_without_header_help() {
        let quoted_markers = concat!(
            "diff --git a/placeholder b/placeholder\n",
            "--- \"a/.env\"\n+++ \"b/.env\"\n@@ -1 +1 @@\n-SECRET=1\n",
        );
        assert_eq!(
            filter_secret_paths_from_patch(quoted_markers),
            "",
            "quoted marker lines must drop the section on their own"
        );
        let spaced_marker = concat!(
            "diff --git a/placeholder b/placeholder\n",
            "--- a/my dir/.env\n+++ b/my dir/.env\n@@ -1 +1 @@\n-SECRET=1\n",
        );
        assert_eq!(
            filter_secret_paths_from_patch(spaced_marker),
            "",
            "space-bearing marker paths must drop the section on their own"
        );
    }

    /// A removed line whose CONTENT starts with `-- a/x` is emitted by git as
    /// `-` + content = `--- a/x`, indistinguishable from a real marker; the
    /// same holds for added `++ b/x` lines. The filter errs conservative and
    /// drops the whole (innocent) section. Pin that intent: a silent preview
    /// loss must stay a deliberate, tested trade-off, never an accident.
    #[test]
    fn content_lines_shaped_like_markers_drop_the_section_conservatively() {
        let patch = concat!(
            "diff --git a/docs.md b/docs.md\n",
            "--- a/docs.md\n",
            "+++ b/docs.md\n",
            "@@ -1,2 +1,2 @@\n",
            " context\n",
            "--- a/.env\n",
            "+++ b/.env\n",
        );
        assert_eq!(
            filter_secret_paths_from_patch(patch),
            "",
            "marker-shaped content lines must drop the section (conservative)"
        );
    }

    /// 评审 M2 回归：restore 打 PreRestore 触发 LRU 淘汰时不得淘汰恢复目标
    /// 本身（目标恰在淘汰区时 ref 被删 + commit 被 prune → read-tree 失败且
    /// 用户请求的历史被销毁）。
    #[test]
    fn restore_preserves_target_from_pre_restore_eviction() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("preserve-ledger");
        let exec = TestDir::new("preserve-exec");
        exec.write("a.txt", "0\n");
        let target = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // 恰好打满 LRU 上限（target 是最老条目但尚未被淘汰）；restore 的
        // PreRestore 是第 MAX+1 条，溢出淘汰的第一顺位就是 target。
        for turn in 2..=MAX_CHECKPOINTS {
            exec.write("a.txt", &format!("{turn}\n"));
            create_checkpoint(
                ledger.path(),
                exec.path(),
                Some(turn as u32),
                CheckpointKind::Turn,
                "t",
            )
            .unwrap();
        }
        // restore 目标是最老条目：PreRestore 会触发淘汰，但 preserve 保住 target。
        let undo = restore_checkpoint(ledger.path(), exec.path(), &target.id)
            .unwrap()
            .undo;
        assert_eq!(undo.kind, CheckpointKind::PreRestore);
        assert_eq!(exec.read("a.txt").as_deref(), Some("0\n"));
        // 目标条目仍在 index（未被自己的 PreRestore 淘汰）。
        let listed = list_checkpoints(ledger.path()).unwrap();
        assert!(
            listed.iter().any(|entry| entry.id == target.id),
            "恢复目标不得被 PreRestore 的淘汰挤出: {listed:?}"
        );
    }

    /// 评审 M3 回归：损坏的 index.json 被隔离为 index.json.corrupt 并从空索引
    /// 重建——该会话的 checkpoint 能力恢复（此前所有操作永久失败）。
    #[test]
    fn corrupt_index_is_quarantined_and_rebuilt_empty() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("corrupt-ledger");
        let exec = TestDir::new("corrupt-exec");
        exec.write("a.txt", "a\n");
        fs::create_dir_all(checkpoints_dir(ledger.path())).unwrap();
        fs::write(index_path(ledger.path()), b"{ not valid json !!!").unwrap();

        let index = load_index(ledger.path(), true).expect("quarantined load");
        assert!(index.entries.is_empty());
        // 隔离文件带时间戳后缀（二次损坏不覆盖首次取证）。
        let quarantined = fs::read_dir(checkpoints_dir(ledger.path()))
            .unwrap()
            .flatten()
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("index.json.corrupt-")
            });
        assert!(quarantined);
        assert!(!index_path(ledger.path()).exists());
        // 快照能力恢复。
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        assert_eq!(list_checkpoints(ledger.path()).unwrap().len(), 1);
    }

    /// 评审 M4 回归：嵌套 git 仓库在 changes 清单中标注为 gitlink（快照不跟踪
    /// 其内容、restore 不 materialize——UI 必须如实区分，不能暗示可回退）。
    #[test]
    fn nested_git_repo_is_labeled_gitlink_in_changes() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("gitlink-ledger");
        let exec = TestDir::new("gitlink-exec");
        exec.write("ok.txt", "v1\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // turn 1：在执行根内 clone 出一个嵌套仓库（git 以 gitlink 记录；
        // 需要真实 .git 子目录 + commit——--git-dir 指向目录本身只会产生普通文件，
        // unborn HEAD 的空仓库也不会进 index）。
        exec.write("ok.txt", "v2\n");
        let nested = exec.path().join("vendor/lib");
        let nested_git = nested.join(".git");
        fs::create_dir_all(&nested).unwrap();
        git_ok(&nested_git, &nested, &["init"]).unwrap();
        git_ok(&nested_git, &nested, &["config", "user.name", "T"]).unwrap();
        git_ok(&nested_git, &nested, &["config", "user.email", "t@t"]).unwrap();
        exec.write("vendor/lib/README.md", "lib\n");
        git_ok(&nested_git, &nested, &["add", "README.md"]).unwrap();
        git_ok(&nested_git, &nested, &["commit", "-m", "init"]).unwrap();

        let diff = diff_checkpoint(ledger.path(), exec.path(), &first.id, true).unwrap();
        let gitlink = diff
            .changes
            .iter()
            .find(|change| change.path == "vendor/lib")
            .expect("nested repo in changes");
        assert_eq!(gitlink.status, "gitlink");
        assert!(
            diff.changes
                .iter()
                .any(|change| change.path == "ok.txt" && change.status == "modified")
        );
    }

    /// 对迁移前的 legacy 快照做 diff 预览（快照树里含 .env）：变更列表不得
    /// 泄露敏感条目或密钥明文；普通文件变更正常渲染。
    #[test]
    fn diff_preview_filters_secret_paths_from_legacy_snapshot() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("difffilter-ledger");
        let exec = TestDir::new("difffilter-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".env", "SECRET=old\n");
        // 同 restore 测试：手工构造含秘密的 legacy 快照并登记。
        let repo = repo_dir(ledger.path());
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, exec.path(), &["init"]).unwrap();
        git_ok(&repo, exec.path(), &["config", "core.autocrlf", "false"]).unwrap();
        git_ok(&repo, exec.path(), &["add", "-f", "ok.txt", ".env"]).unwrap();
        let tree = git_ok(&repo, exec.path(), &["write-tree"])
            .unwrap()
            .trim()
            .to_string();
        let commit = git_ok(
            &repo,
            exec.path(),
            &[
                "-c",
                "user.name=Pinvou",
                "-c",
                "user.email=pinvou@localhost",
                "commit-tree",
                &tree,
                "-m",
                "legacy snapshot",
            ],
        )
        .unwrap()
        .trim()
        .to_string();
        git_ok(
            &repo,
            exec.path(),
            &["update-ref", "refs/checkpoints/c1-1", &commit],
        )
        .unwrap();
        save_index(
            ledger.path(),
            &CheckpointIndex {
                version: 1,
                entries: vec![CheckpointMeta {
                    id: "c1-1".into(),
                    turn: Some(1),
                    kind: CheckpointKind::Turn,
                    label: String::new(),
                    commit,
                    created_at: 0,
                }],
            },
        )
        .unwrap();

        // 当前状态：ok.txt 改了，.env 也改了（purge 后不在 index，快照→当前
        // 的原始 diff 会显示 D .env）。
        // This test exercises secret filtering, not Git's stat cache. On
        // Windows a rapid equal-size replacement can keep the old index blob;
        // make this ordinary-file change unambiguously visible by size.
        let current_normal_file = "v2 changed\n";
        assert_ne!(current_normal_file.len(), "v1\n".len());
        exec.write("ok.txt", current_normal_file);
        assert_eq!(exec.read("ok.txt").as_deref(), Some(current_normal_file));
        exec.write(".env", "SECRET=current\n");
        let diff = diff_checkpoint(ledger.path(), exec.path(), "c1-1", true).unwrap();
        assert!(
            diff.changes.iter().all(|change| change.path != ".env"),
            "敏感条目不得出现在变更清单: {:?}",
            diff.changes
        );
        if !diff.changes.iter().any(|change| change.path == "ok.txt") {
            // Diagnose this ordinary fixture only; never print secret paths or
            // contents. A disk/index mismatch distinguishes Git stat caching
            // from a path accidentally removed by the preview filter.
            let disk = git_ok(
                &repo,
                exec.path(),
                &[
                    "hash-object",
                    "--no-filters",
                    exec.path().join("ok.txt").to_str().unwrap(),
                ],
            );
            let index = git_ok(&repo, exec.path(), &["rev-parse", ":ok.txt"]);
            let raw = git_ok(
                &repo,
                exec.path(),
                &[
                    "diff",
                    "--cached",
                    "--raw",
                    "refs/checkpoints/c1-1",
                    "--",
                    "ok.txt",
                ],
            );
            let stat = git_ok(&repo, exec.path(), &["ls-files", "--debug", "--", "ok.txt"]);
            panic!(
                "ordinary preview fixture missing: disk={disk:?}, index={index:?}, raw={raw:?}, stat={stat:?}"
            );
        }
        // The patch renders straight to the CLI: the secret section (path
        // and content) must be stripped wholesale, normal files kept.
        assert!(
            !diff.patch.contains("SECRET"),
            "secret content must not enter the patch: {:?}",
            diff.patch
        );
        assert!(
            !diff.patch.contains(".env"),
            "secret path must not enter the patch: {:?}",
            diff.patch
        );
        assert!(
            diff.patch.contains("ok.txt"),
            "normal file diffs must survive in the patch: {:?}",
            diff.patch
        );
    }

    /// The secret filter parses `a/` / `b/` path prefixes, and those prefixes
    /// are configurable. `isolated_git_command` neutralizes the system and
    /// global config but not the shadow repo's own, which for an unbound
    /// session lives inside the directory the agent's tools can write. A
    /// single `diff.noprefix = true` there used to make every section
    /// unparseable and pass `.env` plaintext straight into the preview.
    #[test]
    fn diff_preview_filters_secrets_even_when_the_repo_config_drops_diff_prefixes() {
        // git_available() itself logs the skip; no inline copy needed.
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("noprefix-ledger");
        let exec = TestDir::new("noprefix-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".env", "SECRET=old\n");
        let repo = repo_dir(ledger.path());
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, exec.path(), &["init"]).unwrap();
        git_ok(&repo, exec.path(), &["config", "core.autocrlf", "false"]).unwrap();
        // The hostile bit: repo-local config that strips the prefixes.
        git_ok(&repo, exec.path(), &["config", "diff.noprefix", "true"]).unwrap();
        git_ok(&repo, exec.path(), &["add", "-f", "ok.txt", ".env"]).unwrap();
        let tree = git_ok(&repo, exec.path(), &["write-tree"])
            .unwrap()
            .trim()
            .to_string();
        let commit = git_ok(
            &repo,
            exec.path(),
            &[
                "-c",
                "user.name=Pinvou",
                "-c",
                "user.email=pinvou@localhost",
                "commit-tree",
                &tree,
                "-m",
                "legacy snapshot",
            ],
        )
        .unwrap()
        .trim()
        .to_string();
        git_ok(
            &repo,
            exec.path(),
            &["update-ref", "refs/checkpoints/np-1", &commit],
        )
        .unwrap();
        save_index(
            ledger.path(),
            &CheckpointIndex {
                version: 1,
                entries: vec![CheckpointMeta {
                    id: "np-1".into(),
                    turn: Some(1),
                    kind: CheckpointKind::Turn,
                    label: String::new(),
                    commit,
                    created_at: 0,
                }],
            },
        )
        .unwrap();
        // Secret-prefix hardening requires a real ordinary-file diff; avoid
        // the confirmed equal-size Windows stat-cache fixture ambiguity.
        let current_normal_file = "v2 changed\n";
        assert_ne!(current_normal_file.len(), "v1\n".len());
        exec.write("ok.txt", current_normal_file);
        assert_eq!(exec.read("ok.txt").as_deref(), Some(current_normal_file));
        exec.write(".env", "SECRET=current\n");
        let diff = diff_checkpoint(ledger.path(), exec.path(), "np-1", true).unwrap();
        assert!(
            !diff.patch.contains("SECRET"),
            "repo-local diff.noprefix must not defeat the secret filter: {:?}",
            diff.patch
        );
        assert!(
            !diff.patch.contains(".env"),
            "repo-local diff.noprefix must not leak the secret path: {:?}",
            diff.patch
        );
        assert!(
            diff.patch.contains("ok.txt"),
            "the non-secret section must still be rendered: {:?}",
            diff.patch
        );
    }

    /// The filter rewrites the patch line by line, so it must not silently
    /// normalize line endings: a CRLF project's diff that comes back LF-only
    /// no longer applies, and a patch without a trailing newline must not
    /// grow one.
    #[test]
    fn secret_filter_preserves_line_endings_verbatim() {
        let crlf = "diff --git a/ok.txt b/ok.txt\r\n--- a/ok.txt\r\n+++ b/ok.txt\r\n-a\r\n+b\r\n";
        assert_eq!(
            filter_secret_paths_from_patch(crlf),
            crlf,
            "CR bytes must survive the filter"
        );
        let no_trailing_newline = "diff --git a/ok.txt b/ok.txt\n-a\n+b";
        assert_eq!(
            filter_secret_paths_from_patch(no_trailing_newline),
            no_trailing_newline,
            "the filter must not append a terminator the input did not have"
        );
        // Still filters, with CRLF input.
        let secret = "diff --git a/.env b/.env\r\n-SECRET=1\r\n";
        assert_eq!(filter_secret_paths_from_patch(secret), "");
    }

    /// The checkpoint index carries the first 80 characters of user messages
    /// as labels, so it must be created private and STAY private when
    /// rewritten over a world-readable file from an older build.
    #[test]
    fn checkpoint_index_is_written_private() {
        use crate::platform::test_support::{loosen_to_world_readable_for_test, permission_bits};
        let ledger = TestDir::new("index-perms");
        let index = CheckpointIndex {
            version: 1,
            entries: Vec::new(),
        };
        save_index(ledger.path(), &index).unwrap();
        let path = index_path(ledger.path());
        let Some(mode) = permission_bits(&path) else {
            return; // the platform has no POSIX mode bits
        };
        assert_eq!(mode, 0o600, "a fresh checkpoint index must be private");

        // An index left behind by a build that used fs::File::create.
        assert!(loosen_to_world_readable_for_test(&path));
        save_index(ledger.path(), &index).unwrap();
        assert_eq!(
            permission_bits(&path),
            Some(0o600),
            "a rewritten index must be tightened to private"
        );
    }

    /// Patch output beyond `DIFF_PATCH_LIMIT` must truncate and set the flag,
    /// and truncation happens after the secret filter (the dropped tail can
    /// never be unfiltered content).
    #[test]
    fn diff_patch_truncates_to_limit_with_flag() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("patchtrunc-ledger");
        let exec = TestDir::new("patchtrunc-exec");
        exec.write("big.txt", "v1\n");
        let target = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write(
            "big.txt",
            &format!("v2\n{}\n", "x".repeat(DIFF_PATCH_LIMIT)),
        );
        let diff = diff_checkpoint(ledger.path(), exec.path(), &target.id, true).unwrap();
        assert!(
            diff.patch_truncated,
            "a patch over the cap must carry the truncation flag: len={}",
            diff.patch.len()
        );
        // Truncation semantics: the body is clamped to DIFF_PATCH_LIMIT and
        // the notice travels only through the `patch_truncated` flag — no
        // (single-language) tail is embedded in the data.
        assert!(
            !diff.patch.contains("已截断"),
            "the patch data must not embed a notice tail: {:?}",
            &diff.patch[diff.patch.len().saturating_sub(64)..]
        );
        assert!(
            diff.patch.len() <= DIFF_PATCH_LIMIT,
            "the patch must be clamped to DIFF_PATCH_LIMIT: len={}",
            diff.patch.len()
        );
        // Truncation lands on a line boundary (the `--output` file is read
        // back line-clamped): the secret filter depends on whole
        // `diff --git` headers to drop sections wholesale — a half header
        // could both miss a section and leak fragments to the consumer.
        assert!(
            diff.patch.ends_with('\n') || diff.patch.is_empty(),
            "the truncated patch must end on a whole line: {:?}",
            &diff.patch[diff.patch.len().saturating_sub(64)..]
        );
        assert!(
            diff.patch.contains("big.txt"),
            "the retained head must still carry the file header: {:?}",
            &diff.patch[..diff.patch.len().min(200)]
        );
        // The spill file must not outlive the call: `.checkpoint-spill-*.tmp`
        // holds the UNFILTERED diff (secret sections included), so a leftover
        // is plaintext residue beside the shadow repo. Guards both the
        // CheckpointSpill drop and the spill's placement under the ledger (a
        // regression to a shared temp dir would also fail the read-dir here).
        let spills: Vec<String> = fs::read_dir(ledger.path().join("checkpoints"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".checkpoint-spill-"))
            .collect();
        assert!(
            spills.is_empty(),
            "diff spill files must be reaped after the call: {spills:?}"
        );
    }

    /// The post-filter clamp exists for `from_utf8_lossy` expansion: a raw
    /// diff under the cap whose bytes are invalid UTF-8 grows threefold when
    /// read back as a String and can cross the cap after filtering. The flag
    /// must flip even though the raw read never truncated.
    #[test]
    fn lossy_expansion_crossing_the_cap_flips_the_truncated_flag() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("lossy-ledger");
        let exec = TestDir::new("lossy-exec");
        exec.write("blob.txt", "");
        let target = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // Lone continuation bytes (0x80..0x9F): invalid UTF-8, no NUL anywhere
        // (so git still emits a TEXT diff), ~200 KB raw — under the cap.
        let bytes: Vec<u8> = (0..200_000usize)
            .map(|i| 0x80u8 + (i % 0x20) as u8)
            .collect();
        fs::write(exec.path().join("blob.txt"), &bytes).unwrap();
        let diff = diff_checkpoint(ledger.path(), exec.path(), &target.id, true).unwrap();
        assert!(
            diff.patch_truncated,
            "lossy expansion past the cap must set the flag: len={}",
            diff.patch.len()
        );
        assert!(
            diff.patch.len() <= DIFF_PATCH_LIMIT,
            "the post-filter clamp must hold: len={}",
            diff.patch.len()
        );
        assert!(
            diff.patch.ends_with('\n'),
            "the clamp must end on a line boundary"
        );
    }

    /// `--raw` C-quotes paths containing quotes/tabs even with
    /// `core.quotepath=false`; the trailing quote defeats a plain suffix
    /// match, so the changes list would keep an entry the patch filter drops.
    #[test]
    fn raw_status_quoted_secret_paths_still_match() {
        assert!(raw_status_path_is_secret(".env"));
        assert!(raw_status_path_is_secret("my key.pem"));
        // The C-quoted form as `--raw` emits it, outer quotes and all.
        assert!(raw_status_path_is_secret("\"my \\\"key.pem\""));
        assert!(!raw_status_path_is_secret("ok.txt"));
        assert!(!raw_status_path_is_secret("\"quoted but clean.txt\""));
    }

    /// A spill file left by a hard kill must be reaped by the next
    /// ensure_repo once it is older than the safety window; a recent one (a
    /// live diff in this or another process) must be left alone.
    #[test]
    fn stale_checkpoint_spill_files_are_reaped() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("spill-reap-ledger");
        let exec = TestDir::new("spill-reap-exec");
        exec.write("a.txt", "v1\n");
        let dir = ledger.path().join("checkpoints");
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join(".checkpoint-spill-1-100.tmp");
        fs::write(&stale, b"stale unfiltered git output").unwrap();
        let fresh = dir.join(".checkpoint-spill-1-200.tmp");
        fs::write(&fresh, b"live git output").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&stale, old);
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        assert!(!stale.exists(), "a stale spill must be reaped");
        assert!(fresh.exists(), "a recent spill must be kept");
    }

    /// 2026-11-28 评审 P3（升级后旧前缀临时文件跳过过期清理）：spill 改名前
    /// （TempDiffFile 时代）异常退出留下的文件叫
    /// `.checkpoint-diff-<pid>-<nanos>.tmp`，与现名同处账本 checkpoints 目录。
    /// 旧实现只按新前缀匹配——升级后同一账本里的旧前缀残留即使越过原有清理
    /// 期限也永久滞留（内含未过滤 diff 明文）。同一过期规则必须兼容旧命名；
    /// 现名行为由 stale_checkpoint_spill_files_are_reaped 单独钉住。回到只认
    /// 新前缀的匹配本钉红——旧前缀过期文件留存。
    #[test]
    fn stale_legacy_checkpoint_diff_files_are_reaped() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("spill-reap-legacy-ledger");
        let exec = TestDir::new("spill-reap-legacy-exec");
        exec.write("a.txt", "v1\n");
        let dir = ledger.path().join("checkpoints");
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join(".checkpoint-diff-1-100.tmp");
        fs::write(&stale, b"stale unfiltered legacy diff").unwrap();
        let fresh = dir.join(".checkpoint-diff-1-200.tmp");
        fs::write(&fresh, b"live legacy diff").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&stale, old);
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        assert!(!stale.exists(), "a stale legacy spill must be reaped");
        assert!(fresh.exists(), "a recent legacy spill must be kept");
    }

    /// 按 id 作废「未成活」快照：条目与 ref 都移除；不存在幂等 false；
    /// turn 序号为 None 的条目同样可按 id 删。
    #[test]
    fn drop_checkpoint_removes_entry_by_id() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("drop-ledger");
        let exec = TestDir::new("drop-exec");
        exec.write("a.txt", "0\n");
        let kept = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let unsent = create_checkpoint(
            ledger.path(),
            exec.path(),
            None,
            CheckpointKind::Turn,
            "unsent",
        )
        .unwrap();

        assert!(drop_checkpoint(ledger.path(), &unsent.id).unwrap());
        let listed = list_checkpoints(ledger.path()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, kept.id);
        // ref 已删；幂等：再删返回 false。
        let repo = repo_dir(ledger.path());
        let ref_exists = git(
            &repo,
            exec.path(),
            &[
                "show-ref",
                "--verify",
                &format!("refs/checkpoints/{}", unsent.id),
            ],
        )
        .map(|output| output.status.success())
        .unwrap_or(false);
        assert!(!ref_exists);
        assert!(!drop_checkpoint(ledger.path(), &unsent.id).unwrap());
        // 非法 id 如实报错。
        assert!(drop_checkpoint(ledger.path(), "../escape").is_err());
    }

    #[test]
    fn rejects_invalid_checkpoint_ids() {
        assert!(validate_checkpoint_id("c1-123").is_ok());
        assert!(validate_checkpoint_id("").is_err());
        assert!(validate_checkpoint_id("../escape").is_err());
        assert!(validate_checkpoint_id("a/b").is_err());
        assert!(validate_checkpoint_id("a b").is_err());
        assert!(validate_checkpoint_id(&"x".repeat(65)).is_err());
    }

    #[test]
    fn errors_honestly_when_execution_root_missing() {
        let ledger = TestDir::new("missing-ledger");
        let missing = TestDir::new("missing-exec");
        let ghost = missing.path().join("ghost");
        let result =
            create_checkpoint(ledger.path(), &ghost, Some(1), CheckpointKind::Turn, "test");
        assert!(result.is_err());
        assert!(list_checkpoints(ledger.path()).unwrap().is_empty());
    }

    #[test]
    fn create_list_and_restore_round_trip() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("round-ledger");
        let exec = TestDir::new("round-exec");
        exec.write("src/main.rs", "fn main() {}\n");
        exec.write("README.md", "v1\n");

        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "第一轮消息",
        )
        .unwrap();
        assert_eq!(first.turn, Some(1));

        // turn 1 的改动：修改既有文件、新建文件、子目录文件。
        exec.write("src/main.rs", "fn main() { println!(\"hi\"); }\n");
        exec.write("src/new.rs", "pub fn added() {}\n");
        std::fs::remove_file(exec.path().join("README.md")).unwrap();

        let second = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "第二轮消息",
        )
        .unwrap();

        let listed = list_checkpoints(ledger.path()).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, first.id);
        assert_eq!(listed[1].id, second.id);

        // diff 预览：快照（第一轮前）→ 当前 = 3 个文件的变更。
        let diff = diff_checkpoint(ledger.path(), exec.path(), &first.id, true).unwrap();
        assert_eq!(diff.checkpoint.id, first.id);
        assert_eq!(diff.changes.len(), 3);
        assert!(
            diff.changes
                .iter()
                .any(|change| change.path == "src/new.rs" && change.status == "added")
        );
        assert!(
            diff.changes
                .iter()
                .any(|change| change.path == "README.md" && change.status == "deleted")
        );
        assert!(
            diff.changes
                .iter()
                .any(|change| change.path == "src/main.rs" && change.status == "modified")
        );
        // The patch must carry the round trip too: a fresh file's diff body is
        // what the CLI renderer prints, not just the status line.
        assert!(
            diff.patch.contains("src/new.rs") && diff.patch.contains("pub fn added()"),
            "added files must appear in the patch with content: {:?}",
            &diff.patch[..diff.patch.len().min(400)]
        );

        // 回滚到第一轮前：文件内容还原、新建文件被删除；返回回滚点可反悔。
        let undo = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .unwrap()
            .undo;
        assert_eq!(undo.kind, CheckpointKind::PreRestore);
        assert_eq!(exec.read("src/main.rs").as_deref(), Some("fn main() {}\n"));
        assert_eq!(exec.read("README.md").as_deref(), Some("v1\n"));
        assert!(exec.read("src/new.rs").is_none());

        // 反悔：回滚到回滚点，turn 1 的改动回来。
        restore_checkpoint(ledger.path(), exec.path(), &undo.id).unwrap();
        assert_eq!(
            exec.read("src/main.rs").as_deref(),
            Some("fn main() { println!(\"hi\"); }\n")
        );
        assert_eq!(
            exec.read("src/new.rs").as_deref(),
            Some("pub fn added() {}\n")
        );
        assert!(exec.read("README.md").is_none());

        // 未知 checkpoint 如实报错。
        assert!(restore_checkpoint(ledger.path(), exec.path(), "c999-1").is_err());
    }

    #[test]
    fn empty_turn_reuses_previous_commit_but_keeps_alignment() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("empty-ledger");
        let exec = TestDir::new("empty-exec");
        exec.write("a.txt", "a\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // 无变更的 turn：复用同一 commit，但 meta 仍登记（turn 对齐不漂移）。
        let second = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        assert_eq!(first.commit, second.commit);
        assert_ne!(first.id, second.id);
        assert_eq!(list_checkpoints(ledger.path()).unwrap().len(), 2);
    }

    #[test]
    fn lru_keeps_only_newest_entries() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("lru-ledger");
        let exec = TestDir::new("lru-exec");
        exec.write("a.txt", "0\n");
        for turn in 1..=(MAX_CHECKPOINTS + 3) {
            exec.write("a.txt", &format!("{turn}\n"));
            create_checkpoint(
                ledger.path(),
                exec.path(),
                Some(turn as u32),
                CheckpointKind::Turn,
                "t",
            )
            .unwrap();
        }
        let listed = list_checkpoints(ledger.path()).unwrap();
        assert_eq!(listed.len(), MAX_CHECKPOINTS);
        // 最老的 3 条已被裁掉，剩余保持创建顺序。
        assert_eq!(listed[0].turn, Some(4));
        assert_eq!(
            listed.last().unwrap().turn,
            Some((MAX_CHECKPOINTS + 3) as u32)
        );
        // 裁剪后恢复仍可用（最新 checkpoint 的对象可达）。
        exec.write("a.txt", "dirty\n");
        let newest = listed.last().unwrap().id.clone();
        restore_checkpoint(ledger.path(), exec.path(), &newest).unwrap();
        assert_eq!(
            exec.read("a.txt").as_deref(),
            Some(format!("{}\n", MAX_CHECKPOINTS + 3).as_str())
        );
    }

    #[test]
    fn ledger_inside_execution_root_is_excluded_from_snapshot_and_clean() {
        if !git_available() {
            return;
        }
        // 临时代码会话两根相同：checkpoint 数据在执行根内，必须被排除，
        // 否则快照自我递归、restore 的 clean 会误删账本。
        let root = TestDir::new("same-root");
        let ledger = root.path().join("ledger-nested");
        fs::create_dir_all(&ledger).unwrap();
        root.write("code.txt", "v1\n");
        create_checkpoint(&ledger, root.path(), Some(1), CheckpointKind::Turn, "t1").unwrap();
        root.write("code.txt", "v2\n");
        let undo = restore_checkpoint(
            &ledger,
            root.path(),
            &list_checkpoints(&ledger).unwrap()[0].id.clone(),
        )
        .unwrap();
        let _ = undo;
        assert_eq!(root.read("code.txt").as_deref(), Some("v1\n"));
        // checkpoint 数据未被 clean 删除，索引与仓库仍在。
        assert!(index_path(&ledger).is_file());
        assert!(repo_dir(&ledger).join("HEAD").is_file());
        assert_eq!(list_checkpoints(&ledger).unwrap().len(), 2);
    }

    #[test]
    fn ignored_directories_are_not_tracked() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("ignore-ledger");
        let exec = TestDir::new("ignore-exec");
        exec.write("src/a.rs", "a\n");
        exec.write("node_modules/pkg/index.js", "dep\n");
        // fs_is_case_insensitive 的探针文件：并发同根会话的 add -A 不得卷入。
        exec.write(".Pinvou-Icase-Probe-1234", "");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());
        let tracked = git_ok(&repo, exec.path(), &["ls-files"]).unwrap();
        assert!(
            !tracked
                .lines()
                .any(|line| line.starts_with(".Pinvou-Icase-Probe-")),
            "探针文件不得进快照: {tracked}"
        );
        // node_modules 内的变化不产生新 commit（被 exclude，不进入快照）。
        exec.write("node_modules/pkg/index.js", "dep2\n");
        let second = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t",
        )
        .unwrap();
        assert_eq!(first.commit, second.commit);
        // restore 不删除 turn 中新建的 ignored 文件（已知限制，protect node_modules）。
        exec.write("node_modules/pkg/new.js", "new dep\n");
        restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert!(exec.read("node_modules/pkg/new.js").is_some());
    }

    /// P0 修复：回退后作废旧分支 Turn 快照——只移除 turn > keep_turns 的 Turn
    /// 条目并删其 ref；PreRestore 保留、原顺序保留、幂等。
    #[test]
    fn invalidate_turn_checkpoints_after_removes_only_abandoned_branch() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("inval-ledger");
        let exec = TestDir::new("inval-exec");
        exec.write("a.txt", "0\n");
        let t1 = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write("a.txt", "1\n");
        let t2 = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "t2",
        )
        .unwrap();
        exec.write("a.txt", "2\n");
        let t3 = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(3),
            CheckpointKind::Turn,
            "t3",
        )
        .unwrap();
        let pre = create_checkpoint(
            ledger.path(),
            exec.path(),
            None,
            CheckpointKind::PreRestore,
            "回滚点",
        )
        .unwrap();

        // 回退到第 1 轮：turn 2/3 的 Turn 快照作废，turn 1 与 PreRestore 保留。
        let removed = invalidate_turn_checkpoints_after(ledger.path(), 1).unwrap();
        assert_eq!(removed, 2);
        let listed = list_checkpoints(ledger.path()).unwrap();
        let ids: Vec<&str> = listed.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![t1.id.as_str(), pre.id.as_str()],
            "保序且 PreRestore 不动"
        );

        // 被作废条目的 ref 已删，保留条目的 ref 仍在。
        let repo = repo_dir(ledger.path());
        let ref_exists = |id: &str| {
            git(
                &repo,
                exec.path(),
                &["show-ref", "--verify", &format!("refs/checkpoints/{id}")],
            )
            .map(|output| output.status.success())
            .unwrap_or(false)
        };
        assert!(!ref_exists(&t2.id));
        assert!(!ref_exists(&t3.id));
        assert!(ref_exists(&t1.id));
        assert!(ref_exists(&pre.id));

        // 幂等：再调一次返回 0，索引不变。
        assert_eq!(
            invalidate_turn_checkpoints_after(ledger.path(), 1).unwrap(),
            0
        );
        assert_eq!(list_checkpoints(ledger.path()).unwrap().len(), 2);

        // keep_turns=0：Turn 全部作废，PreRestore 仍保留。
        let removed = invalidate_turn_checkpoints_after(ledger.path(), 0).unwrap();
        assert_eq!(removed, 1);
        let listed = list_checkpoints(ledger.path()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].kind, CheckpointKind::PreRestore);
    }

    /// 陈旧快照和解（评审 finding）：只作废「turn > keep_turns 且创建于截断
    /// 时刻之前」的 Turn 条目；回退后新分支的同号快照（创建于截断后）保留；
    /// 幂等。
    #[test]
    fn invalidate_stale_turn_checkpoints_respects_creation_cutoff() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("stale-ledger");
        let exec = TestDir::new("stale-exec");
        exec.write("a.txt", "0\n");
        let t1 = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        exec.write("a.txt", "1\n");
        let old_t2 = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "old t2",
        )
        .unwrap();
        // 截断时刻。created_at 是秒级：睡过一秒边界，保证与前后快照可区分。
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let cutoff = now_seconds();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        // 回退后的新分支同号快照（创建于截断之后）。
        exec.write("a.txt", "1-new\n");
        let new_t2 = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "new t2",
        )
        .unwrap();

        let removed = invalidate_stale_turn_checkpoints(ledger.path(), 1, cutoff).unwrap();
        assert_eq!(removed, 1);
        let listed = list_checkpoints(ledger.path()).unwrap();
        let ids: Vec<&str> = listed.iter().map(|entry| entry.id.as_str()).collect();
        assert!(ids.contains(&t1.id.as_str()), "turn <= keep 的不动");
        assert!(
            !ids.contains(&old_t2.id.as_str()),
            "被弃分支的旧快照必须作废"
        );
        assert!(ids.contains(&new_t2.id.as_str()), "新分支同号快照必须保留");
        // 幂等：再次和解无条目可删。
        assert_eq!(
            invalidate_stale_turn_checkpoints(ledger.path(), 1, cutoff).unwrap(),
            0
        );
    }

    /// GIT_* environment isolation (review nit + issue #492): host GIT_DIR /
    /// GIT_WORK_TREE / GIT_INDEX_FILE / GIT_OBJECT_DIRECTORY must not redirect
    /// the shadow repo's internal operations to unrelated locations. Asserts
    /// the strip contract of `isolated_git_command` directly via
    /// `Command::get_envs` instead of mutating the process-global environment:
    /// process-level `set_var` used to race with concurrent git-subprocess
    /// tests, causing intermittent full-suite failures (issue #492).
    #[test]
    fn git_subprocess_ignores_host_git_environment() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("env-ledger");
        let exec = TestDir::new("env-exec");
        exec.write("a.txt", "0\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());

        // Assert the strip contract directly via `Command::get_envs` without
        // mutating the process-global environment: process-level `set_var`
        // races with concurrent git-subprocess tests (the intermittent
        // full-suite failures of issue #492). Full coverage of the strip key
        // lists is anchored by the platform::process tests.
        let command = isolated_git_command();
        let env: Vec<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> = command.get_envs().collect();
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_COMMON_DIR",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            // The shadow repo's commit identity is provided explicitly via -c
            // by the caller; host identity variables must not leak either.
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
        ] {
            assert!(
                matches!(
                    env.iter()
                        .find(|(name, _)| name == &std::ffi::OsStr::new(key)),
                    Some((_, None))
                ),
                "{key} must be stripped via env_remove"
            );
        }
        assert_eq!(
            env.iter()
                .find(|(name, _)| name == &std::ffi::OsStr::new("GIT_CONFIG_GLOBAL"))
                .and_then(|(_, value)| *value),
            Some(std::ffi::OsStr::new(crate::platform::os::null_device())),
            "GIT_CONFIG_GLOBAL must be redirected to the null device"
        );
        assert_eq!(
            env.iter()
                .find(|(name, _)| name == &std::ffi::OsStr::new("GIT_CONFIG_NOSYSTEM"))
                .and_then(|(_, value)| *value),
            Some(std::ffi::OsStr::new("1")),
            "GIT_CONFIG_NOSYSTEM must be pinned"
        );
        // `get_envs()` only contains explicitly set/removed entries (inherited
        // variables never appear), so this actually constrains that no non-
        // GIT_* entry is explicitly added or removed.
        assert!(
            env.iter()
                .all(|(name, _)| name.as_encoded_bytes().starts_with(b"GIT_")),
            "no non-GIT_* entry may be explicitly added or removed"
        );

        // Smoke check: with the host environment in place, shadow-repo git
        // operations still succeed and a.txt stays tracked. Regression
        // protection is carried by the get_envs contract assertions above;
        // this test no longer mutates the process environment, so the old
        // set_var-era assertion pointing at a bogus directory is dropped.
        let output = isolated_git_command()
            .arg(format!("--git-dir={}", repo.display()))
            .arg(format!("--work-tree={}", exec.path().display()))
            .arg("ls-files")
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let tracked = String::from_utf8_lossy(&output.stdout);
        assert!(tracked.lines().any(|line| line == "a.txt"));
    }
}
