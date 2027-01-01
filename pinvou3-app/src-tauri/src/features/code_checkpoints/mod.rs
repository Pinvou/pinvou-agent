// architecture-guard: allow-target-cfg -- 测试夹具与白盒断言需按宿主构造符号链接/FIFO/权限位场景（#[cfg(unix)] 测试）；生产路径的 Unix 权限/打开方式适配均落在本 feature 的 platform/ 层，此处无生产 cfg(unix) 分支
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
//!   The forms that broke this promise are all closed at restore time: the
//!   replacement conflicts — the snapshot tracks a path whose on-disk form is
//!   a directory holding ignored files (matched under the work tree's own
//!   case semantics), or an ignored file occupies a path component a tracked
//!   entry needs as a directory — refuse the whole rewind before any write
//!   (see `restore_checkpoint`), and a rule flip (the restored snapshot's
//!   `.gitignore` turns a locally ignored file cleanable) does not refuse at
//!   all: the surviving set is admitted to the shadow repo's `info/exclude`
//!   for the span of the post-write-back clean, so clean's own rule engine
//!   keeps them.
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
    /// 空清单表示本次恢复没有文件需要放回。调用方按各自披露策略使用（桌面
    /// 与 CLI 均只记数量，路径清单不入日志；成功后 `keep_dir` 已清理，完整
    /// 路径清单仅在此返回值存续期间可得）。
    pub preserved_secrets: Vec<String>,
}

/// 一个待保留敏感文件的暂存条目：相对执行根的路径 + 源文件的 Unix 模式
/// （放回时还原——暂存副本统一 0600，「原样放回」不能让文件静默变 0600，
/// round-10 审）。非 Unix 平台无模式位，占位 0 且 `platform::restore_file_mode`
/// 在非 Unix 返回 None（保持创建权限）。路径用 `PathBuf` 保留原始字节，非 UTF-8
/// 文件名经 `OsStr` 直接寻址与传递，不做 lossy 拼接。
#[derive(Debug, Clone)]
pub(crate) struct StagedSecret {
    relative: PathBuf,
    original_mode: u32,
}

impl AsRef<Path> for StagedSecret {
    fn as_ref(&self) -> &Path {
        &self.relative
    }
}

