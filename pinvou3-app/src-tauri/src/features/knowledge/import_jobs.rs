//! 知识集批量导入任务的持久化状态机。
//!
//! 任务与文件状态写入知识库同一 SQLite；进程异常退出后将 `running` 文件恢复为
//! `pending`，由用户明确续跑。正式文档分块的原子提交由 `L1Store` 完成。
//!
// architecture-guard: allow-target-cfg -- one Windows-only fixture below
// (unique_existing_files_keeps_verbatim_and_plain_sensitive_siblings) must
// create real `folder.`/`folder` sibling directories. The collision it
// guards is a Win32 namespace semantic: plain parsing folds the trailing
// dot of every component, so the two plain spellings resolve to one file
// unless the literal `folder.` is reached through the verbatim grammar
// (other filesystems keep the names lexically distinct); the fixture
// exercises this feature consumer against the platform adapter's identity
// semantics, and moving it into the adapter would invert the
// app->features->platform dependency.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::now;

const FAILED_FILES_PREVIEW_LIMIT: usize = 20;
const FAILED_FILES_PAGE_MAX: usize = 50;

#[derive(Debug, Clone)]
pub(super) struct ImportItem {
    pub id: i64,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FailedImportFile {
    pub item_id: i64,
    pub name: String,
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FailedImportFilePage {
    pub files: Vec<FailedImportFile>,
    pub next_offset: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImportJobState {
    pub job_id: Option<String>,
    pub running: bool,
    pub resumable: bool,
    /// The job was explicitly cancelled. Without this flag a cancelled job
    /// is indistinguishable from a finished one (running=false with a
    /// job_id), which made the CLI's phase derivation report `done` right
    /// after a successful cancel.
    pub cancelled: bool,
    pub collection_id: i64,
    /// 已处理文件数（成功、跳过和失败）。
    pub done: u64,
    pub total: u64,
    pub failed: u64,
    pub current_path: Option<String>,
    pub current_chunks_done: u64,
    pub current_chunks_total: u64,
    /// Job-row `updated_at` (epoch seconds). Round-37 review: this is the
    /// WALK-phase heartbeat the CLI's stall detector reads — the source-root
    /// walk and the model load run before any item exists, so the per-item
    /// counters above cannot move; the importer ticks this column instead,
    /// and a frozen `updated_at` on a preparing/running job is the real
    /// wedged-thread signal.
    #[serde(default)]
    pub updated_at: Option<i64>,
    /// Files the explicit-import walk enumerated and the exclusion rules
    /// rejected directly (round-51 limits audit disclosure). The allowlist
    /// (`Excluder::default`) prunes silently by design, which left an import
    /// over a non-whitelisted root (e.g. a source tree) staging zero files
    /// with only the survivor count visible — this count makes the pruning
    /// visible in the job state/result. A lower bound by construction: a
    /// pruned DIRECTORY cuts its whole subtree before enumeration, so files
    /// under it are neither walked nor counted. `0` on jobs walked before
    /// the column existed (pre-v5 stores).
    #[serde(default)]
    pub skipped_by_excluder: u64,
    /// Warnings from files that indexed but only PARTIALLY (the parser had to
    /// skip parts, e.g. unreadable worksheets). Persisted on the completed
    /// item's `error` column by `L1Store::ingest_import_item` — `NULL`
    /// means a complete index — and aggregated here so a local partial import
    /// warns visibly like the remote-KB lane instead of reading as a clean
    /// success. Kept bounded: at most `PARTIAL_WARNINGS_KEEP` named entries
    /// plus a trailing "...and N more" summary entry when truncated.
    #[serde(default)]
    pub partial_warnings: Vec<String>,
    pub failed_files: Vec<FailedImportFile>,
}

/// Named partial-index warnings kept per job before truncation (mirrors the
/// parser-side cap in pinvou-knowledge; the UI surfaces the notice, not the
/// full log).
const PARTIAL_WARNINGS_KEEP: usize = 5;

#[derive(Clone)]
pub(super) struct ImportJobStore {
    conn: Arc<Mutex<Connection>>,
}

impl ImportJobStore {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }

    /// 进程已经消失，数据库里的 running/preparing 不可能仍在执行。将当前文件退回
    /// pending，保留已暂存的 chunks，等待用户续跑。
    pub fn recover_interrupted(&self) -> rusqlite::Result<Option<ImportJobState>> {
        let c = self.conn.lock();
        let now = now();
        c.execute(
            "UPDATE knowledge_import_items SET state='pending',updated_at=?1 \
             WHERE state='running' AND job_id IN (SELECT id FROM knowledge_import_jobs \
             WHERE state IN ('preparing','running'))",
            params![now],
        )?;
        c.execute(
            "UPDATE knowledge_import_jobs SET state='interrupted',updated_at=?1 \
             WHERE state IN ('preparing','running')",
            params![now],
        )?;
        drop(c);
        self.latest_state()
    }

    pub fn create(&self, collection_id: i64, roots: &[PathBuf]) -> rusqlite::Result<String> {
        let id = format!(
            "kb-import-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let roots: Vec<String> = roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let roots_json = serde_json::to_string(&roots).unwrap_or_else(|_| "[]".into());
        let now = now();
        let changed = self.conn.lock().execute(
            "INSERT INTO knowledge_import_jobs(id,collection_id,roots_json,state,created_at,updated_at) \
             SELECT ?1,?2,?3,'preparing',?4,?4 WHERE EXISTS(SELECT 1 FROM collections WHERE id=?2)",
            params![id, collection_id, roots_json, now],
        )?;
        if changed == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(id)
    }

    pub fn roots(&self, job_id: &str) -> rusqlite::Result<Vec<PathBuf>> {
        let raw: String = self.conn.lock().query_row(
            "SELECT roots_json FROM knowledge_import_jobs WHERE id=?1",
            params![job_id],
            |r| r.get(0),
        )?;
        let roots: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
        Ok(roots.into_iter().map(PathBuf::from).collect())
    }

    pub fn prepare_items(&self, job_id: &str, files: &[PathBuf]) -> rusqlite::Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let state: String = tx.query_row(
            "SELECT state FROM knowledge_import_jobs WHERE id=?1",
            params![job_id],
            |r| r.get(0),
        )?;
        if state == "cancelled" {
            tx.commit()?;
            return Ok(());
        }
        let now = now();
        // The promotion carries the same state guard as `resume`: a job that a
        // concurrent interrupt (e.g. the CLI's stall timeout) or cancel pulled
        // out of the pre-item walk must never be resurrected to `running`.
        let promoted = tx.execute(
            "UPDATE knowledge_import_jobs SET state='running',updated_at=?2 \
             WHERE id=?1 AND state IN ('preparing','running')",
            params![job_id, now],
        )?;
        if promoted == 0 {
            tx.commit()?;
            return Ok(());
        }
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR IGNORE INTO knowledge_import_items(job_id,path,name,state,updated_at) \
                 VALUES(?1,?2,?3,'pending',?4)",
            )?;
            for path in files {
                let path_str = path.to_string_lossy();
                let name = path
                    .file_name()
                    .and_then(|v| v.to_str())
                    .unwrap_or("(unnamed)");
                stmt.execute(params![job_id, path_str.as_ref(), name, now])?;
            }
        }
        tx.commit()
    }

    /// Persist the explicit-import walk's excluded-file count (round-51
    /// limits audit disclosure): the allowlist prunes silently by design,
    /// and this count is what makes a fully-pruned root legible in the job
    /// state/result instead of only the survivor count. The v5 column exists
    /// on every store after `Store::open`'s migration, so a failure here is
    /// a real store fault and the caller routes it through the same
    /// infrastructure-error path as `prepare_items`.
    pub fn set_skipped_by_excluder(&self, job_id: &str, skipped: u64) -> rusqlite::Result<()> {
        // SQLite has no unsigned 64-bit type; clamp instead of wrapping a
        // huge count negative.
        let skipped = i64::try_from(skipped).unwrap_or(i64::MAX);
        self.conn.lock().execute(
            "UPDATE knowledge_import_jobs SET skipped_by_excluder=?2 WHERE id=?1",
            params![job_id, skipped],
        )?;
        Ok(())
    }

    pub fn item_count(&self, job_id: &str) -> rusqlite::Result<i64> {
        self.conn.lock().query_row(
            "SELECT COUNT(*) FROM knowledge_import_items WHERE job_id=?1",
            params![job_id],
            |r| r.get(0),
        )
    }

