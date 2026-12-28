//! Windows needs to discard stat metadata that can hide equal-length edits.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::{checkpoints_dir, git_ok};

/// A checkpoint operation still holds the workspace or metadata lock.
#[derive(Debug)]
pub struct CheckpointWorkspaceBusy;

impl std::fmt::Display for CheckpointWorkspaceBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("检查点影子仓库正在使用")
    }
}

impl std::error::Error for CheckpointWorkspaceBusy {}

/// 快照/恢复/索引元数据锁的统一有界等待预算：瞬时的预览 `add -A`、2 s 以上的
/// `update-ref`/`gc --auto` 临界区短暂交叠时等待持锁方收尾，超时后仍返回
/// `CheckpointWorkspaceBusy` 交由上层如实上报，绝不无限阻塞。锁获取顺序恒为
/// `workspace.lock` → `metadata.lock`（或单独 `metadata.lock`），无反向环路。
pub(super) const SNAPSHOT_LOCK_WAIT: Duration = Duration::from_secs(3);
pub(super) const METADATA_LOCK_WAIT: Duration = Duration::from_secs(3);

pub(super) fn lock_workspace(ledger_root: &Path) -> Result<Option<File>> {
    lock_workspace_with_timeout(ledger_root, SNAPSHOT_LOCK_WAIT)
}

pub(super) fn lock_workspace_with_timeout(
    ledger_root: &Path,
    wait: Duration,
) -> Result<Option<File>> {
    lock_repository(ledger_root, "workspace.lock", wait)
}

pub(super) fn lock_metadata(ledger_root: &Path, wait: Duration) -> Result<Option<File>> {
    lock_repository(ledger_root, "metadata.lock", wait)
}

fn lock_repository(ledger_root: &Path, name: &str, wait: Duration) -> Result<Option<File>> {
    let dir = checkpoints_dir(ledger_root);
    fs::create_dir_all(&dir)?;
    let lock = crate::platform::filesystem::open_private_lock_file(&dir.join(name))?;
    if lock_file_until(&lock, wait).context("锁定检查点影子仓库失败")? {
        Ok(Some(lock))
    } else {
        Err(CheckpointWorkspaceBusy.into())
    }
}

/// `try_lock` + 截止时间的有界等待循环（非 cfg 抽离，供非 Windows 宿主直接单测
/// 超时/释放后获取语义）。返回 `Ok(false)` 表示预算内未拿到锁（持锁方未出错）。
fn lock_file_until(lock: &File, wait: Duration) -> std::io::Result<bool> {
    let deadline = Instant::now() + wait;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(true),
            Err(fs::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(false);
                }
                std::thread::sleep(remaining.min(Duration::from_millis(25)));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Unix 源文件模式位（非 Unix 占位 0）。
pub(super) fn original_unix_mode(metadata: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

/// 账本私有目录的 0700 权限收口（仅账本侧使用，工作区目录不调用）。
pub(super) fn ensure_private_dir_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// 放回敏感文件时传给原子拷贝的目标模式位（非 Unix 为 None，保持默认创建权限）。
pub(super) fn restore_file_mode(original_mode: u32) -> Option<u32> {
    #[cfg(unix)]
    {
        Some(original_mode)
    }
    #[cfg(not(unix))]
    {
        let _ = original_mode;
        None
    }
}

/// 在临时句柄上设置模式位（`fchmod` 语义，不经路径打开，无 chmod 穿链窗口）。
pub(super) fn set_open_file_mode(file: &File, mode: Option<u32>) -> std::io::Result<()> {
    #[cfg(not(unix))]
    let _ = file;
    if let Some(mode) = mode {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
        }
    }
    Ok(())
}

/// 独占创建临时文件：`create_new(true)` 即原子 `O_CREAT|O_EXCL`（POSIX 规定
/// 即使目标是悬空符号链接也以 `EEXIST` 失败，绝不打开或截断既有 inode），
/// Unix 再加 `O_NOFOLLOW | O_NONBLOCK` 双保险与 0600 初始权限。
pub(super) fn create_exclusive_temp_file(path: &Path) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

/// 只读打开常规源文件并校验打开句柄类型：Unix `O_NOFOLLOW` 拒绝符号链接源、
/// `O_NONBLOCK` 防止 lstat 后被换成 FIFO 时 `open` 永久阻塞；类型校验在已打开
/// 描述符上做，关闭 lstat→open 窗口。
pub(super) fn open_regular_file_nofollow(path: &Path) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "source handle is not a regular file",
        ));
    }
    Ok(file)
}