/// `create_dir_all` + Unix 0700 收口（权限收口在 `platform` 层）：账本私有树内
/// 目录统一 0700（0600 文件口径的目录侧对应）。只用于账本侧；工作区目录走
/// `ensure_safe_parent_under_root` 逐组件 `create_dir` 裸建（不改既有权限、拒
/// 绝符号链接祖先），不能动用户项目的权限面。
fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    platform::ensure_private_dir_permissions(path)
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
        fs::symlink_metadata(path)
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
            let root_is_real_dir = entry
                .file_type()
                .ok()
                .is_some_and(|file_type| file_type.is_dir() && !file_type.is_symlink());
            if !root_is_real_dir {
                continue;
            }
            let Ok(keeps) = fs::read_dir(entry.path()) else {
                continue;
            };
            for keep in keeps.flatten() {
                let keep_is_real_dir = keep
                    .file_type()
                    .ok()
                    .is_some_and(|file_type| file_type.is_dir() && !file_type.is_symlink());
                if !keep_is_real_dir {
                    continue;
                }
                let keep_path = keep.path();
                if !is_stale(&keep_path) {
                    continue;
                }
                if reconcile_keep_dir(execution_root, &keep_path) {
                    let still_real_dir = fs::symlink_metadata(&keep_path)
                        .map(|metadata| {
                            metadata.file_type().is_dir() && !metadata.file_type().is_symlink()
                        })
                        .unwrap_or(false);
                    if still_real_dir {
                        let _ = fs::remove_dir_all(&keep_path);
                    }
                } else {
                    preserve_keep_dir(&keep_path, ledger_root);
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
    let Ok(keep_metadata) = fs::symlink_metadata(keep_dir) else {
        return false;
    };
    if keep_metadata.file_type().is_symlink() || !keep_metadata.file_type().is_dir() {
        return false;
    }
    let Ok(canonical_keep_dir) = fs::canonicalize(keep_dir) else {
        return false;
    };
    let Ok(canonical_root) = fs::canonicalize(execution_root) else {
        return false;
    };
    let mut relatives = Vec::new();
    collect_keep_files(keep_dir, keep_dir, &mut relatives);
    let mut reconciled = true;
    for relative in &relatives {
        // 祖先链安全校验必须先于 destination.symlink_metadata()/files_equal：
        // 祖先若是符号链接，lstat 与比较都会穿到工作区外（可能删掉明文副本或
        // 把明文写到外部目录）。父目录缺失时由助手按组件逐个创建（只建不改权）。
        let canonical_parent = match ensure_safe_parent_under_root(&canonical_root, relative) {
            Ok(parent) => parent,
            Err(_) => {
                reconciled = false;
                continue;
            }
        };
        let Some(file_name) = relative.file_name() else {
            reconciled = false;
            continue;
        };
        let destination = canonical_parent.join(file_name);
        // round-12 审：destination 只用 symlink_metadata 分类——`exists()`
        // 会跟随链接，悬空 symlink 会被误判「目的地缺失」而把明文穿链写到
        // 任意目标。非普通文件（FIFO/套接字/设备）同样拒绝对账写入，绝不打开。
        match destination.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                reconciled = false;
                continue;
            }
            Ok(meta) if !meta.file_type().is_file() => {
                reconciled = false;
                continue;
            }
            Ok(_) => {
                let copy = match verified_keep_source(keep_dir, &canonical_keep_dir, relative) {
                    Ok(Some(source)) => source,
                    Ok(None) => continue,
                    Err(_) => {
                        reconciled = false;
                        continue;
                    }
                };
                match files_equal(&copy, &destination) {
                    Ok(true) => {
                        if !remove_verified_keep_source(keep_dir, &canonical_keep_dir, relative) {
                            reconciled = false;
                        }
                        continue;
                    }
                    Ok(false) | Err(_) => {
                        reconciled = false;
                        continue;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                reconciled = false;
                continue;
            }
        }
        let copy = match verified_keep_source(keep_dir, &canonical_keep_dir, relative) {
            Ok(Some(source)) => source,
            Ok(None) => continue,
            Err(_) => {
                reconciled = false;
                continue;
            }
        };
        // 先写同目录 O_EXCL 临时文件再原子改名——(a) 中断的拷贝不会在工作区留
        // 半截明文；(b) rename 是原子替换、不打开目标，不会写穿目标链接/FIFO；
        // (c) 临时文件自身以 create_new + O_NOFOLLOW 创建，拒绝对预置链接写穿。
        // 成功落位后顺手删除冗余明文副本，避免目录后续进 preserved 区时残留副本。
        match copy_file_atomically(&copy, &destination, None) {
            Ok(()) => {
                if !remove_verified_keep_source(keep_dir, &canonical_keep_dir, relative) {
                    reconciled = false;
                }
            }
            Err(_) => reconciled = false,
        }
    }
    reconciled
}

fn verified_keep_source(
    keep_dir: &Path,
    canonical_keep_dir: &Path,
    relative: &Path,
) -> std::io::Result<Option<PathBuf>> {
    use std::io::ErrorKind;

    let invalid = || std::io::Error::new(ErrorKind::InvalidInput, "unverified keep source");
    let file_name = relative.file_name().ok_or_else(invalid)?;
    let source = keep_dir.join(relative);
    let parent = source.parent().ok_or_else(invalid)?;
    let canonical_parent = match fs::canonicalize(parent) {
        Ok(parent) => parent,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !canonical_parent.starts_with(canonical_keep_dir) {
        return Err(invalid());
    }
    let canonical_source = canonical_parent.join(file_name);
    match fs::symlink_metadata(&canonical_source) {
        Ok(metadata) if metadata.file_type().is_file() && !metadata.file_type().is_symlink() => {
            Ok(Some(canonical_source))
        }
        Ok(_) => Err(invalid()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn remove_verified_keep_source(
    keep_dir: &Path,
    canonical_keep_dir: &Path,
    relative: &Path,
) -> bool {
    match verified_keep_source(keep_dir, canonical_keep_dir, relative) {
        Ok(Some(source)) => fs::remove_file(source).is_ok(),
        Ok(None) => true,
        Err(_) => false,
    }
}

/// round-13 F-29 / P1-3 加固：写入侧统一走「已校验父目录内的 O_EXCL 临时句柄 +
/// 句柄拷贝 + 原子改名」。临时名由 pid + UUID v4（122 位随机）+ 进程内原子序号
/// 组成，`create_new(true)`（POSIX 原子 `O_CREAT|O_EXCL`，对已存在或悬空符号
/// 链接均以 `EEXIST` 失败）配 Unix `O_NOFOLLOW | O_NONBLOCK` 打开——预置符号
/// 链接/FIFO 既不会被写穿也不会被阻塞，冲突重试最多 16 次。内容经已打开的源/目标
/// 文件句柄 `io::copy` 写入，目标模式位在改名前对临时句柄设置（`fchmod`，无路径
/// 穿链窗口），flush 并关闭句柄后才 `rename` 替换目标。任何失败仅清理本次自己
/// 创建的临时文件（`AlreadyExists` 冲突的他人文件绝不动）。目标叶若是预存在的
/// 符号链接（或非普通文件）一律拒绝写入。
fn copy_file_atomically(
    source: &Path,
    destination: &Path,
    mode: Option<u32>,
) -> std::io::Result<()> {
    use std::io::ErrorKind;

    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "destination has no parent"))?;
    let Some(file_name) = destination.file_name() else {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "destination has no file name",
        ));
    };
    // canonicalize 父目录：临时文件与 rename 目标都落在解析后的真实父目录内，
    // 保证同文件系统原子替换，且父路径不再含未解析的符号链接。
    let canonical_parent = fs::canonicalize(parent)?;
    let target = canonical_parent.join(file_name);
    ensure_regular_or_missing_target(&target)?;

    let mut source_file = platform::open_regular_file_nofollow(source)?;

    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut created: Option<(std::path::PathBuf, fs::File)> = None;
    for _ in 0..16 {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(file_name);
        temp_name.push(format!(
            ".pinvou-atomic-{}-{}-{seq}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let temp = canonical_parent.join(temp_name);
        match platform::create_exclusive_temp_file(&temp) {
            Ok(file) => {
                created = Some((temp, file));
                break;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let Some((temp, mut temp_file)) = created else {
        return Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            "could not create exclusive atomic temp file after 16 attempts",
        ));
    };

    let stage_result = (|| -> std::io::Result<()> {
        std::io::copy(&mut source_file, &mut temp_file)?;
        platform::set_open_file_mode(&temp_file, mode)?;
        std::io::Write::flush(&mut temp_file)?;
        Ok(())
    })();
    // Windows 改名前必须关闭文件句柄。
    drop(temp_file);
    if let Err(copy_error) = stage_result {
        let _ = fs::remove_file(&temp);
        return Err(copy_error);
    }
    if let Err(error) =
        ensure_regular_or_missing_target(&target).and_then(|()| fs::rename(&temp, &target))
    {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

fn ensure_regular_or_missing_target(target: &Path) -> std::io::Result<()> {
    match target.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to write through a symlink destination",
        )),
        Ok(meta) if !meta.file_type().is_file() => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to replace a non-regular destination",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// 流式逐字节比较（64 KiB 块，长度先行）：keep 副本与工作区原件都可能
/// 很大，整读进内存不可取。读失败按「不等」由调用方保守处理。
fn files_equal(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read as _;
    let mut left = platform::open_regular_file_nofollow(a)?;
    let mut right = platform::open_regular_file_nofollow(b)?;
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
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            collect_keep_files(&path, keep_dir, out);
        } else if file_type.is_file()
            && let Ok(relative) = path.strip_prefix(keep_dir)
        {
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
    let _metadata_lock = platform::lock_metadata(ledger_root, platform::METADATA_LOCK_WAIT)?;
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
/// The two pre-write-back replacement-conflict probes (2026-12-31/2027-01-01
/// review P1) stop the forms that bypass the guarantee above before checkout:
/// when the snapshot tracks a path as a regular file while the same local
/// path is a directory, checkout would physically delete the directory tree;
/// and when an ignored file occupies a path component a tracked entry needs
/// as a directory, the write-back removes it to rebuild that directory. If a
/// replacement site or victim holds sensitive rescue candidates or ignored
/// files (absent from both the snapshot and the undo snapshot, which clean
/// would keep), the whole rewind is refused and the workspace is untouched.
/// The 2027-01-01 review P1 rule-flip gap is handled without refusing:
/// checkout restores the snapshot's `.gitignore`, so a file ignored under the
/// local rules may become cleanable under the restored ones — the surviving
/// set (enumerated before the write-back with the same rule engine clean
/// uses) is admitted to the shadow repo's `info/exclude` between checkout and
/// clean, and restored afterwards, so clean itself keeps them.
pub fn restore_checkpoint(
    ledger_root: &Path,
    execution_root: &Path,
    checkpoint_id: &str,
) -> Result<RestoreOutcome> {
    let _workspace_lock = platform::lock_workspace(ledger_root)?;
    let _metadata_lock = platform::lock_metadata(ledger_root, platform::METADATA_LOCK_WAIT)?;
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
    let rescue_candidates = collect_rescue_candidates(&repo, &execution_root)
        .map_err(|error| error.context("枚举待保留的敏感文件失败（回退已中止，工作区未动）"))?;
    // 2026-12-31 review P1 (directory→regular-file replacement conflict must
    // be detected before write-back): when a snapshot tracked some path as a
    // regular file while the workspace holds a directory at the same path
    // containing keep-worthy sensitive files, `checkout-index -f -a` must
    // replace the directory with a regular file — verified in practice
    // (including local POSIX Git and the review's Windows Git fixture) to
    // physically delete the directory tree, so the originals die before the
    // post-write-back keep judgment runs; afterwards, once the ignore rules
    // flip, check-ignore still reports "ignored" for the now-missing
    // subpaths, and the old implementation dropped the copies on that basis
    // and reported success. Detect this conflict before checkout and abort
    // the whole rewind: the workspace stays untouched, all originals
    // survive, and the staged plaintext copies are cleaned up as redundant.
    // The probe itself is fail-closed: a listing failure also aborts before
    // write-back.
    //
    // 2027-01-01 review P1: the probe must see ALL rescue candidates, before
    // the staging filter. A candidate judged ignored with no possible ignore
    // flip is never staged, yet checkout-index replacing its ancestor
    // directory destroys it exactly the same (the whole directory tree dies
    // with the write-back, reviewed above); probing only the staged subset
    // saw an empty set, passed, and the write-back destroyed the only data
    // before any later check could run. Run the probe first, then stage the
    // filtered subset.
    match find_tracked_conflict_with_rescue_candidates(&repo, &execution_root, &rescue_candidates) {
        Ok(true) => {
            let cleanup = fs::remove_dir_all(&keep_dir);
            bail!(
                "快照会把包含待保留文件的目录替换为普通文件（替换冲突，回退已中止，工作区未动）；请先手动处理冲突后重试；敏感文件副本{}",
                if cleanup.is_ok() {
                    "已清理"
                } else {
                    "清理失败，明文副本滞留"
                }
            );
        }
        Ok(false) => {}
        Err(error) => {
            let cleanup = fs::remove_dir_all(&keep_dir);
            bail!(
                "探测快照与本地目录的替换冲突失败（回退已中止，工作区未动；敏感文件副本{}）: {error:#}",
                if cleanup.is_ok() {
                    "已清理"
                } else {
                    "清理失败，明文副本滞留"
                }
            );
        }
    }
    // 2027-01-01 review P1 (second form of the replacement conflict): the
    // probe above only knows sensitive rescue candidates. When an ordinary
    // local document excluded by gitignore (a `*.local.md` rule, say) sits
    // inside a directory the snapshot tracks as a regular file, it is
    // invisible to the rescue layer — the snapshot and the undo snapshot both
    // exclude it as ignored, and clean -fd (no -x) would keep it — but
    // checkout-index replacing the directory with the tracked file physically
    // deletes the whole directory tree (verified with a Git fixture: the file
    // is judged ignored and listed by ls-files --others, and the exact
    // checkout operation removes it, nested copies included). The restore
    // contract promises ignored files survive a rewind, so before the
    // write-back this probes "the on-disk directory a tracked path will
    // replace holds ignored descendants" and refuses the whole rewind — the
    // same fail-closed semantics as above; a probe failure aborts too.
    match find_ignored_descendant_replacement_conflict(&repo, &execution_root) {
        Ok(true) => {
            let cleanup = fs::remove_dir_all(&keep_dir);
            bail!(
                "快照会把包含忽略文件的目录替换为普通文件（替换冲突，回退已中止，工作区未动）；请先手动处理冲突后重试{}",
                if cleanup.is_ok() {
                    ""
                } else {
                    "；恢复暂存目录清理失败"
                }
            );
        }
        Ok(false) => {}
        Err(error) => {
            let cleanup = fs::remove_dir_all(&keep_dir);
            bail!(
                "探测目录替换的忽略文件冲突失败（回退已中止，工作区未动；暂存目录{}）: {error:#}",
                if cleanup.is_ok() {
                    "已清理"
                } else {
                    "清理失败"
                }
            );
        }
    }
    // 2027-01-01 review P1 (third gap — the ignore-rule flip): the write-back
    // restores the snapshot's `.gitignore`, so a file ignored under the LOCAL
    // rules at restore start may become cleanable under the restored rules,
    // and the post-write-back clean -fd would delete it although the module
    // contract promises that files excluded from the snapshots survive a
    // rewind. The sensitive layer stages its own candidates; ordinary ignored
    // files have no staging layer, so their surviving set is enumerated HERE
    // — before the write-back, under the same rule engine clean uses
    // (`--exclude-standard`) — and admitted to the shadow repo's
    // `info/exclude` after the write-back (see the admission below the
    // checkout): for the span of the clean, clean's own engine judges them
    // ignored and keeps them — no plaintext copies, no refusal, a rewind that
    // flips rules still completes. Any enumeration failure aborts here,
    // before the workspace is touched.
    let clean_keep = write_clean_kept_patterns_spill(&repo, &execution_root)
        .map_err(|error| error.context("枚举本地忽略文件失败（回退已中止，工作区未动）"))?;
    let staged_secrets =
        stage_rescue_candidates(&repo, &execution_root, &keep_dir, &rescue_candidates).map_err(
            |error| {
                // Mid-staging failure: the plaintext copies already ledgered
                // are all redundant at this point (the originals are still
                // alive); clean up in the same direction as the checkout
                // failure branch, and record the directory location into the
                // error when cleanup fails (round-10 review: they used to
                // linger silently until the 600s reaper).
                let cleanup = fs::remove_dir_all(&keep_dir);
                error.context(format!(
                    "暂存待保留的敏感文件失败（回退已中止，工作区未动；副本{}）",
                    if cleanup.is_ok() {
                        "已清理"
                    } else {
                        "清理失败，明文副本滞留"
                    }
                ))
            },
        )?;
    if let Err(checkout_error) = git_ok(&repo, &execution_root, &["checkout-index", "-f", "-a"]) {
        // 原件仍在（clean 未执行），暂存副本是冗余明文：先尝试清理账本里的
        // 副本；清不掉就把目录位置写进错误——绝不让明文副本无披露地滞留
        // （round-9 审：此前的 `?` 直接返回，副本静默滞留到 600s reaper）。
        // round-12 审：目录位置只在副本真的滞留时披露（round-10/11 的
        // 「清不掉才写位置」设计意图在此落地——清理成功仍写路径，等于把
        // 私有树布局无谓地交给 UI 气泡/日志）。checkout-index -f -a 不是
        // 原子操作（实测会在部分文件已写回后才失败），错误措辞必须如实
        // state that the workspace may have been partially written back. The
        // guidance must be actionable (PR #940 round-6 review P2): the
        // orchestration command returns early on this error and the
        // truncate-side recovery-point record is not yet committed, so a first
        // rewind failure has no resolvable record for "undo the rewind" — this
        // must not promise Undo again; the working self-rescue is to retry the
        // operation directly (the write-back is idempotent, a retry redoes the
        // unfinished write-back, and the same retry serves the rewind and the
        // undo paths alike), the same contract as the existing truncate-failure
        // guidance.
        let cleanup = fs::remove_dir_all(&keep_dir);
        let stranded = cleanup.is_err().then(|| keep_dir.display().to_string());
        bail!(
            "写回 checkpoint 文件失败（操作未完成，工作区可能已部分写回；请直接重试，写回幂等会重做未完成的写回；应用内没有单独恢复代码的入口；敏感文件副本{}{}）: {checkout_error:#}{}",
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
    //
    // Before that judgment, admit the clean-surviving set (enumerated above,
    // pre-write-back) to the shadow repo's info/exclude: the rules on disk
    // are now the snapshot's, so a locally ignored file the snapshot flips to
    // cleanable stays ignored for clean through the injected patterns (the
    // staged-candidates judgment below consults the same file — a staged
    // candidate that is also protected stays ignored, its original survives
    // and the redundant plaintext copy is dropped, which is consistent).
    // Failure here must not fall through to an unprotected clean: the
    // write-back has already happened, so the guidance names the same
    // idempotent-retry contract as the checkout failure above and never
    // promises the in-app Undo (no recovery record exists yet on this path).
    let exclude_backup = match clean_keep.as_ref() {
        Some(spill) => match admit_clean_kept_patterns(&repo, spill.path()) {
            Ok(backup) => Some(backup),
            Err(admit_error) => {
                let cleanup = fs::remove_dir_all(&keep_dir);
                bail!(
                    "写入清理保护规则失败（写回已完成，清理未执行；请直接重试，写回幂等会重做未完成的写回；敏感文件副本{}）: {admit_error:#}",
                    if cleanup.is_ok() {
                        "已清理"
                    } else {
                        "清理失败，明文副本滞留"
                    }
                );
            }
        },
        None => None,
    };
    let preserved = partition_staged_secrets(&repo, &execution_root, &staged_secrets, &keep_dir);
    // 2026-11-27 评审 P2：清理成败都进恢复处置——clean 失败不再跳过放回。
    // 暂存副本可能是仅存数据；失败路径仍尝试放回，并如实报告已完成的阶段
    // （checkpoint 已写回、新建文件未清理、敏感文件去向）与暂存目录位置。
    if let Err(clean_error) = git_ok(&repo, &execution_root, RESTORE_CLEAN_ARGS) {
        // Restoring the shadow exclude's original content takes priority over
        // the disposition report: a polluted rule keeps affecting the ignore
        // decisions of subsequent snapshots/rewinds until ensure_repo
        // re-corrects it on the next snapshot, so make a best-effort restore
        // here first; on failure only leave a trace (the next snapshot
        // self-heals).
        if let Some(backup) = exclude_backup.as_deref() {
            if let Err(error) = restore_info_exclude(&repo, backup) {
                eprintln!("[checkpoints] 恢复影子排除文件失败（下次快照自动校正）: {error:#}");
            }
        }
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
    // clean has finished: restore the shadow exclude's original content right
    // away so the injected protection rules no longer affect later operations.
    // The protected files stay in the workspace (every file ignored before the
    // rewind survives); if the restore fails, the next snapshot's ensure_repo
    // corrects it, without blocking the receipt.
    if let Some(backup) = exclude_backup.as_deref() {
        if let Err(error) = restore_info_exclude(&repo, backup) {
            eprintln!("[checkpoints] 恢复影子排除文件失败（下次快照自动校正）: {error:#}");
        }
    }
    Ok(RestoreOutcome {
        undo,
        preserved_secrets: preserved
            .iter()
            .map(|entry| entry.relative.to_string_lossy().into_owned())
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

/// Before a restore rewrites the workspace, enumerate the candidates for
/// "sensitive excluded files that `clean -fd` could hit": return the FULL set
/// BEFORE filtering (staging) — the 2027-01-01 review P1 replacement-conflict
/// probe ([`find_tracked_conflict_with_rescue_candidates`]) must consume this
/// full set before [`stage_rescue_candidates`] filters it for staging; looking
/// only at the staged subset misses the directory-replacement conflicts of
/// candidates that are "ignored with no possible flip → not staged" (when
/// checkout-index replaces their ancestor directory they are physically
/// destroyed all the same).
///
/// 枚举用 `ls-files --others -z`（**刻意不带 `--exclude-standard`**）：影子仓库的
/// `info/exclude` 本身就列出全部敏感模式（`.env`、`*.pem` 等），一旦加
/// `--exclude-standard`，git 会把这些文件判为 ignored 并在 `ls-files` 阶段直接
/// 漏掉（git 2.54 实测确认）——既让初判 ignored 候选清空、惰性
/// [`snapshot_ignore_flip_dirs`] 根本不触发，又会在快照 `.gitignore` 含 `!.env`
/// 类放行规则、写回后忽略状态翻转时漏暂存，导致 `clean -fd` 销毁敏感文件。
/// Ignore filtering is therefore delegated uniformly to the `check-ignore`
/// inside [`stage_rescue_candidates`] (the same rule engine as `clean`), with
/// ignore flips filled in by `flip_dirs`. The listing is streamed out to the
/// ledger's private spill file via [`git_listing_spilled`] and read back
/// record by record via [`for_each_listing_record`] (`ls-files` has no
/// `--output` flag; streaming keeps legitimately large listings from being
/// truncated by the 4 MiB capture cap).
///
/// 路径含非 UTF-8 字节（unpaired surrogate、二进制杂散字节）时以 `PathBuf`
/// 原始字节寻址：敏感模式匹配在 lossy 形态上做，但路径拼接、`check-ignore`
/// 输入/输出与暂存读写全部使用原始 `OsStr` 字节——git-ignored 的非 UTF-8
/// `.pem` 由 ignore 过滤自然跳过，非 ignored 的非 UTF-8 敏感文件同样正常
/// 暂存放回，绝不因 `String::from_utf8` 失败而 `bail!` 永久阻断恢复。
///
/// 本函数的任何失败都发生在 checkout-index 之前，回退整体中止、工作区
/// 未动（调用方给错误加上「工作区文件未动」语境）。
fn collect_rescue_candidates(repo: &Path, execution_root: &Path) -> Result<Vec<StagedSecret>> {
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
    // 非符号链接常规文件），再用批量 `git check-ignore -z --stdin` 判 ignored
    // ——避免每候选起一个 git 进程的 O(N) 进程启动开销。
    let mut candidates: Vec<StagedSecret> = Vec::new();
    for_each_listing_record(std::io::BufReader::new(file), |record| {
        // 敏感模式匹配对 lossy 形态做（invalid 字节只影响名称中段，`.pem`
        // 类通配后缀匹配不受影响）；文件寻址保留 raw `PathBuf` 字节。
        let lossy_path = String::from_utf8_lossy(record);
        if lossy_path.is_empty() || !secret_path_matches(&lossy_path) {
            return Ok(());
        }
        let relative = platform::path_from_bytes(record);
        let absolute = execution_root.join(&relative);
        // 符号链接不暂存（不跟随链接读目标，避免把外部文件明文拷进账本）；
        // FIFO/套接字/设备文件同样跳过。枚举后已消失的路径（并发删除竞态）
        // 按无需保留跳过；其余 lstat 失败如实失败——clean 尚未执行，中止回退
        // 不丢任何文件。错误不携带路径（count-only 披露同口径）。
        let metadata = match fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error).context("读取待保留文件元数据失败"),
        };
        if !metadata.is_file() {
            return Ok(());
        }
        candidates.push(StagedSecret {
            relative,
            original_mode: platform::original_unix_mode(&metadata),
        });
        Ok(())
    })?;
    Ok(candidates)
}

/// After the full set from [`collect_rescue_candidates`] has received its
/// initial ignored verdict and flip completion, stage the subset that must be
/// kept into `keep_dir` and return the list of staged candidates (the final
/// keep-or-drop decision happens after write-back in
/// [`partition_staged_secrets`]).
///
/// The initial "not ignored" verdict is delegated to `check-ignore` (the same
/// rule engine as clean): a .gitignore negation rule (`!.env`) outranks
/// info/exclude, and an admitted `.env` is therefore judged not ignored —
/// exactly the dangerous shape that was once deleted by mistake. Candidates
/// initially judged ignored need no staging by default (clean does not touch
/// ignored files), but if any directory on their chain holds a
/// snapshot-tracked `.gitignore` that differs from the on-disk content
/// ([`snapshot_ignore_flip_dirs`]), the write-back may flip their ignored
/// state to not ignored — such candidates are staged regardless of the initial
/// verdict and left to the final decision after write-back. A `check-ignore`
/// execution failure or abnormal exit (anything other than 0/1) returns `Err`
/// and aborts the restore fail-closed (this happens before checkout-index, the
/// workspace is untouched, and all plaintext originals stay in place); it
/// never silently continues on an empty ignored set. The flip set is computed
/// on demand: only candidates initially judged ignored consume it — candidates
/// judged not ignored are staged unconditionally and are unrelated to the flip
/// set, and with no (ignored) candidates the restore path pays no failure
/// surface for a comparison that cannot matter (2026-11-28 review P2: running
/// it unconditionally used to abort even workspaces with no keep-worthy files
/// on the rule-object comparison).
///
/// Any failure of this function happens before checkout-index: the rollback is
/// aborted as a whole and the workspace is untouched (the caller adds the
/// "workspace files untouched" context to the error).
fn stage_rescue_candidates(
    repo: &Path,
    execution_root: &Path,
    keep_dir: &Path,
    candidates: &[StagedSecret],
) -> Result<Vec<StagedSecret>> {
    // The flip set is computed lazily, at the first candidate initially judged
    // ignored (see the function doc).
    let mut flip_dirs: Option<Vec<String>> = None;
    let ignored_set = batch_check_ignored(repo, execution_root, candidates)?;
    let mut staged = Vec::new();
    for entry in candidates {
        let path = entry.relative.as_path();
        let ignored = ignored_set.contains(path);
        if ignored {
            if flip_dirs.is_none() {
                flip_dirs = Some(snapshot_ignore_flip_dirs(repo, execution_root)?);
            }
            // flip_dirs 刚在上方补齐，必然 Some；if let 收敛避免 unwrap_used。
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
            // 错误同样不携带路径（round-11 审）。
            ensure_private_dir(parent).context("创建恢复暂存目录失败")?;
        }
        // 通过 O_NOFOLLOW 已打开句柄读取并复核常规文件类型（避开 lstat→open
        // 竞态与 FIFO 阻塞），副本统一 0600。错误不携带路径。
        let mut source =
            platform::open_regular_file_nofollow(&absolute).context("打开待保留的敏感文件失败")?;
        let mut destination_file = crate::platform::filesystem::create_secret_file(&destination)
            .context("创建待保留的敏感文件副本失败")?;
        std::io::copy(&mut source, &mut destination_file).context("暂存待保留的敏感文件失败")?;
        staged.push(entry.clone());
    }
    Ok(staged)
}

const CHECK_IGNORE_INPUT_BATCH_BYTES: usize = 1024 * 1024;

fn check_ignore_batches<'a, T: AsRef<Path>>(
    candidates: &'a [T],
    max_input_bytes: usize,
) -> Vec<&'a [T]> {
    let mut batches = Vec::new();
    let mut start = 0;
    let mut batch_bytes = 0usize;
    for (index, candidate) in candidates.iter().enumerate() {
        let entry_bytes = platform::pathspec_bytes(candidate.as_ref())
            .len()
            .saturating_add(1);
        if index > start && batch_bytes.saturating_add(entry_bytes) > max_input_bytes {
            batches.push(&candidates[start..index]);
            start = index;
            batch_bytes = 0;
        }
        batch_bytes = batch_bytes.saturating_add(entry_bytes);
    }
    if start < candidates.len() {
        batches.push(&candidates[start..]);
    }
    batches
}

/// Batched ignored set for rescue candidates (round-7 review P-2): batches
/// `git check-ignore -z --stdin` by a 1 MiB input-byte budget instead of one
/// process per candidate or one unbounded call whose stdout can cross the 4 MiB
/// capture kill limit. Each `-z` record emits at most its input path bytes plus
/// NUL, so normal batch stdout stays within the same 1 MiB budget. Input and
/// output use raw path bytes (`PathBuf` and `OsStr`), so non-UTF-8 paths
/// round-trip losslessly and compare exactly against candidates.
///
/// **Fail-closed**: only git `check-ignore` exit codes `0` (ignored match found)
/// and `1` (no match) are trusted; every other exit code (typically **128**
/// `beyond a symbolic link` when a path traverses a symlink ancestor, or
/// `128`/`129` for unsupported pathspec magic), termination by signal
/// (`code() == None`), and process spawn/timeout/output-limit failures all
/// return `Err` rather than degrading to an empty ignored set (an empty set
/// would misclassify a path as "not ignored", causing writes through symlinks
/// or unintended overwrites on restore). If any batch fails, return `Err` for
/// the whole call; `Err` messages never embed paths or stderr (stderr may
/// contain sensitive file names).
///
/// `--stdin` is the only batch form `check-ignore` supports; write each batch's
/// candidates in sequence to a 0600 staging file used as the child process's
/// stdin source, avoiding deadlock between pipe writes and the timeout guard.
fn batch_check_ignored(
    repo: &Path,
    execution_root: &Path,
    candidates: &[impl AsRef<Path>],
) -> Result<std::collections::HashSet<PathBuf>> {
    if candidates.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let spill = CheckpointSpill::create(repo).context("创建 check-ignore 输入暂存失败")?;
    let mut ignored = std::collections::HashSet::new();
    for batch in check_ignore_batches(candidates, CHECK_IGNORE_INPUT_BATCH_BYTES) {
        let mut pathspec = Vec::new();
        for candidate in batch {
            pathspec.extend_from_slice(&platform::pathspec_bytes(candidate.as_ref()));
            pathspec.push(0);
        }
        fs::write(spill.path(), &pathspec).context("写入 check-ignore 输入失败")?;
        let output = git_bounded(
            repo,
            Some(execution_root),
            &["check-ignore", "-z", "--stdin"],
            Some(spill.path()),
            |error| anyhow::anyhow!("failed to run git check-ignore: {error}"),
        )
        .map_err(|error| {
            log::warn!("git check-ignore 探针执行失败（fail-closed）: {error:#}");
            anyhow::anyhow!("git check-ignore 探针执行失败，拒绝按未忽略处理")
        })?;
        match output.status.code() {
            Some(0) | Some(1) => {}
            _ => {
                log::warn!(
                    "git check-ignore 探针异常退出（{:?}），fail-closed 拒绝判定",
                    output.status.code()
                );
                bail!(
                    "git check-ignore 异常退出（退出码 {:?}），拒绝判定忽略状态",
                    output.status.code()
                );
            }
        }
        for record in output.stdout.split(|byte| *byte == 0u8) {
            if record.is_empty() {
                continue;
            }
            ignored.insert(platform::path_from_bytes(record));
        }
    }
    Ok(ignored)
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
/// 单次 `git hash-object --no-filters -- <paths...>` 调用的路径数与参数字节上限。
/// 字节预算按最坏引号/反斜杠转义（约 2× 膨胀 + 每参引号）仍远低于 Windows
/// 32,767 UTF-16 命令行上限与 POSIX `ARG_MAX`，同时把 500 个 `.gitignore` 的
/// 进程数从 500 压到个位数（批量路径 argv 直传，不经 shell、不 C 引号转义）。
const HASH_OBJECT_BATCH_MAX_PATHS: usize = 256;
const HASH_OBJECT_BATCH_MAX_BYTES: usize = 8 * 1024;

/// 把 `lengths` 切分为连续 `(start, end)` 批次下标区间：每批至多
/// [`HASH_OBJECT_BATCH_MAX_PATHS`] 项且 `sum(len + 4)` 不超过字节预算；单条超
/// 预算的路径仍独占一批（保证 `end > start` 不死循环）。纯函数便于单测批数。
fn plan_hash_batches(lengths: &[usize]) -> Vec<(usize, usize)> {
    let mut batches = Vec::new();
    let mut start = 0;
    while start < lengths.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < lengths.len() && end - start < HASH_OBJECT_BATCH_MAX_PATHS {
            let cost = lengths[end].saturating_add(4);
            if end > start && bytes.saturating_add(cost) > HASH_OBJECT_BATCH_MAX_BYTES {
                break;
            }
            bytes = bytes.saturating_add(cost);
            end += 1;
        }
        batches.push((start, end));
        start = end;
    }
    batches
}

/// 批量 `git hash-object --no-filters -- <absolute paths...>`：从工作区读原始
/// 文件字节流式哈希（不经属性/CRLF 过滤器，与逐文件 `hash-object` 哈希逐字节
/// 一致），返回与输入顺序一一对应的 OID 列表。非零退出或行数不符即报错
/// （本函数在 checkout-index 之前调用，报错中止恢复，工作区未动）。
fn run_hash_objects_batch(
    repo: &Path,
    execution_root: &Path,
    disk_paths: &[&str],
) -> Result<Vec<String>> {
    if disk_paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut args: Vec<&str> = vec!["hash-object", "--no-filters", "--"];
    args.extend_from_slice(disk_paths);
    let output = git(repo, execution_root, &args).context("批量计算工作区 .gitignore 指纹失败")?;
    if !output.status.success() {
        bail!("git hash-object 批量计算工作区 .gitignore 指纹失败");
    }
    let hashes: Vec<String> = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let text = std::str::from_utf8(line)
                .map_err(|_| anyhow::anyhow!("git hash-object 输出非法编码"))?;
            let trimmed = text.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("git hash-object 输出非法对象哈希");
            }
            Ok(trimmed.to_string())
        })
        .collect::<Result<Vec<_>>>()?;
    if hashes.len() != disk_paths.len() {
        bail!(
            "git hash-object 批量输出数量不匹配（期望 {}，实得 {}）",
            disk_paths.len(),
            hashes.len()
        );
    }
    Ok(hashes)
}

fn push_flip_dir(
    path: &str,
    differs: bool,
    flip_dirs: &mut Vec<String>,
    flip_dir_set: &mut std::collections::HashSet<String>,
) {
    if !differs {
        return;
    }
    let dir = match path.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    };
    if flip_dir_set.insert(dir.clone()) {
        flip_dirs.push(dir);
    }
}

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
    let mut flip_dir_set: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    // 常规 blob 且盘上是常规文件的待哈希项：(blob_oid, path, on_disk)。其内容
    // 比较在清单读完后统一分批 `hash-object`（把 O(N) git 子进程降为 O(N/批)）。
    let mut hash_candidates: Vec<(String, String, PathBuf)> = Vec::new();
    let blob_bytes = |oid: &str| -> Result<Vec<u8>> {
        let blob = git(repo, execution_root, &["cat-file", "blob", oid])?;
        if !blob.status.success() {
            bail!(
                "git cat-file blob 失败: {}",
                String::from_utf8_lossy(&blob.stderr).trim()
            );
        }
        Ok(blob.stdout)
    };
    for_each_listing_record(std::io::BufReader::new(file), |raw_record| {
        // lossy 解码即可：`.gitignore` 后缀是 ASCII，invalid 字节只出现在
        // 名称中段（非 UTF-8 盘路径无法经 `to_str` 交给 argv 时在下方保守翻转）。
        let record = String::from_utf8_lossy(raw_record);
        let record = record.as_ref();
        // `ls-files -s -z` 记录形如「<mode> <oid> <stage>\t<path>\0」。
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
        if !seen.insert((oid.to_string(), path.to_string())) {
            return Ok(());
        }
        let on_disk = execution_root.join(path);

        if mode == "120000" {
            // 索引是符号链接：写回的是链接目标路径本身而非规则文本。
            let differs = match fs::symlink_metadata(&on_disk) {
                Ok(disk) if disk.is_symlink() => {
                    let target = fs::read_link(&on_disk)
                        .with_context(|| format!("读取工作区 .gitignore 链接目标失败: {path}"))?;
                    target.as_os_str().as_encoded_bytes() != blob_bytes(oid)?.as_slice()
                }
                _ => true,
            };
            push_flip_dir(path, differs, &mut flip_dirs, &mut flip_dir_set);
            return Ok(());
        }
        if mode == "100644" || mode == "100755" {
            match fs::symlink_metadata(&on_disk) {
                // 缺失或父位置被普通文件占住（NotADirectory）：写回前读不到规则，翻转。
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    push_flip_dir(path, true, &mut flip_dirs, &mut flip_dir_set);
                    return Ok(());
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("读取工作区 .gitignore 元数据失败: {path}"));
                }
                // 盘上常规文件：收集到批量哈希队列，用 `--no-filters` OID 与
                // 索引 blob OID 比较（原始字节一致 ⇔ 指纹一致）。
                Ok(disk) if disk.is_file() => {
                    hash_candidates.push((oid.to_string(), path.to_string(), on_disk));
                    return Ok(());
                }
                // 目录、符号链接（git 对链接 O_NOFOLLOW 不读规则）、FIFO 等特殊
                // 文件：写回常规 blob 必然改变规则生效形态，保守按翻转。
                Ok(_) => {
                    push_flip_dir(path, true, &mut flip_dirs, &mut flip_dir_set);
                    return Ok(());
                }
            }
        }
        // 其余索引形态（gitlink 等）不读盘，保守按翻转。
        push_flip_dir(path, true, &mut flip_dirs, &mut flip_dir_set);
        Ok(())
    })?;

    let mut hash_differs: Vec<bool> = vec![true; hash_candidates.len()];
    let mut hashable_indices: Vec<usize> = Vec::new();
    let mut hashable_paths: Vec<&str> = Vec::new();
    for (index, (_, _, on_disk)) in hash_candidates.iter().enumerate() {
        // 非 UTF-8 绝对路径保留默认 `true`（保守翻转），与逐文件版一致。
        if let Some(disk_path) = on_disk.to_str() {
            hashable_indices.push(index);
            hashable_paths.push(disk_path);
        }
    }
    let lengths: Vec<usize> = hashable_paths.iter().map(|path| path.len()).collect();
    for (start, end) in plan_hash_batches(&lengths) {
        let computed = run_hash_objects_batch(repo, execution_root, &hashable_paths[start..end])?;
        for (offset, disk_oid) in computed.iter().enumerate() {
            let candidate_index = hashable_indices[start + offset];
            hash_differs[candidate_index] =
                disk_oid.as_str() != hash_candidates[candidate_index].0.as_str();
        }
    }
    for ((_, path, _), differs) in hash_candidates.iter().zip(hash_differs) {
        push_flip_dir(path, differs, &mut flip_dirs, &mut flip_dir_set);
    }
    Ok(flip_dirs)
}

/// Directory-replacement conflict probe before the rewind write-back
/// (2026-12-31 review P1): the shadow index holds the restore target tree at
/// this point (after read-tree plus sensitive-entry cleanup), and the tracked
/// listing is streamed record by record to decide whether any tracked entry
/// lands on an ancestor path of a rescue candidate — or exactly equals the
/// candidate path (which cleanup should have removed; defensive fallback).
/// Such entries make `checkout-index -f -a` replace the directory containing
/// the candidate with a regular file/symlink: Git physically removes the
/// directory tree first (same verified behavior on POSIX and Windows), so
/// the keep-worthy originals die before the post-write-back keep judgment
/// runs; afterwards the rule-based check-ignore can still report ignored for
/// the now-missing subpaths, dropping the only copy while reporting success.
///
/// 2027-01-01 review P1: the caller must pass the FULL candidate set from
/// [`collect_rescue_candidates`], before the staging filter. A candidate the
/// rule engine judges ignored with no possible ignore flip is never staged,
/// yet the directory-replacement destruction is identical for it — probing
/// only the staged subset let such a conflict through and the write-back
/// destroyed the only data.
///
/// Returns `Ok(true)` on a hit; a listing failure returns `Err`, and the
/// caller aborts the whole rewind before write-back (fail-closed). One
/// record at a time stays in memory and the conflict set is the candidates'
/// few ancestors; errors carry no path (the candidates hold sensitive
/// relative paths, same disclosure contract as the module's other errors).
fn find_tracked_conflict_with_rescue_candidates(
    repo: &Path,
    execution_root: &Path,
    candidates: &[StagedSecret],
) -> Result<bool> {
    if candidates.is_empty() {
        return Ok(false);
    }
    // 2027-01-01 review P1, scenario 1: the candidate ancestors come from the
    // work-tree walk (the on-disk spelling) while the tracked listing carries
    // the INDEX spelling. On a case-insensitive execution root both spellings
    // resolve to the same on-disk name, so exact byte lookups miss the
    // conflict (`item` tracked vs directory `Item/` — the write-back deletes
    // the directory and the ignored note inside). Compare through the work
    // tree's own case semantics instead.
    let fold = fs_is_case_insensitive(execution_root);
    let mut conflict_paths: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
    for entry in candidates {
        let mut ancestor = entry.relative.parent();
        while let Some(dir) = ancestor {
            if dir.as_os_str().is_empty() {
                break;
            }
            conflict_paths.insert(work_tree_path_key(dir, fold));
            ancestor = dir.parent();
        }
        conflict_paths.insert(work_tree_path_key(&entry.relative, fold));
    }
    let spill = CheckpointSpill::create(repo)?;
    let output = git_listing_spilled(repo, execution_root, &["ls-files", "-z"], &spill)?;
    if !output.status.success() {
        bail!(
            "git ls-files 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let file = fs::File::open(spill.path()).context("open checkpoint tracked listing spill")?;
    let mut conflict = false;
    for_each_listing_record(std::io::BufReader::new(file), |record| {
        let key = work_tree_path_key(&platform::path_from_bytes(record), fold);
        if conflict_paths.contains(&key) {
            conflict = true;
        }
        Ok(())
    })?;
    Ok(conflict)
}

/// Ignored-descendant replacement conflict probe (2027-01-01 review P1,
/// second form of the write-back destruction): the rescue-candidate probe
/// ([`find_tracked_conflict_with_rescue_candidates`]) only knows sensitive
/// files. An ignored non-secret file — a `*.local.md` note under a
/// `*.local.md` rule — inside a directory that the snapshot tracks as a
/// regular file is invisible to that layer: the snapshot never tracked it
/// (excluded as ignored), the pre-restore undo snapshot excludes it for the
/// same reason, and `clean -fd` would keep it. Yet `checkout-index -f -a`
/// replacing the directory with the tracked file physically deletes it —
/// verified with an isolated Git fixture (the note is judged ignored and is
/// listed by `ls-files --others`, and the exact checkout operation removes
/// it, nested copies included) — so the only copy dies without clean or the
/// keep judgment ever seeing it. The restore contract (module docs) promises
/// that turn-new ignored files survive a rewind, so this probe refuses the
/// rewind before any write when a replacement site holds ignored
/// descendants.
///
/// Replacement sites: tracked paths whose on-disk form is a directory.
/// `git ls-files -m -z` (against the just-read target tree in the shadow
/// index) lists every path whose worktree stat differs from the index —
/// including the directory-at-tracked-path typechange — so the site set is
/// the listed records that lstat as a directory (usually empty, which skips
/// the second listing entirely; only changed paths are lstat'ed, never the
/// whole tree). A tree cannot hold a blob and a subpath at one path, so any
/// tracked entry written through such a path replaces the directory
/// wholesale. Symlinks are never followed (`symlink_metadata`), so a
/// linked directory is not mistaken for a site.
///
/// Replacement victims (2027-01-01 review P1, scenario 2 — the opposite
/// direction): the same modified listing, but the conflict sits on an
/// ANCESTOR component of the tracked path. When that component is occupied
/// on disk by a non-directory — rules like `/sub` plus `!/sub/` keep a plain
/// file `sub` ignored while the snapshot tracks `sub/readme.txt` — the
/// write-back must rebuild the directory and removes the occupying file
/// first (verified with a real Git fixture: modified listing
/// `sub/readme.txt`, ignored listing `sub`, checkout replaced the file with
/// the directory). The old probe skipped the record on `NotADirectory` and
/// never inspected the ancestors, so the ignored occupant died although
/// clean would have kept it; the victim set is therefore every ancestor
/// component that lstats as a non-directory, shallow-to-deep, and an ignored
/// listing record EQUAL to a victim conflicts just as an ignored descendant
/// of a site does. A plain file occupying a component that is not ignored
/// does not conflict: it is either tracked in a later snapshot (recoverable
/// from there, the blessed replacement in
/// restore_survives_rule_directory_occupied_by_a_plain_file) or untracked
/// non-ignored territory clean -fd would delete anyway.
///
/// Ignored matching: `git ls-files --others --ignored
/// --exclude-standard -z` is the same rule engine `clean -fd` (no `-x`)
/// uses to keep ignored files, evaluated at the pre-write-back rule state
/// (the workspace's own rules; a flip analysis of the snapshot's rules is
/// handled by the clean-surviving admission in `restore_checkpoint`, not by
/// refusal here). A listed record whose ancestor chain contains a site — or
/// which is itself a victim — would be physically destroyed by the
/// write-back while clean would have kept it — the exact contract breach.
/// The listing streams one record at a time (memory bounded), ancestor
/// chains are walked with plain parent steps and membership lookups — the
/// same shape as the rescue-candidate probe — and the site/victim sets are
/// a few paths in any realistic workspace. Both sets and the listing
/// records are compared through [`work_tree_path_key`]: the modified
/// listing carries the index spelling while the ignored listing carries the
/// work-tree spelling, and on a case-insensitive root only folded comparison
/// matches them (2027-01-01 review P1, scenario 1).
///
/// Any failure is fail-closed before write-back (the caller aborts the
/// whole rewind, the workspace is untouched); errors carry no paths.
fn find_ignored_descendant_replacement_conflict(
    repo: &Path,
    execution_root: &Path,
) -> Result<bool> {
    let fold = fs_is_case_insensitive(execution_root);
    let spill = CheckpointSpill::create(repo)?;
    let output = git_listing_spilled(repo, execution_root, &["ls-files", "-m", "-z"], &spill)?;
    if !output.status.success() {
        bail!(
            "git ls-files -m 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let file = fs::File::open(spill.path()).context("open checkpoint modified listing spill")?;
    let mut replacement_sites: std::collections::HashSet<Vec<u8>> =
        std::collections::HashSet::new();
    let mut replacement_victims: std::collections::HashSet<Vec<u8>> =
        std::collections::HashSet::new();
    for_each_listing_record(std::io::BufReader::new(file), |record| {
        if record.is_empty() {
            return Ok(());
        }
        let relative = platform::path_from_bytes(record);
        // Ancestor components shallow-to-deep: the first non-directory is the
        // victim (nothing beneath it can exist), a missing component means
        // checkout creates it (nothing to destroy), and NotADirectory means a
        // SHALLOWER component already owns the victim slot (walked in this
        // order). Other lstat failures fail closed — clean has not run yet,
        // so aborting the rewind loses no file.
        let components: Vec<_> = relative.components().collect();
        let mut occupied = PathBuf::new();
        for component in components.iter().take(components.len().saturating_sub(1)) {
            occupied.push(component.as_os_str());
            let metadata = match fs::symlink_metadata(execution_root.join(&occupied)) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => break,
                Err(error) => return Err(error).context("读取跟踪路径祖先元数据失败"),
            };
            if !metadata.is_dir() {
                replacement_victims.insert(work_tree_path_key(&occupied, fold));
                break;
            }
        }
        // The tracked path itself: a directory on disk is a replacement site
        // (a vanished path or a content rewrite is neither site nor victim;
        // NotADirectory is already attributed to an ancestor above). Same
        // discipline as the rescue-candidate enumeration for the failure
        // kinds.
        let metadata = match fs::symlink_metadata(execution_root.join(&relative)) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => return Ok(()),
            Err(error) => return Err(error).context("读取跟踪路径元数据失败"),
        };
        if metadata.is_dir() {
            replacement_sites.insert(work_tree_path_key(&relative, fold));
        }
        Ok(())
    })?;
    if replacement_sites.is_empty() && replacement_victims.is_empty() {
        return Ok(false);
    }
    let spill = CheckpointSpill::create(repo)?;
    let output = git_listing_spilled(
        repo,
        execution_root,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ],
        &spill,
    )?;
    if !output.status.success() {
        bail!(
            "git ls-files --ignored 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let file = fs::File::open(spill.path()).context("open checkpoint ignored listing spill")?;
    let mut conflict = false;
    for_each_listing_record(std::io::BufReader::new(file), |record| {
        let relative = platform::path_from_bytes(record);
        // The record itself may be the victim: an ignored plain file
        // occupying a tracked path component dies with the write-back even
        // though it has no ancestors.
        if replacement_victims.contains(&work_tree_path_key(&relative, fold)) {
            conflict = true;
            return Ok(());
        }
        let mut ancestor = relative.parent();
        while let Some(dir) = ancestor {
            if dir.as_os_str().is_empty() {
                break;
            }
            if replacement_sites.contains(&work_tree_path_key(dir, fold)) {
                conflict = true;
                break;
            }
            ancestor = dir.parent();
        }
        Ok(())
    })?;
    Ok(conflict)
}

/// 候选路径是否落在会翻转 ignore 状态的目录链上（[`snapshot_ignore_flip_dirs`]
/// 结果的命中判定）：目录前缀按 ASCII 折叠大小写比较，根目录差异（空串）
/// 命中一切。非 UTF-8 路径无法做精确字符串前缀比对，保守返回 true（多暂存
/// 一份，写回后若仍 ignored 由 partition 立即丢弃冗余明文副本）。
fn ignore_flip_possible(path: &Path, flip_dirs: &[String]) -> bool {
    let Some(text) = path.to_str() else {
        return true;
    };
    let path = text.to_ascii_lowercase();
    flip_dirs
        .iter()
        .any(|dir| dir.is_empty() || path.starts_with(&format!("{}/", dir.to_ascii_lowercase())))
}

/// The path comparison key for the replacement-conflict probes. The two
/// listings can spell the same on-disk directory differently: `ls-files -m`
/// (reading the index) yields the index spelling, while `ls-files --others
/// --ignored` (walking the work tree) yields the on-disk spelling — on a
/// case-insensitive execution root the two resolve to the same name, and a
/// byte-exact lookup misses the conflict (`item` tracked entry vs on-disk
/// directory `Item/`, whose ignored files the write-back would delete along
/// with the directory — 2027-01-01 review P1, scenario 1). When the
/// execution root is case-insensitive, compare with ASCII case folding (the
/// minimal conservative subset of the common Unix/Windows semantics); when
/// it is case-sensitive, keep exact byte comparison — on a case-sensitive
/// root, folding would merge two genuinely distinct spellings into one key
/// and wrongly reject a legitimate rewind. Non-ASCII bytes take part as-is:
/// the host's non-ASCII case folding is locale-dependent, and ASCII folding
/// neither covers it nor can safely extrapolate it; missing a conflict that
/// differs only in a non-ASCII case variant is a recorded residual risk
/// (same-name non-ASCII variants within one directory are rare in real
/// workspaces). A false rejection loses no files, and a miss is on par with
/// the old behavior.
fn work_tree_path_key(path: &Path, fold: bool) -> Vec<u8> {
    let bytes = platform::pathspec_bytes(path);
    if fold {
        bytes
            .into_iter()
            .map(|byte| byte.to_ascii_lowercase())
            .collect()
    } else {
        bytes
    }
}

/// 写回后、clean 前的最终保留判断：对每个已暂存候选询问 clean 的同一套
/// 规则引擎（`check-ignore`，clean 起步时的同一工作区状态）——非 ignored
/// 的必被 clean 物理删除，进入放回清单；仍 ignored 的不被 clean 波及，
/// 其明文副本就地丢弃（原件持续存活，不制造多余副本）。check-ignore 自身
/// 失败（含 `checkout-index` 把祖先目录替换成符号链接导致 exit 128）按
/// 「会被清理、需要保留」的保守方向处理：全部暂存项进入待保留集（不删任何
/// 明文副本），随后由 `reinstate_rescued_secret_files` 的祖先非符号链接 +
/// 根包含校验把关——祖先若真是符号链接则拒绝写入、保留副本并如实报错，
/// 绝不写穿到工作区外。
///
/// 本步没有可失败分支：改写后的失败面保持在既有「如实报告已完成阶段」的
/// 清理/放回路径内，不会制造「报错但回退已发生」的新状态。
///
/// 2026-12-31 review P1 (the final judgment must verify the original is
/// alive): check-ignore is a pure rule decision and never asks whether the
/// path still exists. The "still ignored → clean does not touch it → copy is
/// redundant" reasoning silently assumes the original still sits at the old
/// path; once checkout-index has already replaced the candidate's directory
/// (residual replacement paths outside the probe net) the rule describes a
/// subpath that no longer exists, and dropping the copy then destroys the
/// only remaining data while reporting success. A candidate judged ignored
/// must therefore have its original re-verified via lstat as still a regular
/// file before the copy is dropped; candidates whose original is missing or
/// no longer a regular file enter the reinstate list, where the reinstate
/// side's ancestor check honestly reports "reinstate failed, copy kept".
fn partition_staged_secrets(
    repo: &Path,
    execution_root: &Path,
    staged: &[StagedSecret],
    keep_dir: &Path,
) -> Vec<StagedSecret> {
    let ignored_set = match batch_check_ignored(repo, execution_root, staged) {
        Ok(set) => set,
        Err(error) => {
            log::warn!(
                "写回后 check-ignore 判定失败，全部暂存副本按待保留处理（交由放回防穿链校验）: {error:#}"
            );
            return staged.to_vec();
        }
    };
    staged
        .iter()
        .filter(|entry| {
            let ignored = ignored_set.contains(entry.relative.as_path());
            if !ignored {
                return true;
            }
            // clean does not touch ignored files, so the plaintext copy's
            // mission ends the moment the original is confirmed alive — drop
            // it immediately; plaintext enters the ledger only when necessary
            // (best effort; leftovers are cleaned up uniformly by the
            // keep_dir epilogue). When the original is missing or no longer a
            // regular file, the copy is the only data: keep it in the
            // reinstate list.
            let original_alive = fs::symlink_metadata(execution_root.join(&entry.relative))
                .map(|meta| meta.is_file())
                .unwrap_or(false);
            if original_alive {
                let _ = fs::remove_file(keep_dir.join(&entry.relative));
            }
            !original_alive
        })
        .cloned()
        .collect()
}

/// 2027-01-01 review P1, scenario 3 (the ignore-rule flip): checkout-index
/// restores the snapshot's `.gitignore`, so a file that is ignored under the
/// LOCAL rules when the restore starts may become cleanable under the
/// restored rules, and the post-write-back clean -fd would delete it although
/// the module contract promises that files excluded from the snapshots
/// survive a rewind (reproduced with a real Git fixture: snapshot rules
/// `build/`, local rules `build/` + `*.local.md`, checkout restores the old
/// rules, clean deletes notes.local.md). The sensitive layer stages its own
/// candidates, but ordinary ignored files have no staging layer and a copied
/// staging of arbitrary local documents would scale horribly
/// (node_modules-class trees), so the surviving set is instead enumerated
/// BEFORE the write-back — the listing runs with `--exclude-standard`, the
/// same rule engine clean uses, at the pre-write-back rule state — and
/// re-admitted to the shadow repo's `info/exclude` for the span of the clean
/// (see [`admit_clean_kept_patterns`]): clean's own engine then judges them
/// ignored and keeps them, whatever the restored rules say. The set is a
/// superset of the actual flip (a file that stays ignored after the write
/// back is protected harmlessly), which avoids materializing snapshot rule
/// content just to evaluate it. The listing and the pattern file are
/// streamed one record at a time; any failure before the write-back aborts
/// the rewind with the workspace untouched (fail-closed). Returns `None`
/// when nothing is ignored, so a clean workspace never pays the exclude
/// rewrite. Non-UTF-8 path bytes round-trip raw on Unix; on Windows the
/// listing's lossy spelling is accepted as the documented limitation of the
/// platform path carrier (the same posture as `batch_check_ignored`).
fn write_clean_kept_patterns_spill(
    repo: &Path,
    execution_root: &Path,
) -> Result<Option<CheckpointSpill>> {
    let listing = CheckpointSpill::create(repo)?;
    let output = git_listing_spilled(
        repo,
        execution_root,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ],
        &listing,
    )?;
    if !output.status.success() {
        bail!(
            "git ls-files --ignored 失败: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let file = fs::File::open(listing.path()).context("open checkpoint ignored listing spill")?;
    let patterns = CheckpointSpill::create(repo)?;
    let mut writer = std::io::BufWriter::new(
        fs::OpenOptions::new()
            .write(true)
            .open(patterns.path())
            .context("open checkpoint keep-pattern spill")?,
    );
    let mut any = false;
    for_each_listing_record(std::io::BufReader::new(file), |record| {
        if record.is_empty() {
            return Ok(());
        }
        let Some(line) = escaped_anchored_keep_pattern(record) else {
            return Ok(());
        };
        // io::Write in scope via the BufWriter call below; the module has no
        // blanket io import, so qualify explicitly.
        {
            use std::io::Write as _;
            writer
                .write_all(&line)
                .context("write keep-pattern spill")?;
            writer
                .write_all(b"\n")
                .context("write keep-pattern spill")?;
        }
        any = true;
        Ok(())
    })?;
    {
        use std::io::Write as _;
        writer.flush().context("flush keep-pattern spill")?;
    }
    if !any {
        // The patterns spill is dropped here and its file removed: an empty
        // protection set must not rewrite the exclude file at all.
        return Ok(None);
    }
    Ok(Some(patterns))
}

/// One anchored gitignore pattern (from the restore probe's `ls-files
/// --others --ignored --exclude-standard` listing, NUL-delimited raw bytes)
/// that matches exactly the listed path: the leading slash anchors at the
/// work-tree root (without it the pattern would match the basename in every
/// directory), gitignore metacharacters are backslash-escaped (`\` `*` `?`
/// `[`), and trailing spaces — which gitignore strips — are escaped too. A
/// trailing slash is stripped first (`ls-files` lists files; a directory
/// form would silently change the pattern's meaning). Returns `None` for a
/// record that is empty or only slashes, which the caller skips. Case
/// matching follows the shadow repo's `core.ignorecase` (set from the
/// execution root's semantics in `ensure_repo`), so a folded host matches
/// folded spellings exactly like the rest of the rule engine.
fn escaped_anchored_keep_pattern(record: &[u8]) -> Option<Vec<u8>> {
    let mut end = record.len();
    while end > 0 && record[end - 1] == b'/' {
        end -= 1;
    }
    let path = &record[..end];
    if path.is_empty() {
        return None;
    }
    let trailing_spaces = path.iter().rev().take_while(|&&byte| byte == b' ').count();
    let body_end = path.len() - trailing_spaces;
    let mut pattern = Vec::with_capacity(path.len() + 2 + trailing_spaces);
    pattern.push(b'/');
    for (index, &byte) in path.iter().enumerate() {
        if matches!(byte, b'\\' | b'*' | b'?' | b'[') || (index >= body_end && byte == b' ') {
            pattern.push(b'\\');
        }
        pattern.push(byte);
    }
    Some(pattern)
}

/// Admit the enumerated surviving set to the shadow repo's `info/exclude`:
/// append the anchored patterns behind the existing content and return the
/// previous bytes as the backup for [`restore_info_exclude`]. Runs strictly
/// between the write-back and the clean — after checkout restored the
/// snapshot's rule files, before clean evaluates them — so clean's own rule
/// engine (standard excludes include `info/exclude`) keeps every enumerated
/// file regardless of the flip direction. The write is atomic and private;
/// a crash between admission and [`restore_info_exclude`] leaves the
/// injected patterns behind until the next `ensure_repo` rewrites the file
/// canonically (the next snapshot or restore self-heals; snapshots and
/// restores serialize on the workspace lock, so no concurrent reader sees a
/// half-written file).
fn admit_clean_kept_patterns(repo: &Path, patterns_path: &Path) -> Result<Vec<u8>> {
    let exclude = repo.join("info").join("exclude");
    let backup = match fs::read(&exclude) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error).context("读取影子排除文件失败"),
    };
    let mut payload = backup.clone();
    if !payload.is_empty() && !payload.ends_with(b"\n") {
        payload.push(b'\n');
    }
    payload.extend(fs::read(patterns_path).context("读取清理保护模式暂存失败")?);
    if !payload.ends_with(b"\n") {
        payload.push(b'\n');
    }
    crate::platform::filesystem::atomic_write_private(&exclude, &payload)
        .context("写入影子排除文件失败")?;
    Ok(backup)
}

/// Restore the shadow repo's `info/exclude` to the bytes captured before
/// [`admit_clean_kept_patterns`]. Best-effort at both call sites (after a
/// clean success and inside the clean failure branch): a failure leaves the
/// injected patterns in place until the next `ensure_repo` rewrite, which is
/// the documented self-heal.
fn restore_info_exclude(repo: &Path, backup: &[u8]) -> Result<()> {
    let exclude = repo.join("info").join("exclude");
    crate::platform::filesystem::atomic_write_private(&exclude, backup)
        .context("写入影子排除文件失败")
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

/// 校验并（在父目录缺失时）逐组件创建工作区目标父目录，确保每个已存在/刚建
/// 的祖先组件都不是符号链接（`symlink_metadata`）且 canonical 父目录包含在
/// canonical `execution_root` 之内。返回解析后的真实父目录供调用方直接拼接
/// 文件名写盘，避免后续步骤再走未解析的祖先路径。
///
/// 仅用于工作区父目录：逐组件 `create_dir`（已存在不 chmod）而非对含链接的
/// 路径直接 `create_dir_all`；拒绝 `..`/根/盘符组件。所有错误消息均不嵌入
/// 路径或组件名（`relative` 可能是 `.env` 等敏感相对路径，不进错误链）。
fn ensure_safe_parent_under_root(canonical_root: &Path, relative: &Path) -> Result<PathBuf> {
    use std::path::Component;

    if relative.is_absolute() {
        bail!("目标相对路径不合法");
    }
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    let mut current = canonical_root.to_path_buf();
    for component in parent.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                current.push(part);
                let mut need_create = false;
                match fs::symlink_metadata(&current) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        bail!("目标父路径包含符号链接，拒绝越界写入");
                    }
                    Ok(meta) if !meta.is_dir() => {
                        bail!("目标父路径被非目录占用，拒绝写入");
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        need_create = true;
                    }
                    Err(error) => return Err(error).context("检查目标父目录失败"),
                }
                if need_create {
                    if let Err(error) = fs::create_dir(&current) {
                        if error.kind() != std::io::ErrorKind::AlreadyExists {
                            return Err(error).context("创建目标父目录失败");
                        }
                    }
                }
                // 创建后复核一次，消除 create 与被植入链接之间的窗口。
                let meta = fs::symlink_metadata(&current).context("复核目标父目录失败")?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    bail!("目标父路径不是安全的普通目录");
                }
            }
            _ => bail!("目标相对路径包含非法组件"),
        }
    }
    let canonical_parent = fs::canonicalize(&current).context("解析目标父目录真实路径失败")?;
    if !canonical_parent.starts_with(canonical_root) {
        bail!("目标父目录不在执行根内，拒绝写入");
    }
    Ok(canonical_parent)
}

