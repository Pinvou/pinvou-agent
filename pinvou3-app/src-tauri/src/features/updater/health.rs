use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const UPDATE_HEALTH_SCHEMA_VERSION: u32 = 1;
const UPDATE_HEALTH_FILE: &str = "update-health.json";
const MAX_UPDATE_HEALTH_BYTES: u64 = 16 * 1024;
const MAX_VERSION_CHARS: usize = 128;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum UpdateHealthPhase {
    Pending,
    Ready,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct UpdateHealthRecord {
    schema_version: u32,
    transaction_id: String,
    from_version: String,
    target_version: String,
    platform: String,
    phase: UpdateHealthPhase,
    installed_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ready_at: Option<String>,
}

fn health_path() -> PathBuf {
    crate::platform::paths::updates_dir().join(UPDATE_HEALTH_FILE)
}

fn normalize_version(value: &str) -> Result<String, String> {
    let normalized = value.trim().trim_start_matches(['v', 'V']);
    if normalized.is_empty()
        || normalized.chars().count() > MAX_VERSION_CHARS
        || normalized.chars().any(char::is_whitespace)
    {
        return Err("更新健康状态包含无效版本号".to_string());
    }
    Ok(normalized.to_string())
}

#[cfg(test)]
fn write_record(path: &Path, record: &UpdateHealthRecord) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "更新健康状态路径没有父目录".to_string())?;
    std::fs::create_dir_all(parent).map_err(|error| format!("创建更新状态目录失败: {error}"))?;
    let payload = serde_json::to_vec_pretty(record)
        .map_err(|error| format!("序列化更新健康状态失败: {error}"))?;
    crate::platform::filesystem::atomic_write_private(path, &payload)
        .map_err(|error| format!("写入更新健康状态失败: {error}"))
}

fn read_record(path: &Path) -> Result<Option<UpdateHealthRecord>, String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("读取更新健康状态元数据失败: {error}")),
    };
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err("更新健康状态必须是普通非符号链接文件".to_string());
    }
    if metadata.len() > MAX_UPDATE_HEALTH_BYTES {
        return Err(format!(
            "更新健康状态超过 {} bytes 上限",
            MAX_UPDATE_HEALTH_BYTES
        ));
    }
    // 读走平台私有读原语（O_NOFOLLOW + 普通文件门 + 有界读）：元数据检查
    // 与实际读取之间的换文件窗口由读侧自检兜底（round-10 审 TOCTOU）。
    // round-11 审：读取预算收口在本文件自己的 16 KiB 门，而不是原语的
    // 16 MiB 默认档——换文件窗口内被换成 ≤16 MiB 的大文件时，读侧只
    // 分配本文件预算的量再如实拒绝。
    let payload = crate::platform::filesystem::read_private_data_file_bytes_within(
        path,
        MAX_UPDATE_HEALTH_BYTES,
    )
    .map_err(|error| format!("读取更新健康状态失败: {error}"))?;
    if payload.len() as u64 > MAX_UPDATE_HEALTH_BYTES {
        return Err(format!(
            "更新健康状态超过 {} bytes 上限",
            MAX_UPDATE_HEALTH_BYTES
        ));
    }
    let record: UpdateHealthRecord = serde_json::from_slice(&payload)
        .map_err(|error| format!("解析更新健康状态失败: {error}"))?;
    validate_record(record).map(Some)
}

fn validate_record(mut record: UpdateHealthRecord) -> Result<UpdateHealthRecord, String> {
    if record.schema_version != UPDATE_HEALTH_SCHEMA_VERSION {
        return Err(format!(
            "不支持的更新健康状态版本: {}",
            record.schema_version
        ));
    }
    record.from_version = normalize_version(&record.from_version)?;
    record.target_version = normalize_version(&record.target_version)?;
    if record.transaction_id.trim().is_empty()
        || record.transaction_id.len() > 64
        || record.platform.trim().is_empty()
        || record.platform.len() > 32
        || record.installed_at.trim().is_empty()
    {
        return Err("更新健康状态字段无效".to_string());
    }
    Ok(record)
}

