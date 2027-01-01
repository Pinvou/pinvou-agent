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
//!   index.json.lock  # per-ledger cross-process index RMW lock (slow git cleanup is not held under it)
//! ```
//!
//! 恢复语义：`read-tree <commit>` + `checkout-index -f -a` 把快照内容写回执行根，
//! `clean -fd` 删除快照后新建的文件；恢复前先自动打一个「回滚点」快照，回滚可反悔。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub(crate) mod turns;

pub(crate) use turns::count_user_turns;
pub use turns::count_user_turns_in_json;

/// 每会话保留的 checkpoint 上限（LRU，超出裁掉最老条目）。条目数远大于旧值
/// （20）是安全的：影子仓库对象按内容寻址天然去重（未变更的树复用上一
/// 提交），提升上限的边际存储成本很小；字节总量由 [`MAX_SHADOW_REPO_BYTES`]
/// 单独把守，不会因条目上限放松而失守。
const MAX_CHECKPOINTS: usize = 100;
/// Bounded `load_index` read cap: a normal index holds ~`MAX_CHECKPOINTS`
/// small entries (~100 B each without file lists). 32 MiB matches the rewind
/// sidecar scale and leaves headroom for oversized hand-grown indexes to be
/// quarantined as corrupt rather than OOMing or wedging `index.json.lock`,
/// without ever rejecting a legitimate index.
const MAX_CHECKPOINT_INDEX_BYTES: u64 = 32 * 1024 * 1024;
/// Hard row-count ceiling for a deserialized index before treating it as
/// corrupt (far above `MAX_CHECKPOINTS` and any `preserve` slack; quarantine
/// rebuilds empty instead of silently truncating entries).
const MAX_CHECKPOINT_INDEX_ENTRIES: usize = 10_000;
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
/// error rather than parsed as a path.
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

fn checkpoints_dir(ledger_root: &Path) -> PathBuf {
    ledger_root.join("checkpoints")
}

fn repo_dir(ledger_root: &Path) -> PathBuf {
    checkpoints_dir(ledger_root).join("repo")
}

fn index_path(ledger_root: &Path) -> PathBuf {
    checkpoints_dir(ledger_root).join("index.json")
}

/// Cross-process per-ledger lock serializing checkpoint-index RMW. It replaces
/// the broad sidecar rewind admission lock as the checkpoint-index serializer:
/// the admission flock is global across sessions (and its sidecar-RMW twin's
/// waiters time out at 10 s), while slow git ref/gc cleanup must not park
/// unrelated sessions or be held under the index lock. This lock is per ledger
/// root (one session's private workspace), so only users of the same ledger
/// contend.
///
/// Hold discipline: index mutations hold it across load→mutate→save ONLY; the
/// slow external `git update-ref`/`gc` cleanup runs after the index write and
/// outside this lock (see [`CheckpointRefCleanup`]).
const CHECKPOINT_INDEX_LOCK_WAIT: Duration = Duration::from_secs(10);

// Thread-local test failpoint: fires only on the test's own thread so parallel
// checkpoint tests cannot trip over each other. Set/reset via a Drop guard.
#[cfg(test)]
thread_local! {
    static FAIL_CHECKPOINT_BEFORE_INDEX_SAVE_FOR_TEST: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

fn checkpoint_index_lock_path(ledger_root: &Path) -> PathBuf {
    checkpoints_dir(ledger_root).join("index.json.lock")
}

fn lock_checkpoint_index(ledger_root: &Path) -> Result<std::fs::File> {
    let path = checkpoint_index_lock_path(ledger_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建 checkpoint 目录失败: {}", parent.display()))?;
    }
    let file = crate::platform::filesystem::open_private_lock_file(&path)
        .with_context(|| format!("打开 checkpoint 索引锁失败: {}", path.display()))?;
    let deadline = std::time::Instant::now() + CHECKPOINT_INDEX_LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    bail!(
                        "等待 checkpoint 索引锁超时（{} 秒）: {}",
                        CHECKPOINT_INDEX_LOCK_WAIT.as_secs(),
                        path.display()
                    );
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error)
                    .with_context(|| format!("锁定 checkpoint 索引失败: {}", path.display()));
            }
        }
    }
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

/// 拒绝把形状非法的 commit 引用交给 git argv 的标记错误（fail-closed）。
/// `meta.commit` 源自 index.json，而手工构造的索引可以把 `--index-output=…`
/// 这类 git 选项塞进 commit 槽位——`read-tree` 会照单全收并把影子 index 写到
/// 攻击者选择的路径。拒绝必须发生在任何子进程派生之前；本类型让调用方/测试
/// 能用 `downcast_ref` 精确断言「是形状拒绝，不是别的 git 失败」。
#[derive(Debug)]
struct InvalidCheckpointCommitRef(String);

impl std::fmt::Display for InvalidCheckpointCommitRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "checkpoint 索引的 commit 值不是合法的 40/64 位小写十六进制 SHA，已拒绝执行 git: {}",
            self.0
        )
    }
}

impl std::error::Error for InvalidCheckpointCommitRef {}