/// 从 NUL 分隔的 `git ls-files` / `check-ignore -z` 原始输出还原 `PathBuf`：
/// Unix 保留原始字节（非 UTF-8 路径不再经 `from_utf8` 丢失或中止）。
pub(super) fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// `Path` 写入 `check-ignore --stdin` 的字节形态（Unix 原始 `OsStr` 字节，
/// 不经 lossy UTF-8 转换；非 Unix 用 UTF-8 有损形态，与 git for Windows 参数一致）。
pub(super) fn pathspec_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

pub(super) const fn list_can_quarantine() -> bool {
    // Read-only callers cannot rename the live index while a writer owns it.
    !cfg!(windows)
}

pub(super) fn constrain_git(command: &mut Command) {
    if cfg!(windows) {
        command.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ]);
    }
}

pub(super) fn constrain_attributes(info_dir: &Path) -> Result<()> {
    if cfg!(windows) {
        // Git reads this file ahead of workspace .gitattributes. Keep built-in
        // line ending and other Git attribute behavior, but disable named
        // external filters before forcing an index-wide content refresh.
        crate::platform::filesystem::atomic_write_private(
            &info_dir.join("attributes"),
            b"* -filter\n",
        )?;
    }
    Ok(())
}

pub(super) fn stage_workspace(repo: &Path, execution_root: &Path) -> Result<()> {
    if cfg!(windows) {
        let tree = git_ok(repo, execution_root, &["write-tree"])?;
        git_ok(repo, execution_root, &["read-tree", tree.trim()])?;
    }
    git_ok(repo, execution_root, &["add", "-A"])?;
    Ok(())
}

#[cfg(test)]
mod lock_wait_tests {
    use super::*;

    #[test]
    fn snapshot_and_metadata_lock_budgets_are_bounded_and_consistent() {
        assert_eq!(SNAPSHOT_LOCK_WAIT, Duration::from_secs(3));
        assert_eq!(METADATA_LOCK_WAIT, SNAPSHOT_LOCK_WAIT);
        assert!(!SNAPSHOT_LOCK_WAIT.is_zero());
    }

    #[test]
    fn lock_file_until_times_out_while_held_and_acquires_after_release() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("probe.lock");
        let first = crate::platform::filesystem::open_private_lock_file(&lock_path).unwrap();
        assert!(lock_file_until(&first, Duration::from_millis(50)).unwrap());

        let second = crate::platform::filesystem::open_private_lock_file(&lock_path).unwrap();
        let started = Instant::now();
        let acquired = lock_file_until(&second, Duration::from_millis(120)).unwrap();
        let elapsed = started.elapsed();
        assert!(!acquired, "a second handle must not acquire a held lock");
        assert!(
            elapsed >= Duration::from_millis(100) && elapsed < Duration::from_secs(2),
            "bounded wait should sleep roughly the budget, got {elapsed:?}"
        );