/// clean 收尾后，把暂存的敏感文件原样放回执行根。放回前先用
/// [`ensure_safe_parent_under_root`] 校验并重建非符号链接祖先链、核对根包含；
/// 拒绝叶符号链接与非普通文件；内容与目标已相同时跳过重写；否则经
/// `copy_file_atomically`（`O_EXCL` 临时文件 + 句柄模式还原 + 原子改名）落位。
fn reinstate_rescued_secret_files(
    execution_root: &Path,
    keep_dir: &Path,
    preserved: &[StagedSecret],
) -> Result<()> {
    let canonical_root = fs::canonicalize(execution_root).context("解析执行根真实路径失败")?;
    for entry in preserved {
        let canonical_parent = ensure_safe_parent_under_root(&canonical_root, &entry.relative)
            .context("重建目标目录失败")?;
        let Some(file_name) = entry.relative.file_name() else {
            bail!("放回目标路径不合法");
        };
        let destination = canonical_parent.join(file_name);
        let copy = keep_dir.join(&entry.relative);
        match destination.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                bail!("放回目标位置被符号链接占用，拒绝穿链写入");
            }
            Ok(meta) if !meta.file_type().is_file() => {
                bail!("放回目标位置被非普通文件占用，拒绝写入");
            }
            Ok(_) if files_equal(&copy, &destination).unwrap_or(false) => {
                // clean 失败分支中原件未被删且内容相同：无需重写（Windows
                // 只读/被占用原文件也不会因无谓改名失败）。
                continue;
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("读取放回目标元数据失败"),
        }
        copy_file_atomically(
            &copy,
            &destination,
            platform::restore_file_mode(entry.original_mode),
        )
        .context("放回被保留的敏感文件失败")?;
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
    // Every prune that rewrites the index is a writer: create/restore hold the
    // metadata lock on all platforms, so this path must take it on all
    // platforms too whenever a match was seen, or a concurrent create landing
    // between the load above and the save below would be lost. On Windows the
    // lock additionally serializes the quarantine rename in the reload below
    // (a rename fails while another handle holds the file); on Unix the rename
    // alone would not need it, but the lost-update window does. The reload
    // taken under the lock is the copy that gets saved.
    let _lock = if index.entries.iter().any(&matches) {
        let lock = platform::lock_metadata(ledger_root, platform::METADATA_LOCK_WAIT)?;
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

    /// 2027-01-01 review P1 (clean-surviving admission): the anchored keep
    /// pattern must match EXACTLY the listed path — anchoring, metacharacter
    /// escaping (a wildcard in a name would otherwise over-protect unrelated
    /// paths), trailing-space escaping (gitignore strips them) and the
    /// directory-form slash strip are all load-bearing; a plain
    /// concatenation would make clean keep files it must remove.
    #[test]
    fn escaped_anchored_keep_pattern_matches_exactly_the_listed_path() {
        assert_eq!(
            escaped_anchored_keep_pattern(b"notes.local.md").as_deref(),
            Some(b"/notes.local.md".as_slice()),
        );
        assert_eq!(
            escaped_anchored_keep_pattern(b"sub/dir/notes.local.md").as_deref(),
            Some(b"/sub/dir/notes.local.md".as_slice()),
        );
        // A wildcard in the name must not become a pattern wildcard: "/a*b"
        // would also match "aXb" (over-protection = clean would keep a file
        // it must remove). `?` is a single-char wildcard and `[` opens a
        // class, so both escape; a lone `]` outside a class is literal in
        // gitignore fnmatch and needs no escape.
        assert_eq!(
            escaped_anchored_keep_pattern(b"weird*name[1]?").as_deref(),
            Some(b"/weird\\*name\\[1]\\?".as_slice()),
        );
        // Trailing spaces are stripped by gitignore unless escaped.
        assert_eq!(
            escaped_anchored_keep_pattern(b"trailing  ").as_deref(),
            Some(b"/trailing\\ \\ ".as_slice()),
        );
        // A backslash in the name must not escape the anchor's semantics.
        assert_eq!(
            escaped_anchored_keep_pattern(b"back\\slash").as_deref(),
            Some(b"/back\\\\slash".as_slice()),
        );
        // A directory-form record is defensive (ls-files lists files): the
        // slash is stripped so the pattern stays an exact root-anchored path
        // (gitignore's trailing slash would change it into a directory
        // semantic); empty and slash-only records match nothing and are
        // skipped.
        assert_eq!(
            escaped_anchored_keep_pattern(b"dir/").as_deref(),
            Some(b"/dir".as_slice()),
        );
        assert_eq!(escaped_anchored_keep_pattern(b""), None);
        assert_eq!(escaped_anchored_keep_pattern(b"///"), None);
    }

    /// The probe comparison key: byte-exact on a case-sensitive root (folding
    /// there could merge two genuinely distinct spellings and refuse a
    /// legitimate rewind), ASCII-folded on a case-insensitive one (the index
    /// spelling and the work-tree spelling of the same on-disk name must
    /// produce the same key), and non-ASCII bytes pass through untouched in
    /// both modes.
    #[test]
    fn work_tree_path_key_folds_only_ascii_on_case_insensitive_roots() {
        let path = Path::new("Item/Notizen.md");
        let exact = work_tree_path_key(path, false);
        assert_eq!(exact, b"Item/Notizen.md".to_vec());
        let folded = work_tree_path_key(path, true);
        assert_eq!(folded, b"item/notizen.md".to_vec());
        assert_eq!(
            work_tree_path_key(Path::new("item/notizen.md"), true),
            folded,
            "cross-spelling lookups must collide under folding",
        );
        // Distinct spellings stay distinct on a case-sensitive root.
        assert_ne!(
            work_tree_path_key(Path::new("item"), false),
            work_tree_path_key(Path::new("Item"), false),
        );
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

    /// PR #940 round-6 review (P2): checkout-index -f -a is not atomic and the
    /// rewind command returns before any recovery point is recorded, so a
    /// first rewind that fails here has NO undo record to resolve — the
    /// failure guidance must not advertise the in-app Undo. Pin the bail copy
    /// to the working self-rescue (retry the operation; the rewrite is
    /// idempotent), the same contract as the truncate-failure guidance.
    #[test]
    fn failed_checkout_guidance_offers_retry_not_undo() {
        let source = include_str!("mod.rs");
        let branch = source
            .split("if let Err(checkout_error) = git_ok(&repo, &execution_root, &[\"checkout-index\", \"-f\", \"-a\"])")
            .nth(1)
            .expect("checkout-index failure branch must exist");
        let message = branch
            .split("bail!(")
            .nth(1)
            .and_then(|rest| rest.split('"').nth(1))
            .expect("the failure branch must bail with a literal message");
        assert!(
            !message.contains("撤销"),
            "the guidance must not offer the in-app Undo: no recovery point is recorded on this path"
        );
        assert!(
            message.contains("请直接重试"),
            "the guidance must point at the idempotent retry"
        );
        assert!(
            message.contains("工作区可能已部分写回"),
            "the partial-write disclosure must stay"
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

    /// 非 UTF-8 字节的 git-ignored `.pem`（P2-8a）：`ls-files --others` 列出它、
    /// 旧实现 `from_utf8` 失败在 ignore 过滤前 `bail!`，导致每次回退永久失败。
    /// 修复后 raw 字节经 `PathBuf` 进入 `batch_check_ignored` 判为 ignored 并跳过，
    /// 回退成功、跟踪文件恢复、被 ignored 的非 UTF-8 文件原样存活。
    #[test]
    #[cfg(unix)]
    fn ignored_non_utf8_pem_never_aborts_restore() {
        use std::os::unix::ffi::OsStrExt as _;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("nonutf8-ign-ledger");
        let exec = TestDir::new("nonutf8-ign-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "*.pem\n");
        let secret_name = PathBuf::from(std::ffi::OsStr::from_bytes(b"key\xffdir.pem"));
        if let Err(error) = std::fs::write(exec.path().join(&secret_name), b"TOKEN=before\n") {
            eprintln!(
                "[checkpoints] skipping ignored_non_utf8_pem coverage: filesystem rejected non-UTF-8 name ({error})"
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

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect("git-ignored 非 UTF-8 .pem 不得中止恢复");
        assert!(outcome.preserved_secrets.is_empty());
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            fs::read(exec.path().join(&secret_name)).unwrap(),
            b"TOKEN=after\n"
        );
    }

    /// 非 ignored 的非 UTF-8 敏感文件：`PathBuf` 原始字节寻址使其正常进入暂存，
    /// `clean -fd` 后原样放回（不再中止回退，也不因 lossy 路径找不到而漏暂存被
    /// clean 删除）。替换旧「非 UTF-8 一律 bail」行为。
    #[test]
    #[cfg(unix)]
    fn non_ignored_non_utf8_secret_is_rescued_without_abort() {
        use std::os::unix::ffi::OsStrExt as _;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("nonutf8-rescue-ledger");
        let exec = TestDir::new("nonutf8-rescue-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "!*.pem\n");
        let secret_name = PathBuf::from(std::ffi::OsStr::from_bytes(b"na\xffve.pem"));
        if let Err(error) = std::fs::write(exec.path().join(&secret_name), b"TOKEN=before\n") {
            eprintln!(
                "[checkpoints] skipping non_utf8 rescue coverage: filesystem rejected non-UTF-8 name ({error})"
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
        fs::write(exec.path().join(&secret_name), b"TOKEN=after\n").unwrap();

        restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect("非 ignored 非 UTF-8 敏感文件应可经 PathBuf 暂存放回");
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            fs::read(exec.path().join(&secret_name)).unwrap(),
            b"TOKEN=after\n"
        );
    }

    #[test]
    fn raw_path_byte_helpers_roundtrip_non_utf8() {
        #[cfg(unix)]
        {
            let raw = b"dir\xff/.env";
            let path = platform::path_from_bytes(raw);
            assert_eq!(platform::pathspec_bytes(&path), raw);
        }
    }

    /// P1-2 端到端（真实 git）：快照里 `sub` 是指向工作区外 `outside` 的符号链接；
    /// 恢复前工作区把 `sub` 换成真实目录并放入敏感 `.env`（暂存进 keep_dir）。
    /// 2026-12-31 评审 P1 后契约升级：写回前的目录替换冲突探测在 `checkout-index`
    /// **之前**中止整个回退（跟踪条目 `sub` 占住候选祖先路径，写回必然把目录
    /// 替换回符号链接）——工作区未动、外部金丝雀不可能被波及、原件全部存活
    /// （无需救援副本，暂存目录按冗余清理）。放回侧祖先非符号链接校验仍是
    /// 探测网外的防御纵深（源码契约钉 + reconcile 侧钉保留覆盖）。
    #[test]
    #[cfg(unix)]
    fn restore_refuses_ancestor_symlink_escape_and_keeps_outside_untouched() {
        use std::os::unix::fs::symlink;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("p12-ledger");
        let exec = TestDir::new("p12-exec");
        let outside = TestDir::new("p12-outside");
        outside.write(".env", "OUTSIDE_CANARY\n");
        exec.write(".gitignore", "!.env\n");
        exec.write("ok.txt", "v1\n");
        symlink(outside.path(), exec.path().join("sub")).unwrap();
        let target = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        fs::remove_file(exec.path().join("sub")).unwrap();
        fs::create_dir_all(exec.path().join("sub")).unwrap();
        fs::write(exec.path().join("sub/.env"), b"WORKSPACE_SECRET\n").unwrap();
        exec.write("ok.txt", "v2\n");

        let error = restore_checkpoint(ledger.path(), exec.path(), &target.id)
            .expect_err("祖先被快照跟踪条目占住时必须在写回前中止回退并如实报错");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("替换冲突") && rendered.contains("工作区未动"),
            "错误必须说明替换冲突与工作区未动: {rendered}"
        );
        assert!(
            !rendered.contains("sub/.env") && !rendered.contains("WORKSPACE_SECRET"),
            "错误消息不得泄露敏感路径或内容: {rendered}"
        );
        assert_eq!(
            fs::read_to_string(outside.path().join(".env")).unwrap(),
            "OUTSIDE_CANARY\n",
            "外部 .env 绝不能被工作区秘密覆盖"
        );
        assert_eq!(
            fs::read_dir(outside.path()).unwrap().count(),
            1,
            "外部目录不得新增任何文件"
        );
        // 中止发生在 checkout 之前：目录与其中的原件原样保留。
        assert_eq!(
            fs::read_to_string(exec.path().join("sub/.env"))
                .ok()
                .as_deref(),
            Some("WORKSPACE_SECRET\n"),
            "待保留原件必须在写回前中止下原样存活"
        );
        assert_eq!(
            exec.read("ok.txt").as_deref(),
            Some("v2\n"),
            "checkout 不得执行（快照内容不得写回）"
        );
        // 原件全部存活：暂存副本按冗余清理，preserved 区不产生救援副本
        // （该目录仅在放回失败滞留时才创建；缺失同样视为无副本）。
        let kept_root = checkpoints_dir(ledger.path()).join(RESTORE_KEEP_PRESERVED_DIR);
        let mut rescued = false;
        for entry in fs::read_dir(&kept_root)
            .map(|entries| entries.flatten().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            let candidate = entry.path().join("sub/.env");
            if fs::read(&candidate).ok().as_deref() == Some(b"WORKSPACE_SECRET\n".as_slice()) {
                rescued = true;
            }
        }
        assert!(!rescued, "原件存活时不得产生冗余明文救援副本");
    }

    /// P1-2 对账侧（reconcile_keep_dir）：祖先是指向外部目录的符号链接时，无论
    /// 外部叶文件原本不存在还是存在且内容不同，都拒绝写穿/打开，返回 false
    /// 交由调用方把 keep 目录送 preserved 区。
    #[test]
    #[cfg(unix)]
    fn reconcile_keep_dir_refuses_symlinked_ancestor() {
        use std::os::unix::fs::symlink;
        let exec = TestDir::new("recon-link-exec");
        let outside = TestDir::new("recon-link-outside");
        outside.write("existing.env", "OUTSIDE_EXISTING\n");
        symlink(outside.path(), exec.path().join("linkdir")).unwrap();

        let keep = TestDir::new("recon-link-keep");
        keep.write("linkdir/new.env", "NEW_SECRET\n");
        keep.write("linkdir/existing.env", "STAGED_SECRET\n");

        assert!(!reconcile_keep_dir(exec.path(), keep.path()));
        assert!(
            !outside.path().join("new.env").exists(),
            "外部目录不得经符号链接祖先被新建秘密文件"
        );
        assert_eq!(
            fs::read_to_string(outside.path().join("existing.env")).unwrap(),
            "OUTSIDE_EXISTING\n",
            "外部既有文件不得被改动或读取后触发副本删除"
        );
        assert!(keep.path().join("linkdir/new.env").is_file());
        assert!(keep.path().join("linkdir/existing.env").is_file());
    }

    #[test]
    #[cfg(unix)]
    fn safe_parent_helper_rejects_dotdot_and_symlink_components() {
        use std::os::unix::fs::symlink;
        let root = TestDir::new("safe-parent-root");
        let outside = TestDir::new("safe-parent-outside");
        let canonical_root = fs::canonicalize(root.path()).unwrap();

        assert!(
            ensure_safe_parent_under_root(&canonical_root, Path::new("../escape/.env")).is_err()
        );
        assert!(ensure_safe_parent_under_root(&canonical_root, Path::new("/abs/.env")).is_err());

        let ok_parent =
            ensure_safe_parent_under_root(&canonical_root, Path::new("sub/deep/.env")).unwrap();
        assert!(ok_parent.starts_with(&canonical_root));
        assert!(ok_parent.is_dir());

        symlink(outside.path(), root.path().join("sub/link")).unwrap();
        assert!(
            ensure_safe_parent_under_root(&canonical_root, Path::new("sub/link/child/.env"),)
                .is_err(),
            "遇到符号链接祖先立即拒绝，不继续向下创建目录"
        );
        assert!(!outside.path().join("child").exists());
    }

    /// P1-2 `batch_check_ignored` exit 128 单测（真实 git 验证过的 beyond-symlink
    /// 形态）+ 0/1 正常路径对照。
    #[test]
    #[cfg(unix)]
    fn batch_check_ignored_fails_closed_on_exit_128_and_handles_zero_and_one() {
        use std::os::unix::fs::symlink;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("batch128-ledger");
        let exec = TestDir::new("batch128-exec");
        let outside = TestDir::new("batch128-outside");
        exec.write("plain.txt", "hello\n");
        symlink(outside.path(), exec.path().join("linkdir")).unwrap();
        let repo = ensure_repo(ledger.path(), exec.path()).unwrap();

        let normal = batch_check_ignored(
            &repo,
            exec.path(),
            &[PathBuf::from(".env"), PathBuf::from("plain.txt")],
        )
        .expect("正常 0/1 判定应成功");
        assert!(normal.contains(Path::new(".env")), "info/exclude 忽略 .env");
        assert!(!normal.contains(Path::new("plain.txt")));

        let beyond = batch_check_ignored(&repo, exec.path(), &[PathBuf::from("linkdir/.env")]);
        assert!(
            beyond.is_err(),
            "git check-ignore 在符号链接之后的路径上 exit 128，必须返回 Err 而非空集"
        );
    }

    #[test]
    fn batch_check_ignored_handles_36000_ignored_pem_paths() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("batch36k-ledger");
        let exec = TestDir::new("batch36k-exec");
        exec.write(".gitignore", "*.pem\n");
        let repo = ensure_repo(ledger.path(), exec.path()).unwrap();
        let segment = "abcdefgh".repeat(14);
        let ignored: Vec<PathBuf> = (0..36_000)
            .map(|i| PathBuf::from(format!("secrets/{i:05}/{segment}key-{i:05}.pem")))
            .collect();
        let total_input_bytes: usize = ignored
            .iter()
            .map(|path| platform::pathspec_bytes(path).len() + 1)
            .sum();
        assert!(
            total_input_bytes > 5_000_000,
            "fixture must exceed 4 MiB capture limit"
        );
        let controls: Vec<PathBuf> = (0..32)
            .map(|i| PathBuf::from(format!("src/tracked-{i}.rs")))
            .collect();
        let mut all = ignored.clone();
        all.extend(controls.iter().cloned());

        let found = batch_check_ignored(&repo, exec.path(), &all)
            .expect("multi-megabyte check-ignore workload must not be killed at 4 MiB");
        assert_eq!(found.len(), ignored.len());
        for path in &ignored {
            assert!(found.contains(path.as_path()), "missing ignored candidate");
        }
        for path in &controls {
            assert!(!found.contains(path.as_path()));
        }
    }

    #[test]
    fn check_ignore_batches_respect_input_budget_and_single_entry_minimum() {
        let paths = vec![
            PathBuf::from("a".repeat(4)),
            PathBuf::from("b".repeat(5)),
            PathBuf::from("c".repeat(3)),
            PathBuf::from("d".repeat(20)),
            PathBuf::from("e".repeat(2)),
        ];
        let batches = check_ignore_batches(&paths, 10);
        assert_eq!(
            batches.iter().map(|batch| batch.len()).collect::<Vec<_>>(),
            vec![1, 2, 1, 1]
        );
        assert_eq!(batches.concat(), paths);
        for batch in &batches {
            let bytes: usize = batch
                .iter()
                .map(|path| platform::pathspec_bytes(path).len() + 1)
                .sum();
            assert!(
                bytes <= 10 || batch.len() == 1,
                "only an unavoidable single oversize entry may exceed the budget"
            );
        }

        let exact = vec![
            PathBuf::from("x".repeat(CHECK_IGNORE_INPUT_BATCH_BYTES - 1)),
            PathBuf::from("y"),
        ];
        let exact_batches = check_ignore_batches(&exact, CHECK_IGNORE_INPUT_BATCH_BYTES);
        assert_eq!(exact_batches.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn batch_check_ignored_fails_closed_when_a_later_batch_errors() {
        use std::os::unix::fs::symlink;
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("batch-later128-ledger");
        let exec = TestDir::new("batch-later128-exec");
        let outside = TestDir::new("batch-later128-outside");
        symlink(outside.path(), exec.path().join("linkdir")).unwrap();
        let repo = ensure_repo(ledger.path(), exec.path()).unwrap();

        let filler: Vec<PathBuf> = (0..12_000)
            .map(|i| PathBuf::from(format!("batchfill/{i:05}/{}.pem", "x".repeat(100))))
            .collect();
        let first = batch_check_ignored(&repo, exec.path(), &filler).unwrap();
        assert_eq!(
            first.len(),
            12_000,
            "first multi-hundred-kilobyte ignored batch must succeed before the failing batch"
        );

        let mut all = filler;
        all.push(PathBuf::from("linkdir/.env"));
        let result = batch_check_ignored(&repo, exec.path(), &all);
        assert!(
            result.is_err(),
            "a later batch exit 128 must fail the whole check-ignore result closed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reaper_refuses_symlinked_restore_keeps_root_without_touching_outside() {
        use std::os::unix::fs::symlink;

        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-root-link-ledger");
        let exec = TestDir::new("keep-root-link-exec");
        let outside = TestDir::new("keep-root-link-outside");
        let outside_keep = outside.path().join("outside-keep");
        fs::create_dir_all(&outside_keep).unwrap();
        fs::write(outside_keep.join("victim.env"), b"OUTSIDE_ROOT_SECRET\n").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        backdate_mtime(&outside_keep, old);
        let checkpoints = checkpoints_dir(ledger.path());
        fs::create_dir_all(&checkpoints).unwrap();
        let root_link = checkpoints.join(RESTORE_KEEP_DIR);
        symlink(outside.path(), &root_link).unwrap();

        reap_stale_checkpoint_spills(ledger.path(), exec.path());

        assert_eq!(
            fs::read(outside_keep.join("victim.env")).ok().as_deref(),
            Some(b"OUTSIDE_ROOT_SECRET\n".as_slice()),
            "reaper must never follow a symlinked restore-keeps root and delete external files"
        );
        assert!(!exec.path().join("victim.env").exists());
        assert!(
            fs::symlink_metadata(&root_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn reaper_skips_planted_source_symlinks_and_reconciles_legitimate_keep_dirs() {
        use std::os::unix::fs::symlink;

        if !git_available() {
            return;
        }
        let ledger = TestDir::new("keep-nested-link-ledger");
        let exec = TestDir::new("keep-nested-link-exec");
        let outside = TestDir::new("keep-nested-link-outside");
        outside.write("direct.env", "OUTSIDE_DIRECT\n");
        outside.write("nested/deep.pem", "OUTSIDE_NESTED\n");
        let old = SystemTime::now() - Duration::from_secs(3600);

        let keeps_root = checkpoints_dir(ledger.path()).join(RESTORE_KEEP_DIR);
        fs::create_dir_all(&keeps_root).unwrap();
        let linked_keep_target = outside.path().join("linked-keep");
        fs::create_dir_all(&linked_keep_target).unwrap();
        fs::write(
            linked_keep_target.join("linked-victim.env"),
            b"LINKED_KEEP\n",
        )
        .unwrap();
        backdate_mtime(&linked_keep_target, old);
        symlink(&linked_keep_target, keeps_root.join("keep-link")).unwrap();

        let keep = keeps_root.join("crash-undo");
        fs::create_dir_all(&keep).unwrap();
        symlink(outside.path(), keep.join("nested")).unwrap();
        symlink(outside.path().join("direct.env"), keep.join("leaf.env")).unwrap();

        let legit = keeps_root.join("legit-crash");
        fs::create_dir_all(legit.join("sub")).unwrap();
        fs::write(legit.join("sub/real.pem"), b"LEGIT_SECRET\n").unwrap();
        backdate_mtime(&legit, old);
        backdate_mtime(&keep, old);

        reap_stale_checkpoint_spills(ledger.path(), exec.path());

        assert_eq!(
            fs::read(outside.path().join("direct.env")).ok().as_deref(),
            Some(b"OUTSIDE_DIRECT\n".as_slice())
        );
        assert_eq!(
            fs::read(outside.path().join("nested/deep.pem"))
                .ok()
                .as_deref(),
            Some(b"OUTSIDE_NESTED\n".as_slice())
        );
        assert_eq!(
            fs::read(linked_keep_target.join("linked-victim.env"))
                .ok()
                .as_deref(),
            Some(b"LINKED_KEEP\n".as_slice())
        );
        assert!(!exec.path().join("nested/deep.pem").exists());
        assert!(!exec.path().join("leaf.env").exists());
        assert!(!exec.path().join("linked-victim.env").exists());
        assert_eq!(
            exec.read("sub/real.pem").as_deref(),
            Some("LEGIT_SECRET\n"),
            "legitimate in-root keep copies must still be reconciled"
        );
        assert!(
            !legit.exists(),
            "reconciled legitimate keep dir must be cleaned up"
        );
    }

    /// P1-3 预置旧规律临时名符号链接（`.env.pinvou-atomic-0`）与目标叶符号链接：
    /// `create_new(true)`（原子 `O_CREAT|O_EXCL`）保证预存在 symlink 处直接 `EEXIST`
    /// 失败；copy 函数改用不可预测名 + 独占创建绕开旧占位，且显式拒绝 symlink 叶目标。
    #[test]
    #[cfg(unix)]
    fn copy_file_atomically_never_writes_through_planted_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = TestDir::new("atomic-symlink-dir");
        let source = dir.path().join("source.bin");
        fs::write(&source, b"NEW_SECRET").unwrap();
        let outside_target = dir.path().join("outside-target.bin");
        fs::write(&outside_target, b"OUTSIDE_ORIGINAL").unwrap();

        let destination = dir.path().join(".env");
        for legacy in [".env.pinvou-atomic-0", ".env.pinvou-atomic-1"] {
            symlink(&outside_target, dir.path().join(legacy)).unwrap();
        }

        copy_file_atomically(&source, &destination, None).expect("unique O_EXCL temp write");
        assert_eq!(
            fs::read_to_string(&outside_target).unwrap(),
            "OUTSIDE_ORIGINAL"
        );
        assert!(destination.symlink_metadata().unwrap().is_file());
        assert_eq!(fs::read_to_string(&destination).unwrap(), "NEW_SECRET");
        // 预置的 legacy 链接文件原样保留（未截断、未被删除冒充本次产物）。
        assert!(
            dir.path()
                .join(".env.pinvou-atomic-0")
                .symlink_metadata()
                .is_ok()
        );

        // 直接钉底层 O_EXCL 打开：对普通/悬空 symlink 都必须失败且不触碰目标。
        let dangling = dir.path().join("dangling-temp");
        symlink(dir.path().join("nonexistent-target"), &dangling).unwrap();
        assert!(platform::create_exclusive_temp_file(&dangling).is_err());
        assert!(
            platform::create_exclusive_temp_file(&dir.path().join(".env.pinvou-atomic-0")).is_err()
        );

        // 叶目标是预存在 symlink 时拒绝写入，外部目标保持原样。
        let leaf_link = dir.path().join("leaf-link.env");
        symlink(&outside_target, &leaf_link).unwrap();
        assert!(copy_file_atomically(&source, &leaf_link, None).is_err());
        assert_eq!(
            fs::read_to_string(&outside_target).unwrap(),
            "OUTSIDE_ORIGINAL"
        );
        assert!(leaf_link.symlink_metadata().unwrap().is_symlink());
    }

    /// P1-3 并发写同一目标：8 线程 × 25 轮并发写不同完整 payload，全部必须成功
    /// 返回、最终文件恰为某一份完整 payload（无交叉截断/半文件），且目录内不留
    /// 任何 `.pinvou-atomic-` 临时残留。
    #[test]
    fn copy_file_atomically_concurrent_writers_produce_whole_payloads() {
        let dir = TestDir::new("atomic-concurrent");
        let destination = dir.path().join(".env");
        let mut expected = std::collections::HashSet::new();
        for t in 0..8u32 {
            for i in 0..25u32 {
                expected.insert(format!("writer={t};iter={i};body={}", "ab".repeat(2048)));
            }
        }
        std::thread::scope(|scope| {
            for t in 0..8u32 {
                let destination = &destination;
                let dir_path = dir.path();
                scope.spawn(move || {
                    for i in 0..25u32 {
                        let payload = format!("writer={t};iter={i};body={}", "ab".repeat(2048));
                        // 每次写入用独立源文件，避免源本身被并发覆盖。
                        let thread_source = dir_path.join(format!(".source-w{t}-{i}.tmp-source"));
                        fs::write(&thread_source, &payload).unwrap();
                        copy_file_atomically(&thread_source, destination, None).unwrap_or_else(
                            |error| panic!("concurrent atomic write failed: {error}"),
                        );
                        let _ = fs::remove_file(&thread_source);
                    }
                });
            }
        });

        let final_content = fs::read_to_string(&destination).unwrap();
        assert!(
            expected.contains(&final_content),
            "最终文件必须是某一份完整写入"
        );
        assert!(destination.symlink_metadata().unwrap().is_file());
        for entry in fs::read_dir(dir.path()).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains(".pinvou-atomic-"),
                "成功并发写不得残留临时文件: {name}"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn copy_file_atomically_applies_mode_before_rename() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = TestDir::new("atomic-mode");
        let source = dir.path().join("source.bin");
        fs::write(&source, b"MODE_TEST").unwrap();
        let destination = dir.path().join(".env");
        copy_file_atomically(&source, &destination, Some(0o640)).unwrap();
        let mode = fs::metadata(&destination).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    /// P2-8c 批次规划纯函数契约：上限生效、区间连续无缝覆盖、单条超大仍前进。
    #[test]
    fn plan_hash_batches_respects_caps_and_covers_all_paths() {
        assert!(plan_hash_batches(&[]).is_empty());
        assert_eq!(plan_hash_batches(&[usize::MAX]), vec![(0, 1)]);

        let lengths = vec![80usize; 500];
        let batches = plan_hash_batches(&lengths);
        assert!(
            batches.len() <= 6,
            "500 个常规长度路径应只需极少数批次: {batches:?}"
        );
        let mut cursor = 0;
        for (start, end) in &batches {
            assert_eq!(*start, cursor);
            assert!(*end > *start);
            assert!(*end - *start <= HASH_OBJECT_BATCH_MAX_PATHS);
            let bytes: usize = lengths[*start..*end].iter().map(|len| len + 4).sum();
            assert!(bytes <= HASH_OBJECT_BATCH_MAX_BYTES || end - start == 1);
            cursor = *end;
        }
        assert_eq!(cursor, lengths.len());
    }

    /// P2-8c 真实 git 单批对照：含空格、双引号、前导 `-` 目录与非 ASCII 目录的
    /// 绝对路径经 `--` argv 批量哈希，与逐文件 `hash-object` 完全一致。
    #[test]
    fn run_hash_objects_batch_matches_per_file_baseline_for_special_paths() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("hash-batch-ledger");
        let exec = TestDir::new("hash-batch-exec");
        let rel_paths = [
            "plain/.gitignore",
            "-dash/.gitignore",
            "space dir/.gitignore",
            "quote\"dir/.gitignore",
            "子目录/.gitignore",
        ];
        for (index, rel) in rel_paths.iter().enumerate() {
            exec.write(rel, &format!("# rule {index}\n*.log\n"));
        }
        let repo = ensure_repo(ledger.path(), exec.path()).unwrap();
        let abs_paths: Vec<String> = rel_paths
            .iter()
            .map(|rel| exec.path().join(rel).to_string_lossy().into_owned())
            .collect();
        let refs: Vec<&str> = abs_paths.iter().map(String::as_str).collect();
        let batch = run_hash_objects_batch(&repo, exec.path(), &refs).unwrap();
        assert_eq!(batch.len(), refs.len());
        for (index, path) in refs.iter().enumerate() {
            let single = git_ok(
                &repo,
                exec.path(),
                &["hash-object", "--no-filters", "--", path],
            )
            .unwrap();
            assert_eq!(
                batch[index],
                single.trim(),
                "batch oid must match per-file oid"
            );
        }
    }

    /// P2-8c 500 个跟踪 `.gitignore` 集成测试：只有实际内容变化的目录（含特殊
    /// 字符目录）出现在 `flip_dirs`，顺序无重复、无漏报/误报，且批次数远小于文件数。
    #[test]
    fn snapshot_ignore_flip_dirs_batches_500_files_and_matches_expected_dirs() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("flip500-ledger");
        let exec = TestDir::new("flip500-exec");
        let dir_name = |index: usize| -> String {
            match index % 50 {
                0 => format!("space dir-{index}"),
                10 => format!("quote\"dir-{index}"),
                20 => format!("子目录-{index}"),
                30 => format!("-lead-{index}"),
                _ => format!("pkg-{index:03}"),
            }
        };
        for index in 0..500 {
            exec.write(
                &format!("{}/.gitignore", dir_name(index)),
                &format!("# rule {index}\n*.log\n"),
            );
        }
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        let modified = [0usize, 10, 20, 30, 50, 7, 199, 321, 499];
        for index in modified {
            exec.write(
                &format!("{}/.gitignore", dir_name(index)),
                &format!("# CHANGED {index}\n!.env\n"),
            );
        }

        let repo = repo_dir(ledger.path());
        let started = std::time::Instant::now();
        let flip_dirs = snapshot_ignore_flip_dirs(&repo, exec.path()).unwrap();
        let elapsed = started.elapsed();
        eprintln!("[checkpoints] snapshot_ignore_flip_dirs 500 files took {elapsed:?}");

        let expected: std::collections::HashSet<String> =
            modified.iter().map(|index| dir_name(*index)).collect();
        let actual: std::collections::HashSet<String> = flip_dirs.iter().cloned().collect();
        assert_eq!(actual, expected, "批量哈希结果必须与预期翻转目录集合一致");
        assert_eq!(flip_dirs.len(), expected.len(), "flip_dirs 不得含重复目录");

        let lengths: Vec<usize> = (0..500)
            .map(|index| {
                exec.path()
                    .join(format!("{}/.gitignore", dir_name(index)))
                    .as_os_str()
                    .len()
            })
            .collect();
        let batches = plan_hash_batches(&lengths);
        assert!(
            batches.len() < 20,
            "500 文件只需少数几批 git 进程: {}",
            batches.len()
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

    /// 2026-12-31 评审 P1（分区终判必须核实原件存活）：`check-ignore` 是纯
    /// 规则判定，不管路径是否还存在。checkout-index 把候选所在目录替换成
    /// 普通文件后原件已不在，规则却仍说「ignored → clean 不波及 → 副本冗
    /// 余」——旧实现据此丢弃副本并报成功，唯一数据随之消失。修复后只有
    /// 原件经 lstat 复核仍存活时才丢弃副本；原件缺失的候选进入放回清单，
    /// 由放回侧的祖先校验如实报「放回失败、副本保留」。本钉红：原件不在
    /// （目录被替换的最小形）时被忽略的候选必须保留副本；对照项原件存活
    /// 时副本照旧丢弃。把「缺失也丢弃」改回去本钉红。
    #[test]
    fn partition_keeps_staged_copy_when_original_gone_despite_ignored() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("partition-gone-ledger");
        let exec = TestDir::new("partition-gone-exec");
        exec.write("seed.txt", "seed\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        let keep_dir = checkpoints_dir(ledger.path())
            .join(RESTORE_KEEP_DIR)
            .join("partition-probe");
        ensure_private_dir(&keep_dir).unwrap();
        let staged = vec![
            StagedSecret {
                relative: PathBuf::from("subdir/.env"),
                original_mode: 0o644,
            },
            StagedSecret {
                relative: PathBuf::from(".env"),
                original_mode: 0o644,
            },
        ];
        fs::create_dir_all(keep_dir.join("subdir")).unwrap();
        fs::write(keep_dir.join("subdir").join(".env"), "TOKEN=dir\n").unwrap();
        fs::write(keep_dir.join(".env"), "TOKEN=root\n").unwrap();
        // 原件：根 .env 存活；subdir/.env 已消失（checkout 目录替换后的形态）。
        // 影子仓库 info/exclude 的敏感模式让两条路径都判 ignored。
        exec.write(".env", "TOKEN=root-live\n");

        let preserved =
            partition_staged_secrets(&repo_dir(ledger.path()), exec.path(), &staged, &keep_dir);
        assert_eq!(
            preserved.len(),
            1,
            "原件缺失的候选不得按 ignored 丢弃: {preserved:?}"
        );
        assert_eq!(preserved[0].relative, PathBuf::from("subdir/.env"));
        assert!(
            keep_dir.join("subdir").join(".env").exists(),
            "原件缺失时暂存副本是唯一数据，必须保留"
        );
        assert!(
            !keep_dir.join(".env").exists(),
            "原件存活时冗余副本仍应就地丢弃"
        );
    }

    /// 2026-12-31 评审 P1（目录→普通文件替换冲突必须在写回前检出）：快照把
    /// `subdir` 跟踪成普通文件，回退时本地 `subdir/` 却是目录且内含待保留的
    /// 敏感文件。checkout-index 必须把目录替换成普通文件——Windows Git 会
    /// 物理删除目录树（评审用 Windows Git fixture 复现），原件先于保留判断
    /// 死亡；写回后忽略规则翻转，check-ignore 对已不存在的子路径仍说
    /// 「ignored」，旧实现丢副本报成功。修复后在 checkout 前检出该冲突并
    /// 中止整个回退：工作区未动、原件全部存活。本钉红：旧实现在 POSIX 上
    /// 走 checkout 失败分支（错误措辞不同且 ok.txt 已被写回快照内容），
    /// 在 Windows 上直接报成功且 .env 丢失。
    #[test]
    fn restore_aborts_when_snapshot_entry_replaces_rescue_directory() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("dir-replace-ledger");
        let exec = TestDir::new("dir-replace-exec");
        // turn 1：快照把 subdir 跟踪成普通文件。
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "build/\n");
        exec.write("subdir", "blob content\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        // turn 2（不建快照）：subdir 变目录且内含 .env；磁盘 .gitignore 的
        // `!.env` 否定规则让候选写回前判非 ignored（必然暂存）。
        fs::remove_file(exec.path().join("subdir")).unwrap();
        fs::create_dir_all(exec.path().join("subdir")).unwrap();
        exec.write("subdir/.env", "TOKEN=local\n");
        exec.write("ok.txt", "v2-local\n");
        exec.write(".gitignore", "build/\n!.env\n");

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect_err("目录替换冲突必须在写回前中止回退");
        let message = format!("{error:#}");
        assert!(
            message.contains("替换冲突") && message.contains("工作区未动"),
            "错误必须说明冲突与工作区未动: {message}"
        );
        // 中止在 checkout 之前：用户当前内容全部原样保留。
        assert_eq!(
            exec.read("subdir/.env").as_deref(),
            Some("TOKEN=local\n"),
            "待保留文件必须在写回前中止下存活"
        );
        assert_eq!(
            exec.read("ok.txt").as_deref(),
            Some("v2-local\n"),
            "checkout 不得执行（快照内容不得写回）"
        );
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some("build/\n!.env\n"),
            "快照的 .gitignore 不得写回"
        );
    }

    /// 2027-01-01 review P1 (the replacement-conflict probe must cover ALL
    /// keep candidates, not only the staged subset): candidate `item/.env` is
    /// judged ignored by the shadow repo's info/exclude default sensitive
    /// exclusions, and neither the snapshot nor the workspace has a
    /// `.gitignore` — the flip set is empty, so the candidate fails the
    /// "stage" condition and is skipped. The old probe looked only at the
    /// staged set and let the empty set straight through; checkout-index then
    /// wrote back the snapshot-tracked regular file `item`, physically
    /// deleting the directory `item/` (including `item/.env`; verified in
    /// practice on both POSIX and Windows Git) — the original died before any
    /// later keep decision. After the fix the probe runs the file/ancestor
    /// conflict check over ALL candidates before any filtering: a checkout
    /// conflict aborts the whole rollback with the workspace untouched and the
    /// original alive. This pin turns red if the probe is reverted to looking
    /// only at the staged set (or if ignored candidates are excluded from the
    /// probe again).
    #[test]
    fn restore_aborts_when_snapshot_entry_replaces_unstaged_rescue_directory() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("dir-replace-unstaged-ledger");
        let exec = TestDir::new("dir-replace-unstaged-exec");
        // turn 1: the snapshot tracks `item` as a regular file; no .gitignore
        // on either side.
        exec.write("ok.txt", "v1\n");
        exec.write("item", "blob content\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        // turn 2 (no snapshot taken): `item` becomes a directory holding only
        // default-excluded sensitive files. No .gitignore → the candidate is
        // judged ignored before write-back with an empty flip set → not
        // staged; the old probe looked only at the staged set and could not
        // see this conflict.
        fs::remove_file(exec.path().join("item")).unwrap();
        fs::create_dir_all(exec.path().join("item")).unwrap();
        exec.write("item/.env", "TOKEN=local\n");
        exec.write("ok.txt", "v2-local\n");

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect_err("the directory replacement conflict of an unstaged candidate must abort the rollback before write-back");
        let message = format!("{error:#}");
        assert!(
            message.contains("替换冲突") && message.contains("工作区未动"),
            "the error must state both the conflict and the untouched workspace: {message}"
        );
        // Aborts before checkout: all of the user's current content survives
        // as-is.
        assert_eq!(
            exec.read("item/.env").as_deref(),
            Some("TOKEN=local\n"),
            "the unstaged keep-worthy file must survive the pre-write-back abort"
        );
        assert_eq!(
            exec.read("ok.txt").as_deref(),
            Some("v2-local\n"),
            "checkout must not run (snapshot content must not be written back)"
        );
    }

    /// 2027-01-01 review P1 (the replacement conflict must also cover ignored
    /// NON-secret descendants): the snapshot tracks `item` as a regular file
    /// and the workspace rule is `*.local.md`. The note `item/notes.local.md`
    /// (plus a nested copy) is ignored — invisible to the rescue-candidate
    /// layer (not a sensitive pattern), never tracked by the snapshot nor by
    /// the pre-restore undo snapshot (both exclude ignored files), and
    /// `clean -fd` would keep it. Yet the write-back replacing the directory
    /// `item/` with the tracked file `item` physically deletes it: the Git
    /// fixture verified the note is judged ignored and listed by
    /// `ls-files --others`, and the exact `checkout-index` operation removes
    /// it, nested copies included. The old probe only knew the sensitive
    /// rescue candidates, found none here, and let the write-back destroy the
    /// only data. After the fix a replacement site holding ignored
    /// descendants refuses the rewind before any write: the workspace is
    /// untouched and the notes survive the refused rewind. This pin turns red
    /// if the probe again ignores non-secret ignored descendants (or if the
    /// refusal stops covering nested ignored directories).
    #[test]
    fn restore_aborts_when_snapshot_entry_replaces_ignored_note_directory() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("dir-replace-ignored-ledger");
        let exec = TestDir::new("dir-replace-ignored-exec");
        // turn 1: the snapshot tracks `item` as a regular file; `*.local.md`
        // is the workspace's ignore rule for local notes.
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "*.local.md\n");
        exec.write("item", "blob content\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        // turn 2 (no snapshot): `item` becomes a directory holding only
        // ignored local notes — one at the top level and one nested deeper.
        fs::remove_file(exec.path().join("item")).unwrap();
        fs::create_dir_all(exec.path().join("item").join("cache")).unwrap();
        exec.write("item/notes.local.md", "local notes\n");
        exec.write("item/cache/more.local.md", "deeper notes\n");
        exec.write("ok.txt", "v2-local\n");

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id).expect_err(
            "the replacement conflict of an ignored note must abort the rollback before write-back",
        );
        let message = format!("{error:#}");
        assert!(
            message.contains("替换冲突") && message.contains("工作区未动"),
            "the error must state both the conflict and the untouched workspace: {message}"
        );
        // Aborts before checkout: the refused rewind leaves every ignored
        // note in place and the user's current content untouched.
        assert_eq!(
            exec.read("item/notes.local.md").as_deref(),
            Some("local notes\n"),
            "the ignored local note must survive the refused rewind"
        );
        assert_eq!(
            exec.read("item/cache/more.local.md").as_deref(),
            Some("deeper notes\n"),
            "nested ignored notes must survive the refused rewind too"
        );
        assert_eq!(
            exec.read("ok.txt").as_deref(),
            Some("v2-local\n"),
            "checkout must not run (snapshot content must not be written back)"
        );
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some("*.local.md\n"),
            "the snapshot's rule file must not be written back either"
        );
    }

    /// Negative control for the ignored-descendant replacement probe: a
    /// replacement site holding only NON-ignored untracked files must not
    /// refuse the rewind. Those files die at the write-back, but that is the
    /// documented restore contract — `clean -fd` deletes them anyway, and the
    /// pre-restore undo snapshot keeps them recoverable. Over-refusing here
    /// would brick legitimate rewinds; this pin keeps the refusal scoped to
    /// files nothing else protects (ignored ones).
    #[test]
    fn restore_proceeds_when_replacement_directory_holds_only_cleanable_files() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("dir-replace-cleanable-ledger");
        let exec = TestDir::new("dir-replace-cleanable-exec");
        // turn 1: the snapshot tracks `item` as a regular file; no rules put
        // anything in the directory beyond clean's reach.
        exec.write("ok.txt", "v1\n");
        exec.write("item", "blob content\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        // turn 2 (no snapshot): `item` becomes a directory holding only an
        // ordinary untracked draft — clean -fd territory, nothing ignored.
        fs::remove_file(exec.path().join("item")).unwrap();
        fs::create_dir_all(exec.path().join("item")).unwrap();
        exec.write("item/draft.txt", "throwaway\n");

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id).expect(
            "a replacement directory without ignored descendants must not refuse the rewind",
        );
        assert!(!outcome.undo.id.is_empty(), "the undo point must exist");
        assert!(
            outcome.preserved_secrets.is_empty(),
            "no sensitive files are involved: {outcome:?}"
        );
        assert_eq!(
            exec.read("item").as_deref(),
            Some("blob content\n"),
            "the snapshot-tracked file must be written back through the replaced path"
        );
        assert_eq!(
            exec.read("ok.txt").as_deref(),
            Some("v1\n"),
            "the restored checkpoint content must come back"
        );
        assert!(
            !exec.path().join("item/draft.txt").exists(),
            "the ordinary draft is clean's documented territory and must be removed"
        );
    }

    /// 2027-01-01 review P1, scenario 3 (same-spelling guard): the snapshot
    /// tracks `item` as a regular file while the workspace holds a directory
    /// at the same path holding an ignored note. The write-back replaces the
    /// directory — and physically deletes the ignored note with it — although
    /// clean -fd (no -x) would have kept the note, so the whole rewind must
    /// be refused before any write (reviewed at
    /// [`find_ignored_descendant_replacement_conflict`]). This pins the
    /// same-spelling detection the round-36 fix shipped; the case-insensitive
    /// spelling variant and the opposite replacement direction below extend
    /// the same contract.
    #[test]
    fn restore_refuses_directory_replacement_holding_ignored_files() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("icase-guard-ledger");
        let exec = TestDir::new("icase-guard-exec");
        exec.write("item", "v1\n");
        exec.write(".gitignore", "*.local.md\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // Local: replace the tracked file with a directory holding an ignored
        // note, spelled identically to the tracked entry.
        fs::remove_file(exec.path().join("item")).unwrap();
        fs::create_dir_all(exec.path().join("item")).unwrap();
        exec.write("item/notes.local.md", "my local notes\n");

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .err()
            .expect("a replacement directory holding an ignored note must refuse the rewind");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("替换冲突") && rendered.contains("工作区未动"),
            "the refusal must name the replacement conflict and the untouched workspace: {rendered}"
        );
        assert_eq!(
            exec.read("item/notes.local.md").as_deref(),
            Some("my local notes\n"),
            "the ignored note must survive the refused rewind untouched"
        );
    }

    /// 2027-01-01 review P1, scenario 1: the same replacement conflict as
    /// above, but the on-disk directory is spelled differently from the
    /// tracked entry (`item` tracked, directory `Item/`) on a
    /// case-insensitive volume. Git lists the tracked path `item` as
    /// modified and the ignored note under its work-tree spelling
    /// `Item/notes.local.md`; the probe's exact `HashSet<PathBuf>` lookups
    /// compared the two spellings byte-wise, missed the parent, let the
    /// write-back through, and checkout physically deleted the note
    /// (reproduced with a real Git fixture: modified listing `item`, ignored
    /// listing `Item/notes.local.md`, checkout removes the note). Path
    /// comparisons in the replacement-conflict probes must therefore use the
    /// work tree's own case semantics: on a case-insensitive execution root
    /// both sides are matched through ASCII-folded keys. Pinned red: the
    /// exact-comparison probes let the rewind through and the note died.
    #[test]
    fn restore_refuses_case_insensitive_directory_replacement_conflict() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("icase-ledger");
        let exec = TestDir::new("icase-exec");
        if !fs_is_case_insensitive(exec.path()) {
            // On a case-sensitive root the scenario is not a breach at all:
            // the tracked `item` and the directory `Item` are distinct
            // entries, checkout creates the file beside the directory, and
            // the note survives — the destructive spelling mismatch cannot
            // exist here (the fixture is exercised on case-insensitive CI
            // hosts, including the reviewer's Windows and the macOS lanes).
            eprintln!(
                "[checkpoints] skipping case-insensitive replacement coverage: execution root is case-sensitive"
            );
            return;
        }
        exec.write("item", "v1\n");
        exec.write(".gitignore", "*.local.md\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // Local: replace the tracked file `item` with a directory `Item`
        // (different spelling of the same on-disk name) holding the note.
        fs::remove_file(exec.path().join("item")).unwrap();
        fs::create_dir_all(exec.path().join("Item")).unwrap();
        exec.write("Item/notes.local.md", "my local notes\n");
        // Fixture anchors from the reproduced failure: the modified listing
        // reports the INDEX spelling and the ignored listing reports the
        // work-tree spelling.
        let repo = repo_dir(ledger.path());
        git_ok(&repo, exec.path(), &["read-tree", &first.commit]).unwrap();
        let modified = git_ok(&repo, exec.path(), &["ls-files", "-m"]).unwrap();
        assert_eq!(
            modified.trim(),
            "item",
            "fixture: the modified listing must report the tracked spelling"
        );
        let ignored = git_ok(
            &repo,
            exec.path(),
            &["ls-files", "--others", "--ignored", "--exclude-standard"],
        )
        .unwrap();
        assert_eq!(
            ignored.trim(),
            "Item/notes.local.md",
            "fixture: the ignored listing must report the work-tree spelling"
        );

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .err()
            .expect("a cross-spelling replacement conflict must refuse the rewind on a case-insensitive root");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("替换冲突") && rendered.contains("工作区未动"),
            "the refusal must name the replacement conflict and the untouched workspace: {rendered}"
        );
        assert_eq!(
            exec.read("Item/notes.local.md").as_deref(),
            Some("my local notes\n"),
            "the ignored note must survive the refused rewind untouched"
        );
    }

    /// 2027-01-01 review P1, scenario 2: the opposite replacement direction.
    /// The rules `/sub` plus `!/sub/` make the snapshot track `sub/readme.txt`
    /// while an ignored regular FILE may occupy the path component `sub`.
    /// Checkout-index must rebuild the directory to write the tracked entry,
    /// so it removes the occupying file first (reproduced with a real Git
    /// fixture: modified listing `sub/readme.txt`, ignored listing `sub`,
    /// checkout replaced the file with the directory) — although clean -fd
    /// would have kept the ignored file. The old probe only classified the
    /// tracked path's own on-disk form and skipped the record on
    /// `NotADirectory`, so the ignored ancestor was never seen. The probe
    /// must additionally treat an ancestor component occupied by a
    /// non-directory as a replacement victim and refuse when that victim is
    /// ignored. Pinned red: the rewind proceeded and the local file's only
    /// copy died.
    #[test]
    fn restore_refuses_ignored_file_at_tracked_path_component() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("victim-ledger");
        let exec = TestDir::new("victim-exec");
        exec.write(".gitignore", "/sub\n!/sub/\n");
        exec.write("sub/readme.txt", "readme v1\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // Local: remove the directory and occupy the path component with an
        // ignored regular file (the `!/sub/` negation matches directories
        // only, so the plain file stays ignored under the same rules).
        fs::remove_dir_all(exec.path().join("sub")).unwrap();
        exec.write("sub", "irreplaceable local data\n");

        let error = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .err()
            .expect(
                "a tracked entry whose path component holds an ignored file must refuse the rewind",
            );
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("替换冲突") && rendered.contains("工作区未动"),
            "the refusal must name the replacement conflict and the untouched workspace: {rendered}"
        );
        assert_eq!(
            exec.read("sub").as_deref(),
            Some("irreplaceable local data\n"),
            "the ignored plain file must survive the refused rewind untouched"
        );
    }

    /// 2027-01-01 review P1, scenario 3: the snapshot's `.gitignore` is older
    /// than the local one. A note ignored under the CURRENT local rules
    /// (`*.local.md`) becomes cleanable once checkout-index writes back the
    /// snapshot's rules (only `build/`), and the subsequent clean -fd deletes
    /// it — the module contract promises that files excluded from the
    /// snapshots survive the rewind. The restore must complete (rule
    /// restoration is the point of the rewind) while keeping every file that
    /// was ignored when the restore started: the surviving set is admitted to
    /// the shadow repo's info/exclude for the span of the clean and restored
    /// afterwards, so clean's engine itself keeps them without any copied
    /// plaintext. Pinned red: clean deleted the note after the rule flip.
    /// The bound undo path replays the same machinery in the opposite
    /// direction and must keep the note too.
    #[test]
    fn restore_preserves_locally_ignored_files_flipped_cleanable_by_restored_rules() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("flip-ledger");
        let exec = TestDir::new("flip-exec");
        exec.write("ok.txt", "v1\n");
        exec.write(".gitignore", "build/\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        // Local turn state: extended rules + ignored notes at two depths, and
        // an ordinary untracked file that clean's documented semantics must
        // still remove (the protection may not over-protect).
        exec.write(".gitignore", "build/\n*.local.md\n");
        exec.write("ok.txt", "v2\n");
        exec.write("notes.local.md", "root note\n");
        exec.write("sub/notes.local.md", "nested note\n");
        exec.write("junk-new.txt", "turn-new junk\n");

        let outcome = restore_checkpoint(ledger.path(), exec.path(), &first.id)
            .expect("a rule flip must not refuse the rewind");
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some("build/\n"),
            "the snapshot's rules must be genuinely restored"
        );
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v1\n"));
        assert_eq!(
            exec.read("notes.local.md").as_deref(),
            Some("root note\n"),
            "a file ignored when the restore started must survive the rule flip"
        );
        assert_eq!(
            exec.read("sub/notes.local.md").as_deref(),
            Some("nested note\n"),
            "the nested ignored note must survive the rule flip too"
        );
        assert!(
            !exec.path().join("junk-new.txt").exists(),
            "untracked non-ignored files stay clean's documented territory"
        );

        // The bound undo path: back to the pre-restore state (local rules
        // restored), the notes must still be alive afterwards.
        restore_checkpoint(ledger.path(), exec.path(), &outcome.undo.id)
            .expect("the bound undo must complete");
        assert_eq!(
            exec.read(".gitignore").as_deref(),
            Some("build/\n*.local.md\n"),
            "the undo must restore the local rules"
        );
        assert_eq!(exec.read("ok.txt").as_deref(), Some("v2\n"));
        assert_eq!(
            exec.read("notes.local.md").as_deref(),
            Some("root note\n"),
            "the note must survive the complete restore AND undo path"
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
        let reinstate_body = source
            .split("fn reinstate_rescued_secret_files(")
            .nth(1)
            .and_then(|rest| rest.split("\nfn ").next())
            .expect("reinstate body must be extractable");
        assert!(
            reinstate_body.contains("ensure_safe_parent_under_root(")
                && reinstate_body.contains(".context(\"重建目标目录失败\")?"),
            "放回侧目录创建必须走祖先防穿链校验 + 无路径 context 形态"
        );
        assert!(
            !reinstate_body.contains("fs::create_dir_all("),
            "放回侧不得再对未逐组件校验的路径裸调 create_dir_all"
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
        let candidates = collect_rescue_candidates(&repo, exec.path()).unwrap();
        let staged = stage_rescue_candidates(&repo, exec.path(), keep.path(), &candidates).unwrap();
        let staged_paths: Vec<&Path> = staged
            .iter()
            .map(|entry| entry.relative.as_path())
            .collect();
        assert_eq!(
            staged_paths,
            vec![Path::new(".env")],
            "ignored 候选不得进入暂存清单"
        );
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
        // FIFO 必须位于精确命中 SECRET_EXCLUDES（`.env`）且被 `!.env` 豁免的路径，
        // 才会真正走到 is_file() 跳过分支（`payload.env` 不匹配任何 SECRET_EXCLUDES
        // 模式，会在模式过滤处提前返回，测不到本分支）。
        fs::create_dir_all(exec.path().join("sub")).unwrap();
        let fifo = exec.path().join("sub/.env");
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
        let candidates = collect_rescue_candidates(&repo, exec.path()).unwrap();
        let staged = stage_rescue_candidates(&repo, exec.path(), keep.path(), &candidates).unwrap();
        let staged_paths: Vec<&Path> = staged
            .iter()
            .map(|entry| entry.relative.as_path())
            .collect();
        assert_eq!(
            staged_paths,
            vec![Path::new(".env")],
            "FIFO 候选必须被跳过（既不阻塞也不入清单）"
        );
        assert!(!keep.path().join("sub/.env").exists(), "FIFO 不得落盘暂存");
        // FIFO 原样保留（未被消费/删除）。
        assert!(fifo.symlink_metadata().is_ok(), "FIFO 本身不得被改动");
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

    /// The prune path rewrites the index, so it must contend on the metadata
    /// lock on every platform (create/restore hold it everywhere). While a
    /// writer holds the lock, an invalidate that matched an entry reports busy
    /// instead of rewriting the index behind the writer's back — without the
    /// lock the rewrite below would silently drop the concurrent writer's new
    /// entry (lost update). An invalidate with no matching entry stays
    /// read-only and takes no lock; once the writer releases, the prune
    /// proceeds against the reloaded index.
    #[test]
    fn invalidate_prune_contends_on_metadata_lock_while_writer_holds_it() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("inval-lock-ledger");
        let exec = TestDir::new("inval-lock-exec");
        exec.write("a.txt", "0\n");
        create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();

        let writer = platform::lock_metadata(ledger.path(), platform::METADATA_LOCK_WAIT)
            .unwrap()
            .expect("metadata lock must be acquirable while no one else holds it");
        let busy = invalidate_turn_checkpoints_after(ledger.path(), 0)
            .expect_err("a matching prune must contend on the metadata lock");
        assert!(
            busy.is::<CheckpointWorkspaceBusy>(),
            "expected busy error, got {busy:#}"
        );
        // No matching entry: the read-only fast path must not take the lock.
        assert_eq!(
            invalidate_turn_checkpoints_after(ledger.path(), u32::MAX).unwrap(),
            0
        );
        drop(writer);
        assert_eq!(
            invalidate_turn_checkpoints_after(ledger.path(), 0).unwrap(),
            1
        );
        assert!(list_checkpoints(ledger.path()).unwrap().is_empty());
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