    pub fn resume(&self, job_id: &str) -> rusqlite::Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let now = now();
        let changed = tx.execute(
            "UPDATE knowledge_import_jobs SET state='running',updated_at=?2,finished_at=NULL \
             WHERE id=?1 AND state='interrupted'",
            params![job_id, now],
        )?;
        if changed == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.execute(
            "UPDATE knowledge_import_items SET state='pending',updated_at=?2 \
             WHERE job_id=?1 AND state='running'",
            params![job_id, now],
        )?;
        tx.commit()
    }

    pub fn retry_item(&self, job_id: &str, item_id: i64) -> rusqlite::Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let now = now();
        // 只允许从中断或部分失败的任务重试单个失败文件；已取消或已完成的任务不能被单文件
        // 重试悄悄复活。job 与 item 的状态迁移在同一事务内，任一不满足条件整体回滚。
        let job_changed = tx.execute(
            "UPDATE knowledge_import_jobs SET state='running',updated_at=?2,finished_at=NULL \
             WHERE id=?1 AND state IN ('interrupted','done_with_errors')",
            params![job_id, now],
        )?;
        if job_changed == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let item_changed = tx.execute(
            "UPDATE knowledge_import_items SET state='pending',error=NULL,updated_at=?3 \
             WHERE id=?2 AND job_id=?1 AND state='failed'",
            params![job_id, item_id, now],
        )?;
        if item_changed == 0 {
            // Round-45 review: the job-level and item-level misses must not
            // share `QueryReturnedNoRows` — a script keying on the CLI's
            // `knowledge_index_job_not_found` code would take the wrong
            // branch for a bad item id on a perfectly resumable job. The
            // CLI maps this marker to `knowledge_index_item_not_found`.
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "knowledge index item {item_id}{}{job_id}",
                super::INDEX_ITEM_NOT_FAILED_MARKER
            )));
        }
        tx.commit()
    }

    pub fn claim_next(&self, job_id: &str) -> rusqlite::Result<Option<ImportItem>> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let row = tx
            .query_row(
                "SELECT id,path FROM knowledge_import_items \
                 WHERE job_id=?1 AND state='pending' ORDER BY id LIMIT 1",
                params![job_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((id, path)) = row else {
            tx.commit()?;
            return Ok(None);
        };
        tx.execute(
            "UPDATE knowledge_import_items SET state='running',attempts=attempts+1,\
             error=NULL,updated_at=?2 WHERE id=?1",
            params![id, now()],
        )?;
        tx.commit()?;
        Ok(Some(ImportItem {
            id,
            path: PathBuf::from(path),
        }))
    }

    /// 只允许当前任务仍在运行时把它已 claim 的文件标为失败。取消任务或删除知识集后，
    /// 晚到的后台结果必须成为 no-op，不能把 cancelled 状态复活为 failed。
    pub fn mark_failed(&self, job_id: &str, item_id: i64, error: &str) {
        let _ = self.conn.lock().execute(
            "UPDATE knowledge_import_items SET state='failed',error=?3,updated_at=?4 \
             WHERE id=?2 AND job_id=?1 AND state='running' \
             AND EXISTS(SELECT 1 FROM knowledge_import_jobs WHERE id=?1 AND state='running')",
            params![job_id, item_id, error, now()],
        );
    }

    /// Walk-phase heartbeat (round-37 review MAJOR): the source-root walk
    /// runs before any item exists, so the per-item progress the CLI's
    /// liveness signature reads cannot move and a healthy import used to
    /// look wedged. Tick the job row's `updated_at` — a column both
    /// surfaces already read — so the CLI's stall detector sees life
    /// through the walk. Round-40 review: the doc used to claim the
    /// embedder load is covered too; it is NOT (nothing can tick beside
    /// that in-process call) — a load outlasting the stall bound lands
    /// `interrupted`/resumable, and the CLI's timeout remedy names that
    /// quiet phase. Guarded to non-terminal states so a terminal row's
    /// feed ordering is untouched. Best-effort: the caller treats a failed
    /// tick as one silent beat, not a stall.
    pub fn touch(&self, job_id: &str) -> rusqlite::Result<bool> {
        let c = self.conn.lock();
        let now = now();
        let touched = c.execute(
            "UPDATE knowledge_import_jobs SET updated_at=?1 \
             WHERE id=?2 AND state IN ('preparing','running')",
            params![now, job_id],
        )?;
        Ok(touched > 0)
    }

    /// Test seam: freeze a job row's heartbeat at a fixed epoch second — the
    /// crashed-owner shape the freshness guards
    /// (`KnowledgeService::start_index`,
    /// `refuse_fresh_foreign_running_import`) must degrade to allow on.
    #[cfg(test)]
    pub(crate) fn test_freeze_updated_at(&self, job_id: &str, updated_at: i64) -> usize {
        self.conn
            .lock()
            .execute(
                "UPDATE knowledge_import_jobs SET updated_at=?2 WHERE id=?1",
                params![job_id, updated_at],
            )
            .unwrap()
    }

    /// Park a running job at `interrupted` and return whether the transition
    /// APPLIED. A `false` return means the job was already terminal (the
    /// last item finished between the caller's state read and this call),
    /// so the caller must not park its collection at `pending` — a
    /// fully-indexed collection must not read as needing work with no
    /// self-healing path (`index resume` refuses a non-interrupted job).
    /// A transaction/execute/commit FAILURE also returns `false` (round-37
    /// review: never silently — all failure arms warn, so a busy-locked store
    /// or a rolled-back commit leaving the job `running` is diagnosable
    /// instead of reading as an already-terminal race).
    pub fn interrupt(&self, job_id: &str) -> bool {
        let mut c = self.conn.lock();
        let Ok(tx) = c.transaction() else {
            log::warn!(
                "knowledge import interrupt {job_id}: cannot start a transaction; the job stays running"
            );
            return false;
        };
        let now = now();
        if let Err(error) = tx.execute(
            "UPDATE knowledge_import_items SET state='pending',updated_at=?2 \
             WHERE job_id=?1 AND state='running'",
            params![job_id, now],
        ) {
            log::warn!(
                "knowledge import interrupt {job_id}: resetting the running item failed: {error}"
            );
        }
        let applied = tx
            .execute(
                "UPDATE knowledge_import_jobs SET state='interrupted',updated_at=?2 \
                 WHERE id=?1 AND state IN ('preparing','running')",
                params![job_id, now],
            )
            .map(|rows| rows > 0)
            .unwrap_or_else(|error| {
                log::warn!("knowledge import interrupt {job_id}: the transition failed: {error}");
                false
            });
        // Round-51 review: a rolled-back commit must not read as applied —
        // the execute above ran INSIDE the transaction, so a commit failure
        // (SQLITE_FULL / IOERR on a full disk) leaves the job `running`
        // while the row count said otherwise. The result is decision-bearing
        // (the caller parks its collection at `pending`), so the commit arm
        // follows the function's own "never silently" policy.
        tx.commit()
            .map(|_| applied)
            .unwrap_or_else(|error| {
                log::warn!(
                    "knowledge import interrupt {job_id}: the commit rolled back; the job stays running: {error}"
                );
                false
            })
    }

    pub fn cancel(&self, job_id: &str) -> rusqlite::Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let now = now();
        tx.execute(
            "UPDATE knowledge_import_jobs SET state='cancelled',updated_at=?2,finished_at=?2 \
             WHERE id=?1 AND state IN ('preparing','running','interrupted')",
            params![job_id, now],
        )?;
        tx.execute(
            "UPDATE knowledge_import_items SET state='cancelled',updated_at=?2 \
             WHERE job_id=?1 AND state IN ('pending','running')",
            params![job_id, now],
        )?;
        tx.execute(
            "DELETE FROM knowledge_import_staged_chunks WHERE job_id=?1",
            params![job_id],
        )?;
        tx.commit()
    }

    /// Whether the job has LEFT its runnable states (`preparing`/`running`)
    /// — an external `interrupt` or `cancel` landed mid-import. The ingest
    /// loop stops on this, not just on its in-memory `cancel` flag: a thread
    /// that is merely slow must not keep claiming the items `interrupt()`
    /// moved back to pending and end the job fully-ingested yet
    /// `interrupted`, which would force a no-op `index resume` purely to
    /// reconcile the state.
    ///
    /// Round-45 review: a read error is reported to the caller instead of
    /// being folded into `true` — an unreadable status read is
    /// indistinguishable from a wedged store, and silently treating it as
    /// "stopped" let the loop exit without `infrastructure_error`, leaving
    /// the row `running` with a `ready` collection badge. The caller routes
    /// the error through the same interrupt + infrastructure-error path as
    /// `claim_next`'s error arm.
    pub fn is_stopped(&self, job_id: &str) -> rusqlite::Result<bool> {
        self.conn.lock().query_row(
            "SELECT state NOT IN ('preparing','running') \
             FROM knowledge_import_jobs WHERE id=?1",
            params![job_id],
            |r| r.get::<_, bool>(0),
        )
    }

    pub fn finish(&self, job_id: &str) -> rusqlite::Result<()> {
        let c = self.conn.lock();
        let cancelled: bool = c.query_row(
            "SELECT state='cancelled' FROM knowledge_import_jobs WHERE id=?1",
            params![job_id],
            |r| r.get(0),
        )?;
        let pending: i64 = c.query_row(
            "SELECT COUNT(*) FROM knowledge_import_items WHERE job_id=?1 AND state IN ('pending','running')",
            params![job_id],
            |r| r.get(0),
        )?;
        if pending > 0 || cancelled {
            return Ok(());
        }
        let failed: i64 = c.query_row(
            "SELECT COUNT(*) FROM knowledge_import_items WHERE job_id=?1 AND state='failed'",
            params![job_id],
            |r| r.get(0),
        )?;
        let state = if failed > 0 {
            "done_with_errors"
        } else {
            "done"
        };
        let now = now();
        // The same state guard `prepare_items`/`resume` carry: an interrupted
        // or cancelled job must never be promoted to a terminal success by a
        // `finish` that lands after the interruption. The window is real —
        // the CLI's stall timeout can interrupt during a >300s
        // `expand_import_roots` walk, the guarded prepare then stages zero
        // items, and this finish (called by the import loop's ordinary
        // exit) would otherwise overwrite `interrupted` with `done`,
        // turning "zero sources ingested, resumable" into an exit-0
        // success whose promised remedy never materializes.
        c.execute(
            "UPDATE knowledge_import_jobs SET state=?2,updated_at=?3,finished_at=?3 \
             WHERE id=?1 AND state IN ('preparing','running')",
            params![job_id, state, now],
        )?;
        Ok(())
    }

    pub fn state(&self, job_id: &str) -> rusqlite::Result<ImportJobState> {
        self.read_state(Some(job_id))?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }

    pub fn latest_state(&self) -> rusqlite::Result<Option<ImportJobState>> {
        self.read_state(None)
    }

    pub fn failed_files_page(
        &self,
        job_id: &str,
        offset: usize,
        limit: usize,
    ) -> rusqlite::Result<FailedImportFilePage> {
        let limit = limit.clamp(1, FAILED_FILES_PAGE_MAX);
        // SQLite's OFFSET is i64 and treats a negative value as 0, so a raw
        // `offset as i64` would wrap a >i64::MAX usize negative and silently
        // serve page 0 again. Clamp into i64 at the top instead: an offset
        // that huge is past every stored row anyway, so the normal
        // LIMIT/OFFSET path answers the same honest empty page
        // (`next_offset: None`) with no special-cased early return.
        let offset = i64::try_from(offset).unwrap_or(i64::MAX);
        let c = self.conn.lock();
        let exists: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_import_jobs WHERE id=?1)",
            params![job_id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let mut stmt = c.prepare(
            "SELECT id,name,path,COALESCE(error,'') FROM knowledge_import_items \
             WHERE job_id=?1 AND state='failed' ORDER BY id LIMIT ?2 OFFSET ?3",
        )?;
        let files = stmt
            .query_map(params![job_id, (limit + 1) as i64, offset], |r| {
                Ok(FailedImportFile {
                    item_id: r.get(0)?,
                    name: r.get(1)?,
                    path: r.get(2)?,
                    error: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = files.len() > limit;
        Ok(FailedImportFilePage {
            files: files.into_iter().take(limit).collect(),
            // Only compute the next page offset when a next page exists.
            next_offset: has_more.then(|| (offset as u64) + (limit as u64)),
        })
    }

    /// 某任务 completed-with-warning 行的 (总数, 截断后文案) 读取。每个保留
    /// 条目带文件身份：警告文本只数不可读工作表，混合批量里横幅说不出哪个
    /// 文档要修复；同批次内 basename 撞名（East/West 的 Report.xlsx）时回退
    /// 存储路径消歧（审阅 P2 @3acf3325c），独立名保持短名形态。
    fn load_partial_warnings(
        c: &rusqlite::Connection,
        job_id: &str,
    ) -> rusqlite::Result<(i64, Vec<String>)> {
        let total: i64 = c.query_row(
            "SELECT COUNT(*) FROM knowledge_import_items \
             WHERE job_id=?1 AND state='completed' AND COALESCE(error,'')<>''",
            params![job_id],
            |r| r.get(0),
        )?;
        if total == 0 {
            return Ok((0, Vec::new()));
        }
        let mut stmt = c.prepare(
            "SELECT COALESCE(name,''), COALESCE(path,''), COALESCE(error,'') \
             FROM knowledge_import_items \
             WHERE job_id=?1 AND state='completed' AND COALESCE(error,'')<>'' \
             ORDER BY id LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![job_id, PARTIAL_WARNINGS_KEEP as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // 撞名计数横跨整个任务的 completed 行（审阅 P2 跟进 @54a918cad）：
        // 只数保留的警告行会漏两类歧义——姊妹同名文件是干净行（不在警告查
        // 询里）、或撞名对落在保留帽之外。GROUP BY 全量 completed 行后，
        // basename 在任务内出现 >1 即歧义，与该行是否带警告无关。
        let mut name_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        {
            let mut count_stmt = c.prepare(
                "SELECT COALESCE(name,''), COUNT(*) FROM knowledge_import_items \
                 WHERE job_id=?1 AND state='completed' AND COALESCE(name,'')<>'' \
                 GROUP BY COALESCE(name,'')",
            )?;
            let counted = count_stmt
                .query_map(params![job_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (name, count) in counted {
                name_counts.insert(name, count as usize);
            }
        }
        let warnings = rows
            .into_iter()
            .map(|(name, path, warning)| {
                let label = if name.is_empty() {
                    return warning;
                } else if name_counts.get(name.as_str()).copied().unwrap_or(0) > 1 {
                    // Same display name on two different files: the bare
                    // basename cannot say which one to repair — qualify with
                    // the stored path (empty paths degrade to the bare name
                    // rather than an empty label).
                    if path.is_empty() {
                        name.as_str()
                    } else {
                        path.as_str()
                    }
                } else {
                    name.as_str()
                };
                format!("{label}: {warning}")
            })
            .collect();
        Ok((total, warnings))
    }

    fn read_state(&self, job_id: Option<&str>) -> rusqlite::Result<Option<ImportJobState>> {
        let c = self.conn.lock();
        let row = if let Some(id) = job_id {
            c.query_row(
                "SELECT id,collection_id,state,updated_at FROM knowledge_import_jobs WHERE id=?1",
                params![id],
                read_job_row,
            )
            .optional()?
        } else {
            // 当前运行/可恢复/有失败项的任务始终优先于普通历史任务，避免新的成功任务
            // 遮蔽仍需用户处理的旧失败任务。多个失败任务按更新时间依次处理即可。
            c.query_row(
                "SELECT id,collection_id,state,updated_at \
                 FROM knowledge_import_jobs ORDER BY \
                 CASE state \
                   WHEN 'preparing' THEN 0 WHEN 'running' THEN 0 \
                   WHEN 'interrupted' THEN 1 WHEN 'done_with_errors' THEN 2 \
                   ELSE 3 END, updated_at DESC LIMIT 1",
                [],
                read_job_row,
            )
            .optional()?
        };
        let Some((id, collection_id, phase, updated_at)) = row else {
            return Ok(None);
        };
        let (total, completed, skipped, failed): (i64, i64, i64, i64) = c.query_row(
            "SELECT COUNT(*),\
             COALESCE(SUM(CASE WHEN state='completed' THEN 1 ELSE 0 END),0),\
             COALESCE(SUM(CASE WHEN state='skipped' THEN 1 ELSE 0 END),0),\
             COALESCE(SUM(CASE WHEN state='failed' THEN 1 ELSE 0 END),0)\
             FROM knowledge_import_items WHERE job_id=?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let current = c
            .query_row(
                "SELECT path,completed_chunks,total_chunks FROM knowledge_import_items \
                 WHERE job_id=?1 AND (state='running' OR (state='pending' AND completed_chunks>0)) \
                 ORDER BY CASE state WHEN 'running' THEN 0 ELSE 1 END,completed_chunks DESC,id LIMIT 1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        let mut stmt = c.prepare(
            "SELECT id,name,path,COALESCE(error,'') FROM knowledge_import_items \
             WHERE job_id=?1 AND state='failed' ORDER BY id LIMIT ?2",
        )?;
        let failed_files = stmt
            .query_map(params![id, FAILED_FILES_PREVIEW_LIMIT as i64], |r| {
                Ok(FailedImportFile {
                    item_id: r.get(0)?,
                    name: r.get(1)?,
                    path: r.get(2)?,
                    error: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let (current_path, current_chunks_done, current_chunks_total) = current
            .map(|(path, done, total)| (Some(path), done as u64, total as u64))
            .unwrap_or((None, 0, 0));
        let skipped_by_excluder: i64 = c.query_row(
            "SELECT COALESCE(skipped_by_excluder,0) FROM knowledge_import_jobs WHERE id=?1",
            params![id],
            |r| r.get(0),
        )?;
        // Completed items whose `error` column carries the parser's partial
        // warning (see ImportJobState::partial_warnings). Counted first so a
        // truncation can keep an honest "...and N more" tail instead of a
        // silently dropped remainder.
        let (mut partial_warnings_total, mut partial_warnings) =
            Self::load_partial_warnings(&c, &id)?;
        // 警告面的权威来源 = **最新的终态批次**（审阅 P2 @82be7c6be）：
        // general 轮询的状态体归属所选任务（旧失败/interrupted 优先是
        // failed-file 面的刻意设计），但 partial 警告必须跟随最新完成结果——
        // - 修复后重导（最新终态批次无警告）→ 不再回显更旧批次的过期警告
        //   （「最新带警告批次」规则会让 repaired 条目继续挂过期警告）；
        // - 旧 interrupted 任务被选中时，更新完成批次的警告照常显示（旧
        //   phase 守卫会把新批次警告藏掉）；
        // - 同一时间戳以 rowid 破平局（后建批次=当前批次）。failed_files 仍
        //   归所选任务；显式按 id 查询保持原样（该调用方点名要那个任务）。
        if job_id.is_none() {
            let latest_terminal = c
                .query_row(
                    "SELECT j.id FROM knowledge_import_jobs j \
                     WHERE j.state IN ('done','done_with_errors','cancelled') \
                     ORDER BY j.updated_at DESC, j.rowid DESC LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            match latest_terminal {
                Some(source_job) if source_job != id => {
                    let (shadow_total, shadow_warnings) =
                        Self::load_partial_warnings(&c, &source_job)?;
                    partial_warnings_total = shadow_total;
                    partial_warnings = shadow_warnings;
                }
                _ => {}
            }
        }
        if let Some(remaining) = usize::try_from(partial_warnings_total)
            .ok()
            .and_then(|total| {
                total
                    .checked_sub(partial_warnings.len())
                    .filter(|more| *more > 0)
            })
        {
            partial_warnings.push(format!("...and {remaining} more partially indexed file(s)"));
        }
        Ok(Some(ImportJobState {
            job_id: Some(id),
            running: matches!(phase.as_str(), "preparing" | "running"),
            resumable: phase == "interrupted",
            cancelled: phase == "cancelled",
            collection_id,
            done: (completed + skipped + failed) as u64,
            total: total as u64,
            failed: failed as u64,
            current_path,
            current_chunks_done,
            current_chunks_total,
            updated_at,
            skipped_by_excluder: skipped_by_excluder.max(0) as u64,
            partial_warnings,
            failed_files,
        }))
    }
}

fn read_job_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, i64, String, Option<i64>)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

/// The dedup key uses the platform-wide path-identity folding
/// ([`crate::platform::os::filesystem_path_identity_key`] — case/separator
/// insensitive on Windows), consistent with the projects/sessions/codex_acp/
/// remote_knowledge domains; a bare string key would import different
/// spellings of the same file as duplicates.
pub(super) fn unique_existing_files(files: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut files: Vec<_> = files.into_iter().filter(|p| p.is_file()).collect();
    files.sort_by_key(|a| crate::platform::os::filesystem_path_identity_key(&a.to_string_lossy()));
    files.dedup_by(|a, b| {
        crate::platform::os::filesystem_path_identity_key(&a.to_string_lossy())
            == crate::platform::os::filesystem_path_identity_key(&b.to_string_lossy())
    });
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::knowledge::l1::L1Store;
    use crate::features::knowledge::store::Store;

    fn setup() -> (ImportJobStore, L1Store, i64) {
        let store = Store::open_in_memory().unwrap();
        let conn = store.conn_arc();
        let l1 = L1Store::new(conn.clone());
        let collection_id = l1.create_collection("测试", None, None).unwrap();
        (ImportJobStore::new(conn), l1, collection_id)
    }

    /// Round-37 review MAJOR: `touch` is the walk-phase heartbeat the CLI's
    /// stall detector reads — it must move a preparing/running job's
    /// `updated_at` (the only observable that moves before items exist)
    /// and must leave TERMINAL rows untouched (a cancelled job's feed
    /// ordering rides `updated_at`; ticking it would re-rank history).
    #[test]
    fn touch_moves_running_rows_and_leaves_terminal_rows_frozen() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];
        let job_id = jobs.create(collection_id, &roots).unwrap();
        // Force a distinguishable baseline: the clock may not have ticked a
        // whole second since create, so "moved" must be proven against a
        // frozen sentinel, not against create-time.
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_jobs SET updated_at=1000 WHERE id=?1",
                params![job_id],
            )
            .unwrap();
        }
        assert_eq!(
            jobs.touch(&job_id).unwrap(),
            true,
            "a preparing job must accept the heartbeat"
        );
        let after = jobs.state(&job_id).unwrap().updated_at;
        assert_ne!(
            after,
            Some(1000),
            "touch must move the row off the frozen baseline (the CLI's \
             signature reads exactly this field)"
        );

        // Terminal rows stay frozen.
        jobs.cancel(&job_id).unwrap();
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_jobs SET updated_at=2000 WHERE id=?1",
                params![job_id],
            )
            .unwrap();
        }
        assert_eq!(
            jobs.touch(&job_id).unwrap(),
            false,
            "a cancelled (terminal) job must refuse the heartbeat"
        );
        let frozen = jobs.state(&job_id).unwrap().updated_at;
        assert_eq!(frozen, Some(2000), "the terminal row's stamp is untouched");
    }

    #[test]
    fn restart_preserves_completed_items_and_chunk_checkpoint() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];
        let job_id = jobs.create(collection_id, &roots).unwrap();
        jobs.prepare_items(
            &job_id,
            &[PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.md")],
        )
        .unwrap();
        let first = jobs.claim_next(&job_id).unwrap().unwrap();
        let second = {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed' WHERE id=?1",
                params![first.id],
            )
            .unwrap();
            drop(c);
            jobs.claim_next(&job_id).unwrap().unwrap()
        };
        jobs.conn
            .lock()
            .execute(
                "INSERT INTO knowledge_import_staged_chunks(job_id,item_id,ord,text,n_tokens) VALUES(?1,?2,0,'部分内容',4)",
                params![job_id, second.id],
            )
            .unwrap();
        jobs.conn
            .lock()
            .execute(
                "UPDATE knowledge_import_items SET total_chunks=3,completed_chunks=1 WHERE id=?1",
                params![second.id],
            )
            .unwrap();

        let recovered = jobs.recover_interrupted().unwrap().unwrap();
        assert!(recovered.resumable);
        // a.md 已完成、b.md 退回 pending：done 只计已完成的那份。
        assert_eq!(recovered.done, 1);
        assert_eq!(recovered.total, 2);
        let pending: String = jobs
            .conn
            .lock()
            .query_row(
                "SELECT state FROM knowledge_import_items WHERE id=?1",
                params![second.id],
                |r| r.get(0),
            )
            .unwrap();
        let staged: i64 = jobs
            .conn
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM knowledge_import_staged_chunks WHERE item_id=?1",
                params![second.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pending, "pending");
        assert_eq!(staged, 1, "重启恢复不能丢失文件内分块检查点");
    }

    #[test]
    fn retry_only_requeues_selected_failed_item() {
        let (jobs, _l1, collection_id) = setup();
        let job_id = jobs.create(collection_id, &[]).unwrap();
        jobs.prepare_items(
            &job_id,
            &[PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.md")],
        )
        .unwrap();
        let first = jobs.claim_next(&job_id).unwrap().unwrap();
        jobs.mark_failed(&job_id, first.id, "失败 A");
        let second = jobs.claim_next(&job_id).unwrap().unwrap();
        jobs.mark_failed(&job_id, second.id, "失败 B");
        jobs.finish(&job_id).unwrap();

        jobs.retry_item(&job_id, first.id).unwrap();
        let states: Vec<(i64, String)> = {
            let c = jobs.conn.lock();
            let mut stmt = c
                .prepare("SELECT id,state FROM knowledge_import_items ORDER BY id")
                .unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(states[0], (first.id, "pending".into()));
        assert_eq!(states[1], (second.id, "failed".into()));
    }

    /// Round-45 review: an item-level miss (bad item id on a resumable job)
    /// must not share `QueryReturnedNoRows` with the job-level miss — the
    /// CLI maps that shape to `knowledge_index_job_not_found`, which sent
    /// scripts hunting for a job problem when the item id was at fault.
    #[test]
    fn retry_item_distinguishes_an_item_miss_from_a_job_miss() {
        let (jobs, _l1, collection_id) = setup();
        let job_id = jobs.create(collection_id, &[]).unwrap();
        jobs.prepare_items(&job_id, &[PathBuf::from("/tmp/a.md")])
            .unwrap();
        let item = jobs.claim_next(&job_id).unwrap().unwrap();
        jobs.mark_failed(&job_id, item.id, "失败");
        jobs.finish(&job_id).unwrap();

        let error = jobs.retry_item(&job_id, 999_999).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(crate::features::knowledge::INDEX_ITEM_NOT_FAILED_MARKER.trim()),
            "item miss must carry the item-level marker, got: {error}"
        );
        // The failed item update rolled back: the job stays resumable.
        let state: String = {
            let c = jobs.conn.lock();
            c.query_row(
                "SELECT state FROM knowledge_import_jobs WHERE id=?1",
                params![job_id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(state, "done_with_errors");

        // The job-level miss keeps the driver's no-rows shape the CLI
        // already maps to `knowledge_index_job_not_found`.
        let error = jobs.retry_item("no-such-job", item.id).unwrap_err();
        assert!(matches!(error, rusqlite::Error::QueryReturnedNoRows));
    }

    /// Round-45 review: an unreadable status read must surface as `Err` for
    /// the ingest loop to route through interrupt + infrastructure_error —
    /// folding it into `true` broke the loop without `infrastructure_error`
    /// and left a zombie `running` row under a `ready` collection badge.
    #[test]
    fn is_stopped_reports_read_errors_instead_of_failing_open() {
        let (jobs, _l1, collection_id) = setup();
        let job_id = jobs.create(collection_id, &[]).unwrap();
        assert_eq!(jobs.is_stopped(&job_id).unwrap(), false);
        jobs.cancel(&job_id).unwrap();
        assert_eq!(jobs.is_stopped(&job_id).unwrap(), true);
        {
            let c = jobs.conn.lock();
            c.execute("DROP TABLE knowledge_import_jobs", []).unwrap();
        }
        assert!(jobs.is_stopped(&job_id).is_err());
    }

    #[test]
    fn actionable_job_is_not_hidden_and_all_failed_items_are_returned() {
        let (jobs, _l1, collection_id) = setup();
        let failed_job = jobs.create(collection_id, &[]).unwrap();
        let files: Vec<PathBuf> = (0..105)
            .map(|n| PathBuf::from(format!("/tmp/failed-{n}.md")))
            .collect();
        jobs.prepare_items(&failed_job, &files).unwrap();
        while let Some(item) = jobs.claim_next(&failed_job).unwrap() {
            jobs.mark_failed(&failed_job, item.id, "解析失败");
        }
        jobs.finish(&failed_job).unwrap();

        let successful_job = jobs.create(collection_id, &[]).unwrap();
        jobs.prepare_items(&successful_job, &[]).unwrap();
        jobs.finish(&successful_job).unwrap();

        let visible = jobs.latest_state().unwrap().unwrap();
        assert_eq!(visible.job_id.as_deref(), Some(failed_job.as_str()));
        assert_eq!(visible.failed, 105);
        assert_eq!(visible.failed_files.len(), FAILED_FILES_PREVIEW_LIMIT);
        let first = jobs.failed_files_page(&failed_job, 0, 50).unwrap();
        let second = jobs
            .failed_files_page(&failed_job, first.next_offset.unwrap() as usize, 50)
            .unwrap();
        let third = jobs
            .failed_files_page(&failed_job, second.next_offset.unwrap() as usize, 50)
            .unwrap();
        assert_eq!(first.files.len(), 50);
        assert_eq!(second.files.len(), 50);
        assert_eq!(third.files.len(), 5);
        assert_eq!(third.next_offset, None);
    }

    /// An offset past i64::MAX cannot be a SQLite OFFSET (negative there
    /// means page 0), and `offset + limit` near usize::MAX would overflow
    /// before SQL ever ran. The usize→i64 clamp saturates at i64::MAX — an
    /// offset past every stored row — so both the saturating arm (usize::MAX)
    /// and the exact i64::MAX offset answer an honestly empty page
    /// (`next_offset: None`) instead of wrapping to page 0.
    #[test]
    fn huge_offset_answers_an_empty_page_without_wrapping() {
        let (jobs, _l1, collection_id) = setup();
        let job_id = jobs.create(collection_id, &[]).unwrap();
        jobs.prepare_items(&job_id, &[PathBuf::from("/tmp/a.md")])
            .unwrap();
        let item = jobs.claim_next(&job_id).unwrap().unwrap();
        jobs.mark_failed(&job_id, item.id, "失败 A");
        jobs.finish(&job_id).unwrap();

        for offset in [usize::MAX, i64::MAX as usize] {
            let page = jobs.failed_files_page(&job_id, offset, 50).unwrap();
            assert!(
                page.files.is_empty(),
                "an offset past i64::MAX must not serve page 0 again"
            );
            assert_eq!(page.next_offset, None);
        }
    }

    #[test]
    fn late_failure_does_not_revive_cancelled_item() {
        let (jobs, _l1, collection_id) = setup();
        let job_id = jobs.create(collection_id, &[]).unwrap();
        jobs.prepare_items(&job_id, &[PathBuf::from("/tmp/a.md")])
            .unwrap();
        let item = jobs.claim_next(&job_id).unwrap().unwrap();
        jobs.cancel(&job_id).unwrap();
        jobs.mark_failed(&job_id, item.id, "晚到的错误");

        let state: String = jobs
            .conn
            .lock()
            .query_row(
                "SELECT state FROM knowledge_import_items WHERE id=?1",
                params![item.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "cancelled");
    }

    #[test]
    fn cancel_propagates_sqlite_failure_and_rolls_back_state() {
        let (jobs, _l1, collection_id) = setup();
        let job_id = jobs.create(collection_id, &[]).unwrap();
        jobs.prepare_items(&job_id, &[PathBuf::from("/tmp/a.md")])
            .unwrap();
        jobs.conn
            .lock()
            .execute("DROP TABLE knowledge_import_staged_chunks", [])
            .unwrap();

        assert!(jobs.cancel(&job_id).is_err());
        let state = jobs.state(&job_id).unwrap();
        assert!(state.running, "取消事务失败时不得伪装为已取消");
    }

    #[test]
    fn retry_file_cannot_revive_cancelled_job() {
        let (jobs, _l1, collection_id) = setup();
        let job_id = jobs.create(collection_id, &[]).unwrap();
        jobs.prepare_items(
            &job_id,
            &[PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.md")],
        )
        .unwrap();
        let first = jobs.claim_next(&job_id).unwrap().unwrap();
        jobs.mark_failed(&job_id, first.id, "失败 A");
        // 取消后 failed 项保持 failed；重试它绝不能把 cancelled 任务悄悄翻回 running，
        // 否则其余被取消的文件会被永久遗弃。
        jobs.cancel(&job_id).unwrap();

        assert!(jobs.retry_item(&job_id, first.id).is_err());
        let job_state = jobs.state(&job_id).unwrap();
        assert!(
            !job_state.running && !job_state.resumable,
            "已取消任务不得被单文件重试复活"
        );
        let item_state: String = jobs
            .conn
            .lock()
            .query_row(
                "SELECT state FROM knowledge_import_items WHERE id=?1",
                params![first.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(item_state, "failed", "重试被拒时失败项状态不得变动");
    }

    #[test]
    fn interrupt_landing_during_prepare_is_not_promoted_back() {
        let (jobs, _l1, collection_id) = setup();
        let job_id = jobs.create(collection_id, &[]).unwrap();
        // The CLI's stall-timeout interrupt can land while the import thread
        // is still in the pre-item walk: the job is already `interrupted` by
        // the time the prepare transaction runs.
        jobs.interrupt(&job_id);
        jobs.prepare_items(
            &job_id,
            &[PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.md")],
        )
        .unwrap();

        let state = jobs.state(&job_id).unwrap();
        assert!(
            !state.running && state.resumable,
            "prepare must not resurrect an interrupted job to running"
        );
        assert_eq!(
            jobs.item_count(&job_id).unwrap(),
            0,
            "the refused prepare must not stage any items"
        );

        // Round-21 review finding (finish's missing state guard): the
        // import thread continues past the refused prepare, its loop sees
        // zero staged items, and its exit calls finish() — which must not
        // overwrite `interrupted` with a terminal success, or the CLI
        // reports "index completed" (exit 0) for a job that ingested
        // nothing and whose promised `index resume` remedy never comes.
        jobs.finish(&job_id).unwrap();
        let state = jobs.state(&job_id).unwrap();
        assert!(
            !state.running && state.resumable,
            "finish must not promote an interrupted job to done: state is {state:?}"
        );
    }

    /// PR #802 review P2: Win32 normalization strips the trailing `.` from
    /// every PLAIN component, so the plain spelling `...\folder.\report.txt`
    /// resolves to `...\folder\report.txt` while the verbatim
    /// `\\?\...\folder.\report.txt` keeps the literal `folder.` directory —
    /// two distinct files. The identity key used to strip the verbatim
    /// prefix unconditionally, collapsing the two namespace spellings onto
    /// one key, so the key-based dedup below silently dropped one import
    /// source. Windows-only: the literal-name directory only comes into
    /// existence through a verbatim path.
    #[cfg(target_os = "windows")]
    #[test]
    fn unique_existing_files_keeps_verbatim_and_plain_sensitive_siblings() {
        let dir =
            std::env::temp_dir().join(format!("pinvou3-import-sensitive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // The dotless sibling `folder\report.txt` (what the plain spelling
        // of `folder.\report.txt` resolves to on this OS).
        let plain_file = dir.join("folder").join("report.txt");
        std::fs::create_dir_all(plain_file.parent().unwrap()).unwrap();
        std::fs::write(&plain_file, b"plain").unwrap();
        // The literal `folder.\report.txt`, only creatable through the
        // verbatim spelling that skips the trailing-dot normalization.
        let verbatim_file = PathBuf::from(format!(r"\\?\{}", dir.display()))
            .join("folder.")
            .join("report.txt");
        std::fs::create_dir_all(verbatim_file.parent().unwrap()).unwrap();
        std::fs::write(&verbatim_file, b"verbatim").unwrap();
        assert!(plain_file.is_file() && verbatim_file.is_file());

        // The colliding input pair: both spellings of the sensitive name —
        // the plain one (resolving to the dotless file) and the verbatim
        // one (the literal file).
        let plain_spelled = dir.join("folder.").join("report.txt");
        assert!(plain_spelled.is_file());
        assert_ne!(
            crate::platform::os::filesystem_path_identity_key(&plain_spelled.to_string_lossy()),
            crate::platform::os::filesystem_path_identity_key(&verbatim_file.to_string_lossy()),
            "plain and verbatim spellings of a trailing-dot path must not share one key"
        );

        let kept = unique_existing_files(vec![plain_spelled.clone(), verbatim_file.clone()]);
        assert_eq!(
            kept.len(),
            2,
            "both distinct sources must survive the key-based dedup, got {kept:?}"
        );
        assert!(kept.contains(&plain_spelled) && kept.contains(&verbatim_file));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Round-51 limits audit disclosure pin: the walk's excluded-file count
    /// persists on the job row and surfaces in `read_state`'s `ImportJobState`,
    /// so a root the allowlist prunes to nothing no longer reports only the
    /// survivor count. A job that never reached the walk reads `0`.
    #[test]
    fn skipped_by_excluder_persists_and_surfaces_in_the_job_state() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];
        let job_id = jobs.create(collection_id, &roots).unwrap();

        // Before any walk ran, the disclosure reads 0 — not an error.
        assert_eq!(jobs.state(&job_id).unwrap().skipped_by_excluder, 0);

        jobs.set_skipped_by_excluder(&job_id, 4321).unwrap();
        assert_eq!(jobs.state(&job_id).unwrap().skipped_by_excluder, 4321);

        // Terminal transitions must not drop the disclosure column.
        jobs.cancel(&job_id).unwrap();
        let cancelled = jobs.state(&job_id).unwrap();
        assert!(cancelled.cancelled);
        assert_eq!(cancelled.skipped_by_excluder, 4321);
    }

    /// A completed item whose `error` column carries the parser's partial
    /// warning (see `L1Store::ingest_import_item`'s success path) must
    /// aggregate into `ImportJobState::partial_warnings`, so a local partial
    /// import warns visibly like the remote-KB lane instead of reading as a
    /// clean success. Bounded like the finding asks: keep the first
    /// [`PARTIAL_WARNINGS_KEEP`] named entries plus a "...and N more" tail.
    /// Skipped/failed items have their own surfaces and never leak in here;
    /// a completed item with `error=NULL` (complete index) stays silent.
    #[test]
    fn partial_warnings_aggregate_from_completed_items_with_a_cap() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];
        let job_id = jobs.create(collection_id, &roots).unwrap();
        let files: Vec<PathBuf> = (0..10)
            .map(|n| PathBuf::from(format!("/tmp/doc-{n}.md")))
            .collect();
        jobs.prepare_items(&job_id, &files).unwrap();
        let mut ids = Vec::new();
        while let Some(item) = jobs.claim_next(&job_id).unwrap() {
            ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            // 0: complete index (error stays NULL); 1..=8: partial warnings;
            // 9: a failed item whose error must NOT enter the notice.
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=NULL WHERE id=?1",
                params![ids[0]],
            )
            .unwrap();
            for id in &ids[1..9] {
                c.execute(
                    "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                    params![id, "Worksheet broken was skipped: overflow"],
                )
                .unwrap();
            }
            c.execute(
                "UPDATE knowledge_import_items SET state='skipped',error='empty body' WHERE id=?1",
                params![ids[9]],
            )
            .unwrap();
        }

        let state = jobs.state(&job_id).unwrap();
        assert_eq!(
            state.partial_warnings.len(),
            PARTIAL_WARNINGS_KEEP + 1,
            "the notice keeps the named cap plus a summary tail: {:?}",
            state.partial_warnings
        );
        assert!(
            state.partial_warnings[0].contains("Worksheet broken was skipped"),
            "the named warnings come first: {:?}",
            state.partial_warnings
        );
        assert!(
            state.partial_warnings[0].starts_with("doc-1.md:"),
            "each entry must name the affected file: {:?}",
            state.partial_warnings[0]
        );
        assert!(
            state
                .partial_warnings
                .last()
                .is_some_and(|entry| entry.contains("...and 3 more partially indexed file(s)")),
            "the truncation must be disclosed, not silent: {:?}",
            state.partial_warnings
        );
        assert!(
            state
                .partial_warnings
                .iter()
                .all(|entry| !entry.contains("empty body")),
            "skipped items keep their own surface: {:?}",
            state.partial_warnings
        );
    }

    /// Two-file batch where only the second workbook is partial: exactly one
    /// aggregated warning and it must name the affected file, so the user can
    /// tell which document needs repair and reimport (review P2 at 1ec5b81e:
    /// both documents previously read as parsed and the banner could not
    /// disambiguate).
    #[test]
    fn partial_warning_names_the_affected_file_in_a_mixed_batch() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];
        let job_id = jobs.create(collection_id, &roots).unwrap();
        let files = vec![
            PathBuf::from("/tmp/alpha.xlsx"),
            PathBuf::from("/tmp/beta.xlsx"),
        ];
        jobs.prepare_items(&job_id, &files).unwrap();
        let mut ids = Vec::new();
        while let Some(item) = jobs.claim_next(&job_id).unwrap() {
            ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            // alpha: complete index (error stays NULL); beta: partial workbook.
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=NULL WHERE id=?1",
                params![ids[0]],
            )
            .unwrap();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                params![
                    ids[1],
                    "部分工作表的值读取失败，2 个工作表仅余注记；正文不是文件完整内容"
                ],
            )
            .unwrap();
        }

        let state = jobs.state(&job_id).unwrap();
        assert_eq!(
            state.partial_warnings.len(),
            1,
            "exactly one file is partial: {:?}",
            state.partial_warnings
        );
        assert!(
            state.partial_warnings[0].starts_with("beta.xlsx:"),
            "the warning must name the affected workbook: {:?}",
            state.partial_warnings[0]
        );
        assert!(
            !state.partial_warnings[0].contains("alpha"),
            "the clean file must not be implicated: {:?}",
            state.partial_warnings[0]
        );
    }

    /// Folder import with same-named workbooks (review P2 @3acf3325c):
    /// `East/Report.xlsx` and `West/Report.xlsx` share the basename, so a
    /// name-only prefix leaves the repair action ambiguous when either one
    /// is the only partial file. Ambiguous basenames fall back to the
    /// stored path, while a lone distinct name keeps the short form.
    #[test]
    fn partial_warning_qualifies_same_named_workbooks_with_their_paths() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];
        let job_id = jobs.create(collection_id, &roots).unwrap();
        let files = vec![
            PathBuf::from("/tmp/import/East/Report.xlsx"),
            PathBuf::from("/tmp/import/West/Report.xlsx"),
            PathBuf::from("/tmp/import/notes.md"),
        ];
        jobs.prepare_items(&job_id, &files).unwrap();
        let mut ids = Vec::new();
        while let Some(item) = jobs.claim_next(&job_id).unwrap() {
            ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            // Both same-named workbooks are partial; the distinct-name
            // markdown file is a clean index.
            for id in &ids[0..2] {
                c.execute(
                    "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                    params![
                        id,
                        "部分工作表的值读取失败，1 个工作表仅余注记；正文不是文件完整内容"
                    ],
                )
                .unwrap();
            }
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=NULL WHERE id=?1",
                params![ids[2]],
            )
            .unwrap();
        }

        let state = jobs.state(&job_id).unwrap();
        assert_eq!(
            state.partial_warnings.len(),
            2,
            "both same-named workbooks are partial: {:?}",
            state.partial_warnings
        );
        let east = state
            .partial_warnings
            .iter()
            .find(|entry| entry.contains("East"))
            .expect("the East workbook must be identifiable");
        let west = state
            .partial_warnings
            .iter()
            .find(|entry| entry.contains("West"))
            .expect("the West workbook must be identifiable");
        assert!(
            east.starts_with("/tmp/import/East/Report.xlsx:")
                && west.starts_with("/tmp/import/West/Report.xlsx:"),
            "ambiguous basenames must be path-qualified: {:?}",
            state.partial_warnings
        );
        // The distinct-name control keeps the short basename form.
        let lone = state
            .partial_warnings
            .iter()
            .all(|entry| !entry.contains("notes.md"));
        assert!(
            lone,
            "the clean distinct-name file must not appear: {:?}",
            state.partial_warnings
        );
    }

    /// 撞名计数横跨整个任务的 completed 行（审阅 P2 跟进 @54a918cad）：
    /// East/Report.xlsx 是唯一 partial 而其同名姊妹 West/Report.xlsx 是干净
    /// 行时，只数警告行的旧计数=1，East 的警告仍是歧义 basename——干净姊
    /// 妹同样要求 path 消歧。
    #[test]
    fn partial_warning_counts_a_clean_same_named_sibling_for_disambiguation() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];
        let job_id = jobs.create(collection_id, &roots).unwrap();
        let files = vec![
            PathBuf::from("/tmp/import/East/Report.xlsx"),
            PathBuf::from("/tmp/import/West/Report.xlsx"),
        ];
        jobs.prepare_items(&job_id, &files).unwrap();
        let mut ids = Vec::new();
        while let Some(item) = jobs.claim_next(&job_id).unwrap() {
            ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            // East: the only partial workbook; West: a CLEAN index with the
            // same basename (it must still disambiguate East's entry).
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                params![
                    ids[0],
                    "部分工作表的值读取失败，1 个工作表仅余注记；正文不是文件完整内容"
                ],
            )
            .unwrap();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=NULL WHERE id=?1",
                params![ids[1]],
            )
            .unwrap();
        }

        let state = jobs.state(&job_id).unwrap();
        assert_eq!(
            state.partial_warnings.len(),
            1,
            "only East is partial: {:?}",
            state.partial_warnings
        );
        assert!(
            state.partial_warnings[0].starts_with("/tmp/import/East/Report.xlsx:"),
            "a clean same-named sibling must still force path qualification: {:?}",
            state.partial_warnings[0]
        );
        assert!(
            !state.partial_warnings[0].contains("West"),
            "the clean sibling must not be implicated: {:?}",
            state.partial_warnings[0]
        );
    }

    /// Distinct basenames in the same batch keep the short name prefix even
    /// when a path is available (the disambiguation is collision-driven, not
    /// unconditional — review P2 @3acf3325c's folder-qualified ask stays
    /// scoped to genuinely ambiguous entries).
    #[test]
    fn partial_warning_keeps_the_short_name_for_distinct_basenames() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];
        let job_id = jobs.create(collection_id, &roots).unwrap();
        let files = vec![
            PathBuf::from("/tmp/batch/one.xlsx"),
            PathBuf::from("/tmp/batch/two.xlsx"),
        ];
        jobs.prepare_items(&job_id, &files).unwrap();
        let mut ids = Vec::new();
        while let Some(item) = jobs.claim_next(&job_id).unwrap() {
            ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            for (index, id) in ids.iter().enumerate() {
                c.execute(
                    "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                    params![
                        id,
                        format!(
                            "部分工作表的值读取失败，{index} 个工作表仅余注记；正文不是文件完整内容"
                        )
                    ],
                )
                .unwrap();
            }
        }

        let state = jobs.state(&job_id).unwrap();
        assert_eq!(state.partial_warnings.len(), 2);
        assert!(
            state
                .partial_warnings
                .iter()
                .all(|entry| { entry.starts_with("one.xlsx:") || entry.starts_with("two.xlsx:") }),
            "distinct basenames must not be path-qualified: {:?}",
            state.partial_warnings
        );
        assert!(
            state
                .partial_warnings
                .iter()
                .all(|entry| !entry.contains("/tmp/batch")),
            "no path qualification for unambiguous names: {:?}",
            state.partial_warnings
        );
    }

    /// 终态选择的遮蔽（审阅 P2-B @3acf3325c）：旧失败任务（priority 2）压过
    /// 新完成的批次（ELSE 3）时，general 状态轮询拿旧任务——当前批次的
    /// partial 警告会缺席或消失。修复后：所选旧失败任务自身无警告时，警告
    /// 面从最新的带警告终态批次补齐；failed_files 仍归旧任务（列表保留）。
    #[test]
    fn terminal_shadow_selection_still_carries_the_current_batch_warnings() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];

        // 旧任务 A：一个失败文件、无 partial 警告 → done_with_errors。
        let old_job = jobs.create(collection_id, &roots).unwrap();
        let old_files = vec![PathBuf::from("/tmp/old-broken.md")];
        jobs.prepare_items(&old_job, &old_files).unwrap();
        let mut old_ids = Vec::new();
        while let Some(item) = jobs.claim_next(&old_job).unwrap() {
            old_ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_items SET state='failed',error='disk full' WHERE id=?1",
                params![old_ids[0]],
            )
            .unwrap();
        }
        jobs.finish(&old_job).unwrap();

        // 新批次 B：一个完成行带 partial 警告 → done（priority ELSE，会被 A
        // 的 priority 2 压过）。
        let new_job = jobs.create(collection_id, &roots).unwrap();
        let new_files = vec![PathBuf::from("/tmp/new/mixed.xlsx")];
        jobs.prepare_items(&new_job, &new_files).unwrap();
        let mut new_ids = Vec::new();
        while let Some(item) = jobs.claim_next(&new_job).unwrap() {
            new_ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                params![
                    new_ids[0],
                    "部分工作表的值读取失败，1 个工作表仅余注记；正文不是文件完整内容"
                ],
            )
            .unwrap();
        }
        jobs.finish(&new_job).unwrap();

        let state = jobs
            .latest_state()
            .unwrap()
            .expect("the general poll must select a job");
        assert_eq!(
            state.job_id.as_deref(),
            Some(old_job.as_str()),
            "the failed-file lane keeps selecting the older failed job"
        );
        assert_eq!(
            state.failed_files.len(),
            1,
            "the older failed list must stay visible"
        );
        assert_eq!(
            state.partial_warnings.len(),
            1,
            "the current batch's terminal warning must ride the shadow back: {:?}",
            state.partial_warnings
        );
        assert!(
            state.partial_warnings[0].contains("mixed.xlsx"),
            "the warning names the current batch's partial file: {:?}",
            state.partial_warnings
        );

        // 对照：显式按新批次 id 查询时警告照常来自该批次本身（shadow 只在
        // 无 id 的 general 轮询生效）。
        let explicit = jobs.state(&new_job).unwrap();
        assert_eq!(explicit.job_id.as_deref(), Some(new_job.as_str()));
        assert_eq!(explicit.partial_warnings.len(), 1);
    }

    /// 警告批次的有意选择（审阅 P2-B 跟进 @54a918cad）：旧失败任务自身也带
    /// partial 警告时，general 轮询仍须显示**最新**批次的警告（不是旧任务
    /// 的）——警告面的选择与所选任务是否为空脱钩；failed_files 仍归旧任务。
    #[test]
    fn terminal_shadow_prefers_the_newest_batch_even_when_the_old_job_has_warnings() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];

        // 旧任务 A：失败文件 + 自带 partial 警告 → done_with_errors。
        let old_job = jobs.create(collection_id, &roots).unwrap();
        let old_files = vec![
            PathBuf::from("/tmp/old-broken.md"),
            PathBuf::from("/tmp/old-mixed.xlsx"),
        ];
        jobs.prepare_items(&old_job, &old_files).unwrap();
        let mut old_ids = Vec::new();
        while let Some(item) = jobs.claim_next(&old_job).unwrap() {
            old_ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_items SET state='failed',error='disk full' WHERE id=?1",
                params![old_ids[0]],
            )
            .unwrap();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                params![
                    old_ids[1],
                    "部分工作表的值读取失败，3 个工作表仅余注记；正文不是文件完整内容"
                ],
            )
            .unwrap();
        }
        jobs.finish(&old_job).unwrap();

        // 新批次 B：自己的 partial 警告 → done（被 A 的 priority 2 压过）。
        let new_job = jobs.create(collection_id, &roots).unwrap();
        let new_files = vec![PathBuf::from("/tmp/new/current.xlsx")];
        jobs.prepare_items(&new_job, &new_files).unwrap();
        let mut new_ids = Vec::new();
        while let Some(item) = jobs.claim_next(&new_job).unwrap() {
            new_ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                params![
                    new_ids[0],
                    "部分工作表的值读取失败，1 个工作表仅余注记；正文不是文件完整内容"
                ],
            )
            .unwrap();
        }
        jobs.finish(&new_job).unwrap();

        let state = jobs
            .latest_state()
            .unwrap()
            .expect("the general poll must select a job");
        assert_eq!(
            state.job_id.as_deref(),
            Some(old_job.as_str()),
            "the failed-file lane keeps selecting the older failed job"
        );
        assert_eq!(state.failed_files.len(), 1, "the older failed list stays");
        assert_eq!(
            state.partial_warnings.len(),
            1,
            "the warning lane shows exactly the newest batch's warning: {:?}",
            state.partial_warnings
        );
        assert!(
            state.partial_warnings[0].contains("current.xlsx"),
            "the NEWEST batch's warning wins over the old job's own warning: {:?}",
            state.partial_warnings
        );
        assert!(
            !state.partial_warnings[0].contains("old-mixed"),
            "the old job's warning must not leak into the current batch's lane: {:?}",
            state.partial_warnings[0]
        );
    }

    /// 修复后重导的过期警告必须被最新权威结果取代（审阅 P2 @82be7c6be）：
    /// 旧 done_with_errors 批次带 partial 警告，更新的批次把同一文件完整
    /// 索引（无警告）——general 轮询的警告面跟随最新终态批次，不再把旧批
    /// 次的过期警告挂在最新状态上；failed_files 仍归旧任务。旧任务必须
    /// 带真实 failed 行（审阅 P3 @5d86cf18d）：否则「failed-file lane 压过
    /// 新批次」的选择只是恰好成立，控制不确定。
    #[test]
    fn terminal_shadow_suppresses_a_stale_warning_after_a_clean_reimport() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];

        // 旧任务 A：一个真实失败文件 + 一个 partial 警告文件 →
        // done_with_errors（priority 2，由 failed 行实际建立）。
        let old_job = jobs.create(collection_id, &roots).unwrap();
        let old_files = vec![
            PathBuf::from("/tmp/old-mixed.xlsx"),
            PathBuf::from("/tmp/old-broken.md"),
        ];
        jobs.prepare_items(&old_job, &old_files).unwrap();
        let mut old_ids = Vec::new();
        while let Some(item) = jobs.claim_next(&old_job).unwrap() {
            old_ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                params![
                    old_ids[0],
                    "部分工作表的值读取失败，3 个工作表仅余注记；正文不是文件完整内容"
                ],
            )
            .unwrap();
            c.execute(
                "UPDATE knowledge_import_items SET state='failed',error='disk full' WHERE id=?1",
                params![old_ids[1]],
            )
            .unwrap();
        }
        jobs.finish(&old_job).unwrap();

        // 新批次 B：同一文件完整索引（无警告）→ done（更新的权威结果）。
        let new_job = jobs.create(collection_id, &roots).unwrap();
        let new_files = vec![PathBuf::from("/tmp/new/old-mixed.xlsx")];
        jobs.prepare_items(&new_job, &new_files).unwrap();
        let mut new_ids = Vec::new();
        while let Some(item) = jobs.claim_next(&new_job).unwrap() {
            new_ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=NULL WHERE id=?1",
                params![new_ids[0]],
            )
            .unwrap();
        }
        jobs.finish(&new_job).unwrap();

        let state = jobs
            .latest_state()
            .unwrap()
            .expect("the general poll must select a job");
        assert_eq!(
            state.job_id.as_deref(),
            Some(old_job.as_str()),
            "the failed-file lane keeps selecting the older failed job"
        );
        assert_eq!(
            state.failed_files.len(),
            1,
            "the failed row owns the failed-file list: {:?}",
            state.failed_files
        );
        assert!(
            state.partial_warnings.is_empty(),
            "the repaired outcome is authoritative: no stale warning may ride the newest state: {:?}",
            state.partial_warnings
        );
    }

    /// 旧 interrupted 任务被 general 轮询选中（priority 1）时，更新完成批次
    /// 的 partial 警告照常显示（审阅 P2 @82be7c6be 的第二半：旧 phase 守卫
    /// 会把新批次警告藏掉）。
    #[test]
    fn terminal_shadow_surfaces_new_batch_warnings_behind_an_interrupted_job() {
        let (jobs, _l1, collection_id) = setup();
        let roots = vec![PathBuf::from("/tmp")];

        // 旧任务 A：interrupted（priority 1，recovery 流程选它）。
        let old_job = jobs.create(collection_id, &roots).unwrap();
        jobs.prepare_items(&old_job, &[PathBuf::from("/tmp/old.md")])
            .unwrap();
        let mut _old_ids = Vec::new();
        while let Some(item) = jobs.claim_next(&old_job).unwrap() {
            _old_ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_jobs SET state='interrupted',updated_at=?2 WHERE id=?1",
                params![old_job, 1_000_i64],
            )
            .unwrap();
        }

        // 新批次 B：partial 警告 → done。
        let new_job = jobs.create(collection_id, &roots).unwrap();
        jobs.prepare_items(&new_job, &[PathBuf::from("/tmp/new/current.xlsx")])
            .unwrap();
        let mut new_ids = Vec::new();
        while let Some(item) = jobs.claim_next(&new_job).unwrap() {
            new_ids.push(item.id);
        }
        {
            let c = jobs.conn.lock();
            c.execute(
                "UPDATE knowledge_import_items SET state='completed',error=?2 WHERE id=?1",
                params![
                    new_ids[0],
                    "部分工作表的值读取失败，1 个工作表仅余注记；正文不是文件完整内容"
                ],
            )
            .unwrap();
        }
        jobs.finish(&new_job).unwrap();

        let state = jobs
            .latest_state()
            .unwrap()
            .expect("the general poll must select a job");
        assert_eq!(
            state.job_id.as_deref(),
            Some(old_job.as_str()),
            "the interrupted recovery lane keeps selecting the older job"
        );
        assert_eq!(
            state.partial_warnings.len(),
            1,
            "the newer completed batch's warning must surface behind the interrupted selection: {:?}",
            state.partial_warnings
        );
        assert!(
            state.partial_warnings[0].contains("current.xlsx"),
            "the warning names the newest batch's partial file: {:?}",
            state.partial_warnings[0]
        );
    }
}