        drop(first);
        assert!(
            lock_file_until(&second, Duration::from_millis(200)).unwrap(),
            "lock must be acquirable once the holder releases it"
        );
        drop(second);
    }

    #[test]
    fn workspace_lock_is_enforced_on_this_platform() {
        let ledger = tempfile::tempdir().unwrap();
        let lock_path = checkpoints_dir(ledger.path()).join("workspace.lock");
        let first = lock_workspace_with_timeout(ledger.path(), Duration::from_millis(50))
            .unwrap()
            .expect("first workspace lock must be held");
        assert!(
            lock_path.is_file(),
            "workspace.lock must live in checkpoints dir"
        );

        let started = Instant::now();
        let busy = lock_workspace_with_timeout(ledger.path(), Duration::from_millis(80))
            .expect_err("second workspace lock must contend with the first");
        assert!(
            busy.is::<CheckpointWorkspaceBusy>(),
            "expected busy error, got {busy:#}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "lock contention must return within its bounded budget"
        );

        let metadata_lock = lock_metadata(ledger.path(), Duration::from_millis(50))
            .unwrap()
            .expect("metadata.lock must be independent of workspace.lock");
        drop(first);
        assert!(
            lock_workspace_with_timeout(ledger.path(), Duration::from_millis(200))
                .unwrap()
                .is_some(),
            "workspace lock must be acquirable after release"
        );
        drop(metadata_lock);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&lock_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "lock file must stay private");
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::features::code_checkpoints::{
        CheckpointKind, create_checkpoint, diff_checkpoint, git_available, repo_dir,
        restore_checkpoint,
    };
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn windows_checkpoint_rehashes_equal_length_edits_with_the_same_mtime() {
        assert!(
            git_available(),
            "Windows checkpoint regression requires Git"
        );
        let ledger = tempfile::tempdir().unwrap();
        let exec = tempfile::tempdir().unwrap();
        let changed_path = exec.path().join("tracked.txt");
        let mtime = UNIX_EPOCH + Duration::from_secs(946_684_800);
        let write_at_same_time = |text: &str| {
            fs::write(&changed_path, text).unwrap();
            fs::File::options()
                .write(true)
                .open(&changed_path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(mtime))
                .unwrap();
            assert_eq!(
                fs::metadata(&changed_path).unwrap().modified().unwrap(),
                mtime
            );
        };
        write_at_same_time("v1\n");
        fs::write(exec.path().join("removed.txt"), "will be removed\n").unwrap();
        let first = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(1),
            CheckpointKind::Turn,
            "first",
        )
        .unwrap();

        let discard = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "unsent",
        )
        .unwrap();
        let lock = lock_workspace(ledger.path()).unwrap().unwrap();
        let rejected = diff_checkpoint(ledger.path(), exec.path(), &first.id, false).unwrap_err();
        assert!(rejected.is::<CheckpointWorkspaceBusy>());
        assert!(super::super::drop_checkpoint(ledger.path(), &discard.id).unwrap());
        drop(lock);

        write_at_same_time("v2\n");
        fs::write(exec.path().join(".gitignore"), "tracked.txt\n").unwrap();
        fs::write(
            exec.path().join(".gitattributes"),
            "*.txt filter=project text eol=lf\n",
        )
        .unwrap();
        fs::write(exec.path().join(".env"), "excluded fixture\n").unwrap();
        fs::write(exec.path().join("new.txt"), "new file\n").unwrap();
        fs::remove_file(exec.path().join("removed.txt")).unwrap();
        let diff = diff_checkpoint(ledger.path(), exec.path(), &first.id, true).unwrap();
        for expected in ["tracked.txt", "removed.txt", "new.txt"] {
            assert!(
                diff.changes.iter().any(|change| change.path == expected),
                "{expected} missing: {:?}",
                diff.changes
            );
        }
        assert!(diff.patch.contains("+v2"));
        assert!(!diff.changes.iter().any(|change| change.path == ".env"));
        assert!(!diff.patch.contains("excluded fixture"));

        write_at_same_time("v3\n");
        let second = create_checkpoint(
            ledger.path(),
            exec.path(),
            Some(2),
            CheckpointKind::Turn,
            "second",
        )
        .unwrap();
        let repo = repo_dir(ledger.path());
        let attributes = git_ok(
            &repo,
            exec.path(),
            &["check-attr", "filter", "text", "--", "tracked.txt"],
        )
        .unwrap();
        assert!(attributes.contains("tracked.txt: filter: unset"));
        assert!(attributes.contains("tracked.txt: text: set"));
        let tracked = |commit| {
            git_ok(
                &repo,
                exec.path(),
                &["show", &format!("{commit}:tracked.txt")],
            )
            .unwrap()
        };
        assert_eq!(tracked(&first.commit), "v1\n");
        assert_eq!(tracked(&second.commit), "v3\n");
        write_at_same_time("v4\n");
        let undo = restore_checkpoint(ledger.path(), exec.path(), &first.id).unwrap();
        assert_eq!(fs::read_to_string(changed_path).unwrap(), "v1\n");
        assert_eq!(tracked(&undo.undo.commit), "v4\n");
        assert_eq!(
            fs::read_to_string(exec.path().join(".env")).unwrap(),
            "excluded fixture\n"
        );
    }
}
