//! Remote Web host-file browsing and Session-owned artifact access.
//!
//! This module owns path authorization and bounded file reads. Relay lifecycle,
//! RPC dispatch, streaming, and upload state remain in [`super::manager`].

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::Serialize;

use super::MAX_TRANSFER_CHUNK_BYTES;
use super::platform;
use crate::features::sessions::SessionStore;
use crate::platform::paths;

const MAX_HOST_ENTRIES: usize = 5_000;

#[derive(Debug, Clone, Serialize)]
pub struct HostFileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostFileRoot {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostFileListing {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<HostFileEntry>,
    pub roots: Vec<HostFileRoot>,
    /// Additive honesty marker: true when the directory holds more raw
    /// entries than the [`MAX_HOST_ENTRIES`] response budget carries (the
    /// tail used to be dropped silently). Web consumers tolerate additive
    /// fields; `false` (or absence in older clients) = complete listing.
    pub truncated: bool,
}

// Round-20 review (disclosure landed in-tree): the post-revoke host file
// listing (list_host_files / read_artifact_chunk) has no
// allow_host_workspace consent gate — whether that surface dies with the
// revoked grant is a product decision (currently kept available, relying on
// the endpoint's own revoke/TTL lifecycle; recorded as a round-15
// disclosure), not an omission.
pub fn list_host_files(requested: Option<String>) -> Result<HostFileListing, String> {
    let requested = requested
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(paths::user_home_dir);
    let directory =
        crate::features::files::file_ingest::validate_browsable_path(&requested.to_string_lossy())?;
    if !directory.is_dir() {
        return Err(format!(
            "host path is not a directory: {}",
            directory.display()
        ));
    }
    let mut entries = Vec::new();
    let mut truncated = false;
    let read_dir = std::fs::read_dir(&directory)
        .map_err(|error| format!("list host path {}: {error}", directory.display()))?;
    // Same raw-entry bound as the former `read_dir.take(MAX_HOST_ENTRIES)`:
    // the cap counts entries as yielded by the iterator (including ones the
    // validation/metadata filters below skip), and a (MAX+1)-th raw entry
    // proves truncation instead of guessing from the pushed count.
    for (index, entry) in read_dir.enumerate() {
        if index >= MAX_HOST_ENTRIES {
            truncated = true;
            break;
        }
        let Ok(entry) = entry else { continue };
        let entry_path = entry.path();
        let Ok(authorized_path) = crate::features::files::file_ingest::validate_browsable_path(
            &entry_path.to_string_lossy(),
        ) else {
            continue;
        };
        let Ok(metadata) = std::fs::metadata(&authorized_path) else {
            continue;
        };
        let is_dir = metadata.is_dir();
        entries.push(HostFileEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: platform::display_path(&authorized_path),
            is_dir,
            size: (!is_dir).then_some(metadata.len()),
        });
    }
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(HostFileListing {
        path: platform::display_path(&directory),
        parent: directory.parent().and_then(|parent| {
            crate::features::files::file_ingest::validate_browsable_path(&parent.to_string_lossy())
                .ok()
                .map(|path| platform::display_path(&path))
        }),
        entries,
        roots: host_roots(),
        truncated,
    })
}

fn host_roots() -> Vec<HostFileRoot> {
    let home = paths::user_home_dir();
    let mut roots = vec![HostFileRoot {
        name: "Home".to_string(),
        path: platform::display_path(&home),
    }];
    for (name, path) in platform::host_file_roots() {
        let display_path = platform::display_path(&path);
        if roots.iter().any(|root| root.path == display_path) {
            continue;
        }
        roots.push(HostFileRoot {
            name,
            path: display_path,
        });
    }
    roots
}

#[derive(Debug, Clone, Serialize)]
pub struct ArtifactChunk {
    pub name: String,
    pub size: u64,
    pub offset: u64,
    pub data_base64: String,
    pub eof: bool,
}

pub fn read_artifact_chunk(
    store: &SessionStore,
    path: &str,
    session_id: &str,
    offset: u64,
    limit: Option<usize>,
) -> Result<ArtifactChunk, String> {
    let session_id = require_explicit_session_id(session_id)?;
    let resolved = resolve_session_artifact_path(store, session_id, path)?;
    read_resolved_file_chunk(&resolved, offset, limit)
}