pub(super) fn observe_pending_update(current_version: &str, platform: &str) {
    match read_record(&health_path()) {
        Ok(None) => {}
        Ok(Some(record)) => crate::platform::startup::mark_with_detail(
            "rust",
            "update_health:observed",
            &format!(
                "phase={:?} from={} target={} current={} platform={} current_platform={}",
                record.phase,
                record.from_version,
                record.target_version,
                current_version,
                record.platform,
                platform,
            ),
        ),
        Err(error) => crate::platform::startup::mark_with_detail(
            "rust",
            "update_health:invalid",
            &format!("preserving recovery artifacts: {error}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(from: &str, target: &str, platform: &str) -> UpdateHealthRecord {
        UpdateHealthRecord {
            schema_version: UPDATE_HEALTH_SCHEMA_VERSION,
            transaction_id: "txn-1".to_string(),
            from_version: from.to_string(),
            target_version: target.to_string(),
            platform: platform.to_string(),
            phase: UpdateHealthPhase::Pending,
            installed_at: "2026-10-08T00:00:00Z".to_string(),
            ready_at: None,
        }
    }

    #[test]
    fn read_record_round_trips_and_normalizes_valid_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UPDATE_HEALTH_FILE);
        assert_eq!(read_record(&path).unwrap(), None);

        write_record(&path, &record("v1.0.0", "2.0.0", "macos")).unwrap();
        let read = read_record(&path).unwrap().expect("marker present");
        assert_eq!(read.from_version, "1.0.0");
        assert_eq!(read.target_version, "2.0.0");
        assert_eq!(read.phase, UpdateHealthPhase::Pending);
    }

    #[test]
    fn malformed_oversized_or_non_regular_marker_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        for payload in [
            b"not-json".to_vec(),
            vec![b'x'; MAX_UPDATE_HEALTH_BYTES as usize + 1],
        ] {
            let path = dir.path().join(format!("state-{}", payload.len()));
            std::fs::write(&path, payload).unwrap();
            assert!(read_record(&path).is_err());
            assert!(path.exists());
        }

        let mut invalid = record("1.0.0", "2.0.0", "macos");
        invalid.schema_version = 99;
        let invalid_path = dir.path().join("bad-schema");
        write_record(&invalid_path, &invalid).unwrap();
        assert!(read_record(&invalid_path).is_err());

        let dir_as_file = dir.path().join("directory-marker");
        std::fs::create_dir_all(&dir_as_file).unwrap();
        assert!(read_record(&dir_as_file).is_err());
    }

    #[test]
    fn observe_pending_update_handles_missing_valid_and_corrupt_markers() {
        crate::platform::test_support::with_temp_home("pinvou-update-health-observe", || {
            observe_pending_update("1.0.0", "macos");
            let path = health_path();
            write_record(&path, &record("1.0.0", "2.0.0", "macos")).unwrap();
            observe_pending_update("2.0.0", "macos");
            std::fs::write(&path, b"corrupt").unwrap();
            observe_pending_update("2.0.0", "macos");
            assert!(path.exists(), "observer must preserve recovery artifacts");
        });
    }

    // 2000 次真实 fs 探针的延迟分布观测：断言为零（仅打印），跑进默认
    // cargo test 只添 CI 噪声——#[ignore] 收口，需要观测时手动跑。
    #[test]
    #[ignore = "latency benchmark: 2000 real fs probes, asserts nothing beyond read_record success"]
    fn missing_marker_probe_reports_manual_latency_distribution() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UPDATE_HEALTH_FILE);
        let mut samples = Vec::with_capacity(2_000);
        for _ in 0..2_000 {
            let started = std::time::Instant::now();
            assert!(read_record(&path).unwrap().is_none());
            samples.push(started.elapsed().as_nanos() as u64);
        }
        samples.sort_unstable();
        eprintln!(
            "update_health_missing_marker_ns p50={} p95={} max={} samples={}",
            samples[samples.len() / 2],
            samples[samples.len() * 95 / 100],
            samples[samples.len() - 1],
            samples.len()
        );
    }
}