/// 40 位 SHA-1 或 64 位 SHA-256 小写十六进制。本模块写入的 commit 恒为
/// `commit-tree` 输出的全小写十六进制；任何其他形态一律视为手工构造的索引。
fn is_valid_commit_sha(commit: &str) -> bool {
    (commit.len() == 40 || commit.len() == 64)
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// 所有把索引中的 commit 值内插进 git argv 的调用点共用的前置闸：在任何
/// 子进程派生之前拒绝。
fn require_valid_commit_sha(commit: &str) -> Result<()> {
    if is_valid_commit_sha(commit) {
        Ok(())
    } else {
        Err(anyhow::Error::new(InvalidCheckpointCommitRef(
            commit.to_string(),
        )))
    }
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

/// Grace window protecting orphan checkpoint refs from being swept while
/// their creation is still in flight. A ref id is stamped (`c<seq>-<nanos>`)
/// BEFORE `update-ref` runs, and the sweep snapshots `now` BEFORE listing
/// refs, so the window must cover the worst case from stamp to ref visibility:
/// two `GIT_COMMAND_TIMEOUT` budgets (the `update-ref` call plus its
/// stale-lock retry) with 60 s of slack. 2 × 120 s + 60 s = 300 s.
const ORPHAN_REF_GRACE_NANOS: u128 = 300_000_000_000;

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
    run_error: impl Fn(&str) -> anyhow::Error,
) -> Result<std::process::Output> {
    let run_bounded = || {
        let mut command = isolated_git_command();
        command.arg(format!("--git-dir={}", repo.display()));
        if let Some(work_tree) = work_tree {
            command.arg(format!("--work-tree={}", work_tree.display()));
        }
        command.args(arguments);
        crate::platform::process::output_with_timeout_and_kill_tree(command, GIT_COMMAND_TIMEOUT)
            .map_err(|error| run_error(&error))
    };
    run_git_with_stale_lock_retry(run_bounded, repo)
}

fn git(repo: &Path, work_tree: &Path, arguments: &[&str]) -> Result<std::process::Output> {
    git_bounded(repo, Some(work_tree), arguments, |error| {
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

/// A `git diff --output` spill beside the shadow repo. Created here with
/// private permissions, removed on drop, and swept by
/// [`reap_stale_diff_spills`] when a crash leaves it behind.
///
/// The spill lives beside the shadow repo, not in the shared temp
/// directory. The git child writes the UNFILTERED diff here, so on a crash
/// or SIGKILL between the write and this guard's drop the leftover is a full
/// plaintext copy of the working tree's changes — including whatever the
/// secret filter would have dropped. Under the ledger it is inside the same
/// private tree as the snapshots themselves and goes away with the session;
/// in `/tmp` it is a world-visible artifact with no reaper and an unbounded
/// lifetime.
struct DiffSpill {
    path: PathBuf,
}

impl DiffSpill {
    fn create(repo: &Path) -> Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let spill_dir = repo.parent().unwrap_or(repo).to_path_buf();
        let path = spill_dir.join(format!(
            ".checkpoint-diff-{}-{nanos}.tmp",
            std::process::id()
        ));
        let spill = DiffSpill { path };
        // Create the spill file ourselves with private permissions: a
        // child-created file would follow the process umask. `git diff --output`
        // truncates an existing file and keeps its mode, so pre-creating with
        // 0600 is enough.
        crate::platform::filesystem::create_secret_file(&spill.path).with_context(|| {
            format!(
                "create private checkpoint diff spill file {}",
                spill.path.display()
            )
        })?;
        Ok(spill)
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DiffSpill {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Same bounded `git` invocation as [`git`], with the diff command's output
/// redirected to a fresh [`DiffSpill`] via `diff --output`: git's stdout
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
) -> Result<DiffSpill> {
    let spill = DiffSpill::create(repo)?;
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

/// The `diff --cached --raw` change list, streamed out of a [`DiffSpill`] by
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
    let file = crate::platform::filesystem::open_private_data_file(spill.path())
        .context("open checkpoint raw-status spill")?;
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
    // Open once and stat the opened fd (not path), and always bound the read to
    // cap + 1 bytes so an inode swap or concurrent growth cannot bypass cap.
    let mut file = crate::platform::filesystem::open_private_data_file(output_path)?;
    let file_len = file.metadata()?.len();
    let truncated = file_len > cap as u64;
    let mut buf = Vec::new();
    (&mut file).take(cap as u64 + 1).read_to_end(&mut buf)?;
    if truncated {
        let mut end = buf.len().min(cap);
        while end > 0 && buf[end - 1] != b'\n' {
            end -= 1;
        }
        buf.truncate(end);
    } else if buf.len() > cap {
        buf.truncate(cap);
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

/// Crash-leftover reaper for diff spill files: `.checkpoint-diff-<pid>-<nanos>.tmp`
/// holds the UNFILTERED diff until [`DiffSpill`] drops it, and a hard kill
/// leaves it behind with no in-process owner. Age-gated far past the 120 s
/// git command timeout so a concurrently running diff (this or another
/// process) is never reaped mid-flight. Best-effort: sweep failures are
/// silent, the next ensure_repo retries.
fn reap_stale_diff_spills(checkpoints_dir: &Path) {
    const STALE_SPILL_AGE: Duration = Duration::from_secs(600);
    let Ok(entries) = fs::read_dir(checkpoints_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(".checkpoint-diff-")
        {
            continue;
        }
        let is_stale = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STALE_SPILL_AGE);
        if is_stale {
            let _ = fs::remove_file(entry.path());
        }
    }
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
    reap_stale_diff_spills(&checkpoints_dir(ledger_root));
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

fn empty_checkpoint_index() -> CheckpointIndex {
    CheckpointIndex {
        version: 1,
        entries: Vec::new(),
    }
}

fn quarantine_index_and_rebuild_empty(path: &Path) -> Result<CheckpointIndex> {
    // Neither the quarantine path (it lives inside the session directory)
    // nor the serde message (it can quote corrupt bytes) may reach stderr —
    // same cleartext-logging surface as the sidecar persist logs. Evidence
    // stays in the quarantined `.corrupt-*` file for manual inspection.
    match crate::platform::filesystem::quarantine_corrupt_file(path) {
        Ok(_) => {
            eprintln!(
                "[checkpoints] corrupt checkpoint index quarantined; rebuilding from an empty index"
            );
            Ok(empty_checkpoint_index())
        }
        Err(error) => {
            // Never report a successful rebuild or let the caller save a partial
            // replacement index when the evidence rename itself failed.
            eprintln!(
                "[checkpoints] failed to quarantine the corrupt index (entry left untouched); refusing to rebuild"
            );
            Err(anyhow::Error::new(error)).with_context(|| {
                format!(
                    "隔离 checkpoint 索引失败，已中止索引改写: {}",
                    path.display()
                )
            })
        }
    }
}

/// Pure index read: NEVER renames/quarantines `index.json` by path. Unlocked
/// readers (`list_checkpoints`, `find_checkpoint`, pre-lock hints) must use this
/// so a reader holding stale corrupt bytes can never rename a peer's freshly
/// saved valid index away to `.corrupt-*`. Unusable regular files read as empty;
/// non-regular / permission-refused entries still return a hard `Err`.
fn load_index(ledger_root: &Path) -> Result<CheckpointIndex> {
    load_index_impl(ledger_root, false)
}

/// RMW index read for callers holding `lock_checkpoint_index` (`index.json.lock`)
/// across load → mutate → save: quarantine renames run only under that lock on a
/// fresh read made inside it, serializing against locked writers.
fn load_index_rmw(ledger_root: &Path) -> Result<CheckpointIndex> {
    load_index_impl(ledger_root, true)
}

fn load_index_impl(ledger_root: &Path, quarantine_under_lock: bool) -> Result<CheckpointIndex> {
    let path = index_path(ledger_root);
    // Hardened private-data reader: O_NOFOLLOW, O_NONBLOCK (planted FIFO never
    // blocks an `index.json.lock` holder), Windows FILE_SHARE_READ|WRITE|DELETE
    // (no sharing violation against a concurrent atomic `ReplaceFileW`), and a
    // bounded read before serde ever parses.
    let bytes = match crate::platform::filesystem::read_private_data_file_bytes_within(
        &path,
        MAX_CHECKPOINT_INDEX_BYTES,
    ) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(empty_checkpoint_index());
        }
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            // InvalidData covers BOTH an over-cap regular file and a refused
            // non-regular file. Only a regular file is quarantine-eligible;
            // a symlink/FIFO/directory refusal stays a hard Err without
            // renaming or touching the entry.
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_file() => {
                    if quarantine_under_lock {
                        return quarantine_index_and_rebuild_empty(&path);
                    }
                    eprintln!(
                        "[checkpoints] checkpoint index exceeds size cap; reading as empty without rename outside index lock"
                    );
                    return Ok(empty_checkpoint_index());
                }
                Ok(_) => {
                    return Err(anyhow::Error::new(error))
                        .with_context(|| format!("读取 checkpoint 索引失败: {}", path.display()));
                }
                Err(stat_error) if stat_error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(empty_checkpoint_index());
                }
                Err(_) => {
                    return Err(anyhow::Error::new(error))
                        .with_context(|| format!("读取 checkpoint 索引失败: {}", path.display()));
                }
            }
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("读取 checkpoint 索引失败: {}", path.display()));
        }
    };
    match serde_json::from_slice::<CheckpointIndex>(&bytes) {
        Ok(index) if index.entries.len() <= MAX_CHECKPOINT_INDEX_ENTRIES => Ok(index),
        Ok(_) | Err(_) if quarantine_under_lock => quarantine_index_and_rebuild_empty(&path),
        Ok(_) | Err(_) => {
            eprintln!(
                "[checkpoints] checkpoint index unreadable or over row cap; reading as empty without rename outside index lock"
            );
            Ok(empty_checkpoint_index())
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
    label: &str,
) -> Result<CheckpointMeta> {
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
    let (meta, cleanup) = create_checkpoint_preserving_deferred(
        ledger_root,
        execution_root,
        turn,
        kind,
        label,
        preserve,
    )?;
    if let Some(cleanup) = cleanup {
        cleanup.finish();
    }
    Ok(meta)
}

/// Deferred-cleanup variant of [`create_checkpoint_preserving`]: commits the
/// index mutation under `index.json.lock` and returns the slow external ref
/// deletions + orphan sweep + gc as a pending [`CheckpointRefCleanup`] WITHOUT
/// running them. Callers that hold a broader lock (e.g. the rewind admission
/// flock across `restore_checkpoint`) finish the cleanup after releasing it;
/// `create_checkpoint_preserving` finishes immediately for the ordinary path.
fn create_checkpoint_preserving_deferred(
    ledger_root: &Path,
    execution_root: &Path,
    turn: Option<u32>,
    kind: CheckpointKind,
    label: &str,
    preserve: &[&str],
) -> Result<(CheckpointMeta, Option<CheckpointRefCleanup>)> {
    let execution_root = canonical_execution_root(execution_root)?;
    let repo = ensure_repo(ledger_root, &execution_root)?;
    // add -A 全量暂存（影子 index），write-tree 取内容树；与上一条 commit 的树相同
    // 则复用（空 turn 不产生冗余快照内容，但 meta 仍按新 turn 登记，保持对齐）。
    git_ok(&repo, &execution_root, &["add", "-A"])?;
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
    // Pre-lock read of the previous tip is ONLY a tree-dedup hint: if a peer
    // commits between this read and our lock acquisition we at worst mint a
    // redundant commit object for the same tree, never a corrupt index. All
    // git subprocesses (commit-tree / update-ref / rev-parse) run BEFORE the
    // index lock so the lock's critical section is load→mutate→save ONLY.
    let index_hint = load_index(ledger_root)?;
    // Capture the previous `refs/checkpoints/head` sha BEFORE `commit_tree`
    // (which updates head) so a failed index commit can CAS-restore it: leaving
    // head on the failed create's commit would keep that snapshot's tree as a
    // permanent git gc reachability root.
    let head_before = read_checkpoint_ref_sha(&repo, "refs/checkpoints/head");
    let commit = match index_hint.entries.last() {
        Some(previous) => {
            // index hint 的 commit 槽位同样可能被手工构造的索引污染：先过形状闸，
            // 不让选项形态的值进 rev-parse argv。
            require_valid_commit_sha(&previous.commit)?;
            let previous_tree = git_ok(
                &repo,
                &execution_root,
                &["rev-parse", &format!("{}^{{tree}}", previous.commit)],
            )?;
            if previous_tree.trim() == tree {
                previous.commit.clone()
            } else {
                commit_tree(&repo, &execution_root, &tree, kind)?
            }
        }
        None => commit_tree(&repo, &execution_root, &tree, kind)?,
    };
    let meta = CheckpointMeta {
        id: format!("c{}-{}", index_hint.entries.len() + 1, now_nanos()),
        turn,
        kind,
        label: normalize_checkpoint_label(label),
        commit,
        created_at: now_seconds(),
    };
    // One ref per checkpoint: an orphan commit is reachable only while a ref
    // points at it, otherwise git gc reclaims un-evicted history snapshot
    // objects as garbage. The new id's ref is written before the index is
    // saved (index-first: prefer an unreferenced orphan ref over a ghost index
    // entry pointing at a pruned commit).
    git_ok(
        &repo,
        &execution_root,
        &[
            "update-ref",
            &format!("refs/checkpoints/{}", meta.id),
            &meta.commit,
        ],
    )?;
    let repo_bytes = shadow_repo_bytes(&repo);
    // Per-ledger index lock serializes load→mutate→save ONLY — no git calls
    // inside. Eviction ref deletions, the orphan sweep and gc are returned as a
    // deferred cleanup and run AFTER save_index committed and after
    // `_index_lock` dropped (and outside any caller-held admission lock). If
    // locking or the index commit fails, the freshly minted ref and `head` are
    // rolled back by CAS after `_index_lock` is released so a failed create
    // never leaks a reachability root into git gc.
    let index_commit_result = (|| -> Result<_> {
        let _index_lock = lock_checkpoint_index(ledger_root)?;
        let mut index = load_index_rmw(ledger_root)?;
        index.entries.push(meta.clone());
        // Eviction helper: moves the oldest evictable entries (skipping
        // preserve) out of the index (in memory only, no git ref touched). The
        // newest entry (the just-registered meta) is always kept: when the
        // pressure branch rolls over quota it lands on the entry preserve
        // shielded — the freshly created PreRestore would be trimmed and then
        // physically deleted by gc --prune=now, silently breaking the undo
        // binding (review M3).
        let mut preserve_with_newest: Vec<&str> = preserve.to_vec();
        preserve_with_newest.push(meta.id.as_str());
        let preserve_set = &preserve_with_newest;
        let evict_oldest = |index: &mut CheckpointIndex, count: usize| -> Vec<String> {
            let mut victims = Vec::new();
            let mut kept = Vec::with_capacity(index.entries.len());
            let mut evictable_left = count;
            for entry in index.entries.drain(..) {
                if evictable_left > 0 && !preserve_set.contains(&entry.id.as_str()) {
                    victims.push(entry.id);
                    evictable_left -= 1;
                } else {
                    kept.push(entry);
                }
            }
            index.entries = kept;
            victims
        };
        let mut evicted_ids = Vec::new();
        let mut run_gc_auto = false;
        if index.entries.len() > MAX_CHECKPOINTS {
            let overflow = index.entries.len() - MAX_CHECKPOINTS;
            evicted_ids.extend(evict_oldest(&mut index, overflow));
            run_gc_auto = true;
        }
        // Storage pressure gate (aligned with base MAX_SHADOW_REPO_BYTES):
        // when over budget, trim half the entries and let a follow-up gc
        // converge (keep at least the newest entry — the just-registered one;
        // evicted undo bindings converge truthfully through the undoability
        // check).
        let mut run_gc_now = false;
        let mut pressure_evicted = 0usize;
        if repo_bytes > MAX_SHADOW_REPO_BYTES && index.entries.len() > 1 {
            let target = (index.entries.len() / 2).max(1);
            let drain_count = index.entries.len() - target;
            let victims = evict_oldest(&mut index, drain_count);
            pressure_evicted = victims.len();
            evicted_ids.extend(victims);
            run_gc_now = true;
        }
        #[cfg(test)]
        if FAIL_CHECKPOINT_BEFORE_INDEX_SAVE_FOR_TEST.with(|fail| fail.replace(false)) {
            bail!("injected checkpoint index failure before save for test");
        }
        save_index(ledger_root, &index)?;
        Ok((evicted_ids, run_gc_auto, run_gc_now, pressure_evicted))
    })();
    let (evicted_ids, run_gc_auto, run_gc_now, pressure_evicted) = match index_commit_result {
        Ok(committed) => committed,
        Err(error) => {
            if !delete_checkpoint_ref_cas(&repo, &meta.id, &meta.commit) {
                eprintln!(
                    "[checkpoints] failed to roll back new checkpoint ref refs/checkpoints/{} after index failure; orphan-ref sweep will retry",
                    meta.id
                );
            }
            restore_checkpoint_head_after_failed_create(
                &repo,
                head_before.as_deref(),
                &meta.commit,
            );
            return Err(error);
        }
    };
    // The committed index is authoritative and never points at a pruned commit.
    // Ref deletion / sweep / gc are returned as a deferred cleanup so callers
    // that hold a broader lock (rewind admission) finish them AFTER releasing
    // it. `create_checkpoint_preserving` finishes immediately.
    let cleanup = (!evicted_ids.is_empty() || run_gc_auto || run_gc_now).then(|| {
        CheckpointRefCleanup::from_create(
            ledger_root,
            &repo,
            evicted_ids,
            run_gc_auto,
            run_gc_now,
            pressure_evicted,
        )
    });
    Ok((meta, cleanup))
}

fn read_checkpoint_ref_sha(repo: &Path, refname: &str) -> Option<String> {
    let output = git_ref(repo, &["rev-parse", "--verify", "--quiet", refname]).ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

/// CAS-rollback `refs/checkpoints/head` after a failed create: restore the
/// previous sha (or delete the ref when there was none) only while head still
/// points at the failed create's commit.
fn restore_checkpoint_head_after_failed_create(
    repo: &Path,
    previous_head: Option<&str>,
    failed_commit: &str,
) {
    let result = match previous_head {
        Some(previous) => git_ref(
            repo,
            &[
                "update-ref",
                "refs/checkpoints/head",
                previous,
                failed_commit,
            ],
        ),
        None => git_ref(
            repo,
            &["update-ref", "-d", "refs/checkpoints/head", failed_commit],
        ),
    };
    if !result.is_ok_and(|output| output.status.success()) {
        eprintln!(
            "[checkpoints] failed to restore refs/checkpoints/head after failed create; orphan refs may remain reachable"
        );
    }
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

/// Delete `refs/checkpoints/<id>` only while it still points at `expected_commit`
/// (compare-and-swap via `git update-ref -d <ref> <old-value>`).
fn delete_checkpoint_ref_cas(repo: &Path, id: &str, expected_commit: &str) -> bool {
    git_ref(
        repo,
        &[
            "update-ref",
            "-d",
            &format!("refs/checkpoints/{id}"),
            expected_commit,
        ],
    )
    .is_ok_and(|output| output.status.success())
}

fn delete_checkpoint_ref(repo: &Path, id: &str) -> bool {
    git_ref(
        repo,
        &["update-ref", "-d", &format!("refs/checkpoints/{id}")],
    )
    .is_ok_and(|output| output.status.success())
}

/// Reclaim leaked `refs/checkpoints/c<seq>-<nanos>` refs that are absent from the
/// committed index. Every ref under `refs/checkpoints/` is a git gc reachability
/// root, so orphan refs pin full workspace trees/blobs past MAX_SHADOW_REPO_BYTES.
///
/// Fail-safe discipline: snapshot the live set under `_index_lock` using ONE
/// hardened, capped read (`read_private_data_file_bytes_within`) and ONE
/// strict parse, enforcing the same byte and row caps as the index loader —
/// never `fs::read`/a second `load_index` read. The live set is positively
/// established only when the file exists, is a regular file within cap, parses
/// strictly, and is within the row cap; any missing/unreadable/non-regular/
/// over-cap/corrupt/over-row index aborts the sweep (returns 0, logs) instead
/// of treating every ref as orphaned. `_index_lock` is dropped before ANY git
/// subprocess runs. `now` is captured BEFORE the `for-each-ref` call so a slow
/// listing cannot age a freshly minted ref. `refs/checkpoints/head`,
/// nested/non-standard ref names, and refs younger than
/// [`ORPHAN_REF_GRACE_NANOS`] (in-flight pre-lock ref creation) are never
/// swept; deletions use CAS on the listed sha so concurrent updates are never
/// clobbered.
fn sweep_orphan_checkpoint_refs(ledger_root: &Path, repo: &Path) -> usize {
    if !repo.join("HEAD").is_file() {
        return 0;
    }
    let live_ids: std::collections::HashSet<String> = {
        let Ok(_index_lock) = lock_checkpoint_index(ledger_root) else {
            return 0;
        };
        let path = index_path(ledger_root);
        let bytes = match crate::platform::filesystem::read_private_data_file_bytes_within(
            &path,
            MAX_CHECKPOINT_INDEX_BYTES,
        ) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!(
                    "[checkpoints] orphan-ref sweep skipped: checkpoint index is missing; live set cannot be established"
                );
                return 0;
            }
            Err(error) => {
                eprintln!(
                    "[checkpoints] orphan-ref sweep skipped: checkpoint index is unreadable ({error}); live set cannot be established"
                );
                return 0;
            }
        };
        let parsed: CheckpointIndex = match serde_json::from_slice(&bytes) {
            Ok(index) => index,
            Err(_) => {
                eprintln!(
                    "[checkpoints] orphan-ref sweep skipped: checkpoint index is corrupt; live set cannot be established"
                );
                return 0;
            }
        };
        if parsed.entries.len() > MAX_CHECKPOINT_INDEX_ENTRIES {
            eprintln!(
                "[checkpoints] orphan-ref sweep skipped: checkpoint index exceeds the row cap; live set cannot be established"
            );
            return 0;
        }
        parsed.entries.into_iter().map(|entry| entry.id).collect()
    };
    let now = now_nanos();
    let output = match git_ref(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/checkpoints/",
        ],
    ) {
        Ok(output) if output.status.success() => output,
        Ok(_) => return 0,
        Err(error) => {
            eprintln!("[checkpoints] orphan checkpoint ref listing failed: {error:#}");
            return 0;
        }
    };
    let mut deleted = 0usize;
    let mut failed = 0usize;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((refname, objectname)) = line.trim().split_once(' ') else {
            continue;
        };
        if objectname.is_empty() || refname == "refs/checkpoints/head" {
            continue;
        }
        let Some(name) = refname.strip_prefix("refs/checkpoints/") else {
            continue;
        };
        if name.contains('/') || live_ids.contains(name) {
            continue;
        }
        let Some(rest) = name.strip_prefix('c') else {
            continue;
        };
        let Some((seq, nanos_text)) = rest.split_once('-') else {
            continue;
        };
        if seq.is_empty()
            || !seq.bytes().all(|byte| byte.is_ascii_digit())
            || nanos_text.is_empty()
            || !nanos_text.bytes().all(|byte| byte.is_ascii_digit())
        {
            continue;
        }
        let Ok(minted_nanos) = nanos_text.parse::<u128>() else {
            continue;
        };
        if now.saturating_sub(minted_nanos) <= ORPHAN_REF_GRACE_NANOS {
            continue;
        }
        let cas_ok = git_ref(repo, &["update-ref", "-d", refname, objectname])
            .is_ok_and(|delete_output| delete_output.status.success());
        if cas_ok {
            deleted += 1;
        } else {
            failed += 1;
        }
    }
    if failed > 0 {
        eprintln!(
            "[checkpoints] {failed} orphan checkpoint ref deletion(s) failed; a later sweep will retry"
        );
    }
    deleted
}

/// 列出会话的全部 checkpoint（按创建顺序升序，turn 对齐用）。
pub fn list_checkpoints(ledger_root: &Path) -> Result<Vec<CheckpointMeta>> {
    Ok(load_index(ledger_root)?.entries)
}

fn find_checkpoint(ledger_root: &Path, checkpoint_id: &str) -> Result<CheckpointMeta> {
    validate_checkpoint_id(checkpoint_id)?;
    load_index(ledger_root)?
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
    let meta = find_checkpoint(ledger_root, checkpoint_id)?;
    let execution_root = canonical_execution_root(execution_root)?;
    let repo = ensure_repo(ledger_root, &execution_root)?;
    // add -A 让影子 index 反映当前执行根，diff --cached <commit> 即「快照→现在」。
    git_ok(&repo, &execution_root, &["add", "-A"])?;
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
/// 保证回滚永远可反悔），返回该回滚点供前端提示。
///
/// 写操作只落在执行根内：read-tree/checkout-index/clean 都以执行根为 work-tree，
/// 且不删 ignored 文件（不用 -x，node_modules 等不受波及）。
pub fn restore_checkpoint(
    ledger_root: &Path,
    execution_root: &Path,
    checkpoint_id: &str,
) -> Result<CheckpointMeta> {
    let (undo, cleanup) =
        restore_checkpoint_preserving_deferred(ledger_root, execution_root, checkpoint_id, &[])?;
    if let Some(cleanup) = cleanup {
        cleanup.finish();
    }
    Ok(undo)
}

/// Deferred-cleanup variant of [`restore_checkpoint`]: every `extra_preserve`
/// id is preserved alongside the restore target during the PreRestore
/// snapshot's LRU/storage-pressure eviction (retry callers pass the prior
/// attempt's PreRestore P1), and the slow ref deletion / orphan sweep / gc
/// triggered by that eviction is returned as a pending [`CheckpointRefCleanup`]
/// instead of running under a caller-held admission lock. The workspace
/// restore itself still runs before returning; callers finish the cleanup
/// after releasing admission.
pub fn restore_checkpoint_preserving_deferred(
    ledger_root: &Path,
    execution_root: &Path,
    checkpoint_id: &str,
    extra_preserve: &[&str],
) -> Result<(CheckpointMeta, Option<CheckpointRefCleanup>)> {
    let meta = find_checkpoint(ledger_root, checkpoint_id)?;
    // 手工构造的 index 可以把 `--index-output=…` 等 git 选项塞进 commit 槽位
    // （read-tree 会照单全收）。形状闸必须先于一切 git 调用（含下面的
    // PreRestore 快照）fail-closed，让恢复/回退在子进程派生前拒绝。
    require_valid_commit_sha(&meta.commit)?;
    let execution_root = canonical_execution_root(execution_root)?;
    // 回滚点快照失败必须中止：没有可反悔的兜底就不能动用户文件。
    // preserve 传入恢复目标（及调用方额外保留的条目）：PreRestore 触发的
    // LRU/存储压力淘汰不得把目标本身裁掉（ref 删除 + commit prune 会让随后的
    // read-tree 失败，用户请求的历史被销毁，评审 M2）。
    let mut preserve: Vec<&str> = Vec::with_capacity(1 + extra_preserve.len());
    preserve.push(meta.id.as_str());
    preserve.extend_from_slice(extra_preserve);
    let (undo, cleanup) = create_checkpoint_preserving_deferred(
        ledger_root,
        &execution_root,
        None,
        CheckpointKind::PreRestore,
        // Fixed zh label persisted as ledger fidelity data (byte-identical
        // with the pre-cleanup surface) and printed verbatim by the CLI;
        // localizing it is a consumer-side decision (PR #602).
        &format!("回滚到 {} 前的自动快照", meta.id),
        &preserve,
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
    git_ok(&repo, &execution_root, &["checkout-index", "-f", "-a"])
        .context("写回 checkpoint 文件失败")?;
    git_ok(&repo, &execution_root, RESTORE_CLEAN_ARGS).context("清理快照后新建文件失败")?;
    Ok((undo, cleanup))
}

/// 恢复收尾的 clean 参数。`-q` 是正确性而不是美观：clean 默认逐文件打印
/// 「Removing <path>」，一次恢复删掉几万个普通小文件（工作区准入允许
/// 20 万条目）时列表会越过平台层 4 MiB 捕获上限，而清理发生在
/// checkout-index 已经重写工作区**之后**——恢复实际完成却报错回滚收据，
/// 后续调度还可能把半程终止。静默后该站点对捕获上限免疫；`-fd` 的语义
/// （含目录、不动 ignored）不变。
const RESTORE_CLEAN_ARGS: &[&str] = &["clean", "-fd", "-q"];

/// 只操作 refs 的 git 调用（update-ref/gc 不需要 work-tree）。
/// 与写路径共用陈旧锁清扫重试：被超时 kill 的 git 会留下
/// `refs/checkpoints/*.lock`，无清扫时删 ref 永久失败，ref 与其对象泄漏。
fn git_ref(repo: &Path, arguments: &[&str]) -> Result<std::process::Output> {
    git_bounded(repo, None, arguments, |error| {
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
/// Returns the number of invalidated entries; idempotently returns 0 (index
/// unchanged) when no entry matches.
pub fn invalidate_turn_checkpoints_after(ledger_root: &Path, keep_turns: u32) -> Result<usize> {
    let (count, cleanup) = invalidate_turn_checkpoints_after_deferred(ledger_root, keep_turns)?;
    cleanup.finish();
    Ok(count)
}

/// Deferred-cleanup variant of [`invalidate_turn_checkpoints_after`]: removes
/// the matching entries from the index under the per-ledger lock (fast) and
/// returns the slow external ref deletion + gc as a [`CheckpointRefCleanup`]
/// for the caller to finish outside the broad rewind admission lock.
pub fn invalidate_turn_checkpoints_after_deferred(
    ledger_root: &Path,
    keep_turns: u32,
) -> Result<(usize, CheckpointRefCleanup)> {
    invalidate_entries_deferred(ledger_root, |entry| {
        entry.kind == CheckpointKind::Turn && entry.turn.is_some_and(|turn| turn > keep_turns)
    })
}

/// Whether stale Turn checkpoint invalidation for `record` is safe to replay
/// against the session's CURRENT transcript state.
///
/// Sidecar records are persisted BEFORE the transcript truncation commit, so a
/// record's existence alone does not prove truncation landed (S5→S6 crash,
/// persist failure, or an orphan record). Moreover, an ordinary transcript
/// write also changes the revision, so "current revision differs from
/// original_revision" is NOT committed-truncation evidence. The committed
/// truncation is positively identified by the record's kept prefix
/// (`kept_message_count` messages hashing to `truncated_revision`): later new
/// turns or edits after that prefix still reconcile, while a legacy record
/// (empty `truncated_revision` — no prefix evidence at all), an edited
/// prefix, or the still-untruncated original transcript (kept prefix followed
/// immediately by the recorded `removed_messages`) is skipped conservatively
/// so live or re-created Turn snapshots are never removed without that proof.
///
/// A RECORDED empty prefix (`kept_message_count == 0` with a non-empty
/// `truncated_revision`) is real evidence, not the legacy shape (PR #1025
/// review P2): rewinding a transcript that starts with a user message commits
/// an empty kept prefix, and treating that zero as "missing evidence" left
/// the abandoned branch's Turn-1 snapshot alive next to the new branch's own
/// Turn-1 snapshot — first-wins selection then restored the abandoned
/// workspace. The zero prefix hashes `current_messages[..0]`, which always
/// matches the recorded revision, so the decision falls to the untruncated-
/// transcript check below: a transcript still carrying the removed messages
/// as its prefix skips, anything else (empty, or a different new first turn)
/// proves the truncation committed and reconciles.
///
/// Round-34 P1-2: records from the era that persisted a real
/// `truncated_revision` but no `kept_message_count` (serde-defaulted to 0)
/// used to fall out of that zero handling with a permanent mismatch — the
/// recorded revision hashes the kept multi-turn prefix while the attempt
/// hashes the empty prefix — so the abandoned branch's same-number snapshots
/// survived a redone conversation forever and first-wins selection restored
/// the abandoned workspace. Such a record now verifies the era's own
/// truncation boundary instead: the kept prefix was the first `kept_turns`
/// complete turns, whose end is the (kept_turns+1)-th user-turn prompt index
/// — the exact cut `truncate_to_user_turn_locked` wrote. A boundary whose
/// revision does not match (edited prefix), a transcript without that turn,
/// or one still carrying the removed suffix at the boundary keeps skipping
/// conservatively.
pub fn should_reconcile_stale_turn(
    record: &crate::features::sessions::RewoundTurnsRecord,
    current_messages: &[deepseek_tui::models::Message],
    _current_turns: u32,
) -> bool {
    if record.truncated_revision.is_empty() || record.kept_message_count > current_messages.len() {
        return false;
    }
    let mut kept_len = record.kept_message_count;
    let prefix_matches = matches!(
        crate::features::sessions::transcript_revision(&current_messages[..kept_len]),
        Ok(prefix_revision) if prefix_revision == record.truncated_revision
    );
    if !prefix_matches {
        // Round-34 P1-2 (legacy prefix evidence): `kept_message_count == 0`
        // with a real `truncated_revision` is ambiguous between the recorded
        // zero-prefix shape and a LEGACY record from the era that persisted
        // the revision but not the count (serde-defaulted to 0 — the count
        // comparison above already passed because a zero never exceeds the
        // transcript length). Reconstruct the era's truncation boundary: the
        // kept prefix was the first `kept_turns` complete turns, whose end is
        // the (kept_turns+1)-th user-turn prompt index — the exact cut
        // `truncate_to_user_turn_locked` wrote (`turn_prompt_indices
        // [keep_turns]`). Verify that boundary's revision against the record
        // before trusting it; an empty-prefix record still resolves through
        // the direct attempt above (boundary 0 hashes the same), so this leg
        // only adds evidence, never weakens it.
        if kept_len != 0 {
            return false;
        }
        let boundary = deepseek_tui::user_turn_prompt_indices(current_messages)
            .get(record.kept_turns as usize)
            .copied();
        let Some(boundary) = boundary else {
            return false;
        };
        match crate::features::sessions::transcript_revision(&current_messages[..boundary]) {
            Ok(prefix_revision) if prefix_revision == record.truncated_revision => {
                kept_len = boundary;
            }
            _ => return false,
        }
    }
    // Exclude the still-untruncated original transcript (S5→S6 crash window):
    // if the removed suffix is still present immediately after the kept prefix,
    // the truncation never committed and the branch's snapshots are live.
    // This is also the ambiguous leg for a recorded zero prefix: a new first
    // turn identical in content to the removed original reads the same as
    // "never truncated" and skips — the ambiguous-restore refusal in the
    // rewind planner handles that window instead.
    let removed_len = record.removed_messages.len();
    if current_messages.len() >= kept_len + removed_len
        && current_messages[kept_len..kept_len + removed_len] == record.removed_messages[..]
    {
        return false;
    }
    true
}

/// Round-34 P1-2: outcome of the shared "rewind to turn N" snapshot
/// selection both rewind orchestrators (GUI and CLI) must use.
#[derive(Debug)]
pub enum RewindTurnSnapshot {
    /// Exactly one live Turn snapshot for the target turn.
    Exact(CheckpointMeta),
    /// No Turn snapshot for the target turn (never captured or evicted).
    Missing,
    /// Multiple same-number Turn snapshots: a healthy ledger holds at most
    /// one per turn (invalidation removes the entry), so duplicates mean an
    /// interrupted invalidation whose reconciliation evidence cannot
    /// establish which snapshot belongs to the current conversation branch.
    /// First-wins selection would restore the abandoned branch's workspace
    /// while the transcript kept the redone branch, so the caller must stop.
    Ambiguous,
}

/// Shared "rewind to turn N" target selection for BOTH the GUI and CLI
/// rewind orchestrators (prevents logic drift — PR #1025 review round-34
/// P1-2): "rewind to turn N" restores the Turn snapshot of turn N+1; a
/// same-number duplicate is reported as [`RewindTurnSnapshot::Ambiguous`]
/// instead of silently selecting the first-created entry.
pub fn resolve_rewind_turn_snapshot(
    entries: &[CheckpointMeta],
    keep_turns: u32,
) -> RewindTurnSnapshot {
    // "Rewind to turn N" = restore the snapshot taken before turn N+1 was
    // written; N=0 = restore the turn-1 snapshot.
    let target_turn = keep_turns + 1;
    let mut matches = entries
        .iter()
        .filter(|entry| entry.kind == CheckpointKind::Turn && entry.turn == Some(target_turn));
    match (matches.next(), matches.next()) {
        (Some(entry), None) => RewindTurnSnapshot::Exact(entry.clone()),
        (None, _) => RewindTurnSnapshot::Missing,
        (Some(_), Some(_)) => RewindTurnSnapshot::Ambiguous,
    }
}

/// Shared stale Turn reconciliation pass for BOTH GUI and CLI rewind
/// orchestrators (prevents logic drift). Returns deferred ref cleanups for the
/// caller to `finish()` after dropping the rewind admission guard; each cleanup
/// is produced and collected before any later fallible step can fail.
/// `current_messages` is the session's current transcript; records whose kept
/// prefix cannot be positively matched skip invalidation conservatively.
pub fn reconcile_stale_turn_checkpoints_deferred(
    ledger_root: &Path,
    records: &[crate::features::sessions::RewoundTurnsRecord],
    current_messages: &[deepseek_tui::models::Message],
    current_turns: u32,
) -> Vec<CheckpointRefCleanup> {
    let mut cleanups = Vec::new();
    for record in records {
        if !should_reconcile_stale_turn(record, current_messages, current_turns) {
            continue;
        }
        let Ok(moment) = chrono::DateTime::parse_from_rfc3339(&record.rewound_at) else {
            eprintln!(
                "[checkpoints] rewind record timestamp unparseable; skipping that stale record"
            );
            continue;
        };
        match invalidate_stale_turn_checkpoints_deferred(
            ledger_root,
            record.kept_turns,
            moment.timestamp(),
        ) {
            Ok((_, cleanup)) => cleanups.push(cleanup),
            Err(error) => {
                eprintln!("[checkpoints] stale checkpoint reconciliation failed: {error:#}");
            }
        }
    }
    cleanups
}

/// Retry PreRestore binding for forward rewind.
///
/// If a previous rewind attempt for the same `keep_turns` restored code to
/// `P1` (bound in `prev.pre_restore_checkpoint_id`) and crashed before its
/// transcript truncate committed (`prev.original_revision` still matches the
/// current untruncated transcript), the current attempt's fresh PreRestore
/// snapshot `P2` was taken from the tree left behind by that attempt. Binding
/// `P2` to the sidecar would make undo restore the post-rewind tree instead of
/// `W0` — but only when the workspace still equals the tree the previous
/// attempt restored (`workspace_matches_target`). If the user edited the
/// workspace between attempts (or the check cannot prove the prior state is
/// still in effect), `P2` really captures the current pre-rewind state and is
/// returned as the default; rebinding prior `P1` would discard those edits.
///
/// Otherwise return `P1` only when it is still a live `PreRestore` entry in
/// `entries` (pass post-restore live entries) and a code restore ran
/// (`default_id`). If an uncommitted retry record has `Some(P1)` but P1 is no
/// longer live, return `Err` rather than falling back to `default_id` (`P2`
/// snapshots the already-restored post-rewind tree, not original `W0`).
/// `default_id` fallback applies only to fresh rewinds, non-retry records,
/// workspace-diverged retries, or prior conversation-only records
/// (`pre_restore_checkpoint_id: None`, where `P2` really is `W0`).
///
/// PR #1025 review 6585027595 P2 (repeated failures): every further failed
/// retry appends ANOTHER pending record whose fresh PreRestore re-snapshots
/// the already-restored tree. Newest-first matching alone would bind that
/// record and Undo would restore the rewound tree with the original
/// transcript, so a matching record whose bound checkpoint's tree equals the
/// rewind's `target_commit` (via `checkpoint_trees_match` over `ledger_root`)
/// is skipped and the older original binding is carried. A user edit between
/// failures is unaffected: the edited binding's tree no longer matches the
/// target, so it still wins.
pub fn resolve_retry_pre_restore_id(
    prev_records: &[crate::features::sessions::RewoundTurnsRecord],
    keep_turns: u32,
    current_revision: Option<&str>,
    entries: &[CheckpointMeta],
    default_id: Option<String>,
    workspace_matches_target: bool,
    ledger_root: &Path,
    target_commit: Option<&str>,
) -> Result<Option<String>> {
    if !workspace_matches_target {
        return Ok(default_id);
    }
    let (Some(current_revision), Some(_)) = (current_revision, default_id.as_ref()) else {
        return Ok(default_id);
    };
    for prev in prev_records.iter().rev() {
        if prev.kept_turns != keep_turns
            || prev.original_revision.is_empty()
            || prev.original_revision != current_revision
        {
            continue;
        }
        if let Some(bound_id) = prev.pre_restore_checkpoint_id.as_ref() {
            // PR #1025 review 6585027595 P2: a repeated post-restore failure
            // appends another pending record whose fresh PreRestore snapshots
            // the ALREADY-RESTORED tree. Such a record does not carry a user
            // edit — it re-binds the restored state — so it is skipped and
            // the OLDER original binding is carried.
            if record_binds_target_tree(ledger_root, entries, bound_id, target_commit) {
                continue;
            }
            if entries
                .iter()
                .any(|entry| entry.kind == CheckpointKind::PreRestore && &entry.id == bound_id)
            {
                return Ok(Some(bound_id.clone()));
            }
            bail!(
                "prior uncommitted rewind's pre-restore checkpoint is no longer in the index; refusing to bind the already-restored tree as undo rollback point"
            );
        }
    }
    Ok(default_id)
}

/// The latest matching prior retry record's PreRestore id WHEN it is still a
/// live `PreRestore` entry in `entries`. Used by rewind orchestrators to add
/// P1 to a fresh restore's preserve set (and to check early liveness) before
/// running `resolve_retry_pre_restore_id`. Matching mirrors the resolver:
/// same `keep_turns` and non-empty `original_revision` equal to the current
/// revision; the first such record carrying a binding decides the answer (a
/// missing live P1 returns `None` rather than falling back to an older
/// record). Records binding the already-restored target tree are skipped
/// (PR #1025 review 6585027595 P2: carry the original binding across repeated
/// post-restore failures).
pub fn matching_retry_pre_restore_id(
    prev_records: &[crate::features::sessions::RewoundTurnsRecord],
    keep_turns: u32,
    current_revision: Option<&str>,
    entries: &[CheckpointMeta],
    ledger_root: &Path,
    target_commit: Option<&str>,
) -> Option<String> {
    let current_revision = current_revision?;
    for prev in prev_records.iter().rev() {
        if prev.kept_turns != keep_turns
            || prev.original_revision.is_empty()
            || prev.original_revision != current_revision
        {
            continue;
        }
        let Some(bound_id) = prev.pre_restore_checkpoint_id.as_ref() else {
            continue;
        };
        if record_binds_target_tree(ledger_root, entries, bound_id, target_commit) {
            continue;
        }
        if entries
            .iter()
            .any(|entry| entry.kind == CheckpointKind::PreRestore && &entry.id == bound_id)
        {
            return Some(bound_id.clone());
        }
        return None;
    }
    None
}

/// Newest matching prior retry record's bound PreRestore id (if any): same
/// kept turn count and non-empty `original_revision` equal to the current
/// transcript revision. Shared by BOTH rewind orchestrators (GUI + CLI) for
/// the pre-restore liveness precheck — the file-local copies this replaces
/// could not skip records binding the already-restored tree, so a repeated
/// failure's record answered the precheck and refused the carried original
/// (PR #1025 review 6585027595 P2). Used to fail BEFORE restore when a prior
/// uncommitted retry's rollback point is no longer live; a still-live binding
/// is pinned through the restore's PreRestore eviction via
/// [`matching_retry_pre_restore_id`].
pub fn matching_prior_retry_bound_id<'a>(
    prev_records: &'a [crate::features::sessions::RewoundTurnsRecord],
    keep_turns: u32,
    current_revision: Option<&str>,
    entries: &[CheckpointMeta],
    ledger_root: &Path,
    target_commit: Option<&str>,
) -> Option<&'a str> {
    let current_revision = current_revision?;
    prev_records.iter().rev().find_map(|prev| {
        if prev.kept_turns != keep_turns
            || prev.original_revision.is_empty()
            || prev.original_revision != current_revision
        {
            return None;
        }
        let bound_id = prev.pre_restore_checkpoint_id.as_deref()?;
        if record_binds_target_tree(ledger_root, entries, bound_id, target_commit) {
            return None;
        }
        Some(bound_id)
    })
}

/// Whether two checkpoint commits (or any commit-ish) resolve to the same tree
/// in the session's shadow repo. Used to prove a retry's fresh PreRestore was
/// taken from the same workspace tree the prior attempt restored; any git
/// failure (bad object, missing repo) returns `false` (fail closed: do not
/// rebind prior P1 without positive evidence).
pub fn checkpoint_trees_match(ledger_root: &Path, commit_a: &str, commit_b: &str) -> bool {
    // 同一 fail-closed 契约：形状非法（手工构造索引的 commit 槽位）的值不进
    // rev-parse argv，直接按「不匹配」处理。
    if !is_valid_commit_sha(commit_a) || !is_valid_commit_sha(commit_b) {
        return false;
    }
    let repo = repo_dir(ledger_root);
    let tree_of = |commit: &str| -> Option<String> {
        let output = git_ref(&repo, &["rev-parse", &format!("{commit}^{{tree}}")]).ok()?;
        if !output.status.success() {
            return None;
        }
        let tree = String::from_utf8_lossy(&output.stdout).trim().to_string();
        (!tree.is_empty()).then_some(tree)
    };
    match (tree_of(commit_a), tree_of(commit_b)) {
        (Some(tree_a), Some(tree_b)) => tree_a == tree_b,
        _ => false,
    }
}

/// PR #1025 review 6585027595 P2: whether `bound_id` names a live PreRestore
/// entry whose tree equals the rewind's target tree. Such a record binds the
/// ALREADY-RESTORED state — the shape a repeated post-restore failure
/// appends — not a user edit, so the binding resolvers skip it and carry the
/// older original binding. Inert when no target commit is known
/// (conversation-only flows) and fail-closed to `false` when the bound entry
/// is not a live PreRestore or its tree cannot be compared: the callers'
/// liveness arms still govern those shapes unchanged.
fn record_binds_target_tree(
    ledger_root: &Path,
    entries: &[CheckpointMeta],
    bound_id: &str,
    target_commit: Option<&str>,
) -> bool {
    let Some(target_commit) = target_commit else {
        return false;
    };
    let Some(entry) = entries
        .iter()
        .find(|entry| entry.kind == CheckpointKind::PreRestore && entry.id == bound_id)
    else {
        return false;
    };
    checkpoint_trees_match(ledger_root, &entry.commit, target_commit)
}

/// Stale snapshot reconciliation (review finding: invalidation failure or
/// crash residue). `invalidate_turn_checkpoints_after` is cleanup-only and
/// logs failures; a leftover branch snapshot would then preempt the same turn
/// number's alignment anchor under first-wins. The sidecar rewind backup is
/// persisted before the truncation, so the record's existence alone does not
/// prove the truncation committed — only after [`should_reconcile_stale_turn`]
/// rules the truncation effective are, for a rewind (keep_turns, truncation
/// instant), `turn > keep_turns` Turn snapshots created before the truncation
/// instant necessarily from the truncated branch (new-branch same-number
/// snapshots are created after the truncation).
/// `created_at` and the truncation instant are both second-granular: entries
/// created in the same second cannot be attributed, and are treated as
/// truncated-branch entries (the safe direction; see the predicate comment).
/// The rewind precheck calls [`reconcile_stale_turn_checkpoints_deferred`] per
/// record, eventually consistent and self-healing.
///
/// `created_before` is a second-granular timestamp (the parsed
/// `rewound_at` of the backup record).
pub fn invalidate_stale_turn_checkpoints(
    ledger_root: &Path,
    keep_turns: u32,
    created_before: i64,
) -> Result<usize> {
    let (count, cleanup) =
        invalidate_stale_turn_checkpoints_deferred(ledger_root, keep_turns, created_before)?;
    cleanup.finish();
    Ok(count)
}

/// Deferred-cleanup variant of [`invalidate_stale_turn_checkpoints`]; see
/// [`invalidate_turn_checkpoints_after_deferred`].
pub fn invalidate_stale_turn_checkpoints_deferred(
    ledger_root: &Path,
    keep_turns: u32,
    created_before: i64,
) -> Result<(usize, CheckpointRefCleanup)> {
    invalidate_entries_deferred(ledger_root, |entry| {
        entry.kind == CheckpointKind::Turn
            && entry.turn.is_some_and(|turn| turn > keep_turns)
            // <= 故意不收紧为 <：秒级精度下同秒条目无法区分归属，按被截分支
            // 处理是安全方向——误删新分支锚点只让后续回退到该轮降级为仅对话，
            // 漏删被截锚点会重新引入 first-wins 劫持，且该截止随记录固定、
            // 不会被后续和解自动修正。
            && entry.created_at <= created_before
    })
}

/// Slow half of an index invalidation or create eviction: delete each removed
/// checkpoint's `refs/checkpoints/<id>` ref, reclaim any other orphan refs with
/// `sweep_orphan_checkpoint_refs`, and run gc per the create flags — all
/// deliberately kept OUTSIDE the per-ledger index lock and the broad rewind
/// admission flock (git subprocesses can take up to 120 s each).
#[must_use = "checkpoint ref cleanup must be finished so evicted/invalidated refs are reclaimed"]
pub struct CheckpointRefCleanup {
    ledger_root: PathBuf,
    repo: PathBuf,
    ids: Vec<String>,
    run_gc_auto: bool,
    run_gc_now: bool,
    pressure_evicted: usize,
}

impl CheckpointRefCleanup {
    fn new_invalidated(ledger_root: &Path, repo: &Path, ids: Vec<String>) -> Self {
        let run_gc_auto = !ids.is_empty();
        Self {
            ledger_root: ledger_root.to_path_buf(),
            repo: repo.to_path_buf(),
            ids,
            run_gc_auto,
            run_gc_now: false,
            pressure_evicted: 0,
        }
    }

    fn from_create(
        ledger_root: &Path,
        repo: &Path,
        ids: Vec<String>,
        run_gc_auto: bool,
        run_gc_now: bool,
        pressure_evicted: usize,
    ) -> Self {
        Self {
            ledger_root: ledger_root.to_path_buf(),
            repo: repo.to_path_buf(),
            ids,
            run_gc_auto,
            run_gc_now,
            pressure_evicted,
        }
    }

    fn is_empty(&self) -> bool {
        self.ids.is_empty() && !self.run_gc_auto && !self.run_gc_now
    }

    /// Run the best-effort git ref deletions, then the orphan-ref sweep, then
    /// `gc --auto` / `gc --prune=now` per flags, outside locks, and clear `ids`
    /// so `Drop` does not repeat them. Leftover refs still pin trees as gc
    /// reachability roots, so the sweep reclaims missed deletions before
    /// pressure gc runs (the index itself remains authoritative).
    pub fn finish(mut self) {
        if self.is_empty() || !self.repo.join("HEAD").is_file() {
            self.ids.clear();
            return;
        }
        let ids = std::mem::take(&mut self.ids);
        let run_gc_auto = self.run_gc_auto;
        let run_gc_now = self.run_gc_now;
        let pressure_evicted = self.pressure_evicted;
        let failed = ids
            .iter()
            .filter(|id| !delete_checkpoint_ref(&self.repo, id))
            .count();
        if failed > 0 {
            eprintln!(
                "[checkpoints] {failed} checkpoint ref deletion(s) failed in finish; orphan-ref sweep will retry"
            );
        }
        if !ids.is_empty() || run_gc_now {
            sweep_orphan_checkpoint_refs(&self.ledger_root, &self.repo);
        }
        if run_gc_auto {
            let _ = git_ref(&self.repo, &["gc", "--auto", "--quiet"]);
        }
        if run_gc_now {
            let _ = git_ref(&self.repo, &["gc", "--prune=now", "--quiet"]);
            eprintln!(
                "[checkpoints] shadow repo over {}MB budget, pruned {pressure_evicted} oldest entries",
                MAX_SHADOW_REPO_BYTES / 1024 / 1024,
            );
        }
    }
}

impl Drop for CheckpointRefCleanup {
    fn drop(&mut self) {
        // Best-effort ref deletes only (no sweep/gc): covers callers dropped on
        // early return, error or panic before finish(). Runs in a detached
        // thread so the drop path never blocks on git subprocesses (it may run
        // on a Tokio worker when a command future is cancelled). Leftover refs
        // are reclaimed by a later orphan-ref sweep.
        if self.ids.is_empty() || !self.repo.join("HEAD").is_file() {
            return;
        }
        let ids = std::mem::take(&mut self.ids);
        let repo = self.repo.clone();
        let spawned = std::thread::Builder::new()
            .name("pinvou-checkpoint-ref-drop".to_string())
            .spawn(move || {
                for id in &ids {
                    let _ = delete_checkpoint_ref(&repo, id);
                }
            });
        if let Err(error) = spawned {
            eprintln!(
                "[checkpoints] failed to spawn detached checkpoint ref cleanup ({error}); a later orphan-ref sweep will retry"
            );
        }
    }
}

/// Remove matching entries from the index under the per-ledger index lock and
/// return the slow ref cleanup for the caller to finish later. Index is the
/// authoritative list (first-wins alignment reads it), so writing the index
/// before deleting refs is safe: a crash in between leaves orphan refs (which
/// still pin trees in `git gc` as reachability roots) until reclaimed by
/// `sweep_orphan_checkpoint_refs`, `CheckpointRefCleanup::finish`, or the
/// detached delete in `Drop`.
/// Stable partition keeps the original entry order; no matches is an idempotent
/// no-op.
fn invalidate_entries_deferred(
    ledger_root: &Path,
    matches: impl Fn(&CheckpointMeta) -> bool,
) -> Result<(usize, CheckpointRefCleanup)> {
    let (count, ids) = {
        let _index_lock = lock_checkpoint_index(ledger_root)?;
        let mut index = load_index_rmw(ledger_root)?;
        // partition is stable: kept is "the original order minus invalidated entries".
        let (kept, invalidated): (Vec<CheckpointMeta>, Vec<CheckpointMeta>) =
            index.entries.into_iter().partition(|entry| !matches(entry));
        if invalidated.is_empty() {
            return Ok((
                0,
                CheckpointRefCleanup::new_invalidated(
                    ledger_root,
                    &repo_dir(ledger_root),
                    Vec::new(),
                ),
            ));
        }
        index.entries = kept;
        save_index(ledger_root, &index)?;
        (
            invalidated.len(),
            invalidated.into_iter().map(|entry| entry.id).collect(),
        )
    };
    Ok((
        count,
        CheckpointRefCleanup::new_invalidated(ledger_root, &repo_dir(ledger_root), ids),
    ))
}

fn invalidate_entries_if(
    ledger_root: &Path,
    matches: impl Fn(&CheckpointMeta) -> bool,
) -> Result<usize> {
    let (count, cleanup) = invalidate_entries_deferred(ledger_root, matches)?;
    cleanup.finish();
    Ok(count)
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

    /// Round-12 复审 P2:快照路径的 add -A 之后必须紧跟 purge。工作树
    /// `.gitignore` 的否定规则(`!.env`)按 gitignore(5) 优先级压过
    /// info/exclude,会在每个快照把敏感文件重新收进影子 index——一次性
    /// 迁移 purge 只在升级时清一次,挡不住下一轮重入。源码契约钉:删掉
    /// 快照流程里的 purge 调用必须在此变红(restore 路径的 read-tree 后
    /// purge 与 ensure_repo 的迁移 purge 是另两处独立防线,不受影响)。
    #[test]
    fn snapshot_purge_follows_the_add_in_the_capture_flow() {
        let source = include_str!("mod.rs");
        let capture = source
            .split("fn create_checkpoint_preserving_deferred(")
            .nth(1)
            .expect("create_checkpoint_preserving_deferred must exist");
        let capture_body = capture
            .split("\nfn ")
            .next()
            .expect("capture body must be extractable");
        let add = capture_body
            .find("&[\"add\", \"-A\"]")
            .expect("capture must stage through add -A");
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
        let index = load_index(dir.path()).expect("a main-era index must deserialize");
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
            // Write-then-rename over the target: the staging file is created
            // while the target still exists, so its inode differs from the
            // target's — and thus from the stat entry git cached at the
            // previous `add`, provided each path is written at most once
            // between index refreshes (every test here does). Rewriting in
            // place or via remove-then-write is not safe: ext4 hands the
            // just-freed inode right back, so a same-length rewrite landing
            // inside one timestamp tick can match the cached entry exactly
            // (same ino/mtime/size) and git trusts it without re-reading —
            // `add -A` keeps the stale blob and diff/restore assertions fail
            // intermittently (2026-09-18 flake, recurred on Linux in #576's
            // CI).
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
        let file = fs::File::options().write(true).open(&lock).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(stale))
            .unwrap();
        drop(file);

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
            .filter(|name| name.starts_with(".checkpoint-diff-"))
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
            !error.contains(".checkpoint-diff-") && !error.contains("--output"),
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

        exec.write("ok.txt", "v2\n");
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
        let undo = restore_checkpoint(ledger.path(), exec.path(), &target.id).unwrap();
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

        let index = load_index_rmw(ledger.path()).expect("quarantined load");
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

    /// 取证文件按 stem 封顶（MAX_QUARANTINE_EVIDENCE_PER_STEM）：反复损坏的
    /// index 此前每次隔离都会新增一份 `index.json.corrupt-<ts>` 副本且无限
    /// 累积（janitor 只清 `.checkpoint-diff-*`）。预置 6 份旧证据后触发一次
    /// 隔离：总量收到上限内，最旧的副本被清理，最新的旧副本与新证据保留，
    /// 隔离路径本身仍 Ok。
    #[test]
    fn corrupt_index_quarantine_caps_accumulated_evidence() {
        let ledger = TestDir::new("corrupt-cap-ledger");
        fs::create_dir_all(checkpoints_dir(ledger.path())).unwrap();
        let stale_names = [
            "index.json.corrupt-20250101T000001.000000001",
            "index.json.corrupt-20250101T000002.000000002",
            "index.json.corrupt-20250101T000003.000000003",
            "index.json.corrupt-20250101T000004.000000004",
            "index.json.corrupt-20250101T000005.000000005",
            "index.json.corrupt-20250101T000006.000000006",
        ];
        for (index, stale) in stale_names.iter().enumerate() {
            fs::write(
                checkpoints_dir(ledger.path()).join(stale),
                format!("stale {index}"),
            )
            .unwrap();
        }
        fs::write(index_path(ledger.path()), b"{ not valid json !!!").unwrap();

        let index = load_index_rmw(ledger.path()).expect("quarantined load");
        assert!(index.entries.is_empty(), "quarantine still rebuilds empty");

        let remaining: Vec<String> = fs::read_dir(checkpoints_dir(ledger.path()))
            .unwrap()
            .flatten()
            .filter_map(|entry| entry.file_name().to_str().map(String::from))
            .filter(|name| name.starts_with("index.json.corrupt-"))
            .collect();
        assert!(
            remaining.len() <= 5,
            "per-stem evidence must be capped at 5 total: {remaining:?}"
        );
        assert!(
            !checkpoints_dir(ledger.path()).join(stale_names[0]).exists(),
            "the oldest evidence must be pruned"
        );
        assert!(
            !checkpoints_dir(ledger.path()).join(stale_names[1]).exists(),
            "the second-oldest evidence must be pruned"
        );
        assert!(
            checkpoints_dir(ledger.path()).join(stale_names[5]).exists(),
            "the newest stale evidence must survive"
        );
        assert!(
            !index_path(ledger.path()).exists(),
            "the corrupt index itself stays quarantined"
        );
    }

    /// 手工构造的 index（`--index-output=…` 塞进 commit 槽位）必须在任何 git
    /// argv 派生前 fail-closed：恢复以专用类型拒绝（downcast 断言，不执行
    /// git），树比对按「不匹配」处理。
    #[test]
    fn crafted_index_commit_ref_is_refused_before_any_git() {
        let ledger = TestDir::new("crafted-commit-ledger");
        let exec = TestDir::new("crafted-commit-exec");
        exec.write("a.txt", "a\n");
        fs::create_dir_all(checkpoints_dir(ledger.path())).unwrap();
        let crafted_commit = "--index-output=/tmp/evil";
        save_index(
            ledger.path(),
            &CheckpointIndex {
                version: 1,
                entries: vec![CheckpointMeta {
                    id: "c1-1".to_string(),
                    turn: Some(1),
                    kind: CheckpointKind::Turn,
                    label: "crafted".to_string(),
                    commit: crafted_commit.to_string(),
                    created_at: 1,
                }],
            },
        )
        .unwrap();

        // 恢复/回退路径：在任何子进程派生前拒绝（错误类型可精确 downcast）。
        let error = restore_checkpoint(ledger.path(), exec.path(), "c1-1")
            .expect_err("a crafted commit ref must refuse the restore");
        assert!(
            error.downcast_ref::<InvalidCheckpointCommitRef>().is_some(),
            "the refusal must carry the typed commit-shape error: {error:?}"
        );
        assert!(
            error.to_string().contains("--index-output=/tmp/evil"),
            "the refusal quotes the refused value for diagnosis: {error}"
        );

        // 树比对：形状非法按「不匹配」处理（fail-closed），不派生 git。
        assert!(
            !checkpoint_trees_match(ledger.path(), crafted_commit, "0".repeat(40).as_str()),
            "a crafted commit side must refuse the tree comparison"
        );

        // 形状闸本身：40 位/64 位小写十六进制合法；大写、短值、选项形态拒绝。
        assert!(is_valid_commit_sha(&"a".repeat(40)));
        assert!(is_valid_commit_sha(&"f".repeat(64)));
        assert!(!is_valid_commit_sha(&"A".repeat(40)));
        assert!(!is_valid_commit_sha(&"a".repeat(39)));
        assert!(!is_valid_commit_sha(crafted_commit));
        assert!(!is_valid_commit_sha(""));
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
        exec.write("ok.txt", "v2\n");
        exec.write(".env", "SECRET=current\n");
        let diff = diff_checkpoint(ledger.path(), exec.path(), "c1-1", true).unwrap();
        assert!(
            diff.changes.iter().all(|change| change.path != ".env"),
            "敏感条目不得出现在变更清单: {:?}",
            diff.changes
        );
        assert!(diff.changes.iter().any(|change| change.path == "ok.txt"));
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
        exec.write("ok.txt", "v2\n");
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
        // The spill file must not outlive the call: `.checkpoint-diff-*.tmp`
        // holds the UNFILTERED diff (secret sections included), so a leftover
        // is plaintext residue beside the shadow repo. Guards both the
        // DiffSpill drop and the spill's placement under the ledger (a
        // regression to a shared temp dir would also fail the read-dir here).
        let spills: Vec<String> = fs::read_dir(ledger.path().join("checkpoints"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".checkpoint-diff-"))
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
    fn stale_diff_spill_files_are_reaped() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("spill-reap-ledger");
        let exec = TestDir::new("spill-reap-exec");
        exec.write("a.txt", "v1\n");
        let dir = ledger.path().join("checkpoints");
        fs::create_dir_all(&dir).unwrap();
        let stale = dir.join(".checkpoint-diff-1-100.tmp");
        fs::write(&stale, b"stale unfiltered diff").unwrap();
        let fresh = dir.join(".checkpoint-diff-1-200.tmp");
        fs::write(&fresh, b"live diff").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        fs::OpenOptions::new()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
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
        let undo = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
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

    /// Review MAJOR fix: deferred invalidation commits the index RMW first
    /// (fast, authoritative) and returns the slow external git ref deletion +
    /// gc as a cleanup the orchestrator runs after dropping the broad rewind
    /// admission flock.
    #[test]
    fn deferred_invalidation_commits_index_first_and_cleans_refs_on_finish() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("deferred-inval-ledger");
        let exec = TestDir::new("deferred-inval-exec");
        exec.write("a.txt", "0\n");
        let _t1 = create_checkpoint(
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
        let (removed, cleanup) =
            invalidate_turn_checkpoints_after_deferred(ledger.path(), 1).unwrap();
        assert_eq!(removed, 1);
        assert!(
            list_checkpoints(ledger.path())
                .unwrap()
                .iter()
                .all(|entry| entry.id != t2.id),
            "the index RMW must land before returning the deferred cleanup"
        );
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
        assert!(
            ref_exists(&t2.id),
            "the slow git ref deletion must be deferred until cleanup.finish()"
        );
        cleanup.finish();
        assert!(
            !ref_exists(&t2.id),
            "cleanup.finish() must delete the deferred ref"
        );
    }

    /// Review MAJOR fix: index RMW uses the dedicated per-ledger lock (not
    /// the global sidecar admission flock); holding it must park a second
    /// ledger mutation until release.
    #[test]
    fn checkpoint_index_lock_serializes_per_ledger_rmw() {
        let ledger = TestDir::new("index-lock-ledger");
        let held = lock_checkpoint_index(ledger.path()).expect("hold index lock");
        let worker_ledger = ledger.path().to_path_buf();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = started_tx.send(());
            invalidate_turn_checkpoints_after_deferred(&worker_ledger, 0)
                .expect("index mutation after release");
        });
        started_rx.recv().expect("worker started");
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            !worker.is_finished(),
            "a second per-ledger index mutation must wait on the index lock"
        );
        drop(held);
        worker.join().expect("no panic");
        assert!(
            checkpoint_index_lock_path(ledger.path()).exists(),
            "the per-ledger lock file lives beside the ledger index"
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
    fn test_message(role: &str, text: &str) -> deepseek_tui::models::Message {
        deepseek_tui::models::Message {
            role: role.into(),
            content: vec![deepseek_tui::models::ContentBlock::Text {
                text: text.to_string(),
                cache_control: None,
            }],
        }
    }

    fn stale_record(
        original_revision: &str,
        kept_turns: u32,
        pre_restore: Option<&str>,
    ) -> crate::features::sessions::RewoundTurnsRecord {
        stale_record_with_truncated(original_revision, kept_turns, pre_restore, "truncated-rev")
    }

    fn stale_record_with_truncated(
        original_revision: &str,
        kept_turns: u32,
        pre_restore: Option<&str>,
        truncated_revision: &str,
    ) -> crate::features::sessions::RewoundTurnsRecord {
        crate::features::sessions::RewoundTurnsRecord {
            rewound_at: chrono::DateTime::from_timestamp(now_seconds() + 60, 0)
                .expect("valid timestamp")
                .to_rfc3339(),
            original_revision: original_revision.to_string(),
            kept_turns,
            pre_restore_checkpoint_id: pre_restore.map(str::to_string),
            kept_message_count: 0,
            truncated_revision: truncated_revision.to_string(),
            removed_messages: Vec::new(),
        }
    }

    #[test]
    fn should_reconcile_stale_turn_requires_committed_truncation_evidence() {
        let prefix = vec![test_message("user", "u1"), test_message("assistant", "a1")];
        let removed = vec![test_message("user", "u2"), test_message("assistant", "a2")];
        let prefix_revision = crate::features::sessions::transcript_revision(&prefix).unwrap();
        let mut committed_shape =
            stale_record_with_truncated("orig-rev", 2, Some("P1"), &prefix_revision);
        committed_shape.kept_message_count = prefix.len();
        committed_shape.removed_messages = removed.clone();

        let untruncated: Vec<_> = prefix
            .iter()
            .cloned()
            .chain(removed.iter().cloned())
            .collect();
        assert!(
            !should_reconcile_stale_turn(&committed_shape, &untruncated, 4),
            "still-untruncated original transcript (kept prefix + removed suffix): truncation never committed — live turn snapshots must NOT be invalidated"
        );
        assert!(
            should_reconcile_stale_turn(&committed_shape, &prefix, 1),
            "positive evidence (kept prefix hashes to truncated_revision): stale cleanup proceeds"
        );
        let mut appended = prefix.clone();
        appended.push(test_message("user", "u3"));
        appended.push(test_message("assistant", "a3"));
        assert!(
            should_reconcile_stale_turn(&committed_shape, &appended, 2),
            "prefix match survives a later new turn appended after truncation: stale cleanup still proceeds"
        );
        let mut edited = prefix.clone();
        edited[0] = test_message("user", "u1-edited");
        assert!(
            !should_reconcile_stale_turn(&committed_shape, &edited, 1),
            "edited prefix is not committed-truncation evidence: skip conservatively"
        );
        let mut legacy_zero = stale_record("orig-rev", 2, None);
        legacy_zero.kept_message_count = 0;
        assert!(
            !should_reconcile_stale_turn(&legacy_zero, &prefix, 1),
            "legacy record without kept_message_count conservatively skips invalidation"
        );
        let untruncated_orphan = stale_record_with_truncated("orig-rev", 2, Some("P1"), "");
        assert!(
            !should_reconcile_stale_turn(&untruncated_orphan, &prefix, 1),
            "an orphan record without truncated_revision must never authorize invalidation"
        );
        let mut too_long = committed_shape;
        too_long.kept_message_count = prefix.len() + 1;
        assert!(
            !should_reconcile_stale_turn(&too_long, &prefix, 1),
            "kept_message_count beyond the current transcript is not evidence"
        );
    }

    /// PR #1025 review P2: a RECORDED empty prefix (kept_message_count == 0
    /// with the REAL empty-prefix revision and the removed suffix recorded) is
    /// committed-truncation evidence, not the legacy shape. Rewinding a
    /// transcript that starts with a user message records exactly this shape;
    /// treating zero as "missing evidence" left the abandoned branch's Turn-1
    /// snapshot alive next to the new branch's own Turn-1 snapshot, and
    /// first-wins selection restored the abandoned workspace.
    #[test]
    fn should_reconcile_stale_turn_accepts_a_recorded_zero_prefix() {
        let removed = vec![test_message("user", "u1"), test_message("assistant", "a1")];
        let empty_revision = crate::features::sessions::transcript_revision(&[]).unwrap();
        let mut recorded_zero =
            stale_record_with_truncated("orig-rev", 0, Some("P1"), &empty_revision);
        recorded_zero.kept_message_count = 0;
        recorded_zero.removed_messages = removed.clone();

        assert!(
            should_reconcile_stale_turn(&recorded_zero, &[], 0),
            "the truncation committed and nothing was appended: the empty transcript is evidence"
        );
        let rebased = vec![test_message("user", "a different first turn")];
        assert!(
            should_reconcile_stale_turn(&recorded_zero, &rebased, 1),
            "a different new first turn after the recorded zero proves the truncation committed: \
             the abandoned branch's snapshots must be invalidated"
        );
        // The ambiguous leg stays conservative: a new first turn whose content
        // equals the removed original is indistinguishable from "never
        // truncated" and skips (the planner refuses the ambiguous restore).
        assert!(
            !should_reconcile_stale_turn(&recorded_zero, &removed, 1),
            "identical-content first turn is ambiguous: skip"
        );
    }

    /// Round-34 P1-2: a LEGACY record from the era that persisted a real
    /// `truncated_revision` but no `kept_message_count` (serde-defaulted to
    /// 0) must still reconcile through the era's own truncation boundary:
    /// the kept prefix was the first `kept_turns` complete turns, whose end
    /// is the (kept_turns+1)-th user-turn prompt index — the exact cut the
    /// truncation wrote (`truncate_to_user_turn_locked` splits at
    /// `turn_prompt_indices[keep_turns]`). Without this leg the abandoned
    /// branch's same-number Turn snapshots survive a redone conversation
    /// forever, and first-wins snapshot selection restored the abandoned
    /// workspace (PR #1025 review round-34 P1-2). The untruncated-original
    /// exclusion still applies to the reconstructed boundary, and any
    /// unverifiable shape keeps skipping conservatively.
    #[test]
    fn should_reconcile_stale_turn_verifies_legacy_prefix_evidence_at_the_turn_boundary() {
        let prefix = vec![test_message("user", "u1"), test_message("assistant", "a1")];
        let removed = vec![test_message("user", "u2"), test_message("assistant", "a2")];
        let prefix_revision = crate::features::sessions::transcript_revision(&prefix).unwrap();
        // Legacy shape: truncated_revision present, kept_message_count
        // missing (0), kept_turns = 1, removed suffix recorded.
        let mut legacy = stale_record_with_truncated("orig-rev", 1, None, &prefix_revision);
        legacy.kept_message_count = 0;
        legacy.removed_messages = removed.clone();

        // Turns 2+ redone with DIFFERENT content after an upgraded record:
        // the boundary prefix matches the recorded revision and the removed
        // suffix is absent — positive committed-truncation evidence.
        let redone: Vec<_> = prefix
            .iter()
            .cloned()
            .chain([
                test_message("user", "u2-redone"),
                test_message("assistant", "a2-redone"),
            ])
            .collect();
        assert!(
            should_reconcile_stale_turn(&legacy, &redone, 2),
            "legacy prefix evidence verified at the turn boundary: the abandoned branch's snapshots must be invalidated"
        );

        // The still-untruncated original (removed suffix still present right
        // after the kept prefix) must keep skipping: truncation never
        // committed, the branch's snapshots are live.
        let untruncated: Vec<_> = prefix
            .iter()
            .cloned()
            .chain(removed.iter().cloned())
            .collect();
        assert!(
            !should_reconcile_stale_turn(&legacy, &untruncated, 2),
            "an untruncated original must not read as committed-truncation evidence"
        );

        // An edited kept prefix hashes differently at the boundary: skip.
        let mut edited = redone.clone();
        edited[0] = test_message("user", "u1-edited");
        assert!(
            !should_reconcile_stale_turn(&legacy, &edited, 2),
            "an edited kept prefix is not committed-truncation evidence"
        );

        // A transcript without the recorded (kept_turns+1)-th turn has no
        // boundary to verify: skip.
        assert!(
            !should_reconcile_stale_turn(&legacy, &prefix, 1),
            "no boundary to verify: skip conservatively"
        );
    }

    /// Round-34 P1-2: the shared "rewind to turn N" snapshot selection both
    /// orchestrators must use. Two same-number Turn entries mean an
    /// interrupted invalidation; first-wins would restore the abandoned
    /// branch's workspace, so the ambiguity is reported to the caller
    /// instead of silently selecting.
    #[test]
    fn rewind_turn_snapshot_selection_refuses_ambiguous_duplicates() {
        fn turn_meta(id: &str, turn: u32, created_at: i64) -> CheckpointMeta {
            CheckpointMeta {
                id: id.to_string(),
                turn: Some(turn),
                kind: CheckpointKind::Turn,
                label: String::new(),
                commit: format!("commit-{id}"),
                created_at,
            }
        }
        let entries = vec![
            turn_meta("t1", 1, 10),
            turn_meta("t2-old", 2, 20),
            turn_meta("t2-new", 2, 30),
            turn_meta("t3", 3, 40),
            CheckpointMeta {
                id: "pr".to_string(),
                turn: Some(2),
                kind: CheckpointKind::PreRestore,
                label: String::new(),
                commit: "commit-pr".to_string(),
                created_at: 35,
            },
        ];
        match resolve_rewind_turn_snapshot(&entries, 2) {
            RewindTurnSnapshot::Exact(meta) => {
                assert_eq!(
                    meta.id, "t3",
                    "exactly one Turn entry for turn 3: select it"
                );
            }
            other => panic!("single Turn entry must resolve Exact, got {other:?}"),
        }
        match resolve_rewind_turn_snapshot(&entries, 1) {
            RewindTurnSnapshot::Ambiguous => {}
            other => panic!(
                "two same-number Turn entries must refuse as Ambiguous, got {other:?} \
                 (first-wins would restore the abandoned branch)"
            ),
        }
        match resolve_rewind_turn_snapshot(&entries, 3) {
            RewindTurnSnapshot::Missing => {}
            other => panic!("a turn without any Turn entry must report Missing, got {other:?}"),
        }
    }

    /// Round-34 P2-5: the PENDING binding record (what
    /// `SessionStore::record_pending_rewind_binding` writes on a post-restore
    /// failure) must drive the retry rebind exactly like an uncommitted
    /// truncation record: the preserve leg pins the original PreRestore
    /// through the fresh restore's eviction, the resolver rebinds it when the
    /// retried restore's tree still matches the target, and a diverged
    /// workspace keeps the fresh snapshot. Without the evidence, the retry
    /// bound its own fresh PreRestore — a snapshot of the ALREADY-RESTORED
    /// tree — and Undo could no longer reach the original workspace.
    #[test]
    fn pending_rewind_binding_record_drives_the_retry_rebind() {
        let current_revision = "rev-of-untruncated";
        let mut pending = stale_record_with_truncated(current_revision, 2, Some("P2"), "");
        // The pending shape: no committed-truncation evidence.
        pending.kept_message_count = 0;
        pending.removed_messages = Vec::new();
        let entries = vec![
            CheckpointMeta {
                id: "P2".to_string(),
                turn: None,
                kind: CheckpointKind::PreRestore,
                label: String::new(),
                commit: "c-p2".to_string(),
                created_at: 1,
            },
            CheckpointMeta {
                id: "P3".to_string(),
                turn: None,
                kind: CheckpointKind::PreRestore,
                label: String::new(),
                commit: "c-p3".to_string(),
                created_at: 2,
            },
        ];
        // Preserve leg: P2 survives the retry restore's PreRestore eviction.
        // The carry filter is inert here (no target commit passed): see the
        // sibling resolver tests for the target-tree carry behavior.
        assert_eq!(
            matching_retry_pre_restore_id(
                std::slice::from_ref(&pending),
                2,
                Some(current_revision),
                &entries,
                std::path::Path::new("/unused-by-inert-target-filter"),
                None,
            ),
            Some("P2".to_string()),
            "the pending record must pin the original rollback point on the retry"
        );
        // Resolve leg, workspace still matching the target: rebind P2.
        assert_eq!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&pending),
                2,
                Some(current_revision),
                &entries,
                Some("P3".to_string()),
                true,
                std::path::Path::new("/unused-by-inert-target-filter"),
                None,
            )
            .expect("resolve"),
            Some("P2".to_string()),
            "the retry must rebind the original PreRestore so Undo reaches the original tree"
        );
        // Resolve leg, workspace edited between attempts: keep the fresh P3.
        assert_eq!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&pending),
                2,
                Some(current_revision),
                &entries,
                Some("P3".to_string()),
                false,
                std::path::Path::new("/unused-by-inert-target-filter"),
                None,
            )
            .expect("resolve"),
            Some("P3".to_string()),
            "a diverged workspace must not be overwritten by a stale binding"
        );

        // The pending shape carries no committed-truncation evidence: the
        // stale-Turn reconciler must skip it (its SessionStore-side writer is
        // `record_pending_rewind_binding`; the skip is pinned here because a
        // sessions-side call would complete a cross-feature import cycle the
        // architecture guard forbids).
        let transcript = vec![test_message("user", "u1"), test_message("assistant", "a1")];
        assert!(
            !should_reconcile_stale_turn(&pending, &transcript, 1),
            "the pending binding record must never read as committed-truncation evidence"
        );
    }

    #[test]
    fn resolve_retry_pre_restore_id_binds_p1_only_on_uncommitted_retry() {
        // The target-tree carry filter is inert here: no target commit is
        // passed (None), so the ledger root is never consulted and the
        // synthetic commit shas below never reach a git subprocess.
        let unused_ledger = std::path::Path::new("/unused-by-inert-target-filter");
        let p1_meta = CheckpointMeta {
            id: "P1".to_string(),
            turn: None,
            kind: CheckpointKind::PreRestore,
            label: String::new(),
            commit: "c1".to_string(),
            created_at: 1,
        };
        let p2_meta = CheckpointMeta {
            id: "P2".to_string(),
            turn: None,
            kind: CheckpointKind::PreRestore,
            label: String::new(),
            commit: "c2".to_string(),
            created_at: 2,
        };
        let entries = vec![p1_meta, p2_meta];
        let prev = stale_record("orig-rev", 5, Some("P1"));

        assert_eq!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                5,
                Some("orig-rev"),
                &entries,
                Some("P2".to_string()),
                true,
                unused_ledger,
                None,
            )
            .unwrap(),
            Some("P1".to_string()),
            "uncommitted prior rewind with untouched workspace: retry must rebind P1 (snapshot of original W0), not fresh P2"
        );
        assert_eq!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                5,
                Some("orig-rev"),
                &entries,
                Some("P2".to_string()),
                false,
                unused_ledger,
                None,
            )
            .unwrap(),
            Some("P2".to_string()),
            "workspace edited between failed attempt and retry: P2 captures the current state and must not be replaced by stale P1"
        );
        assert_eq!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                5,
                Some("post-truncate"),
                &entries,
                Some("P2".to_string()),
                true,
                unused_ledger,
                None,
            )
            .unwrap(),
            Some("P2".to_string()),
            "committed previous rewind: bind the new PreRestore default"
        );
        assert!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                5,
                Some("orig-rev"),
                &entries[1..],
                Some("P2".to_string()),
                true,
                unused_ledger,
                None,
            )
            .is_err(),
            "P1 missing from index on uncommitted retry must error, never fall back to P2 (post-rewind tree)"
        );
        assert_eq!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                4,
                Some("orig-rev"),
                &entries,
                Some("P2".to_string()),
                true,
                unused_ledger,
                None,
            )
            .unwrap(),
            Some("P2".to_string()),
            "different keep_turns is a different rewind target, not a retry"
        );
        assert_eq!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                5,
                Some("orig-rev"),
                &entries,
                None,
                true,
                unused_ledger,
                None,
            )
            .unwrap(),
            None,
            "conversation-only rewind (no code restore) never binds a PreRestore"
        );
        let mut conv_only_prev = prev.clone();
        conv_only_prev.pre_restore_checkpoint_id = None;
        assert_eq!(
            resolve_retry_pre_restore_id(
                std::slice::from_ref(&conv_only_prev),
                5,
                Some("orig-rev"),
                &entries,
                Some("P2".to_string()),
                true,
                unused_ledger,
                None,
            )
            .unwrap(),
            Some("P2".to_string()),
            "prior conversation-only attempt had no P1: default P2 was minted from W0 and is safe"
        );
    }

    #[test]
    fn matching_retry_pre_restore_id_requires_live_p1_and_matching_evidence() {
        // Inert carry filter (no target commit): see the sibling resolver test.
        let unused_ledger = std::path::Path::new("/unused-by-inert-target-filter");
        let p1_meta = CheckpointMeta {
            id: "P1".to_string(),
            turn: None,
            kind: CheckpointKind::PreRestore,
            label: String::new(),
            commit: "c1".to_string(),
            created_at: 1,
        };
        let entries = vec![p1_meta];
        let prev = stale_record("orig-rev", 5, Some("P1"));

        assert_eq!(
            matching_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                5,
                Some("orig-rev"),
                &entries,
                unused_ledger,
                None,
            ),
            Some("P1".to_string())
        );
        assert_eq!(
            matching_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                5,
                Some("orig-rev"),
                &[],
                unused_ledger,
                None,
            ),
            None,
            "P1 must be a live PreRestore entry"
        );
        assert_eq!(
            matching_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                4,
                Some("orig-rev"),
                &entries,
                unused_ledger,
                None,
            ),
            None,
            "different keep_turns is not the same retry"
        );
        assert_eq!(
            matching_retry_pre_restore_id(
                std::slice::from_ref(&prev),
                5,
                None,
                &entries,
                unused_ledger,
                None,
            ),
            None,
            "revision unavailable is not positive evidence"
        );
        let mut older_live = prev.clone();
        older_live.pre_restore_checkpoint_id = Some("P0".to_string());
        let mut newer_stale = prev.clone();
        newer_stale.pre_restore_checkpoint_id = Some("P-missing".to_string());
        assert_eq!(
            matching_retry_pre_restore_id(
                &[older_live, newer_stale],
                5,
                Some("orig-rev"),
                &entries,
                unused_ledger,
                None,
            ),
            None,
            "the latest matching record decides; a missing live P1 must not fall back to an older record"
        );
    }

    /// PR #1025 review 6585027595 P2 (repeat post-restore failures): two
    /// failed attempts append TWO pending records — the first binds the
    /// ORIGINAL tree (P1), the second binds the ALREADY-RESTORED tree (its
    /// fresh PreRestore P2 snapshots the same tree the rewind target holds).
    /// The binding resolvers must carry the original valid binding: scanning
    /// newest-first, a record whose bound checkpoint snapshots the rewind
    /// TARGET tree is the restored state a repeated failure appended — not a
    /// user edit — so it is skipped in favor of the older original. The
    /// pre-fix newest-match rule returned P2, so the successful retry bound
    /// the already-restored tree and Undo restored the rewound tree with the
    /// original transcript. A user EDIT between failures is unaffected: the
    /// edited binding's tree no longer matches the target, so it still wins.
    #[test]
    fn retry_binding_resolvers_carry_the_original_across_repeat_failures() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("repeat-failure-ledger");
        let exec = TestDir::new("repeat-failure-exec");
        // The rewind target tree T: what the first attempt's restore left
        // behind (and what the second attempt's fresh PreRestore therefore
        // re-snapshots).
        exec.write("a.txt", "restored\n");
        let target = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "target",
        )
        .expect("create the rewind target snapshot");
        let p2 = create_checkpoint(
            ledger.path(),
            exec.path(),
            None,
            CheckpointKind::PreRestore,
            "p2",
        )
        .expect("create the second failure's PreRestore");
        assert!(
            checkpoint_trees_match(ledger.path(), &p2.commit, &target.commit),
            "fixture: the second failure's PreRestore snapshots the already-restored tree"
        );
        // P1 (the original W0 binding) stays synthetic: the resolvers must
        // reach it through the record chain without any tree comparison.
        let p1_meta = CheckpointMeta {
            id: "P1".to_string(),
            turn: None,
            kind: CheckpointKind::PreRestore,
            label: String::new(),
            commit: "c1".to_string(),
            created_at: 1,
        };
        let entries = vec![p1_meta, p2.clone()];
        let r1 = stale_record("orig-rev", 5, Some("P1"));
        let r2 = stale_record("orig-rev", 5, Some(p2.id.as_str()));
        let records = vec![r1, r2];

        assert_eq!(
            resolve_retry_pre_restore_id(
                &records,
                5,
                Some("orig-rev"),
                &entries,
                Some("P3".to_string()),
                true,
                ledger.path(),
                Some(target.commit.as_str()),
            )
            .expect("a live original binding resolves"),
            Some("P1".to_string()),
            "the newest record binds the already-restored tree: the original \
             P1 binding must be carried across the repeated failure"
        );
        assert_eq!(
            matching_retry_pre_restore_id(
                &records,
                5,
                Some("orig-rev"),
                &entries,
                ledger.path(),
                Some(target.commit.as_str()),
            ),
            Some("P1".to_string()),
            "the preserve decision must carry the original binding too, or the \
             restore's PreRestore eviction would drop it before the resolver runs"
        );
    }

    #[test]
    fn stale_turn_reconcile_preserves_live_turns_then_cleans_after_commit() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("stale-gate-ledger");
        let exec = TestDir::new("stale-gate-exec");
        let mut turn_six_id = String::new();
        for turn in 1..=10u32 {
            exec.write("a.txt", &format!("{turn}\n"));
            let meta = create_checkpoint(
                ledger.path(),
                exec.path(),
                Some(turn),
                CheckpointKind::Turn,
                "t",
            )
            .unwrap();
            if turn == 6 {
                turn_six_id = meta.id;
            }
        }
        let kept_messages = vec![test_message("user", "u1")];
        let removed_messages = vec![test_message("user", "u2")];
        let kept_revision = crate::features::sessions::transcript_revision(&kept_messages).unwrap();
        let mut rec = stale_record_with_truncated("orig-rev", 5, Some("P1"), &kept_revision);
        rec.kept_message_count = kept_messages.len();
        rec.removed_messages = removed_messages.clone();
        let untruncated: Vec<_> = kept_messages
            .iter()
            .cloned()
            .chain(removed_messages.into_iter())
            .collect();

        let cleanups = reconcile_stale_turn_checkpoints_deferred(
            ledger.path(),
            std::slice::from_ref(&rec),
            &untruncated,
            10,
        );
        for cleanup in cleanups {
            cleanup.finish();
        }
        assert!(
            find_checkpoint(ledger.path(), &turn_six_id).is_ok(),
            "crash window before transcript persist: turn 6 checkpoint belongs to live transcript and must survive"
        );
        assert_eq!(list_checkpoints(ledger.path()).unwrap().len(), 10);

        let cleanups =
            reconcile_stale_turn_checkpoints_deferred(ledger.path(), &[rec], &kept_messages, 5);
        assert!(
            !cleanups.is_empty(),
            "committed truncation pass produces ref cleanup batches"
        );
        for cleanup in cleanups {
            cleanup.finish();
        }
        assert!(
            find_checkpoint(ledger.path(), &turn_six_id).is_err(),
            "after commit evidence, turn 6 checkpoint is invalidated"
        );
        let survivors = list_checkpoints(ledger.path()).unwrap();
        assert_eq!(survivors.len(), 5);
        assert!(survivors.iter().all(|entry| entry.turn.unwrap() <= 5));
        let repo = repo_dir(ledger.path());
        let ref_check = git_ref(
            &repo,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/checkpoints/{turn_six_id}"),
            ],
        )
        .expect("git rev-parse runs");
        assert!(
            !ref_check.status.success(),
            "evicted/invalidated checkpoint ref is removed after finish()"
        );
    }

    #[test]
    fn create_preserving_evicts_index_before_deleting_refs_outside_lock() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("evict-order-ledger");
        let exec = TestDir::new("evict-order-exec");
        exec.write("a.txt", "0\n");
        let mut evicted_ids = Vec::new();
        for turn in 1..=(MAX_CHECKPOINTS + 2) {
            exec.write("a.txt", &format!("{turn}\n"));
            let meta = create_checkpoint(
                ledger.path(),
                exec.path(),
                Some(turn as u32),
                CheckpointKind::Turn,
                "t",
            )
            .unwrap();
            if turn <= 2 {
                evicted_ids.push(meta.id.clone());
            }
        }
        let listed = list_checkpoints(ledger.path()).unwrap();
        assert_eq!(listed.len(), MAX_CHECKPOINTS);
        for survivor in &listed {
            assert!(listed.iter().any(|entry| entry.id == survivor.id));
            let repo = repo_dir(ledger.path());
            let verify = git_ref(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/checkpoints/{}", survivor.id),
                ],
            )
            .unwrap();
            assert!(verify.status.success(), "survivor ref must remain");
        }
        let repo = repo_dir(ledger.path());
        for old_id in &evicted_ids {
            assert!(!listed.iter().any(|entry| entry.id == *old_id));
            let verify = git_ref(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/checkpoints/{old_id}"),
                ],
            )
            .unwrap();
            assert!(
                !verify.status.success(),
                "evicted ref must be deleted by end of create_checkpoint call"
            );
        }

        let source = include_str!("mod.rs");
        let source = source.replace("\r\n", "\n");
        let start = source
            .find("fn create_checkpoint_preserving_deferred(")
            .expect("fn exists");
        let end = source[start..]
            .find("\nfn read_checkpoint_ref_sha(")
            .expect("fn boundary");
        let body = &source[start..start + end];
        let lock_at = body
            .find("let _index_lock = lock_checkpoint_index(ledger_root)?;")
            .expect("index lock acquired");
        let save_at = body
            .find("save_index(ledger_root, &index)?;")
            .expect("index saved");
        let cleanup_at = body
            .find("CheckpointRefCleanup::from_create(")
            .expect("pending cleanup returned after index commit");
        assert!(
            lock_at < save_at && save_at < cleanup_at,
            "index lock → save_index → (outside lock) deferred ref cleanup order"
        );
        let critical = &body[lock_at..save_at];
        assert!(
            !critical.contains("git_ok(")
                && !critical.contains("commit_tree(")
                && !critical.contains("update-ref"),
            "no git subprocess calls inside the _index_lock critical section"
        );
        let after_save = &body[save_at..];
        assert!(
            !after_save.contains("update-ref")
                && !after_save.contains("\"gc\"")
                && !after_save.contains("sweep_orphan_checkpoint_refs"),
            "ref deletion / sweep / gc must not run inside create_checkpoint_preserving_deferred"
        );
        let finish_start = source
            .find("pub fn finish(mut self)")
            .expect("CheckpointRefCleanup::finish exists");
        let finish_body = &source[finish_start..];
        let finish_end = finish_body.find("\n    }\n").expect("finish body boundary");
        let finish_body = &finish_body[..finish_end];
        let delete_at = finish_body
            .find("delete_checkpoint_ref(&self.repo")
            .expect("finish deletes refs");
        let sweep_at = finish_body
            .find("sweep_orphan_checkpoint_refs(&self.ledger_root, &self.repo)")
            .expect("finish sweeps orphan refs");
        let gc_at = finish_body
            .find("\"gc\", \"--auto\"")
            .expect("finish runs gc");
        assert!(
            delete_at < sweep_at && sweep_at < gc_at,
            "finish order: delete ids → sweep orphan refs → gc"
        );
    }

    #[test]
    fn load_index_quarantines_sparse_over_cap_file() {
        let ledger = TestDir::new("oversize-index-ledger");
        fs::create_dir_all(checkpoints_dir(ledger.path())).unwrap();
        let path = index_path(ledger.path());
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_CHECKPOINT_INDEX_BYTES + 1).unwrap();
        drop(file);

        // Unlocked pure read must not rename the over-cap index by path.
        assert!(list_checkpoints(ledger.path()).unwrap().is_empty());
        assert!(
            path.exists(),
            "pure list read must not rename an oversized index"
        );
        let index = load_index_rmw(ledger.path()).expect("oversized index quarantined");
        assert!(index.entries.is_empty());
        assert!(!path.exists(), "over-cap index moved aside");
        let quarantined = fs::read_dir(checkpoints_dir(ledger.path()))
            .unwrap()
            .flatten()
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("index.json.corrupt-")
            });
        assert!(quarantined, "quarantined evidence file must be preserved");
    }

    #[test]
    fn load_index_refuses_non_regular_directory_without_quarantine() {
        let ledger = TestDir::new("dir-index-ledger");
        let path = index_path(ledger.path());
        fs::create_dir_all(&path).unwrap();

        assert!(
            load_index(ledger.path()).is_err(),
            "non-regular index path must return Err rather than quarantine"
        );
        assert!(path.is_dir(), "refused directory is left untouched");
        let quarantined = fs::read_dir(checkpoints_dir(ledger.path()))
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(!quarantined, "no quarantine rename for non-regular path");
    }

    #[test]
    fn load_index_quarantines_absurd_entry_count_but_keeps_normal_roundtrip() {
        let ledger = TestDir::new("rowcap-index-ledger");
        fs::create_dir_all(checkpoints_dir(ledger.path())).unwrap();
        let meta = CheckpointMeta {
            id: "c1".to_string(),
            turn: Some(1),
            kind: CheckpointKind::Turn,
            label: "label".to_string(),
            commit: "abc".to_string(),
            created_at: 1,
        };
        let absurd = CheckpointIndex {
            version: 1,
            entries: vec![meta.clone(); MAX_CHECKPOINT_INDEX_ENTRIES + 1],
        };
        let path = index_path(ledger.path());
        fs::write(&path, serde_json::to_vec(&absurd).unwrap()).unwrap();
        assert!(list_checkpoints(ledger.path()).unwrap().is_empty());
        assert!(
            path.exists(),
            "pure list read must not rename over-row-cap index"
        );
        let loaded = load_index_rmw(ledger.path()).expect("absurd row count quarantined");
        assert!(loaded.entries.is_empty());
        assert!(!path.exists());

        let normal = CheckpointIndex {
            version: 1,
            entries: vec![meta],
        };
        save_index(ledger.path(), &normal).unwrap();
        let reloaded = load_index(ledger.path()).expect("normal index loads");
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(reloaded.entries[0].id, "c1");
    }
    #[test]
    fn unlocked_index_reads_never_rename_corrupt_or_valid_files() {
        let ledger = TestDir::new("pure-read-index-ledger");
        fs::create_dir_all(checkpoints_dir(ledger.path())).unwrap();
        let path = index_path(ledger.path());
        fs::write(&path, b"{ broken json").unwrap();

        assert!(list_checkpoints(ledger.path()).unwrap().is_empty());
        assert!(
            path.exists(),
            "corrupt index must not be renamed by pure read"
        );
        let quarantined_before = fs::read_dir(checkpoints_dir(ledger.path()))
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(
            !quarantined_before,
            "pure read must not create .corrupt-* files"
        );

        let meta = CheckpointMeta {
            id: "c1-1".to_string(),
            turn: Some(1),
            kind: CheckpointKind::Turn,
            label: "fresh".to_string(),
            commit: "abc".to_string(),
            created_at: 1,
        };
        save_index(
            ledger.path(),
            &CheckpointIndex {
                version: 1,
                entries: vec![meta],
            },
        )
        .unwrap();
        assert_eq!(list_checkpoints(ledger.path()).unwrap().len(), 1);
        assert_eq!(list_checkpoints(ledger.path()).unwrap()[0].id, "c1-1");

        // Rename failure (nonexistent path) must surface Err, never Ok(empty) success log.
        assert!(quarantine_index_and_rebuild_empty(&path.join("nonexistent.json")).is_err());
    }

    fn checkpoint_ref_sha(repo: &Path, name: &str) -> Option<String> {
        let output = git_ref(
            repo,
            &["rev-parse", "--verify", &format!("refs/checkpoints/{name}")],
        )
        .ok()?;
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn set_checkpoint_ref_for_test(repo: &Path, name: &str, sha: &str) {
        let output = git_ref(
            repo,
            &["update-ref", &format!("refs/checkpoints/{name}"), sha],
        )
        .expect("update-ref runs");
        assert!(
            output.status.success(),
            "test ref update failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn create_checkpoint_rolls_back_minted_ref_when_index_commit_fails() {
        if !git_available() {
            return;
        }
        struct FailpointReset;
        impl Drop for FailpointReset {
            fn drop(&mut self) {
                FAIL_CHECKPOINT_BEFORE_INDEX_SAVE_FOR_TEST.with(|fail| fail.set(false));
            }
        }

        let ledger = TestDir::new("rollback-ref-ledger");
        let exec = TestDir::new("rollback-ref-exec");
        exec.write("a.txt", "one\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());
        assert!(checkpoint_ref_sha(&repo, &first.id).is_some());
        assert!(checkpoint_ref_sha(&repo, "head").is_some());
        let index_before = fs::read(index_path(ledger.path())).unwrap();

        exec.write("a.txt", "two\n");
        FAIL_CHECKPOINT_BEFORE_INDEX_SAVE_FOR_TEST.with(|fail| fail.set(true));
        let _reset = FailpointReset;
        let result = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "second",
        );
        assert!(
            result.is_err(),
            "injected pre-save failure must fail create"
        );

        assert_eq!(
            fs::read(index_path(ledger.path())).unwrap(),
            index_before,
            "failed index commit must leave index.json on disk unchanged"
        );
        assert_eq!(list_checkpoints(ledger.path()).unwrap().len(), 1);
        assert_eq!(
            checkpoint_ref_sha(&repo, &first.id).as_deref(),
            Some(first.commit.as_str()),
            "pre-existing live checkpoint ref survives rollback"
        );
        assert_eq!(
            checkpoint_ref_sha(&repo, "head").as_deref(),
            Some(first.commit.as_str()),
            "failed create must restore refs/checkpoints/head to the previous checkpoint"
        );
        let refs_output = git_ref(
            &repo,
            &["for-each-ref", "--format=%(refname)", "refs/checkpoints/"],
        )
        .unwrap();
        let mut ref_names: Vec<String> = String::from_utf8_lossy(&refs_output.stdout)
            .lines()
            .map(|line| line.trim().to_string())
            .collect();
        ref_names.sort();
        let mut expected = vec![
            "refs/checkpoints/head".to_string(),
            format!("refs/checkpoints/{}", first.id),
        ];
        expected.sort();
        assert_eq!(
            ref_names, expected,
            "failed create must not leave its newly minted ref behind"
        );
    }

    #[test]
    fn failed_first_create_does_not_leak_head_ref() {
        if !git_available() {
            return;
        }
        struct FailpointReset;
        impl Drop for FailpointReset {
            fn drop(&mut self) {
                FAIL_CHECKPOINT_BEFORE_INDEX_SAVE_FOR_TEST.with(|fail| fail.set(false));
            }
        }

        let ledger = TestDir::new("rollback-first-ledger");
        let exec = TestDir::new("rollback-first-exec");
        exec.write("a.txt", "one\n");
        FAIL_CHECKPOINT_BEFORE_INDEX_SAVE_FOR_TEST.with(|fail| fail.set(true));
        let _reset = FailpointReset;
        let result = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        );
        assert!(
            result.is_err(),
            "injected pre-save failure must fail create"
        );

        let repo = repo_dir(ledger.path());
        assert!(
            checkpoint_ref_sha(&repo, "head").is_none(),
            "failed first create must delete the head ref minted by commit_tree"
        );
        let refs_output = git_ref(
            &repo,
            &["for-each-ref", "--format=%(refname)", "refs/checkpoints/"],
        )
        .unwrap();
        assert!(
            String::from_utf8_lossy(&refs_output.stdout)
                .lines()
                .all(|line| line.trim().is_empty()),
            "failed first create must not leave any checkpoint reachability root"
        );
        assert!(list_checkpoints(ledger.path()).unwrap().is_empty());
    }

    fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if condition() {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn orphan_ref_grace_exceeds_worst_case_pre_lock_creation() {
        assert_eq!(ORPHAN_REF_GRACE_NANOS, 300_000_000_000);
        assert!(
            ORPHAN_REF_GRACE_NANOS
                > (2 * GIT_COMMAND_TIMEOUT.as_secs() as u128 + 30) * 1_000_000_000,
            "grace must cover the pre-lock creation worst case (two git budgets + slack)"
        );
    }

    #[test]
    fn sweep_orphan_checkpoint_refs_reclaims_only_old_unindexed_refs() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("sweep-refs-ledger");
        let exec = TestDir::new("sweep-refs-exec");
        exec.write("a.txt", "one\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());
        let head_before = checkpoint_ref_sha(&repo, "head").expect("head ref exists");
        assert_eq!(head_before, first.commit);

        // Well past the 270 s grace window.
        let old_nanos = now_nanos() - 600_000_000_000;
        let old_orphan = format!("c99-{old_nanos}");
        set_checkpoint_ref_for_test(&repo, &old_orphan, &first.commit);
        let young_orphan = format!("c98-{}", now_nanos());
        set_checkpoint_ref_for_test(&repo, &young_orphan, &first.commit);
        let nested_orphan = format!("nested/c97-{old_nanos}");
        set_checkpoint_ref_for_test(&repo, &nested_orphan, &first.commit);
        let odd_name = "not-a-checkpoint-id";
        set_checkpoint_ref_for_test(&repo, odd_name, &first.commit);

        // An old-nanos entry still listed in index must survive via live_ids.
        let live_old_id = format!("c50-{old_nanos}");
        set_checkpoint_ref_for_test(&repo, &live_old_id, &first.commit);
        let mut index = load_index(ledger.path()).unwrap();
        index.entries.push(CheckpointMeta {
            id: live_old_id.clone(),
            turn: Some(2),
            kind: CheckpointKind::Turn,
            label: "live-old".to_string(),
            commit: first.commit.clone(),
            created_at: now_seconds(),
        });
        save_index(ledger.path(), &index).unwrap();

        assert_eq!(sweep_orphan_checkpoint_refs(ledger.path(), &repo), 1);
        assert!(checkpoint_ref_sha(&repo, &old_orphan).is_none());
        assert!(checkpoint_ref_sha(&repo, &first.id).is_some());
        assert!(checkpoint_ref_sha(&repo, &live_old_id).is_some());
        assert!(checkpoint_ref_sha(&repo, &young_orphan).is_some());
        assert!(checkpoint_ref_sha(&repo, &nested_orphan).is_some());
        assert!(checkpoint_ref_sha(&repo, odd_name).is_some());
        assert_eq!(
            checkpoint_ref_sha(&repo, "head").as_deref(),
            Some(head_before.as_str())
        );

        assert_eq!(
            sweep_orphan_checkpoint_refs(ledger.path(), &repo),
            0,
            "second sweep immediately after is idempotent"
        );

        // Corrupt index on disk must skip sweeping entirely (no mass ref loss).
        let second_old_orphan = format!("c96-{}", now_nanos() - 600_000_000_000);
        set_checkpoint_ref_for_test(&repo, &second_old_orphan, &first.commit);
        fs::write(index_path(ledger.path()), b"{ broken json").unwrap();
        assert_eq!(sweep_orphan_checkpoint_refs(ledger.path(), &repo), 0);
        assert!(checkpoint_ref_sha(&repo, &second_old_orphan).is_some());
    }

    #[test]
    fn sweep_aborts_when_index_is_missing() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("sweep-missing-ledger");
        let exec = TestDir::new("sweep-missing-exec");
        exec.write("a.txt", "one\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());
        let aged_orphan = format!("c99-{}", now_nanos() - 600_000_000_000);
        set_checkpoint_ref_for_test(&repo, &aged_orphan, &first.commit);
        fs::remove_file(index_path(ledger.path())).unwrap();

        assert_eq!(
            sweep_orphan_checkpoint_refs(ledger.path(), &repo),
            0,
            "missing index means the live set cannot be established: sweep must abort"
        );
        assert!(
            checkpoint_ref_sha(&repo, &aged_orphan).is_some(),
            "aged ref must survive a missing-index sweep"
        );
        assert!(!index_path(ledger.path()).exists());

        // A non-regular index path (directory) is refused by the hardened read.
        fs::create_dir_all(index_path(ledger.path())).unwrap();
        assert_eq!(
            sweep_orphan_checkpoint_refs(ledger.path(), &repo),
            0,
            "non-regular index path aborts the sweep"
        );
        assert!(
            checkpoint_ref_sha(&repo, &aged_orphan).is_some(),
            "aged ref must survive a non-regular-index sweep"
        );
    }

    #[test]
    fn sweep_aborts_on_over_cap_valid_index() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("sweep-overcap-ledger");
        let exec = TestDir::new("sweep-overcap-exec");
        exec.write("a.txt", "one\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());
        let aged_orphan = format!("c99-{}", now_nanos() - 600_000_000_000);
        set_checkpoint_ref_for_test(&repo, &aged_orphan, &first.commit);

        // Valid JSON with one entry (well under the row cap) but > 32 MiB.
        let label = "x".repeat(MAX_CHECKPOINT_INDEX_BYTES as usize);
        let json = format!(
            r#"{{"version":1,"entries":[{{"id":"c1-1","turn":1,"kind":"turn","label":"{label}","commit":"{}","createdAt":1}}]}}"#,
            first.commit
        );
        assert!(
            json.len() as u64 > MAX_CHECKPOINT_INDEX_BYTES,
            "fixture must exceed the index byte cap"
        );
        let path = index_path(ledger.path());
        fs::write(&path, json.as_bytes()).unwrap();

        assert_eq!(
            sweep_orphan_checkpoint_refs(ledger.path(), &repo),
            0,
            "over-cap index must abort the sweep instead of yielding an empty live set"
        );
        assert!(
            checkpoint_ref_sha(&repo, &aged_orphan).is_some(),
            "aged ref must survive an over-cap-index sweep"
        );
        assert!(path.exists(), "sweep must not rename or remove the index");
        let quarantined = fs::read_dir(checkpoints_dir(ledger.path()))
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(!quarantined, "sweep must not quarantine the index");
    }

    #[test]
    fn sweep_aborts_on_row_overflow_index() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("sweep-rowcap-ledger");
        let exec = TestDir::new("sweep-rowcap-exec");
        exec.write("a.txt", "one\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());
        let aged_orphan = format!("c99-{}", now_nanos() - 600_000_000_000);
        set_checkpoint_ref_for_test(&repo, &aged_orphan, &first.commit);

        let meta = CheckpointMeta {
            id: "c1".to_string(),
            turn: Some(1),
            kind: CheckpointKind::Turn,
            label: String::new(),
            commit: first.commit.clone(),
            created_at: 1,
        };
        let absurd = CheckpointIndex {
            version: 1,
            entries: vec![meta; MAX_CHECKPOINT_INDEX_ENTRIES + 1],
        };
        fs::write(
            index_path(ledger.path()),
            serde_json::to_vec(&absurd).unwrap(),
        )
        .unwrap();

        assert_eq!(
            sweep_orphan_checkpoint_refs(ledger.path(), &repo),
            0,
            "over-row-cap index must abort the sweep"
        );
        assert!(
            checkpoint_ref_sha(&repo, &aged_orphan).is_some(),
            "aged ref must survive a row-overflow-index sweep"
        );
    }

    #[test]
    fn create_checkpoint_preserving_deferred_returns_pending_cleanup() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("deferred-create-ledger");
        let exec = TestDir::new("deferred-create-exec");
        exec.write("a.txt", "0\n");
        let mut evicted = String::new();
        for turn in 1..=MAX_CHECKPOINTS {
            exec.write("a.txt", &format!("{turn}\n"));
            let meta = create_checkpoint(
                ledger.path(),
                exec.path(),
                Some(turn as u32),
                CheckpointKind::Turn,
                "t",
            )
            .unwrap();
            if turn == 1 {
                evicted = meta.id;
            }
        }
        let repo = repo_dir(ledger.path());
        exec.write("a.txt", &format!("{}\n", MAX_CHECKPOINTS + 1));
        let (meta, cleanup) = create_checkpoint_preserving_deferred(
            ledger.path(),
            exec.path(),
            Some((MAX_CHECKPOINTS + 1) as u32),
            CheckpointKind::Turn,
            "n+1",
            &[],
        )
        .expect("deferred create");
        assert_eq!(meta.turn, Some((MAX_CHECKPOINTS + 1) as u32));
        let cleanup = cleanup.expect("eviction must return pending cleanup");
        assert!(!cleanup.is_empty());
        assert_eq!(
            list_checkpoints(ledger.path()).unwrap().len(),
            MAX_CHECKPOINTS
        );
        assert!(
            checkpoint_ref_sha(&repo, &evicted).is_some(),
            "deferred create must not delete evicted refs before finish()"
        );
        assert!(
            checkpoint_ref_sha(&repo, &meta.id).is_some(),
            "new checkpoint ref is live immediately"
        );
        cleanup.finish();
        assert!(
            checkpoint_ref_sha(&repo, &evicted).is_none(),
            "finish() deletes the evicted ref"
        );
        assert!(checkpoint_ref_sha(&repo, &meta.id).is_some());
    }

    #[test]
    fn restore_preserving_deferred_keeps_extra_ids_and_defers_cleanup() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("deferred-restore-ledger");
        let exec = TestDir::new("deferred-restore-exec");
        exec.write("a.txt", "0\n");
        let target = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "t1",
        )
        .unwrap();
        let mut extra = None;
        let mut evicted = None;
        for turn in 2..=MAX_CHECKPOINTS {
            exec.write("a.txt", &format!("{turn}\n"));
            let meta = create_checkpoint(
                ledger.path(),
                exec.path(),
                Some(turn as u32),
                CheckpointKind::Turn,
                "t",
            )
            .unwrap();
            if turn == 2 {
                extra = Some(meta.clone());
            }
            if turn == 3 {
                evicted = Some(meta.clone());
            }
        }
        let extra = extra.expect("turn 2 checkpoint");
        let evicted = evicted.expect("turn 3 checkpoint");
        let repo = repo_dir(ledger.path());

        let (undo, cleanup) = restore_checkpoint_preserving_deferred(
            ledger.path(),
            exec.path(),
            &target.id,
            &[extra.id.as_str()],
        )
        .expect("deferred restore");
        assert_eq!(undo.kind, CheckpointKind::PreRestore);
        assert_eq!(exec.read("a.txt").as_deref(), Some("0\n"));
        let cleanup = cleanup.expect("eviction must return pending cleanup");
        let listed = list_checkpoints(ledger.path()).unwrap();
        assert_eq!(listed.len(), MAX_CHECKPOINTS);
        assert!(listed.iter().any(|entry| entry.id == target.id));
        assert!(listed.iter().any(|entry| entry.id == extra.id));
        assert!(listed.iter().any(|entry| entry.id == undo.id));
        assert!(!listed.iter().any(|entry| entry.id == evicted.id));
        assert!(
            checkpoint_ref_sha(&repo, &evicted.id).is_some(),
            "deferred restore must not delete evicted refs before finish()"
        );
        assert!(checkpoint_ref_sha(&repo, &target.id).is_some());
        assert!(checkpoint_ref_sha(&repo, &extra.id).is_some());
        cleanup.finish();
        assert!(checkpoint_ref_sha(&repo, &evicted.id).is_none());
        assert!(checkpoint_ref_sha(&repo, &target.id).is_some());
        assert!(checkpoint_ref_sha(&repo, &extra.id).is_some());
        assert!(checkpoint_ref_sha(&repo, &undo.id).is_some());
    }

    #[test]
    fn checkpoint_trees_match_compares_commit_trees() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("tree-match-ledger");
        let exec = TestDir::new("tree-match-exec");
        exec.write("a.txt", "one\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        )
        .unwrap();
        exec.write("a.txt", "two\n");
        let second = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "second",
        )
        .unwrap();
        let third = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(3),
            CheckpointKind::Turn,
            "third",
        )
        .unwrap();

        assert!(
            checkpoint_trees_match(ledger.path(), &second.commit, &third.commit),
            "identical content (reused commit) yields matching trees"
        );
        assert!(
            !checkpoint_trees_match(ledger.path(), &first.commit, &second.commit),
            "different content yields different trees"
        );
        assert!(
            !checkpoint_trees_match(ledger.path(), &first.commit, "not-a-commit"),
            "unresolvable commit fails closed to false"
        );
        assert!(
            !checkpoint_trees_match(ledger.path(), "not-a-commit", "also-bad"),
            "both unresolved fails closed to false"
        );
    }

    #[test]
    fn checkpoint_ref_cleanup_drop_deletes_unfinished_refs_and_finish_runs_once() {
        if !git_available() {
            return;
        }
        let ledger = TestDir::new("cleanup-drop-ledger");
        let exec = TestDir::new("cleanup-drop-exec");
        exec.write("a.txt", "one\n");
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        )
        .unwrap();
        exec.write("a.txt", "two\n");
        let second = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "second",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());
        assert!(checkpoint_ref_sha(&repo, &first.id).is_some());
        assert!(checkpoint_ref_sha(&repo, &second.id).is_some());

        let (count, cleanup) =
            invalidate_entries_deferred(ledger.path(), |entry| entry.id == first.id)
                .expect("invalidate first");
        assert_eq!(count, 1);
        assert!(!cleanup.is_empty());
        drop(cleanup);
        assert!(
            wait_until(Duration::from_secs(10), || {
                checkpoint_ref_sha(&repo, &first.id).is_none()
            }),
            "Drop fallback removes refs in a detached thread when finish was never called"
        );
        assert!(
            checkpoint_ref_sha(&repo, &second.id).is_some(),
            "live checkpoint ref is untouched by Drop fallback"
        );
        assert_eq!(
            checkpoint_ref_sha(&repo, "head"),
            checkpoint_ref_sha(&repo, &second.id)
        );

        let (count2, cleanup2) =
            invalidate_entries_deferred(ledger.path(), |entry| entry.id == second.id)
                .expect("invalidate second");
        assert_eq!(count2, 1);
        cleanup2.finish();
        assert!(checkpoint_ref_sha(&repo, &second.id).is_none());
        assert!(list_checkpoints(ledger.path()).unwrap().is_empty());
    }
}