/// Read a bounded chunk from an already-resolved absolute path. Callers must
/// pass a path that cleared the host-root / session-scope resolution
/// (`resolve_session_artifact_path`, `resolve_conversation_attachment_path`);
/// this function performs no authorization of its own.
pub(crate) fn read_resolved_file_chunk(
    resolved: &Path,
    offset: u64,
    limit: Option<usize>,
) -> Result<ArtifactChunk, String> {
    let limit = limit.unwrap_or(MAX_TRANSFER_CHUNK_BYTES);
    if limit == 0 || limit > MAX_TRANSFER_CHUNK_BYTES {
        return Err(format!(
            "artifact chunk limit must be between 1 and {MAX_TRANSFER_CHUNK_BYTES}"
        ));
    }
    let mut file = File::open(resolved)
        .map_err(|error| format!("open artifact {}: {error}", resolved.display()))?;
    let size = file
        .metadata()
        .map_err(|error| format!("stat artifact {}: {error}", resolved.display()))?
        .len();
    if offset > size {
        return Err(format!("artifact offset {offset} exceeds file size {size}"));
    }
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| format!("seek artifact {}: {error}", resolved.display()))?;
    let mut data = vec![0_u8; limit];
    let read = file
        .read(&mut data)
        .map_err(|error| format!("read artifact {}: {error}", resolved.display()))?;
    data.truncate(read);
    Ok(ArtifactChunk {
        name: resolved
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("artifact")
            .to_string(),
        size,
        offset,
        data_base64: base64::engine::general_purpose::STANDARD.encode(data),
        eof: offset.saturating_add(read as u64) >= size,
    })
}

fn require_explicit_session_id(session_id: &str) -> Result<&str, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("sessionId is required to download an artifact".to_string());
    }
    Ok(session_id)
}

/// Resolve only files owned by the selected Session. For ordinary Sessions,
/// their isolated workspace and private artifacts directory are both owned by
/// that Session. Scheduled Sessions share a wider workspace, so only explicitly
/// recorded deliverables and their private artifacts directory are accepted.
pub(crate) fn resolve_session_artifact_path(
    store: &SessionStore,
    session_id: &str,
    requested: &str,
) -> Result<PathBuf, String> {
    crate::features::sessions::validate_session_id(session_id)
        .map_err(|error| format!("invalid Session id: {error:#}"))?;
    let saved = store
        .load(session_id)
        .map_err(|error| format!("load Session {session_id}: {error:#}"))?;
    let requested = requested.trim();
    if requested.is_empty() {
        return Err("missing artifact path".to_string());
    }
    let workspace = store
        .ledger_root(session_id)
        .map_err(|error| format!("resolve session workspace: {error:#}"))?;
    let scheduled = store.scheduled_profile(session_id).is_some();
    let artifacts = paths::session_artifacts_dir(session_id);
    let workspace_root = workspace
        .canonicalize()
        .map_err(|error| format!("resolve session workspace: {error}"))?;
    let artifacts_root = artifacts.canonicalize().ok();
    let scheduled_artifacts = if scheduled {
        saved
            .artifacts
            .into_iter()
            .filter_map(|artifact| artifact.storage_path.canonicalize().ok())
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    let mut candidates = Vec::new();
    let requested_path = Path::new(requested);
    if requested_path.is_absolute() {
        candidates.push(requested_path.to_path_buf());
    } else {
        candidates.push(workspace.join(requested));
        candidates.push(artifacts.join(requested));
        if let Some(tail) = path_after_segment(requested, "workspace") {
            candidates.push(workspace.join(tail));
        }
        if let Some(tail) = path_after_segment(requested, "artifacts") {
            candidates.push(artifacts.join(tail));
        }
    }
    for candidate in candidates {
        let Ok(canonical) = candidate.canonicalize() else {
            continue;
        };
        if !canonical.is_file() {
            continue;
        }
        let in_private_artifacts = artifacts_root
            .as_ref()
            .is_some_and(|root| canonical.starts_with(root));
        let authorized = if scheduled {
            in_private_artifacts || scheduled_artifacts.iter().any(|path| path == &canonical)
        } else {
            canonical.starts_with(&workspace_root) || in_private_artifacts
        };
        if authorized {
            return Ok(canonical);
        }
    }
    Err(format!(
        "artifact path not found in Session {session_id}: {requested}"
    ))
}

fn path_after_segment(path: &str, segment: &str) -> Option<PathBuf> {
    let normalized = path.replace('\\', "/");
    let mut parts = normalized.split('/').filter(|part| !part.is_empty());
    while let Some(part) = parts.next() {
        if part == segment {
            let tail = parts.collect::<Vec<_>>().join("/");
            return (!tail.is_empty()).then(|| PathBuf::from(tail));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 整组主页环境快照的一次性恢复守卫（2026-11-27 评审 P2）：快照恢复
    /// 只发生一次——手动恢复 + Drop 双恢复会把已还原的有值变量当成缺失
    /// 删除（take() 消费后第二次恢复走 None 臂）。内层子场景快照与外层
    /// 真实快照（2026-11-27 评审 P3）都用这一型：还原与清理都在 Drop
    /// 完成，正常返回与 unwind（含断言 panic）同路，随后才随作用域释放
    /// 共享 ENV_LOCK。
    struct HostHomeEnvGuard {
        previous_home: Option<std::ffi::OsString>,
        previous_pinvou_home: Option<std::ffi::OsString>,
        previous_userprofile: Option<std::ffi::OsString>,
        cleanup_dir: std::path::PathBuf,
    }

    impl Drop for HostHomeEnvGuard {
        fn drop(&mut self) {
            // SAFETY: 用例全程持有共享 ENV_LOCK，Drop 先于锁释放运行。
            unsafe {
                match self.previous_home.take() {
                    Some(value) => std::env::set_var("HOME", value),
                    None => std::env::remove_var("HOME"),
                }
                match self.previous_pinvou_home.take() {
                    Some(value) => std::env::set_var("PINVOU3_HOME", value),
                    None => std::env::remove_var("PINVOU3_HOME"),
                }
                match self.previous_userprofile.take() {
                    Some(value) => std::env::set_var("USERPROFILE", value),
                    None => std::env::remove_var("USERPROFILE"),
                }
            }
            let _ = std::fs::remove_dir_all(&self.cleanup_dir);
        }
    }

    #[test]
    fn host_home_env_guard_restores_value_and_missing_states() {
        // 2026-11-27 评审 P2：恢复的两种初态都要核验——「原本有值」恢复回
        // 原值；「原本缺失」保持缺失，不得被守卫写成别的值。
        let _lock = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let throwaway = std::env::temp_dir().join(format!(
            "pinvou3-file-access-guard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&throwaway).unwrap();
        // 外层真实快照也交给同一型守卫（2026-11-27 评审 P3）：任何一条内层
        // 断言先失败时，unwind 仍先还原真实初值，随后才随作用域释放
        // ENV_LOCK——原来的手动恢复块只活在正常路径上，失败即被跳过，污染
        // 后续用例。声明序（_lock 在前）保证这里的 Drop 先于锁释放运行；
        // throwaway 目录也随同清掉，与内层守卫的重复删除无害（let _ =）。
        let _outer = HostHomeEnvGuard {
            previous_home: std::env::var_os("HOME"),
            previous_pinvou_home: std::env::var_os("PINVOU3_HOME"),
            previous_userprofile: std::env::var_os("USERPROFILE"),
            cleanup_dir: throwaway.clone(),
        };
        // 原本有值：初值 → 守卫改写 → drop → 恢复回初值。
        // SAFETY: 全程持锁。
        unsafe {
            std::env::set_var("HOME", "guard-was-set-home");
            std::env::set_var("PINVOU3_HOME", "guard-was-set-pinvou");
            std::env::set_var("USERPROFILE", "guard-was-set-profile");
        }
        {
            let _guard = HostHomeEnvGuard {
                previous_home: Some("original-home".into()),
                previous_pinvou_home: Some("original-pinvou".into()),
                previous_userprofile: Some("original-profile".into()),
                cleanup_dir: throwaway.clone(),
            };
            // 守卫存续期间环境是夹具值（改写生效）。
            // SAFETY: 同上。
            unsafe {
                std::env::set_var("HOME", "fixture-home");
            }
            assert_eq!(
                std::env::var_os("HOME").as_deref(),
                Some(std::ffi::OsStr::new("fixture-home"))
            );
        }
        assert_eq!(
            std::env::var_os("HOME").as_deref(),
            Some(std::ffi::OsStr::new("original-home"))
        );
        assert_eq!(
            std::env::var_os("PINVOU3_HOME").as_deref(),
            Some(std::ffi::OsStr::new("original-pinvou"))
        );
        assert_eq!(
            std::env::var_os("USERPROFILE").as_deref(),
            Some(std::ffi::OsStr::new("original-profile"))
        );
        // 原本缺失：清空初值 → 守卫快照 None → 三个变量**都先设值**（只设
        // HOME 的话，另外两条 None 臂根本没被走到——守卫存续期它们始终
        // 缺失，「把有值删掉」的路径形同虚设；2026-11-27 评审 P3）→ drop
        // → 逐一检查恢复为缺失。
        // SAFETY: 同上。
        unsafe {
            std::env::remove_var("HOME");
            std::env::remove_var("PINVOU3_HOME");
            std::env::remove_var("USERPROFILE");
        }
        {
            let _guard = HostHomeEnvGuard {
                previous_home: None,
                previous_pinvou_home: None,
                previous_userprofile: None,
                cleanup_dir: throwaway.clone(),
            };
            // 三个都在守卫存续期设值，把「快照 None → 恢复为缺失」真正走一遍。
            // SAFETY: 同上。
            unsafe {
                std::env::set_var("HOME", "fixture-home");
                std::env::set_var("PINVOU3_HOME", "fixture-pinvou");
                std::env::set_var("USERPROFILE", "fixture-profile");
            }
            assert_eq!(
                std::env::var_os("HOME").as_deref(),
                Some(std::ffi::OsStr::new("fixture-home"))
            );
            assert_eq!(
                std::env::var_os("PINVOU3_HOME").as_deref(),
                Some(std::ffi::OsStr::new("fixture-pinvou"))
            );
            assert_eq!(
                std::env::var_os("USERPROFILE").as_deref(),
                Some(std::ffi::OsStr::new("fixture-profile"))
            );
        }
        assert_eq!(
            std::env::var_os("HOME"),
            None,
            "原本缺失的 HOME 必须保持缺失"
        );
        assert_eq!(std::env::var_os("PINVOU3_HOME"), None);
        assert_eq!(std::env::var_os("USERPROFILE"), None);
        // 外层真实初值由 _outer 的 Drop 还原（先于 ENV_LOCK 释放），不再有
        // 手动恢复块。
    }

    #[test]
    fn host_file_listing_accepts_the_default_home_directory() {
        // 两次读 HOME(初始目录 :55 与根列表 :105)隔着 validate/read_dir/
        // metadata,持锁写方(TempHome)在窗口内还原/删除临时目录会让两次读
        // 不一致——整只用例握共享 ENV_LOCK 并把 HOME 钉到本用例自己的稳定
        // 目录,读写窗口不再观察切换中的 HOME(2026-11-26 review 指控 2)。
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let stable_home = std::env::temp_dir().join(format!(
            "pinvou3-file-access-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&stable_home).unwrap();
        // macOS 的 temp_dir 走符号链接(/var/folders → /private/var/...),而
        // validate_browsable_path 会规范化路径——HOME 钉成 canonical 形态,
        // 否则初始目录与根列表的展示路径失配。
        let stable_home = std::fs::canonicalize(&stable_home).unwrap_or(stable_home);
        // round-14 评审 P2-3/P3-5：Windows 的实际用户目录输入是 USERPROFILE
        // （windows_path.rs:11 优先于 HOME），一并钉入夹具。守卫在修改环境
        // 之前建立：还原与清理只在 Drop 一次性完成（2026-11-27 评审 P2——
        // 手动恢复+Drop 双恢复会把已还原的有值变量当成缺失删除），正常返回
        // 与 unwind 同路，随后才随作用域释放 ENV_LOCK。
        let _env_guard = HostHomeEnvGuard {
            previous_home: std::env::var_os("HOME"),
            previous_pinvou_home: std::env::var_os("PINVOU3_HOME"),
            previous_userprofile: std::env::var_os("USERPROFILE"),
            cleanup_dir: stable_home.clone(),
        };
        // SAFETY: 同上，锁仍在握。
        unsafe {
            std::env::set_var("HOME", &stable_home);
            std::env::set_var("PINVOU3_HOME", &stable_home);
            std::env::set_var("USERPROFILE", &stable_home);
        }
        let listing = match list_host_files(None) {
            Ok(listing) => listing,
            Err(error) => panic!("default home directory should be browsable: {error}"),
        };

        let expected_home = platform::display_path(&stable_home);
        assert_eq!(
            listing.path, expected_home,
            "初始目录必须等于夹具 HOME（不得随宿主用户目录漂移）",
        );
        assert!(
            listing.roots.iter().any(|root| root.path == expected_home),
            "home root 应等于夹具 HOME：{:?}",
            listing.roots,
        );
        assert!(
            !listing.truncated,
            "an ordinary directory must not report truncation"
        );
    }

    /// A directory holding more raw entries than the response budget must
    /// report `truncated: true` instead of silently dropping the tail
    /// (limits-audit 2026-11: the old `read_dir.take(MAX)` gave the web UI
    /// no way to know entries were missing). Isolated HOME keeps the 5001
    /// fixture files out of the developer's real home; entry names avoid the
    /// sensitive-component blocklist.
    #[test]
    fn host_file_listing_reports_truncation_past_entry_budget() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&[
            "HOME",
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
        ]);
        // SAFETY: ENV_LOCK held via locked_env; env writes are serialized and
        // restored on drop. HOME covers POSIX/macOS, USERPROFILE the Windows
        // home source (HOMEDRIVE/HOMEPATH only matter when it is unset).
        let home = std::env::temp_dir().join(format!(
            "pinvou-remote-host-truncated-{}-{}",
            std::process::id(),
            crate::features::remote_control::short_token(12)
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        // The ~5001 fixtures must go even when an assert below panics, or a
        // red run leaves bulk files in temp_dir() behind it.
        struct RemoveHomeOnDrop<'a>(&'a std::path::Path);
        impl Drop for RemoveHomeOnDrop<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(self.0);
            }
        }
        let _cleanup = RemoveHomeOnDrop(&home);
        // SAFETY: mutating the process environment is not thread-safe on
        // all platforms; this test setup runs before any test spawns worker
        // threads and the guard above restores HOME on drop, so no other
        // thread can observe a torn write. (clippy::undocumented_unsafe_blocks)
        unsafe { std::env::set_var("HOME", &home) };
        // SAFETY: same single-threaded test-setup invariant as the HOME
        // write immediately above — Windows reads USERPROFILE for the same
        // relocation, and the value is a valid path owned by this test.
        unsafe { std::env::set_var("USERPROFILE", &home) };
        let directory = home.join("bulk");
        std::fs::create_dir_all(&directory).unwrap();
        for index in 0..=MAX_HOST_ENTRIES {
            std::fs::write(directory.join(format!("bulk-entry-{index:05}")), b"").unwrap();
        }

        let listing = list_host_files(Some(directory.to_string_lossy().into_owned()))
            .expect("the isolated bulk directory should be browsable");
        assert!(
            listing.truncated,
            "MAX_HOST_ENTRIES + 1 raw entries must set the truncation marker"
        );
        assert_eq!(
            listing.entries.len(),
            MAX_HOST_ENTRIES,
            "the response budget itself stays at MAX_HOST_ENTRIES"
        );

        // Exactly MAX entries: the iterator exhausts, no truncation marker.
        let last = std::fs::read_dir(&directory)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .last()
            .expect("bulk entries exist");
        std::fs::remove_file(&last).unwrap();
        let exact = list_host_files(Some(directory.to_string_lossy().into_owned()))
            .expect("the bulk directory should stay browsable");
        assert!(
            !exact.truncated,
            "exactly MAX_HOST_ENTRIES entries must not report truncation"
        );
    }

    #[test]
    fn artifact_segment_helper_never_retains_parent_prefix() {
        assert_eq!(
            path_after_segment("ignored/workspace/reports/a.pdf", "workspace"),
            Some(PathBuf::from("reports/a.pdf"))
        );
        assert_eq!(path_after_segment("workspace", "workspace"), None);
    }

    #[test]
    fn artifact_chunk_limit_is_exactly_256_kib() {
        assert_eq!(MAX_TRANSFER_CHUNK_BYTES, 262_144);
    }

    #[test]
    fn artifact_chunk_requires_an_explicit_session_id() {
        assert_eq!(
            require_explicit_session_id("  ").unwrap_err(),
            "sessionId is required to download an artifact"
        );
        assert_eq!(
            require_explicit_session_id(" session-1 ").unwrap(),
            "session-1"
        );
    }

    #[test]
    fn resolved_file_chunks_preserve_offset_limit_and_eof() {
        let directory = std::env::temp_dir().join(format!(
            "pinvou-remote-file-access-{}-{}",
            std::process::id(),
            crate::features::remote_control::short_token(12)
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("artifact.bin");
        std::fs::write(&path, b"abcdef").unwrap();

        let first = read_resolved_file_chunk(&path, 2, Some(3)).unwrap();
        assert_eq!(first.name, "artifact.bin");
        assert_eq!(first.size, 6);
        assert_eq!(first.offset, 2);
        assert_eq!(first.data_base64, "Y2Rl");
        assert!(!first.eof);

        let last = read_resolved_file_chunk(&path, 5, Some(3)).unwrap();
        assert_eq!(last.data_base64, "Zg==");
        assert!(last.eof);

        std::fs::remove_dir_all(directory).unwrap();
    }
}
