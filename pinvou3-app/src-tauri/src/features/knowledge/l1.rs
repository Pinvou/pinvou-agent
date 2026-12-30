//! L1 知识库：选定文件 → 解析(file_ingest) → 切块 → 入库 → 检索。
//! 检索为 fts+向量混合（嵌入模型未挂载时纯 fts；见 retrieve_for_chat_with_vector 的 rrf_merge）。
//! 复用 L0 的同一个 SQLite 连接(同库 index.db，见 [`super::store::Store::conn_arc`])。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use parking_lot::{Mutex, RwLock};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use pinvou_knowledge::chunk_text;
use pinvou_knowledge::embedding::{Embedder, blob_to_vec, cosine, vec_to_blob};

use super::now;

/// Hard row ceiling for `list_documents_snapshot` (desktop-only publish
/// enumeration, audited 20,000-row maximum). Single source shared with
/// `super::KB_PUBLISH_SNAPSHOT_MAX_CAP`; storage re-clamps so a raw
/// `usize::MAX` caller can never turn the LIMIT into an unbounded full-table
/// materialization.
pub(super) const MAX_DOCUMENTS_SNAPSHOT_ROWS: usize = super::KB_PUBLISH_SNAPSHOT_MAX_CAP;
/// chunk 切块参数：~512 token ≈ 中文 600 字符；15% 重叠保留上下文。
const CHUNK_CHARS: usize = 600;
const CHUNK_OVERLAP: usize = 90;
/// 单文档向量化块数上限。超过 → 跳过向量、**仅全文检索**（避免上千块在 CPU 上一次性 embedding
/// 把入库卡死，如 5000 行电子表格 ≈ 1845 块）。表格类大文档关键词检索本就够用。
const MAX_EMBED_CHUNKS: usize = 300;
/// embedding 分批大小：批间让步，不长时间独占模型锁/CPU。
const EMBED_BATCH: usize = 32;

/// 对话注入门控阈值：bge-m3 归一化向量，相关内容余弦通常 0.4~0.7，闲聊/无关 < 0.3。
/// 向量 top 余弦低于此且 FTS 也无命中 → 判定该消息与知识集无关，不注入（治"挂了知识集后
/// 连'谢谢''继续'都注入无关片段"）。经验值，偏保守（宁可多注入也别漏召回真问题）。
const RELEVANCE_MIN_COSINE: f64 = 0.35;

/// 知识集（camelCase 回前端）。DB 的 created_at/updated_at 列保留（排序/迁移用），
/// 但不再进入 DTO——前端从不读它们。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub category: Option<String>,
    pub description: Option<String>,
    pub status: String,
    pub doc_count: i64,
    pub chunk_count: i64,
    pub total_bytes: i64,
}

/// 知识集内文档（来源文件）。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    pub id: i64,
    pub collection_id: i64,
    pub coll_name: Option<String>,
    pub path: String,
    pub name: String,
    pub ext: Option<String>,
    pub size: i64,
    pub mtime: i64,
    pub parse_status: String,
    pub n_chunks: i64,
}

/// 检索命中（带溯源：可定位回原文件）。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChunkHit {
    pub document_id: i64,
    pub text: String,
    pub score: f64,
    pub doc_name: String,
    pub doc_path: String,
    pub ord: i64,
}

/// 跨知识集检索命中。相同来源同时存在于多个知识集时合并 collection_ids，正文只返回一份。
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedChunkHit {
    pub collection_ids: Vec<i64>,
    pub hit: ChunkHit,
}

/// 对话检索结果 + 查询向量是否计算失败（嵌入器挂载但 `embed_one` 报错；未挂载
/// 不算——那条降级路径由调用方在检索前披露）。调用方据此补模型可见的降级警告。
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRetrievalOutcome {
    pub hits: Vec<ScopedChunkHit>,
    pub embed_query_failed: bool,
}

pub(super) enum ImportIngestOutcome {
    Completed,
    Skipped,
    Cancelled,
    Failed(String),
}

#[derive(Clone)]
pub struct L1Store {
    conn: Arc<Mutex<Connection>>,
    /// 配了 embedding 模型则启用向量;None → 纯全文 fts。**可换共享槽**:模型按需下载完成后
    /// `set_embedder` 热加载,所有 L1Store clone(含已在跑的后台线程/会话)立即见新,免重启。
    embedder: Arc<RwLock<Option<Arc<Embedder>>>>,
    /// embedder 空闲卸载巡检的活动时钟（UNIX 秒）：取用模型的路径（向量化、
    /// 检索向量）经 [`Self::embedder`] 刷新，模型热加载经
    /// [`Self::note_embed_activity`] 重置。KnowledgeService 的后台巡检据此
    /// 判定空闲并 `set_embedder(None)` 卸载 ~570MB 模型。u64 秒 + MAX 起始
    /// 值 → 「从未活动」= 永不触发卸载（保守）。
    last_embed_activity_epoch: Arc<AtomicU64>,
    /// 单测专用：把后台导入稳定阻塞在 embedding 完成、写检查点之前，以覆盖取消/删除竞态。
    #[cfg(test)]
    checkpoint_gate: Arc<RwLock<Option<(Arc<Barrier>, Arc<Barrier>)>>>,
}

/// embedder 活动时钟初始值：取 u64::MAX 使 elapsed 计算 saturating 到 0，
/// “从未活动”的库不会被空闲卸载（模型刚装好不该立刻被收走）。
const EMBED_ACTIVITY_NEVER: u64 = u64::MAX;

impl L1Store {
    /// Opens with no embedder installed; the model is attached later via
    /// [`Self::set_embedder`] / `install_embedder` (hot-swappable across all
    /// clones), so the constructor never needs one.
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self {
            conn,
            embedder: Arc::new(RwLock::new(None)),
            last_embed_activity_epoch: Arc::new(AtomicU64::new(EMBED_ACTIVITY_NEVER)),
            #[cfg(test)]
            checkpoint_gate: Arc::new(RwLock::new(None)),
        }
    }

    #[cfg(test)]
    fn set_checkpoint_gate(&self, entered: Arc<Barrier>, release: Arc<Barrier>) {
        *self.checkpoint_gate.write() = Some((entered, release));
    }

    #[cfg(test)]
    fn wait_at_checkpoint_gate(&self) {
        if let Some((entered, release)) = self.checkpoint_gate.read().clone() {
            entered.wait();
            release.wait();
        }
    }

    /// 取当前 embedder 的克隆句柄(只在锁内拷 Arc,立即释锁,不持锁跑推理)。
    /// 同时刷新空闲时钟：所有真正要用模型推理的路径（向量化、检索向量）
    /// 都经此取句柄，取即活动，空闲卸载巡检不会收走在用的模型。
    fn embedder(&self) -> Option<Arc<Embedder>> {
        let embedder = self.embedder.read().clone();
        if embedder.is_some() {
            self.last_embed_activity_epoch
                .store(now_epoch_secs(), Ordering::Release);
        }
        embedder
    }

    /// embedder 空闲秒数（供 KnowledgeService 空闲卸载巡检）。从未活动时
    /// 返回 0（保守：刚加载的模型不该立刻被卸载）。
    pub fn embedder_idle_secs(&self) -> u64 {
        let last = self.last_embed_activity_epoch.load(Ordering::Acquire);
        if last == EMBED_ACTIVITY_NEVER {
            return 0;
        }
        (now().max(0) as u64).saturating_sub(last)
    }

    /// 刷新 embedder 空闲时钟。主要场景是模型热加载（install_embedder）：
    /// 下载完成 / kb_model_status 状态查询触发的重载 / 导入前补载都视为
    /// 用户意图，从加载时刻重新计空闲（防「热加载→巡检马上又卸载」振荡）。
    /// 幂等、单个原子 store。
    pub fn note_embed_activity(&self) {
        self.last_embed_activity_epoch
            .store(now_epoch_secs(), Ordering::Release);
    }

    /// 热加载:换 embedding 模型(模型下载完成后调)。None=卸载回纯全文检索。
    pub fn set_embedder(&self, embedder: Option<Arc<Embedder>>) {
        *self.embedder.write() = embedder;
    }

    pub fn has_embedder(&self) -> bool {
        self.embedder.read().is_some()
    }

    /// (source, model) — 给前端显示语义检索状态。
    pub fn embed_info(&self) -> Option<(String, String)> {
        self.embedder
            .read()
            .as_ref()
            .map(|e| (e.source().to_string(), e.model().to_string()))
    }

    // ───────────────────────── 知识集 CRUD ─────────────────────────

    pub fn create_collection(
        &self,
        name: &str,
        category: Option<&str>,
        description: Option<&str>,
    ) -> rusqlite::Result<i64> {
        let now = now();
        let c = self.conn.lock();
        c.execute(
            "INSERT INTO collections(name,category,description,created_at,updated_at,status) \
             VALUES(?1,?2,?3,?4,?4,'ready')",
            params![name, category, description, now],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn list_collections(&self) -> rusqlite::Result<Vec<Collection>> {
        let c = self.conn.lock();
        let mut stmt = c.prepare(
            "SELECT c.id,c.name,c.category,c.description,c.status, \
                    (SELECT COUNT(*) FROM documents d WHERE d.collection_id=c.id), \
                    (SELECT COUNT(*) FROM chunks   k WHERE k.collection_id=c.id), \
                    COALESCE((SELECT SUM(size) FROM documents d WHERE d.collection_id=c.id),0) \
             FROM collections c ORDER BY c.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Collection {
                id: r.get(0)?,
                name: r.get(1)?,
                category: r.get(2)?,
                description: r.get(3)?,
                status: r.get(4)?,
                doc_count: r.get(5)?,
                chunk_count: r.get(6)?,
                total_bytes: r.get(7)?,
            })
        })?;
        rows.collect()
    }

    /// 单个知识集名（注入对话上下文块的标题用）。不存在返回 None。
    pub fn collection_name(&self, id: i64) -> rusqlite::Result<Option<String>> {
        self.conn
            .lock()
            .query_row(
                "SELECT name FROM collections WHERE id=?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn update_collection(
        &self,
        id: i64,
        name: &str,
        category: Option<&str>,
        description: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.conn.lock().execute(
            "UPDATE collections SET name=?2,category=?3,description=?4,updated_at=?5 WHERE id=?1",
            params![id, name, category, description, now()],
        )?;
        Ok(())
    }

    /// Returns whether the row existed (round-37 review: the CLI's
    /// update lane must not report success for a collection a concurrent
    /// delete removed between its pre-check and this write). Partial
    /// variant of [`Self::update_collection`]: only the provided
    /// columns join the SET list (plus the `updated_at` stamp). Round-45
    /// review: the CLI's update lane used to read-merge-write the whole row,
    /// so a concurrent rename between its read and write was silently
    /// reverted by stale merged values — a partial UPDATE leaves columns the
    /// caller omitted (and concurrent edits to them) untouched, while the
    /// rows-affected return still catches a concurrent delete.
    pub fn update_collection_fields(
        &self,
        id: i64,
        name: Option<&str>,
        category: Option<&str>,
        description: Option<&str>,
    ) -> rusqlite::Result<bool> {
        let mut set_clauses: Vec<String> = Vec::new();
        let mut values: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        for (column, value) in [
            ("name", name),
            ("category", category),
            ("description", description),
        ] {
            if let Some(value) = value {
                set_clauses.push(format!("{}=?{}", column, values.len() + 1));
                values.push(Box::new(value.to_owned()));
            }
        }
        set_clauses.push(format!("updated_at=?{}", values.len() + 1));
        values.push(Box::new(now()));
        values.push(Box::new(id));
        let sql = format!(
            "UPDATE collections SET {} WHERE id=?{}",
            set_clauses.join(","),
            values.len()
        );
        let changed = self.conn.lock().execute(
            &sql,
            rusqlite::params_from_iter(values.iter().map(|v| v.as_ref())),
        )?;
        Ok(changed > 0)
    }

    /// 删知识集 + 其全部文档/块（chunks_fts 由触发器同步）。
    pub fn delete_collection(&self, id: i64) -> rusqlite::Result<()> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        tx.execute(
            "DELETE FROM knowledge_import_staged_chunks WHERE job_id IN \
             (SELECT id FROM knowledge_import_jobs WHERE collection_id=?1)",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM knowledge_import_items WHERE job_id IN \
             (SELECT id FROM knowledge_import_jobs WHERE collection_id=?1)",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM knowledge_import_jobs WHERE collection_id=?1",
            params![id],
        )?;
        tx.execute("DELETE FROM chunks WHERE collection_id=?1", params![id])?;
        tx.execute("DELETE FROM documents WHERE collection_id=?1", params![id])?;
        tx.execute("DELETE FROM collections WHERE id=?1", params![id])?;
        tx.commit()
    }

    pub fn set_collection_status(&self, id: i64, status: &str) {
        let _ = self.conn.lock().execute(
            "UPDATE collections SET status=?2,updated_at=?3 WHERE id=?1",
            params![id, status, now()],
        );
    }

    // ───────────────────────── 文档 ─────────────────────────

    /// Row shape shared by every `documents JOIN collections` read below.
    fn document_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Document> {
        Ok(Document {
            id: r.get(0)?,
            collection_id: r.get(1)?,
            coll_name: r.get(2)?,
            path: r.get(3)?,
            name: r.get(4)?,
            ext: r.get(5)?,
            size: r.get(6)?,
            mtime: r.get(7)?,
            parse_status: r.get(8)?,
            n_chunks: r.get(9)?,
        })
    }

    /// 库里是否存在任意已入库文档（任一知识集）。用于「知识库为空时隐藏
    /// kb_search/kb_open_source 工具」门控：
    /// 删光所有文件后不让模型目录里还留着检索工具。EXISTS 子查询走索引，常数时间。
    pub fn has_any_document(&self) -> rusqlite::Result<bool> {
        self.conn
            .lock()
            .query_row("SELECT EXISTS(SELECT 1 FROM documents)", [], |r| r.get(0))
    }

    /// 列出某知识集文档（collection_id<=0 则列出全部知识集的，按最近解析倒序，给"知识库内文件"表）。
    /// `offset` 支持分页读取：排序键带 `d.id` 决胜（name 分支此前并列名次序不定，
    /// 分页翻页会重/漏行），保证相邻两页的全序稳定。
    pub fn list_documents(
        &self,
        collection_id: i64,
        limit: usize,
        offset: usize,
    ) -> rusqlite::Result<Vec<Document>> {
        let c = self.conn.lock();
        // Clamp the limit with the same policy as Store::search: a raw
        // `as i64` wraps usize::MAX to -1 (SQLite reads it as unbounded),
        // materializing the whole documents table for an arbitrary caller
        // limit.
        let lim = if limit == 0 {
            500
        } else {
            limit.min(crate::features::knowledge::store::SEARCH_LIMIT_CAP)
        } as i64;
        // Clamp instead of casting: usize→i64 would wrap on a hostile offset
        // (SQLite reads negative OFFSET as 0, silently serving page 0) — same
        // policy as import_jobs.rs failed_files_page.
        let off = i64::try_from(offset).unwrap_or(i64::MAX);
        let sql = if collection_id > 0 {
            "SELECT d.id,d.collection_id,c.name,d.path,d.name,d.ext,d.size,d.mtime,d.parse_status,d.n_chunks \
             FROM documents d JOIN collections c ON c.id=d.collection_id \
             WHERE d.collection_id=?1 ORDER BY d.name, d.id LIMIT ?2 OFFSET ?3"
        } else {
            "SELECT d.id,d.collection_id,c.name,d.path,d.name,d.ext,d.size,d.mtime,d.parse_status,d.n_chunks \
             FROM documents d JOIN collections c ON c.id=d.collection_id \
             ORDER BY d.parsed_at DESC, d.id DESC LIMIT ?2 OFFSET ?3"
        };
        let mut stmt = c.prepare(sql)?;
        let rows = stmt.query_map(params![collection_id, lim, off], Self::document_from_row)?;
        rows.collect()
    }

    /// publish 全量枚举专用单查询快照（limits-audit review P2）：整个枚举 =
    /// 一次 SELECT，在 `self.conn.lock()` 保护下执行，对库自身的全部写方
    /// （导入 / 删除通道同进程经同一互斥串行）天然构成一致快照。此前的
    /// keyset 分页修好了位置 OFFSET 的读缝漏行，但每页仍是独立快照——页间
    /// 「删一加一」的成员漂移（队列保留已删源、混入或遗漏其替换行）仍以
    /// 「计数对、成员错」的形态穿过短页完整性证明；单查询语义下该形态在
    /// 构造上不存在。展示表继续用 [`Self::list_documents`]（OFFSET），本
    /// 方法只服务 publish 的全量枚举路径。
    ///
    /// `cap` 是硬上界（runaway guard）：结果行数超过 `cap` 时 `capped=true`
    /// 并截断为 `(name, id)` 全序的前 `cap` 行（确定性前缀），由调用方如实
    /// 报告不完整，绝不按「完整」准备发布。调用方值与存储层上限
    /// [`MAX_DOCUMENTS_SNAPSHOT_ROWS`] 取较小值（防御 `usize::MAX` 把 LIMIT
    /// 退化为无界整表物化；与 [`Self::list_documents`] 同一 cast 政策）。
    pub fn list_documents_snapshot(
        &self,
        collection_id: i64,
        cap: usize,
    ) -> rusqlite::Result<(Vec<Document>, bool)> {
        let c = self.conn.lock();
        let cap = cap.min(MAX_DOCUMENTS_SNAPSHOT_ROWS);
        let lim = i64::try_from(cap.saturating_add(1)).unwrap_or(i64::MAX);
        let sql = "SELECT d.id,d.collection_id,c.name,d.path,d.name,d.ext,d.size,d.mtime,d.parse_status,d.n_chunks \
                   FROM documents d JOIN collections c ON c.id=d.collection_id \
                   WHERE d.collection_id=?1 \
                   ORDER BY d.name, d.id LIMIT ?2";
        let mut stmt = c.prepare(sql)?;
        let mut rows: Vec<Document> = stmt
            .query_map(params![collection_id, lim], Self::document_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        let capped = rows.len() > cap;
        rows.truncate(cap);
        Ok((rows, capped))
    }

    /// 按 id 读取当前知识集内的一份文档。`collection_id` 是权限边界：即使调用方猜到
    /// 其他知识集的 document id，也不会拿到路径或内容。
    pub fn document_in_collection(
        &self,
        collection_id: i64,
        document_id: i64,
    ) -> rusqlite::Result<Option<Document>> {
        let c = self.conn.lock();
        c.query_row(
            "SELECT d.id,d.collection_id,c.name,d.path,d.name,d.ext,d.size,d.mtime,d.parse_status,d.n_chunks \
             FROM documents d JOIN collections c ON c.id=d.collection_id \
             WHERE d.id=?1 AND d.collection_id=?2 AND d.parse_status='parsed'",
            params![document_id, collection_id],
            Self::document_from_row,
        )
        .optional()
    }

    /// 分页读取某份已解析文档的 chunk 快照。这里只查数据库，不重新打开原始 Office/PDF
    /// 文件；二进制解析已经在建索引时由 `file_ingest` 完成。
    /// The `limit` is clamped at the SQL boundary like every other
    /// SQL-facing limit: a raw cast would wrap usize::MAX to -1, which
    /// SQLite reads as unbounded (today's only caller passes a small cap;
    /// the clamp guards future callers).
    pub fn document_chunk_window(
        &self,
        collection_id: i64,
        document_id: i64,
        start_ord: i64,
        limit: usize,
    ) -> rusqlite::Result<Vec<(i64, String)>> {
        let c = self.conn.lock();
        let limit = limit.min(crate::features::knowledge::store::SEARCH_LIMIT_CAP);
        let mut stmt = c.prepare(
            "SELECT k.ord,k.text FROM chunks k JOIN documents d ON d.id=k.document_id \
             WHERE k.document_id=?1 AND k.collection_id=?2 AND d.collection_id=?2 \
               AND k.ord>=?3 ORDER BY k.ord LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![document_id, collection_id, start_ord.max(0), limit as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        rows.collect()
    }

    /// 插入或更新一条文档记录，返回 doc id。
    /// Test-only fixture seeding: production ingestion goes through the
    /// resumable `ingest_import_item` staging pipeline, whose upsert
    /// (`upsert_import_document`) this wraps so the SQL cannot drift.
    #[cfg(test)]
    pub fn upsert_document(
        &self,
        collection_id: i64,
        path: &str,
        name: &str,
        ext: Option<&str>,
        size: i64,
        mtime: i64,
    ) -> rusqlite::Result<i64> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let doc_id = upsert_import_document(&tx, collection_id, path, name, ext, size, mtime)?;
        tx.commit()?;
        Ok(doc_id)
    }

    /// 删除文档及其块。Returns whether the document existed (round-37
    /// review: the CLI's remove lane must not report success for a
    /// document a concurrent delete removed between its pre-check and
    /// this write; the GUI's delete has always been a silent no-op).
    pub fn remove_document(&self, doc_id: i64) -> rusqlite::Result<bool> {
        let c = self.conn.lock();
        c.execute("DELETE FROM chunks WHERE document_id=?1", params![doc_id])?;
        let deleted = c.execute("DELETE FROM documents WHERE id=?1", params![doc_id])?;
        Ok(deleted > 0)
    }

    /// Whether the document exists (headless callers reject unknown ids with
    /// it; the GUI's delete has always been a silent no-op).
    pub fn document_exists(&self, doc_id: i64) -> rusqlite::Result<bool> {
        let c = self.conn.lock();
        c.query_row(
            "SELECT EXISTS(SELECT 1 FROM documents WHERE id=?1)",
            params![doc_id],
            |r| r.get::<_, i64>(0).map(|v| v != 0),
        )
    }

    /// 仅测试夹具使用：正式 chunks 的整体替换写法。生产入库走暂存表 + 事务提交路径。
    #[cfg(test)]
    fn replace_doc_chunks(
        &self,
        doc_id: i64,
        collection_id: i64,
        chunks: &[String],
        vecs: Option<&[Vec<f32>]>,
    ) -> rusqlite::Result<()> {
        let mut guard = self.conn.lock();
        let tx = guard.transaction()?;
        tx.execute("DELETE FROM chunks WHERE document_id=?1", params![doc_id])?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO chunks(document_id,collection_id,ord,text,n_tokens,vec) VALUES(?1,?2,?3,?4,?5,?6)",
            )?;
            for (i, ch) in chunks.iter().enumerate() {
                let blob: Option<Vec<u8>> = vecs.and_then(|vs| vs.get(i)).map(|v| vec_to_blob(v));
                stmt.execute(params![
                    doc_id,
                    collection_id,
                    i as i64,
                    ch,
                    ch.chars().count() as i64,
                    blob
                ])?;
            }
        }
        tx.commit()
    }

    /// 仅测试夹具使用；生产状态迁移在导入事务内完成。夹具不写 parse_complete：
    /// 该行保持 NULL（未知），部分-覆盖-完整的降级守卫对未知不拒绝——需要
    /// 「已知完整」夹具的测试请走 run_one_import 的真实写入路径。
    #[cfg(test)]
    fn set_doc_status(&self, doc_id: i64, status: &str, n_chunks: usize) {
        let _ = self.conn.lock().execute(
            "UPDATE documents SET parse_status=?1,n_chunks=?2,parsed_at=?3 WHERE id=?4",
            params![status, n_chunks as i64, now(), doc_id],
        );
    }

    // ─────────────── 解析 + 入库（单文件；生产入库走 ingest_import_item 暂存管线，
    // ─────────────── 本路径仅作为测试 fixture 播种保留） ───────────────

    /// 可恢复任务使用的单文件入库：每个 embedding 批次先写暂存表；全部完成后，在同一
    /// 事务中替换正式 chunks 并把任务文件标记为 completed。崩溃只会留下不可检索的暂存
    /// 块，续跑会跳过它们，绝不会暴露半份文档或重复正式块。
    pub(super) fn ingest_import_item(
        &self,
        job_id: &str,
        item_id: i64,
        collection_id: i64,
        path: &Path,
        cancel: &AtomicBool,
    ) -> ImportIngestOutcome {
        let path_str = path.to_string_lossy().to_string();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("(unnamed)")
            .to_string();
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_lowercase());
        let (size, mtime) = match std::fs::metadata(path) {
            Ok(m) => (
                m.len() as i64,
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
            ),
            Err(e) => return ImportIngestOutcome::Failed(format!("读取文件信息失败: {e}")),
        };
        if cancel.load(Ordering::Relaxed) {
            return ImportIngestOutcome::Cancelled;
        }

        let res = crate::features::files::file_ingest::ingest(path);
        let warning = res.warning.clone();
        let partial_warnings = res.partial_warnings.clone();
        let body = match res.markdown {
            Some(md) if !md.trim().is_empty() => Some(md),
            _ if res.kind == "image" => crate::features::files::file_ingest::ocr_image_for_kb(path),
            _ => None,
        };
        let Some(markdown) = body.filter(|v| !v.trim().is_empty()) else {
            let mut c = self.conn.lock();
            let result = c.transaction().and_then(|tx| {
                ensure_import_item_running(&tx, job_id, item_id)?;
                let doc_id = upsert_import_document(
                    &tx,
                    collection_id,
                    &path_str,
                    &name,
                    ext.as_deref(),
                    size,
                    mtime,
                )?;
                tx.execute("DELETE FROM knowledge_import_staged_chunks WHERE job_id=?1 AND item_id=?2", params![job_id, item_id])?;
                // 重导同一路径但新内容为空/不可解析时，旧正式块必须与 skipped 状态原子清除，
                // 否则检索仍会命中已经不存在的旧内容。
                tx.execute("DELETE FROM chunks WHERE document_id=?1", params![doc_id])?;
                tx.execute("UPDATE documents SET parse_status='skipped',n_chunks=0,parsed_at=?2,parse_warnings='[]',parse_complete=1 WHERE id=?1", params![doc_id, now()])?;
                tx.execute(
                    "UPDATE knowledge_import_items SET state='skipped',error=?3,total_chunks=0,completed_chunks=0,updated_at=?4 WHERE id=?1 AND job_id=?2 AND state='running'",
                    params![item_id, job_id, warning, now()],
                )?;
                tx.commit()
            });
            return match result {
                Ok(()) => ImportIngestOutcome::Skipped,
                Err(rusqlite::Error::QueryReturnedNoRows) => ImportIngestOutcome::Cancelled,
                Err(e) => ImportIngestOutcome::Failed(format!("保存跳过状态失败: {e}")),
            };
        };
        let chunks = chunk_text(&markdown, CHUNK_CHARS, CHUNK_OVERLAP);
        let content_hash = {
            let mut hasher = Sha256::new();
            for chunk in &chunks {
                hasher.update((chunk.len() as u64).to_le_bytes());
                hasher.update(chunk.as_bytes());
            }
            crate::platform::encoding::hex_lower(&hasher.finalize())
        };

        // 源内容变化时丢弃旧检查点；内容相同则保留已经完成的分块。
        {
            let mut c = self.conn.lock();
            let result = c.transaction().and_then(|tx| {
                let previous: Option<String> = tx.query_row(
                    "SELECT i.content_hash FROM knowledge_import_items i \
                     JOIN knowledge_import_jobs j ON j.id=i.job_id \
                     WHERE i.id=?1 AND i.job_id=?2 AND i.state='running' AND j.state='running'",
                    params![item_id, job_id],
                    |r| r.get(0),
                )?;
                if previous.as_deref() != Some(content_hash.as_str()) {
                    tx.execute("DELETE FROM knowledge_import_staged_chunks WHERE job_id=?1 AND item_id=?2", params![job_id, item_id])?;
                }
                let staged: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM knowledge_import_staged_chunks WHERE job_id=?1 AND item_id=?2",
                    params![job_id, item_id],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "UPDATE knowledge_import_items SET content_hash=?3,total_chunks=?4,completed_chunks=?5,updated_at=?6 WHERE id=?1 AND job_id=?2",
                    params![item_id, job_id, content_hash, chunks.len() as i64, staged, now()],
                )?;
                tx.commit()
            });
            if let Err(e) = result {
                if matches!(e, rusqlite::Error::QueryReturnedNoRows) {
                    return ImportIngestOutcome::Cancelled;
                }
                return ImportIngestOutcome::Failed(format!("初始化分块检查点失败: {e}"));
            }
        }

        let (staged_ords, staged_has_null): (std::collections::HashSet<usize>, bool) = {
            let c = self.conn.lock();
            let mut stmt = match c.prepare(
                "SELECT ord FROM knowledge_import_staged_chunks WHERE job_id=?1 AND item_id=?2",
            ) {
                Ok(v) => v,
                Err(e) => return ImportIngestOutcome::Failed(e.to_string()),
            };
            let ords = match stmt.query_map(params![job_id, item_id], |r| r.get::<_, i64>(0)) {
                Ok(rows) => match rows.collect::<rusqlite::Result<Vec<_>>>() {
                    Ok(v) => v.into_iter().map(|n| n as usize).collect(),
                    Err(e) => return ImportIngestOutcome::Failed(e.to_string()),
                },
                Err(e) => return ImportIngestOutcome::Failed(e.to_string()),
            };
            let has_null: bool = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM knowledge_import_staged_chunks \
                     WHERE job_id=?1 AND item_id=?2 AND vec IS NULL)",
                    params![job_id, item_id],
                    |r| r.get(0),
                )
                .unwrap_or(true);
            (ords, has_null)
        };
        let missing: Vec<usize> = (0..chunks.len())
            .filter(|ord| !staged_ords.contains(ord))
            .collect();
        // 同一文档保持“全向量或全全文”语义。若上次某批已降级为 NULL，续跑不能再形成
        // 一半有向量、一半无向量的文档；模型未就绪或超限时也清除既有暂存向量。
        let mut use_vectors = if staged_has_null {
            None
        } else {
            self.embedder().filter(|_| chunks.len() <= MAX_EMBED_CHUNKS)
        };
        if use_vectors.is_none() && !staged_ords.is_empty() {
            let _ = self.conn.lock().execute(
                "UPDATE knowledge_import_staged_chunks SET vec=NULL WHERE job_id=?1 AND item_id=?2",
                params![job_id, item_id],
            );
        }

        for ord_batch in missing.chunks(EMBED_BATCH) {
            if cancel.load(Ordering::Relaxed) {
                return ImportIngestOutcome::Cancelled;
            }
            let texts: Vec<String> = ord_batch.iter().map(|ord| chunks[*ord].clone()).collect();
            let vectors = if let Some(emb) = &use_vectors {
                match emb.embed(&texts) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        eprintln!("[knowledge] embedding 批失败，该文档降级仅全文: {e}");
                        use_vectors = None;
                        let _ = self.conn.lock().execute(
                            "UPDATE knowledge_import_staged_chunks SET vec=NULL WHERE job_id=?1 AND item_id=?2",
                            params![job_id, item_id],
                        );
                        None
                    }
                }
            } else {
                None
            };
            #[cfg(test)]
            self.wait_at_checkpoint_gate();
            let mut c = self.conn.lock();
            let result = c.transaction().and_then(|tx| {
                ensure_import_item_running(&tx, job_id, item_id)?;
                {
                    let mut stmt = tx.prepare_cached(
                        "INSERT OR REPLACE INTO knowledge_import_staged_chunks(job_id,item_id,ord,text,n_tokens,vec) VALUES(?1,?2,?3,?4,?5,?6)",
                    )?;
                    for (batch_pos, ord) in ord_batch.iter().enumerate() {
                        let text = &chunks[*ord];
                        let vec = vectors
                            .as_ref()
                            .and_then(|all| all.get(batch_pos))
                            .map(|v| vec_to_blob(v));
                        stmt.execute(params![job_id, item_id, *ord as i64, text, text.chars().count() as i64, vec])?;
                    }
                }
                let completed: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM knowledge_import_staged_chunks WHERE job_id=?1 AND item_id=?2",
                    params![job_id, item_id],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "UPDATE knowledge_import_items SET completed_chunks=?2,updated_at=?3 WHERE id=?1",
                    params![item_id, completed, now()],
                )?;
                tx.commit()
            });
            if let Err(e) = result {
                if matches!(e, rusqlite::Error::QueryReturnedNoRows) {
                    return ImportIngestOutcome::Cancelled;
                }
                return ImportIngestOutcome::Failed(format!("保存分块检查点失败: {e}"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        if cancel.load(Ordering::Relaxed) {
            return ImportIngestOutcome::Cancelled;
        }
        let parse_warnings_json =
            serde_json::to_string(&partial_warnings).unwrap_or_else(|_| "[]".to_string());
        let mut c = self.conn.lock();
        let result = c.transaction().and_then(|tx| {
            ensure_import_item_running(&tx, job_id, item_id)?;
            let staged: i64 = tx.query_row(
                "SELECT COUNT(*) FROM knowledge_import_staged_chunks WHERE job_id=?1 AND item_id=?2",
                params![job_id, item_id],
                |r| r.get(0),
            )?;
            if staged != chunks.len() as i64 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let prior: Option<(String, Option<i64>)> = tx
                .query_row(
                    "SELECT parse_status,parse_complete FROM documents \
                     WHERE collection_id=?1 AND path=?2",
                    params![collection_id, path_str],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            // Completeness is the explicit v7 marker, never inferred from
            // empty `parse_warnings`: the v6 migration stamped `'[]'` onto
            // every pre-existing row and older versions could persist
            // partially indexed documents as `parsed` without warnings, so
            // empty warnings are not evidence. NULL (migrated legacy row, or
            // a row not yet written by a v7 parse) means UNKNOWN — the guard
            // must not fire on it, letting the refresh proceed and re-
            // establish the row's true completeness.
            let downgrades_complete = prior
                .as_ref()
                .is_some_and(|(status, complete)| status == "parsed" && *complete == Some(1));
            if !partial_warnings.is_empty() && downgrades_complete {
                // Keep the complete prior index and its chunks intact; record
                // the refusal on the import item as skipped (not failed).
                let detail: String = partial_warnings
                    .join("; ")
                    .chars()
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .take(400)
                    .collect();
                let reason = format!(
                    "Refused to overwrite a complete index with a partial parse: {detail}"
                );
                tx.execute(
                    "DELETE FROM knowledge_import_staged_chunks WHERE job_id=?1 AND item_id=?2",
                    params![job_id, item_id],
                )?;
                tx.execute(
                    "UPDATE knowledge_import_items SET state='skipped',error=?3,total_chunks=0,completed_chunks=0,updated_at=?4 WHERE id=?1 AND job_id=?2 AND state='running'",
                    params![item_id, job_id, reason, now()],
                )?;
                tx.commit()?;
                return Ok(false);
            }
            let doc_id = upsert_import_document(
                &tx,
                collection_id,
                &path_str,
                &name,
                ext.as_deref(),
                size,
                mtime,
            )?;
            tx.execute("DELETE FROM chunks WHERE document_id=?1", params![doc_id])?;
            tx.execute(
                "INSERT INTO chunks(document_id,collection_id,ord,text,n_tokens,vec) \
                 SELECT ?3,?4,ord,text,n_tokens,vec FROM knowledge_import_staged_chunks \
                 WHERE job_id=?1 AND item_id=?2 ORDER BY ord",
                params![job_id, item_id, doc_id, collection_id],
            )?;
            tx.execute(
                "UPDATE documents SET parse_status='parsed',n_chunks=?2,parsed_at=?3,parse_warnings=?4,parse_complete=?5 WHERE id=?1",
                params![
                    doc_id,
                    chunks.len() as i64,
                    now(),
                    parse_warnings_json,
                    if partial_warnings.is_empty() { 1 } else { 0 },
                ],
            )?;
            tx.execute(
                "UPDATE knowledge_import_items SET state='completed',completed_chunks=total_chunks,error=NULL,updated_at=?2 WHERE id=?1",
                params![item_id, now()],
            )?;
            tx.execute(
                "DELETE FROM knowledge_import_staged_chunks WHERE job_id=?1 AND item_id=?2",
                params![job_id, item_id],
            )?;
            tx.commit()?;
            Ok(true)
        });
        match result {
            Ok(true) => ImportIngestOutcome::Completed,
            Ok(false) => {
                eprintln!(
                    "[knowledge] refused partial reindex over complete local index: {path_str}"
                );
                ImportIngestOutcome::Skipped
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => ImportIngestOutcome::Cancelled,
            Err(e) => ImportIngestOutcome::Failed(format!("提交文档失败: {e}")),
        }
    }

    // ───────────────────────── 检索（全文，Phase 3 升级为混合） ─────────────────────────

    /// 全文：≥3 字符走 FTS5 trigram(bm25)，1-2 字符 LIKE 兜底。
    fn search_fts(
        &self,
        collection_id: i64,
        q: &str,
        lim: usize,
    ) -> rusqlite::Result<Vec<ChunkHit>> {
        // Defensive second clamp before the SQL cast (`usize::MAX` would wrap
        // to -1, i.e. unbounded, in SQLite). The doubling that could overflow
        // happens in the CALLER, so the clamp that prevents it lives there
        // (`retrieve_for_chat_with_vector`) — a clamp here is reached only
        // after the multiplication has already been evaluated.
        let lim = lim.min(super::store::SEARCH_LIMIT_CAP);
        let c = self.conn.lock();
        let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ChunkHit> {
            Ok(ChunkHit {
                document_id: r.get(0)?,
                text: r.get(1)?,
                score: r.get(2)?,
                doc_name: r.get(3)?,
                doc_path: r.get(4)?,
                ord: r.get(5)?,
            })
        };
        if q.chars().count() >= super::store::FTS_MIN_CHARS {
            let m = super::store::fts_phrase(q);
            let mut stmt = c.prepare(
                "SELECT d.id,k.text,bm25(chunks_fts) AS score,d.name,d.path,k.ord \
                 FROM chunks_fts JOIN chunks k ON k.id=chunks_fts.rowid \
                 JOIN documents d ON d.id=k.document_id \
                 WHERE k.collection_id=?1 AND chunks_fts MATCH ?2 \
                 ORDER BY score, d.path, k.ord, d.id LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![collection_id, m, lim as i64], map)?;
            rows.collect()
        } else {
            let like = super::store::like_pattern(q);
            let mut stmt = c.prepare(
                "SELECT d.id,k.text,0.0 AS score,d.name,d.path,k.ord \
                 FROM chunks k JOIN documents d ON d.id=k.document_id \
                 WHERE k.collection_id=?1 AND k.text LIKE ?2 \
                 ORDER BY d.path, k.ord, d.id LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![collection_id, like, lim as i64], map)?;
            rows.collect()
        }
    }

    /// 向量召回：加载该集所有有 vec 的 chunk，暴力算余弦，取 top（选定知识集规模下足够）。
    fn search_vec(
        &self,
        collection_id: i64,
        qv: &[f32],
        lim: usize,
    ) -> rusqlite::Result<Vec<ChunkHit>> {
        let c = self.conn.lock();
        let mut stmt = c.prepare(
            "SELECT d.id,k.text,k.vec,d.name,d.path,k.ord \
             FROM chunks k JOIN documents d ON d.id=k.document_id \
             WHERE k.collection_id=?1 AND k.vec IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![collection_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        let mut scored: Vec<(f32, ChunkHit)> = Vec::new();
        for row in rows {
            let (document_id, text, blob, doc_name, doc_path, ord) = row?;
            let s = cosine(qv, &blob_to_vec(&blob));
            scored.push((
                s,
                ChunkHit {
                    document_id,
                    text,
                    score: s as f64,
                    doc_name,
                    doc_path,
                    ord,
                },
            ));
        }
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.doc_path.cmp(&b.1.doc_path))
                .then_with(|| a.1.ord.cmp(&b.1.ord))
                .then_with(|| a.1.document_id.cmp(&b.1.document_id))
        });
        Ok(scored.into_iter().take(lim).map(|(_, h)| h).collect())
    }

    /// 跨多个知识集检索（对话注入专用，区别于通用 `search`：知识库页主动检索不该门控/聚合，
    /// 仍用 `search`）。查询向量只计算一次；每个知识集独立召回后按库内混合检索分稳定归并，
    /// 同一路径、同一 chunk 且正文相同的结果只保留一份，并记录其全部知识集来源；
    /// 同路径的冲突正文分别保留，避免去重掩盖版本差异。
    /// 配了 embedding 时的**相关性门控**：向量 top 余弦低于 [`RELEVANCE_MIN_COSINE`] 且
    /// FTS 也无命中 → 判定与知识集无关，返回空（调用方据此不注入）。纯 FTS 降级模式无
    /// 统一阈值，维持"有命中即返回"。
    /// Carries a degraded disclosure: when the embedder is mounted but this
    /// query's vector computation fails, `embed_query_failed` is true (this
    /// pass degrades silently to pure FTS). A degradation with no embedder
    /// mounted does not count (that is the "not installed/not loaded" path,
    /// disclosed uniformly by the caller before retrieval); the caller must
    /// turn the flag into a model-visible warning, otherwise the model would
    /// answer as if the keyword results were exhaustive.
    pub fn retrieve_for_chat_multi_outcome(
        &self,
        collection_ids: &[i64],
        query: &str,
        k: usize,
    ) -> rusqlite::Result<ChatRetrievalOutcome> {
        let q = query.trim();
        if q.is_empty() || collection_ids.is_empty() {
            return Ok(ChatRetrievalOutcome {
                hits: Vec::new(),
                embed_query_failed: false,
            });
        }
        let lim = if k == 0 { 5 } else { k };
        let (query_vector, embed_query_failed) = match self.embedder() {
            Some(embedder) => match embedder.embed_one(q) {
                Ok(vector) => (Some(vector), false),
                Err(error) => {
                    eprintln!("[knowledge] 对话检索查询向量计算失败（降级纯全文）: {error}");
                    (None, true)
                }
            },
            None => (None, false),
        };
        let mut unique_ids = Vec::new();
        for collection_id in collection_ids.iter().copied().filter(|id| *id > 0) {
            if !unique_ids.contains(&collection_id) {
                unique_ids.push(collection_id);
            }
        }

        let mut candidates = Vec::new();
        for (collection_order, collection_id) in unique_ids.into_iter().enumerate() {
            let hits =
                self.retrieve_for_chat_with_vector(collection_id, q, lim, query_vector.as_deref())?;
            for (rank, hit) in hits.into_iter().enumerate() {
                let score = if query_vector.is_some() {
                    hit.score
                } else {
                    rrf_score(rank)
                };
                candidates.push((score, collection_order, rank, collection_id, hit));
            }
        }
        candidates.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.4.doc_path.cmp(&b.4.doc_path))
                .then_with(|| a.4.ord.cmp(&b.4.ord))
        });

        let mut merged: Vec<ScopedChunkHit> = Vec::new();
        let mut positions: HashMap<(String, i64, String), usize> = HashMap::new();
        for (_, _, _, collection_id, hit) in candidates {
            let source_key = (
                crate::platform::os::filesystem_path_identity_key(&hit.doc_path),
                hit.ord,
                hit.text.replace("\r\n", "\n").trim().to_string(),
            );
            if let Some(index) = positions.get(&source_key).copied() {
                let collection_ids = &mut merged[index].collection_ids;
                if !collection_ids.contains(&collection_id) {
                    collection_ids.push(collection_id);
                }
                continue;
            }
            positions.insert(source_key, merged.len());
            merged.push(ScopedChunkHit {
                collection_ids: vec![collection_id],
                hit,
            });
        }
        merged.truncate(lim);
        Ok(ChatRetrievalOutcome {
            hits: merged,
            embed_query_failed,
        })
    }

    fn retrieve_for_chat_with_vector(
        &self,
        collection_id: i64,
        q: &str,
        k: usize,
        query_vector: Option<&[f32]>,
    ) -> rusqlite::Result<Vec<ChunkHit>> {
        // Clamp here, before the doubling: `k` is caller-supplied, and
        // `lim * 2` would overflow (debug panic / wrap in release) before
        // either search function got a chance to bound it. Halving the cap
        // keeps the doubled value inside it, so both arms of the hybrid merge
        // are bounded by the same number — clamping only inside `search_fts`
        // would leave the vector arm unbounded and skew the RRF merge.
        // (`k == 0` needs no fallback here: the only caller,
        // `retrieve_for_chat_multi_outcome`, applies the `k == 0 -> 5` default
        // before delegating, so `k` always arrives non-zero.)
        let lim = k.min(super::store::SEARCH_LIMIT_CAP / 2);
        let fts = self.search_fts(collection_id, q, lim * 2)?;
        let ranked = if let Some(query_vector) = query_vector {
            let vec = self.search_vec(collection_id, query_vector, lim * 2)?;
            // search_vec 的 score 此刻是余弦（rrf_merge 之后才被改写成 RRF 分）。
            let top_cos = vec.first().map(|h| h.score).unwrap_or(f64::NEG_INFINITY);
            if top_cos < RELEVANCE_MIN_COSINE && fts.is_empty() {
                return Ok(vec![]); // 门控：既无语义相关也无关键词命中
            }
            rrf_merge(fts, vec, lim)
        } else {
            fts.into_iter().take(lim).collect()
        };
        Ok(ranked)
    }
}

fn ensure_import_item_running(
    tx: &rusqlite::Transaction<'_>,
    job_id: &str,
    item_id: i64,
) -> rusqlite::Result<()> {
    let running: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM knowledge_import_items i \
         JOIN knowledge_import_jobs j ON j.id=i.job_id \
         WHERE i.id=?2 AND i.job_id=?1 AND i.state='running' AND j.state='running')",
        params![job_id, item_id],
        |r| r.get(0),
    )?;
    if running {
        Ok(())
    } else {
        Err(rusqlite::Error::QueryReturnedNoRows)
    }
}

/// 可恢复导入只在最终提交事务里创建/更新文档元数据。这样取消新文件不会留下 pending
/// 文档，取消重导也不会提前改动既有文档状态或正式 chunks。
fn upsert_import_document(
    tx: &rusqlite::Transaction<'_>,
    collection_id: i64,
    path: &str,
    name: &str,
    ext: Option<&str>,
    size: i64,
    mtime: i64,
) -> rusqlite::Result<i64> {
    tx.execute(
        "INSERT INTO documents(collection_id,path,name,ext,size,mtime,parse_status,parsed_at) \
         SELECT ?1,?2,?3,?4,?5,?6,'pending',0 \
         WHERE EXISTS(SELECT 1 FROM collections WHERE id=?1) \
         ON CONFLICT(collection_id,path) DO UPDATE SET \
           name=excluded.name,ext=excluded.ext,size=excluded.size,mtime=excluded.mtime",
        params![collection_id, path, name, ext, size, mtime],
    )?;
    tx.query_row(
        "SELECT id FROM documents WHERE collection_id=?1 AND path=?2",
        params![collection_id, path],
        |r| r.get(0),
    )
}

/// 空闲卸载时钟用的 UNIX 秒（u64；负数系统时钟截断为 0，只影响判定方向不致误卸载）。
fn now_epoch_secs() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

/// RRF 的排名→得分公式：`1.0/(K + rank + 1)`（rank 从 0 计），K=60 是
/// 论文默认常数。混合检索合并（[`rrf_merge`]）与多库归并
/// and the multi-collection merge
/// ([`L1Store::retrieve_for_chat_multi_outcome`]) share one formula and one
/// K, so the two cannot drift.
const RRF_K: f64 = 60.0;

fn rrf_score(rank: usize) -> f64 {
    1.0 / (RRF_K + rank as f64 + 1.0)
}

/// 倒数排名融合(RRF)：两路结果按排名给分，按 (docPath#ord) 去重合并，取前 k。
fn rrf_merge(fts: Vec<ChunkHit>, vec: Vec<ChunkHit>, k: usize) -> Vec<ChunkHit> {
    let mut score: HashMap<String, f64> = HashMap::new();
    let mut keep: HashMap<String, ChunkHit> = HashMap::new();
    // 每一路按各自从 0 计的排名给分，两路合并。
    let mut add_stream = |hits: &[ChunkHit]| {
        for (rank, h) in hits.iter().enumerate() {
            let key = format!(
                "{}#{}",
                crate::platform::os::filesystem_path_identity_key(&h.doc_path),
                h.ord
            );
            *score.entry(key.clone()).or_insert(0.0) += rrf_score(rank);
            keep.entry(key).or_insert_with(|| h.clone());
        }
    };
    add_stream(&fts);
    add_stream(&vec);
    let mut merged: Vec<ChunkHit> = keep
        .into_iter()
        .map(|(key, mut h)| {
            h.score = *score.get(&key).unwrap_or(&0.0);
            h
        })
        .collect();
    merged.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.doc_path.cmp(&b.doc_path))
            .then_with(|| a.ord.cmp(&b.ord))
            .then_with(|| a.document_id.cmp(&b.document_id))
    });
    merged.into_iter().take(k).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::knowledge::import_jobs::ImportJobStore;
    use crate::features::knowledge::store::Store;
    use std::fs;
    use std::thread;

    fn mem() -> L1Store {
        let store = Store::open_in_memory().unwrap();
        L1Store::new(store.conn_arc()) // Unit test: plain full-text only, no embedding
    }

    /// Round-45 review: the CLI's update lane used to read-merge-write the
    /// whole row, so a concurrent rename between its read and write was
    /// silently reverted. The partial UPDATE must leave omitted columns (and
    /// concurrent edits to them) untouched while keeping the rows-affected
    /// not-found semantics.
    #[test]
    fn partial_collection_update_leaves_omitted_columns_untouched() {
        let l1 = mem();
        let id = l1
            .create_collection("原始名", Some("cat"), Some("desc"))
            .unwrap();
        // Simulate the concurrent writer: a rename lands between the CLI's
        // read and its write (the writer itself uses the partial form, so it
        // does not clobber the other columns either).
        l1.update_collection_fields(id, Some("并发改名"), None, None)
            .unwrap();
        assert!(
            l1.update_collection_fields(id, None, None, Some("新描述"))
                .unwrap()
        );
        let row = l1
            .list_collections()
            .unwrap()
            .into_iter()
            .find(|collection| collection.id == id)
            .unwrap();
        assert_eq!(row.name, "并发改名");
        assert_eq!(row.category.as_deref(), Some("cat"));
        assert_eq!(row.description.as_deref(), Some("新描述"));
        // An unknown id still reports not-found through rows-affected.
        assert!(
            !l1.update_collection_fields(999_999, Some("x"), None, None)
                .unwrap()
        );
    }

    #[test]
    fn embedder_idle_clock_starts_conservative_and_resets_on_activity() {
        let l1 = mem();
        // 从未活动（时钟为 NEVER 哨兵）→ 空闲 0：刚加载的模型不该立刻被卸载。
        assert_eq!(l1.embedder_idle_secs(), 0);
        // 显式活动（热加载等）后时钟生效：空闲从 0 起计。
        l1.note_embed_activity();
        assert!(l1.embedder_idle_secs() < 60, "活动后应视为刚开始计时");
        // clone 共享同一时钟：后台线程/会话句柄刷新对巡检可见。
        let clone = l1.clone();
        clone.note_embed_activity();
        assert!(l1.embedder_idle_secs() < 60);
    }

    #[test]
    fn chunk_overlap_and_short() {
        assert_eq!(chunk_text("  ", 10, 2), Vec::<String>::new());
        assert_eq!(chunk_text("短文本", 10, 2), vec!["短文本".to_string()]);
        let long: String = "甲乙丙丁戊己庚辛壬癸".chars().cycle().take(50).collect();
        let cs = chunk_text(&long, 20, 5);
        assert!(cs.len() >= 3, "50 字按 20/5 应切多块, got {}", cs.len());
        assert!(cs.iter().all(|c| c.chars().count() <= 20));
    }

    #[test]
    fn collection_crud() {
        let l1 = mem();
        let id = l1
            .create_collection("产品资料", Some("产品"), Some("PRD"))
            .unwrap();
        let list = l1.list_collections().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "产品资料");
        assert_eq!(list[0].doc_count, 0);
        l1.update_collection(id, "产品资料库", Some("产品"), None)
            .unwrap();
        assert_eq!(l1.list_collections().unwrap()[0].name, "产品资料库");
        l1.delete_collection(id).unwrap();
        assert!(l1.list_collections().unwrap().is_empty());
    }

    /// kb_search/kb_open_source 门控核心:has_any_document 反映"库里有没有文档"。空知识集不算;
    /// 删文档 / 删知识集后都应归 false —— 对应 kb_remove_document / kb_collection_delete
    /// 删后 refresh_kb_tool_gate 把两个知识工具加进 disallowed（库空就该隐藏）。
    #[test]
    fn has_any_document_reflects_emptiness() {
        let l1 = mem();
        assert!(!l1.has_any_document().unwrap(), "空库应为 false");

        let cid = l1.create_collection("库", None, None).unwrap();
        assert!(
            !l1.has_any_document().unwrap(),
            "空知识集（无文档）不算有内容"
        );

        let doc = l1
            .upsert_document(cid, "/tmp/a.md", "a.md", Some("md"), 10, 0)
            .unwrap();
        assert!(l1.has_any_document().unwrap(), "入库一篇后应为 true");

        l1.remove_document(doc).unwrap();
        assert!(!l1.has_any_document().unwrap(), "删光文档后应回到 false");

        // 删整个知识集这条路径:连带清文档,也应归 false
        l1.upsert_document(cid, "/tmp/b.md", "b.md", Some("md"), 10, 0)
            .unwrap();
        assert!(l1.has_any_document().unwrap());
        l1.delete_collection(cid).unwrap();
        assert!(!l1.has_any_document().unwrap(), "删知识集应连带清空文档");
    }

    #[test]
    fn document_window_is_scoped_to_collection_and_pageable() {
        let l1 = mem();
        let allowed = l1.create_collection("已挂载", None, None).unwrap();
        let other = l1.create_collection("未挂载", None, None).unwrap();
        let doc = l1
            .upsert_document(
                allowed,
                "/tmp/report.xlsx",
                "report.xlsx",
                Some("xlsx"),
                10,
                0,
            )
            .unwrap();
        let chunks = ["chunk-0", "chunk-1", "chunk-2", "chunk-3"].map(str::to_string);
        l1.replace_doc_chunks(doc, allowed, &chunks, None).unwrap();
        l1.set_doc_status(doc, "parsed", chunks.len());

        let metadata = l1
            .document_in_collection(allowed, doc)
            .unwrap()
            .expect("document in mounted collection");
        assert_eq!(metadata.id, doc);
        assert_eq!(metadata.n_chunks, 4);
        assert!(
            l1.document_in_collection(other, doc).unwrap().is_none(),
            "same document id must not cross collection boundary"
        );

        let page = l1.document_chunk_window(allowed, doc, 1, 2).unwrap();
        assert_eq!(
            page,
            vec![(1, "chunk-1".to_string()), (2, "chunk-2".to_string())]
        );
        assert!(
            l1.document_chunk_window(other, doc, 0, 8)
                .unwrap()
                .is_empty()
        );
    }

    /// publish 全量枚举的单查询快照（limits-audit review P2）：一次 SELECT
    /// 返回 (name, id) 全序下的完整成员——快照一致性由「单条语句 + conn
    /// 互斥」在构造上成立，页间删一加一的成员漂移（keyset 分页的残留形态）
    /// 无从发生。cap 溢出必须截断为确定性前缀并如实置 capped=true；恰好
    /// cap 行不得误报 capped；空集如实返回空且 capped=false。
    #[test]
    fn list_documents_snapshot_is_one_ordered_bounded_read() {
        let l1 = mem();
        // 26 行：doc-00..doc-25（零填充，字典序 == 数值序），id 随插入递增。
        let cid = l1
            .create_collection("publish-snapshot", None, None)
            .unwrap();
        let ids: Vec<i64> = (0..26usize)
            .map(|i| {
                l1.upsert_document(
                    cid,
                    &format!("/tmp/doc-{i:02}.md"),
                    &format!("doc-{i:02}.md"),
                    Some("md"),
                    10,
                    0,
                )
                .unwrap()
            })
            .collect();

        // 完整快照：cap 大于行数 → 全部行按 (name, id) 全序返回，capped=false。
        let (documents, capped) = l1.list_documents_snapshot(cid, 100).unwrap();
        assert!(!capped, "a cap above the row count must read as complete");
        assert_eq!(documents.len(), 26);
        let names: Vec<&str> = documents.iter().map(|d| d.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted, "the snapshot must be in (name, id) order");
        assert_eq!(
            documents[0].name, "doc-00.md",
            "the order must be by (name, id), matching the publish enumeration contract"
        );
        let mut snapshot_ids: Vec<i64> = documents.iter().map(|d| d.id).collect();
        snapshot_ids.sort_unstable();
        let mut expected_ids = ids.clone();
        expected_ids.sort_unstable();
        assert_eq!(snapshot_ids, expected_ids, "no live row may be omitted");

        // cap 溢出：截断为 (name, id) 全序的确定性前缀，capped=true 如实上报。
        let (prefix, capped) = l1.list_documents_snapshot(cid, 10).unwrap();
        assert!(capped, "a result above the cap must read as truncated");
        assert_eq!(prefix.len(), 10);
        assert_eq!(prefix[0].name, "doc-00.md");
        assert_eq!(prefix[9].name, "doc-09.md");
        assert!(
            prefix
                .iter()
                .all(|d| documents[0..10].iter().any(|full| full.id == d.id)),
            "the truncated snapshot must be the exact (name, id) prefix of the full one"
        );

        // cap 恰好等于行数：不溢出，capped=false（LIMIT cap+1 的判定口径）。
        let (exact, capped) = l1.list_documents_snapshot(cid, 26).unwrap();
        assert!(!capped, "exactly-cap results must not read as truncated");
        assert_eq!(exact.len(), 26);

        // 退化 cap=0：LIMIT 1 读到 1 行 > 0 → capped=true 且空集，绝不假装完整。
        let (empty, capped) = l1.list_documents_snapshot(cid, 0).unwrap();
        assert!(
            capped,
            "cap=0 over a non-empty collection must read as truncated"
        );
        assert!(empty.is_empty());

        // 空知识集：空集 + capped=false（诚实空态，与「帽满截断」可区分）。
        let other = l1
            .create_collection("publish-snapshot-empty", None, None)
            .unwrap();
        let (none, capped) = l1.list_documents_snapshot(other, 10).unwrap();
        assert!(!capped);
        assert!(none.is_empty());

        // 集合边界：另一集合的行不得混入（collection_id 是权限边界）。
        l1.upsert_document(other, "/tmp/foreign.md", "doc-00.md", Some("md"), 10, 0)
            .unwrap();
        let (documents, _) = l1.list_documents_snapshot(cid, 100).unwrap();
        assert_eq!(
            documents.len(),
            26,
            "a sibling collection's rows must not leak in"
        );
    }

    /// Storage-layer defense-in-depth: `usize::MAX` or any over-ceiling cap
    /// must clamp to `MAX_DOCUMENTS_SNAPSHOT_ROWS` instead of turning the
    /// LIMIT into an unbounded full-table read. One row past the ceiling is
    /// seeded directly in a single transaction to keep the setup cheap.
    #[test]
    fn list_documents_snapshot_clamps_cap_at_the_storage_layer() {
        let l1 = mem();
        let cid = l1
            .create_collection("publish-snapshot-clamp", None, None)
            .unwrap();
        {
            let mut c = l1.conn.lock();
            let tx = c.transaction().unwrap();
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO documents(collection_id,path,name,ext,size,mtime,parse_status,parsed_at) \
                         VALUES(?1,?2,?3,'md',10,0,'pending',0)",
                    )
                    .unwrap();
                for index in 0..=MAX_DOCUMENTS_SNAPSHOT_ROWS {
                    let name = format!("clamped-{index:05}.md");
                    let path = format!("/tmp/{name}");
                    stmt.execute(params![cid, path, name]).unwrap();
                }
            }
            tx.commit().unwrap();
        }
        for cap in [MAX_DOCUMENTS_SNAPSHOT_ROWS + 1, usize::MAX] {
            let (documents, capped) = l1.list_documents_snapshot(cid, cap).unwrap();
            assert_eq!(
                documents.len(),
                MAX_DOCUMENTS_SNAPSHOT_ROWS,
                "cap {cap} must clamp to the storage ceiling"
            );
            assert!(
                capped,
                "a collection past the ceiling must report capped for cap {cap}"
            );
        }
    }

    /// 快照形状钉（limits-audit review P2）：整个枚举 = 一次 SELECT——方法
    /// 体内恰好一条 prepare（无分页循环、无 OFFSET）。多一页读取就多一个
    /// 并发写窗口，「删一加一」成员漂移正是从页间窗口进来的。
    #[test]
    fn list_documents_snapshot_is_a_single_query_by_shape() {
        let source = include_str!("l1.rs");
        let start = source
            .find("pub fn list_documents_snapshot")
            .expect("the snapshot reader must exist");
        let end = source[start..]
            .find("pub fn document_in_collection")
            .expect("the next public fn must exist");
        let body = &source[start..start + end];
        assert_eq!(
            body.matches(".prepare(").count(),
            1,
            "the snapshot must be exactly one prepared query (a page loop re-opens the inter-page write window)"
        );
        assert!(
            !body.contains("OFFSET"),
            "the snapshot must carry no positional paging"
        );
    }

    #[test]
    fn multi_collection_retrieval_deduplicates_same_source_and_keeps_mount_order() {
        let l1 = mem();
        let first = l1.create_collection("项目资料", None, None).unwrap();
        let second = l1.create_collection("团队规范", None, None).unwrap();
        let conflicting = l1.create_collection("历史版本", None, None).unwrap();
        for collection_id in [first, second] {
            let document_id = l1
                .upsert_document(
                    collection_id,
                    "/tmp/shared.md",
                    "shared.md",
                    Some("md"),
                    10,
                    0,
                )
                .unwrap();
            l1.replace_doc_chunks(
                document_id,
                collection_id,
                &["shared knowledge answer".to_string()],
                None,
            )
            .unwrap();
        }
        let conflicting_document_id = l1
            .upsert_document(
                conflicting,
                "/tmp/shared.md",
                "shared.md",
                Some("md"),
                10,
                0,
            )
            .unwrap();
        l1.replace_doc_chunks(
            conflicting_document_id,
            conflicting,
            &["shared knowledge conflicting answer".to_string()],
            None,
        )
        .unwrap();

        let hits = l1
            .retrieve_for_chat_multi_outcome(&[second, first, conflicting, second], "shared", 5)
            .unwrap()
            .hits;
        assert_eq!(hits.len(), 2, "相同正文去重，但同路径冲突正文必须保留");
        assert_eq!(hits[0].collection_ids, vec![second, first]);
        assert_eq!(hits[0].hit.doc_path, "/tmp/shared.md");
        assert_eq!(hits[1].collection_ids, vec![conflicting]);
        assert!(hits[1].hit.text.contains("conflicting"));
    }

    #[test]
    fn rrf_equal_scores_use_stable_source_order() {
        let hit = |document_id: i64, path: &str| ChunkHit {
            document_id,
            text: path.to_string(),
            score: 0.0,
            doc_name: path.to_string(),
            doc_path: path.to_string(),
            ord: 0,
        };
        // 两条分别只在一路排第一，RRF 分数完全相同；结果不能依赖 HashMap 随机种子。
        let merged = rrf_merge(vec![hit(2, "/tmp/b.md")], vec![hit(1, "/tmp/a.md")], 2);
        assert_eq!(
            merged
                .iter()
                .map(|item| item.doc_path.as_str())
                .collect::<Vec<_>>(),
            vec!["/tmp/a.md", "/tmp/b.md"]
        );
    }

    #[test]
    fn rrf_deduplicates_using_platform_path_identity() {
        let hit = |document_id: i64, path: &str| ChunkHit {
            document_id,
            text: path.to_string(),
            score: 0.0,
            doc_name: path.to_string(),
            doc_path: path.to_string(),
            ord: 0,
        };
        let candidates = [
            (r"C:\Docs\Guide.md", "c:/docs/guide.md"),
            ("/tmp/docs/guide.md", "/tmp/docs/guide.md"),
        ];
        let (first_path, second_path) = candidates
            .into_iter()
            .find(|(first, second)| {
                crate::platform::os::filesystem_path_identity_key(first)
                    == crate::platform::os::filesystem_path_identity_key(second)
            })
            .expect("at least the identical-path fallback must share an identity");
        let merged = rrf_merge(vec![hit(1, first_path)], vec![hit(1, second_path)], 10);

        assert_eq!(merged.len(), 1);
        assert!(merged[0].score > 1.0 / 61.0);
    }

    #[test]
    fn equal_rank_inputs_use_stable_source_order() {
        let l1 = mem();
        let collection_id = l1.create_collection("stable", None, None).unwrap();
        for path in ["/tmp/b.md", "/tmp/a.md"] {
            let document_id = l1
                .upsert_document(collection_id, path, path, Some("md"), 10, 0)
                .unwrap();
            l1.replace_doc_chunks(
                document_id,
                collection_id,
                &["stable ranking term".to_string()],
                Some(&[vec![1.0, 0.0]]),
            )
            .unwrap();
        }

        for hits in [
            l1.search_fts(collection_id, "stable", 10).unwrap(),
            l1.search_fts(collection_id, "st", 10).unwrap(),
            l1.search_vec(collection_id, &[1.0, 0.0], 10).unwrap(),
        ] {
            assert_eq!(
                hits.iter()
                    .map(|hit| hit.doc_path.as_str())
                    .collect::<Vec<_>>(),
                vec!["/tmp/a.md", "/tmp/b.md"]
            );
        }
    }

    /// 热加载槽:set_embedder 换值,L1Store clone 共享同一槽(下载完成后所有在跑线程见新);
    /// 换槽不破坏纯全文检索通路。无法廉价构造真实 Embedder,故只验 None 语义 + 共享 + fts 存活。
    #[test]
    fn embedder_slot_swap_and_share() {
        let l1 = mem();
        assert!(!l1.has_embedder());
        let clone = l1.clone();
        l1.set_embedder(None); // 卸载(本就 None)
        assert!(!clone.has_embedder(), "clone 共享同一 embedder 槽");

        // 换槽后纯全文检索仍可用。
        let cid = l1.create_collection("库", None, None).unwrap();
        let doc = l1
            .upsert_document(cid, "/tmp/x.md", "x.md", Some("md"), 10, 0)
            .unwrap();
        l1.replace_doc_chunks(doc, cid, &["语义检索测试段落".to_string()], None)
            .unwrap();
        assert!(
            !clone
                .retrieve_for_chat_multi_outcome(&[cid], "语义检索", 5)
                .unwrap()
                .hits
                .is_empty()
        );
    }

    #[test]
    fn ingest_and_search() {
        let l1 = mem();
        let cid = l1.create_collection("调研", None, None).unwrap();
        let dir = std::env::temp_dir().join(format!("pinvou3_l1_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("访谈纪要.md");
        fs::write(&f, "# 用户访谈\n受访者认为保险报价流程过于繁琐，希望一键比价。\n竞品在交强险环节体验更顺畅。").unwrap();

        let (_jobs, job_id, item_id) = prepare_import(&l1, cid, &f);
        assert!(matches!(
            l1.ingest_import_item(&job_id, item_id, cid, &f, &AtomicBool::new(false)),
            ImportIngestOutcome::Completed
        ));
        let docs = l1.list_documents(cid, 0, 0).unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].parse_status, "parsed");
        assert!(docs[0].n_chunks >= 1);

        // FTS (>= 3 chars) — goes through the chat retrieval path
        // (retrieve_for_chat_multi_outcome)
        let hits = l1
            .retrieve_for_chat_multi_outcome(&[cid], "交强险", 10)
            .unwrap()
            .hits;
        assert!(!hits.is_empty(), "应检索到含'交强险'的块");
        assert!(hits[0].hit.text.contains("交强险"));
        assert_eq!(hits[0].hit.doc_name, "访谈纪要.md");

        // 知识集计数更新
        let coll = &l1.list_collections().unwrap()[0];
        assert_eq!(coll.doc_count, 1);
        assert!(coll.chunk_count >= 1);

        let _ = fs::remove_dir_all(&dir);
    }

    fn prepare_import(
        l1: &L1Store,
        collection_id: i64,
        file: &Path,
    ) -> (ImportJobStore, String, i64) {
        let jobs = ImportJobStore::new(l1.conn.clone());
        let job_id = jobs.create(collection_id, &[file.to_path_buf()]).unwrap();
        jobs.prepare_items(&job_id, &[file.to_path_buf()]).unwrap();
        let item = jobs.claim_next(&job_id).unwrap().unwrap();
        (jobs, job_id, item.id)
    }

    #[test]
    fn cancel_while_embedding_cannot_write_a_late_checkpoint() {
        let l1 = mem();
        let collection_id = l1.create_collection("并发取消", None, None).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "pinvou3_import_cancel_{}_{}",
            std::process::id(),
            now()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cancel.md");
        fs::write(&file, "需要在取消后保持不可见的导入内容").unwrap();
        let (jobs, job_id, item_id) = prepare_import(&l1, collection_id, &file);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        l1.set_checkpoint_gate(entered.clone(), release.clone());
        let worker_l1 = l1.clone();
        let worker_job = job_id.clone();
        let worker_file = file.clone();
        let worker = thread::spawn(move || {
            worker_l1.ingest_import_item(
                &worker_job,
                item_id,
                collection_id,
                &worker_file,
                &AtomicBool::new(false),
            )
        });

        entered.wait();
        jobs.cancel(&job_id).unwrap();
        release.wait();
        assert!(matches!(
            worker.join().unwrap(),
            ImportIngestOutcome::Cancelled
        ));
        let c = l1.conn.lock();
        let state: String = c
            .query_row(
                "SELECT state FROM knowledge_import_items WHERE id=?1",
                params![item_id],
                |r| r.get(0),
            )
            .unwrap();
        let staged: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM knowledge_import_staged_chunks WHERE item_id=?1",
                params![item_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "cancelled");
        assert_eq!(staged, 0);
        let documents: i64 = c
            .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(documents, 0, "取消新文件不能遗留 pending 文档");
        drop(c);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn delete_collection_while_embedding_cannot_recreate_import_rows() {
        let l1 = mem();
        let collection_id = l1.create_collection("并发删除", None, None).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "pinvou3_import_delete_{}_{}",
            std::process::id(),
            now()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("delete.md");
        fs::write(&file, "知识集删除后不能被后台结果复活").unwrap();
        let (_jobs, job_id, item_id) = prepare_import(&l1, collection_id, &file);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        l1.set_checkpoint_gate(entered.clone(), release.clone());
        let worker_l1 = l1.clone();
        let worker_job = job_id.clone();
        let worker_file = file.clone();
        let worker = thread::spawn(move || {
            worker_l1.ingest_import_item(
                &worker_job,
                item_id,
                collection_id,
                &worker_file,
                &AtomicBool::new(false),
            )
        });

        entered.wait();
        l1.delete_collection(collection_id).unwrap();
        release.wait();
        assert!(matches!(
            worker.join().unwrap(),
            ImportIngestOutcome::Cancelled
        ));
        let c = l1.conn.lock();
        for table in [
            "collections",
            "documents",
            "chunks",
            "knowledge_import_jobs",
            "knowledge_import_items",
            "knowledge_import_staged_chunks",
        ] {
            let count: i64 = c
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "{table} 不应被晚到的 checkpoint 复活");
        }
        drop(c);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reimporting_empty_content_removes_old_searchable_chunks() {
        let l1 = mem();
        let collection_id = l1.create_collection("空内容重导", None, None).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "pinvou3_import_empty_{}_{}",
            std::process::id(),
            now()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("same.md");
        fs::write(&file, "旧内容应该能够被检索命中").unwrap();
        let (_first_jobs, first_job, first_item) = prepare_import(&l1, collection_id, &file);
        assert!(matches!(
            l1.ingest_import_item(
                &first_job,
                first_item,
                collection_id,
                &file,
                &AtomicBool::new(false)
            ),
            ImportIngestOutcome::Completed
        ));
        assert!(
            !l1.retrieve_for_chat_multi_outcome(&[collection_id], "旧内容", 5)
                .unwrap()
                .hits
                .is_empty()
        );

        fs::write(&file, "   \n").unwrap();
        let (_second_jobs, second_job, second_item) = prepare_import(&l1, collection_id, &file);
        assert!(matches!(
            l1.ingest_import_item(
                &second_job,
                second_item,
                collection_id,
                &file,
                &AtomicBool::new(false)
            ),
            ImportIngestOutcome::Skipped
        ));
        assert!(
            l1.retrieve_for_chat_multi_outcome(&[collection_id], "旧内容", 5)
                .unwrap()
                .hits
                .is_empty()
        );
        let document = l1
            .list_documents(collection_id, 0, 0)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(document.parse_status, "skipped");
        assert_eq!(document.n_chunks, 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancelling_reimport_preserves_existing_document_and_chunks() {
        let l1 = mem();
        let collection_id = l1.create_collection("取消重导", None, None).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "pinvou3_import_reimport_cancel_{}_{}",
            std::process::id(),
            now()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("existing.md");
        fs::write(&file, "旧正式内容必须保留").unwrap();
        let (_seed_jobs, seed_job, seed_item) = prepare_import(&l1, collection_id, &file);
        assert!(matches!(
            l1.ingest_import_item(
                &seed_job,
                seed_item,
                collection_id,
                &file,
                &AtomicBool::new(false)
            ),
            ImportIngestOutcome::Completed
        ));
        let before = l1
            .list_documents(collection_id, 0, 0)
            .unwrap()
            .pop()
            .unwrap();

        fs::write(&file, "取消后不能覆盖的全新内容").unwrap();
        let (jobs, job_id, item_id) = prepare_import(&l1, collection_id, &file);
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        l1.set_checkpoint_gate(entered.clone(), release.clone());
        let worker_l1 = l1.clone();
        let worker_job = job_id.clone();
        let worker_file = file.clone();
        let worker = thread::spawn(move || {
            worker_l1.ingest_import_item(
                &worker_job,
                item_id,
                collection_id,
                &worker_file,
                &AtomicBool::new(false),
            )
        });
        entered.wait();
        jobs.cancel(&job_id).unwrap();
        release.wait();
        assert!(matches!(
            worker.join().unwrap(),
            ImportIngestOutcome::Cancelled
        ));

        let after = l1
            .list_documents(collection_id, 0, 0)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(after.id, before.id);
        assert_eq!(after.parse_status, before.parse_status);
        assert_eq!(after.n_chunks, before.n_chunks);
        assert!(
            !l1.retrieve_for_chat_multi_outcome(&[collection_id], "旧正式内容", 5)
                .unwrap()
                .hits
                .is_empty()
        );
        assert!(
            l1.retrieve_for_chat_multi_outcome(&[collection_id], "全新内容", 5)
                .unwrap()
                .hits
                .is_empty()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn retrieve_for_chat_gate() {
        let l1 = mem(); // 无 embedder → 纯 FTS,门控走"无命中即空"分支
        let cid = l1.create_collection("调研", None, None).unwrap();
        let doc = l1
            .upsert_document(cid, "/tmp/doc.md", "doc.md", Some("md"), 100, 0)
            .unwrap();
        let chunks: Vec<String> = vec![
            "第零段甲甲甲".into(),
            "第一段乙乙乙".into(),
            "第二段丙丙丙独有锚点词".into(),
            "第三段丁丁丁".into(),
            "第四段戊戊戊".into(),
        ];
        l1.replace_doc_chunks(doc, cid, &chunks, None).unwrap();

        // 命中 → 只返回命中块(邻域扩展已下线,不再聚合相邻块)。
        let only = l1
            .retrieve_for_chat_multi_outcome(&[cid], "独有锚点词", 5)
            .unwrap()
            .hits;
        assert_eq!(only.len(), 1);
        assert!(only[0].hit.text.contains("第二段丙丙丙"));
        assert!(!only[0].hit.text.contains("第一段"), "只给命中块,不带邻居");

        // 门控:无关键词命中 → 空(不注入)。空 query → 空。
        assert!(
            l1.retrieve_for_chat_multi_outcome(&[cid], "彻底无关的查询词组", 5)
                .unwrap()
                .hits
                .is_empty()
        );
        assert!(
            l1.retrieve_for_chat_multi_outcome(&[cid], "   ", 5)
                .unwrap()
                .hits
                .is_empty()
        );
    }

    fn run_one_import(
        l1: &L1Store,
        cid: i64,
        file: &Path,
    ) -> (ImportJobStore, String, i64, ImportIngestOutcome) {
        let (jobs, job_id, item_id) = prepare_import(l1, cid, file);
        let outcome = l1.ingest_import_item(&job_id, item_id, cid, file, &AtomicBool::new(false));
        (jobs, job_id, item_id, outcome)
    }

    fn doc_parse_warnings(l1: &L1Store, path: &Path) -> String {
        l1.conn
            .lock()
            .query_row(
                "SELECT parse_warnings FROM documents WHERE path=?1",
                params![path.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn partial_warnings_lifecycle_disambiguation_and_overflow_on_documents() {
        let l1 = mem();
        let cid = l1
            .create_collection("partial-lifecycle", None, None)
            .unwrap();
        let jobs = ImportJobStore::new(l1.conn.clone());
        let dir = tempfile::tempdir().unwrap();
        let east_dir = dir.path().join("east");
        let west_dir = dir.path().join("west");
        fs::create_dir_all(&east_dir).unwrap();
        fs::create_dir_all(&west_dir).unwrap();
        let partial_bytes = crate::features::files::file_ingest::partial_workbook_fixture_bytes();

        let east_book = east_dir.join("Report.xlsx");
        let west_book = west_dir.join("Report.xlsx");
        fs::write(&east_book, &partial_bytes).unwrap();
        fs::write(&west_book, &partial_bytes).unwrap();

        let (j1, j1_id, item1, out1) = run_one_import(&l1, cid, &east_book);
        assert!(matches!(out1, ImportIngestOutcome::Completed));
        j1.finish(&j1_id).unwrap();
        let (j2, j2_id, item2, out2) = run_one_import(&l1, cid, &west_book);
        assert!(matches!(out2, ImportIngestOutcome::Completed));
        j2.finish(&j2_id).unwrap();

        // Partial success is a completed item with error=NULL on the item row.
        for item_id in [item1, item2] {
            let err: Option<String> = l1
                .conn
                .lock()
                .query_row(
                    "SELECT error FROM knowledge_import_items WHERE id=?1",
                    params![item_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(err, None);
        }
        assert_ne!(doc_parse_warnings(&l1, &east_book), "[]");

        let east_label = std::path::PathBuf::from("east")
            .join("Report.xlsx")
            .to_string_lossy()
            .into_owned();
        let west_label = std::path::PathBuf::from("west")
            .join("Report.xlsx")
            .to_string_lossy()
            .into_owned();
        let st2 = jobs.latest_state().unwrap().unwrap();
        assert_eq!(st2.partial_warnings.len(), 2);
        assert!(st2.partial_warnings.contains(&east_label), "{st2:?}");
        assert!(st2.partial_warnings.contains(&west_label), "{st2:?}");
        assert_eq!(st2.partial_warnings_more, 0);
        // Every read path computes the same warning view.
        assert_eq!(
            jobs.state(&j1_id).unwrap().partial_warnings,
            st2.partial_warnings
        );
        assert_eq!(
            jobs.state(&j2_id).unwrap().partial_warnings,
            st2.partial_warnings
        );
        let wire = serde_json::to_value(&st2).unwrap();
        assert!(wire.get("partialWarnings").is_some());
        assert!(wire.get("partialWarningsMore").is_some());
        assert!(wire.get("partial_warnings").is_none());

        // Unrelated newer clean batch must not clear another file's warnings.
        let clean_txt = dir.path().join("clean-notes.txt");
        fs::write(&clean_txt, "complete text without skipped sheets").unwrap();
        let (j_clean, clean_job, _, out_clean) = run_one_import(&l1, cid, &clean_txt);
        assert!(matches!(out_clean, ImportIngestOutcome::Completed));
        j_clean.finish(&clean_job).unwrap();
        let after_clean = jobs.latest_state().unwrap().unwrap();
        assert_eq!(after_clean.partial_warnings, st2.partial_warnings);
        assert_eq!(
            jobs.state(&clean_job).unwrap().partial_warnings,
            st2.partial_warnings
        );

        // Newer interrupted batch (highest priority tier) keeps prior partial warnings.
        let pending_file = dir.path().join("pending-later.txt");
        fs::write(&pending_file, "not claimed yet").unwrap();
        let interrupted_id = jobs.create(cid, &[dir.path().to_path_buf()]).unwrap();
        jobs.prepare_items(&interrupted_id, std::slice::from_ref(&pending_file))
            .unwrap();
        jobs.claim_next(&interrupted_id).unwrap();
        assert!(jobs.interrupt(&interrupted_id));
        let interrupted_state = jobs.latest_state().unwrap().unwrap();
        assert_eq!(
            interrupted_state.job_id.as_deref(),
            Some(interrupted_id.as_str())
        );
        assert!(interrupted_state.resumable);
        assert_eq!(interrupted_state.partial_warnings, st2.partial_warnings);
        assert_eq!(
            jobs.state(&interrupted_id).unwrap().partial_warnings,
            st2.partial_warnings
        );

        // Cap at 5 shown items and exact remaining count for >5 partial docs.
        for index in 0..5 {
            let extra = dir.path().join(format!("extra-{index}.xlsx"));
            fs::write(&extra, &partial_bytes).unwrap();
            let (je, jid, _, oe) = run_one_import(&l1, cid, &extra);
            assert!(matches!(oe, ImportIngestOutcome::Completed));
            je.finish(&jid).unwrap();
        }
        let capped = jobs.latest_state().unwrap().unwrap();
        assert_eq!(capped.partial_warnings.len(), 5);
        assert_eq!(capped.partial_warnings_more, 2);

        // Clean reimport of one partial document clears its warning immediately.
        fs::write(
            &east_book,
            crate::features::files::file_ingest::clean_workbook_fixture_bytes(),
        )
        .unwrap();
        let (jr, rjob, _, out_re) = run_one_import(&l1, cid, &east_book);
        assert!(matches!(out_re, ImportIngestOutcome::Completed));
        jr.finish(&rjob).unwrap();
        assert_eq!(doc_parse_warnings(&l1, &east_book), "[]");
        let after_reimport = jr.state(&rjob).unwrap();
        assert!(!after_reimport.partial_warnings.contains(&east_label));
        assert_ne!(doc_parse_warnings(&l1, &west_book), "[]");
        assert_eq!(after_reimport.partial_warnings_more, 1);
        assert_eq!(
            after_reimport.partial_warnings.len() + after_reimport.partial_warnings_more,
            6
        );

        // Removing a partial document removes its warnings from every state view.
        let west_doc_id: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT id FROM documents WHERE path=?1",
                params![west_book.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(l1.remove_document(west_doc_id).unwrap());
        let after_remove = jobs.latest_state().unwrap().unwrap();
        assert!(!after_remove.partial_warnings.contains(&west_label));
        assert_eq!(
            after_remove.partial_warnings.len() + after_remove.partial_warnings_more,
            5
        );
    }

    #[test]
    fn partial_warnings_same_path_across_collections_stay_distinct() {
        let l1 = mem();
        let alpha = l1.create_collection("alpha", None, None).unwrap();
        let beta = l1.create_collection("beta", None, None).unwrap();
        let jobs = ImportJobStore::new(l1.conn.clone());
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("Report.xlsx");
        fs::write(
            &book,
            crate::features::files::file_ingest::partial_workbook_fixture_bytes(),
        )
        .unwrap();

        // The same file indexed by two collections produces two document rows
        // with identical paths; a path-only warning key would collapse them.
        let (ja, aid, _, oa) = run_one_import(&l1, alpha, &book);
        assert!(matches!(oa, ImportIngestOutcome::Completed));
        ja.finish(&aid).unwrap();
        let (jb, bid, _, ob) = run_one_import(&l1, beta, &book);
        assert!(matches!(ob, ImportIngestOutcome::Completed));
        jb.finish(&bid).unwrap();

        let st = jobs.latest_state().unwrap().unwrap();
        assert_eq!(st.partial_warnings.len(), 2);
        assert_eq!(st.partial_warnings_more, 0);
        let path_label = book.to_string_lossy().into_owned();
        let alpha_label = format!("alpha/{}", path_label);
        let beta_label = format!("beta/{}", path_label);
        assert!(
            st.partial_warnings.contains(&alpha_label) && st.partial_warnings.contains(&beta_label),
            "{:?}",
            st.partial_warnings
        );

        // Cleaning one collection's copy drops that collection's label; with
        // the ambiguity gone the ladder returns to the bare file name.
        fs::write(
            &book,
            crate::features::files::file_ingest::clean_workbook_fixture_bytes(),
        )
        .unwrap();
        let (jr, rid, _, or) = run_one_import(&l1, alpha, &book);
        assert!(matches!(or, ImportIngestOutcome::Completed));
        jr.finish(&rid).unwrap();
        let after = jr.state(&rid).unwrap();
        assert_eq!(after.partial_warnings, vec!["Report.xlsx".to_string()]);
    }

    #[test]
    fn lossless_encoding_notes_do_not_produce_partial_warnings() {
        let l1 = mem();
        let cid = l1.create_collection("encoding-notes", None, None).unwrap();
        let dir = tempfile::tempdir().unwrap();

        let mut gbk = b"GBK notes: ".to_vec();
        gbk.extend_from_slice(&[0xD6, 0xD0, 0xCE, 0xC4, 0xB2, 0xE2, 0xCA, 0xD4]);
        let gbk_path = dir.path().join("gbk-notes.txt");
        fs::write(&gbk_path, &gbk).unwrap();

        let mut utf16 = vec![0xFF, 0xFE];
        for unit in "UTF-16 notes 中文内容".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let utf16_path = dir.path().join("utf16-notes.txt");
        fs::write(&utf16_path, &utf16).unwrap();

        for path in [&gbk_path, &utf16_path] {
            let ingest_res = crate::features::files::file_ingest::ingest(path);
            assert!(
                ingest_res.warning.is_some(),
                "lossless conversion note expected"
            );
            assert!(ingest_res.partial_warnings.is_empty());
            let (jobs, job_id, _, outcome) = run_one_import(&l1, cid, path);
            assert!(matches!(outcome, ImportIngestOutcome::Completed));
            jobs.finish(&job_id).unwrap();
            assert_eq!(doc_parse_warnings(&l1, path), "[]");
            let state = jobs.state(&job_id).unwrap();
            assert!(state.partial_warnings.is_empty());
            assert_eq!(state.partial_warnings_more, 0);
        }
    }

    #[test]
    fn partial_over_complete_refuses_downgrade_but_allows_partial_or_missing_prior() {
        let l1 = mem();
        let cid = l1.create_collection("fail-closed", None, None).unwrap();
        let jobs = ImportJobStore::new(l1.conn.clone());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("guard.xlsx");
        fs::write(
            &file,
            crate::features::files::file_ingest::clean_workbook_fixture_bytes(),
        )
        .unwrap();
        let (j1, j1_id, _, out1) = run_one_import(&l1, cid, &file);
        assert!(matches!(out1, ImportIngestOutcome::Completed));
        j1.finish(&j1_id).unwrap();

        let (doc_id, prior_n_chunks, prior_complete): (i64, i64, i64) = l1
            .conn
            .lock()
            .query_row(
                "SELECT id,n_chunks,parse_complete FROM documents WHERE path=?1",
                params![file.to_string_lossy().as_ref()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            prior_complete, 1,
            "a completed import with empty warnings must stamp parse_complete=1"
        );
        let prior_chunks: Vec<(i64, String)> = {
            let conn = l1.conn.lock();
            let mut stmt = conn
                .prepare("SELECT ord,text FROM chunks WHERE document_id=?1 ORDER BY ord")
                .unwrap();
            stmt.query_map(params![doc_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert!(!prior_chunks.is_empty());

        // Partial over complete: refused, prior row and chunks kept, item skipped (not failed).
        fs::write(
            &file,
            crate::features::files::file_ingest::partial_workbook_fixture_bytes(),
        )
        .unwrap();
        let (j2, j2_id, item2, out2) = run_one_import(&l1, cid, &file);
        assert!(matches!(out2, ImportIngestOutcome::Skipped));
        j2.finish(&j2_id).unwrap();
        assert_eq!(doc_parse_warnings(&l1, &file), "[]");
        let after_chunks: Vec<(i64, String)> = {
            let conn = l1.conn.lock();
            let mut stmt = conn
                .prepare("SELECT ord,text FROM chunks WHERE document_id=?1 ORDER BY ord")
                .unwrap();
            stmt.query_map(params![doc_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(after_chunks, prior_chunks);
        assert_eq!(
            l1.conn
                .lock()
                .query_row(
                    "SELECT n_chunks FROM documents WHERE id=?1",
                    params![doc_id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
            prior_n_chunks
        );
        let (item_state, item_error, staged): (String, Option<String>, i64) = l1
            .conn
            .lock()
            .query_row(
                "SELECT state,error,(SELECT COUNT(*) FROM knowledge_import_staged_chunks WHERE item_id=?1) \
                 FROM knowledge_import_items WHERE id=?1",
                params![item2],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(item_state, "skipped");
        assert!(item_error.unwrap_or_default().contains("complete index"));
        assert_eq!(staged, 0);
        let refused_state = j2.state(&j2_id).unwrap();
        assert_eq!(refused_state.failed, 0);
        assert!(refused_state.failed_files.is_empty());
        assert!(refused_state.partial_warnings.is_empty());
        // Round-1061 review P2: the finished state itself must carry the
        // refusal — before `skipped_files` existed, this job read as a clean
        // `done` (zero failures, empty warnings) while search kept serving
        // the preserved previous index.
        assert_eq!(refused_state.skipped_files.len(), 1, "{refused_state:?}");
        assert_eq!(refused_state.skipped_files[0].item_id, item2);
        assert!(
            refused_state.skipped_files[0]
                .error
                .contains("complete index")
        );
        assert_eq!(refused_state.skipped_files_more, 0);
        // The wire keeps the camelCase field names the GUI reads.
        let wire = serde_json::to_value(&refused_state).unwrap();
        assert!(wire.get("skippedFiles").is_some());
        assert!(wire.get("skippedFilesMore").is_some());
        assert!(wire.get("skipped_files").is_none());

        // Partial over missing: allowed and recorded on documents.
        let other = dir.path().join("other-partial.xlsx");
        fs::write(
            &other,
            crate::features::files::file_ingest::partial_workbook_fixture_bytes(),
        )
        .unwrap();
        let (j3, j3_id, _, out3) = run_one_import(&l1, cid, &other);
        assert!(matches!(out3, ImportIngestOutcome::Completed));
        j3.finish(&j3_id).unwrap();
        assert_ne!(doc_parse_warnings(&l1, &other), "[]");
        assert_eq!(jobs.state(&j3_id).unwrap().partial_warnings.len(), 1);
        let partial_complete: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT parse_complete FROM documents WHERE path=?1",
                params![other.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            partial_complete, 0,
            "a partial parse must stamp parse_complete=0, not leave it unknown"
        );

        // Partial over prior partial: allowed to update.
        let (j4, j4_id, _, out4) = run_one_import(&l1, cid, &other);
        assert!(matches!(out4, ImportIngestOutcome::Completed));
        j4.finish(&j4_id).unwrap();
        assert_eq!(j4.state(&j4_id).unwrap().partial_warnings.len(), 1);
    }

    /// Round-1061 review P2 (both reviewers): a migrated legacy row whose
    /// completeness is UNKNOWN must not trigger the partial-refresh refusal.
    /// Older versions could persist partially indexed documents as `parsed`
    /// without retaining warnings, and the v6 migration stamped the `'[]'`
    /// default onto every pre-existing row — so "parsed with empty warnings"
    /// used to masquerade as a complete index and the refresh that would fix
    /// it was refused as a downgrade. With the v7 marker the guard only
    /// refuses on `parse_complete = 1`; NULL lets the refresh proceed and
    /// re-establish the row's true (partial) state.
    #[test]
    fn partial_refresh_proceeds_on_a_legacy_row_of_unknown_completeness() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("knowledge-legacy.db");
        {
            // Pre-v6 store shape: documents WITHOUT parse_warnings and
            // parse_complete; `Store::open` migrates in place and creates the
            // remaining tables (same fixture shape as the store.rs v5 test).
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE documents (
                    id INTEGER PRIMARY KEY,
                    collection_id INTEGER NOT NULL,
                    path TEXT NOT NULL,
                    name TEXT NOT NULL,
                    ext TEXT,
                    mtime INTEGER NOT NULL DEFAULT 0,
                    size INTEGER NOT NULL DEFAULT 0,
                    parse_status TEXT NOT NULL DEFAULT 'pending',
                    n_chunks INTEGER NOT NULL DEFAULT 0,
                    parsed_at INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(collection_id, path)
                 );
                 PRAGMA user_version=5;",
            )
            .unwrap();
        }
        let store = Store::open(&db).unwrap();
        let l1 = L1Store::new(store.conn_arc());
        let cid = l1.create_collection("legacy-partial", None, None).unwrap();
        let file = dir.path().join("legacy.xlsx");
        fs::write(
            &file,
            crate::features::files::file_ingest::partial_workbook_fixture_bytes(),
        )
        .unwrap();
        // The legacy hazard, spelled out the way an old version could have
        // persisted it: `parsed` + chunks, no warnings retained, and (after
        // the migration) a NULL completeness marker.
        l1.conn.lock().execute(
            "INSERT INTO documents(collection_id,path,name,ext,size,mtime,parse_status,n_chunks,parsed_at) \
             VALUES(?1,?2,'legacy.xlsx','xlsx',10,0,'parsed',2,123)",
            params![cid, file.to_string_lossy().as_ref()],
        )
        .unwrap();
        let doc_id: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT id FROM documents WHERE collection_id=?1 AND path=?2",
                params![cid, file.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .unwrap();
        {
            let conn = l1.conn.lock();
            conn.execute(
                "INSERT INTO chunks(document_id,collection_id,ord,text,n_tokens) \
                 VALUES(?1,?2,0,'旧的完整内容',5)",
                params![doc_id, cid],
            )
            .unwrap();
        }
        let complete_before: Option<i64> = l1
            .conn
            .lock()
            .query_row(
                "SELECT parse_complete FROM documents WHERE id=?1",
                params![doc_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            complete_before, None,
            "the migrated legacy row must read completeness-unknown"
        );

        let (jobs, job_id, _, outcome) = run_one_import(&l1, cid, &file);
        assert!(
            matches!(outcome, ImportIngestOutcome::Completed),
            "a partial refresh must proceed on an unknown-completeness row, not be refused"
        );
        jobs.finish(&job_id).unwrap();
        assert_ne!(doc_parse_warnings(&l1, &file), "[]");
        let complete_after: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT parse_complete FROM documents WHERE id=?1",
                params![doc_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            complete_after, 0,
            "the refresh must re-establish the marker as partial"
        );
        let old_text_gone: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM chunks WHERE document_id=?1 AND text='旧的完整内容'",
                params![doc_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            old_text_gone, 0,
            "the refresh must actually replace the legacy index"
        );
    }

    /// Round-1061 review P2: member partial-extraction warnings must survive
    /// archive ingestion. An archive holding a workbook with a readable sheet
    /// and a skipped sheet must be stored as a partial document (warnings
    /// carried with the member prefix, parse_complete=0), and its reimport
    /// over a known-complete index must be REFUSED with the previous chunks
    /// preserved — before the aggregation the archive read as complete and
    /// the incomplete body silently replaced a complete index. Requires 7z
    /// for the real extraction path (same gate as the file_ingest zip e2e).
    #[test]
    #[ignore = "requires 7z (p7zip-full)"]
    fn archive_member_partial_warnings_flow_into_import_and_guard() {
        let dir = tempfile::tempdir().unwrap();
        let make_zip = |zip_path: &Path, inner_name: &str, bytes: &[u8]| {
            let staging = dir.path().join(format!("staging-{}", now()));
            fs::create_dir_all(&staging).unwrap();
            fs::write(staging.join(inner_name), bytes).unwrap();
            let out = std::process::Command::new("7z")
                .current_dir(&staging)
                .arg("a")
                .arg("-tzip")
                .arg(zip_path)
                .arg(inner_name)
                .output()
                .expect("run 7z");
            let _ = fs::remove_dir_all(&staging);
            assert!(
                out.status.success(),
                "7z a failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let chunks_of = |l1: &L1Store, doc: i64| -> Vec<(i64, String)> {
            let conn = l1.conn.lock();
            let mut stmt = conn
                .prepare("SELECT ord,text FROM chunks WHERE document_id=?1 ORDER BY ord")
                .unwrap();
            stmt.query_map(params![doc], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };

        let l1 = mem();
        let cid = l1.create_collection("archive-partial", None, None).unwrap();
        let clean_bytes = crate::features::files::file_ingest::clean_workbook_fixture_bytes();
        let partial_bytes = crate::features::files::file_ingest::partial_workbook_fixture_bytes();

        // First import of the clean archive at this path: a complete index.
        let zip = dir.path().join("bundle.zip");
        make_zip(&zip, "Report.xlsx", &clean_bytes);
        let (j1, j1_id, _, out1) = run_one_import(&l1, cid, &zip);
        assert!(matches!(out1, ImportIngestOutcome::Completed));
        j1.finish(&j1_id).unwrap();
        let (doc_id, prior_complete, prior_warnings): (i64, i64, String) = l1
            .conn
            .lock()
            .query_row(
                "SELECT id,parse_complete,parse_warnings FROM documents WHERE path=?1",
                params![zip.to_string_lossy().as_ref()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            prior_complete, 1,
            "an archive with no member warnings must be recorded complete"
        );
        assert_eq!(prior_warnings, "[]", "{prior_warnings}");
        let prior_chunks = chunks_of(&l1, doc_id);
        assert!(!prior_chunks.is_empty());

        // Reimport the SAME path whose archive now holds the mixed workbook:
        // the aggregated member warning must trip the downgrade guard instead
        // of letting the incomplete archive replace the complete index.
        make_zip(&zip, "Report.xlsx", &partial_bytes);
        let (j2, j2_id, item2, out2) = run_one_import(&l1, cid, &zip);
        assert!(
            matches!(out2, ImportIngestOutcome::Skipped),
            "the incomplete archive must not replace a known-complete index"
        );
        j2.finish(&j2_id).unwrap();
        assert_eq!(chunks_of(&l1, doc_id), prior_chunks, "prior chunks kept");
        assert_eq!(doc_parse_warnings(&l1, &zip), "[]");
        let (item_state, item_error): (String, Option<String>) = l1
            .conn
            .lock()
            .query_row(
                "SELECT state,error FROM knowledge_import_items WHERE id=?1",
                params![item2],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(item_state, "skipped");
        assert!(item_error.unwrap_or_default().contains("complete index"));
        let refused = j2.state(&j2_id).unwrap();
        assert_eq!(refused.skipped_files.len(), 1, "{refused:?}");
        assert_eq!(refused.skipped_files[0].item_id, item2);

        // Fresh path: the FIRST import of a partial archive records the
        // member warning (member-prefixed) and stamps completeness 0, with
        // the readable member's chunks preserved as the body.
        let partial_zip = dir.path().join("partial.zip");
        make_zip(&partial_zip, "Report.xlsx", &partial_bytes);
        let (j3, j3_id, _, out3) = run_one_import(&l1, cid, &partial_zip);
        assert!(matches!(out3, ImportIngestOutcome::Completed));
        j3.finish(&j3_id).unwrap();
        let warnings = doc_parse_warnings(&l1, &partial_zip);
        assert!(warnings.contains("Report.xlsx:"), "{warnings}");
        assert!(warnings.contains("Worksheet Map skipped"), "{warnings}");
        let first_complete: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT parse_complete FROM documents WHERE path=?1",
                params![partial_zip.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            first_complete, 0,
            "a partial archive must stamp parse_complete=0"
        );
        let partial_doc: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT id FROM documents WHERE path=?1",
                params![partial_zip.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!chunks_of(&l1, partial_doc).is_empty());
    }

    /// Round-1061 review P2 (second case): a FAILED member extraction must
    /// classify the archive partial at the archive level. A body-less member
    /// (here a corrupt PDF whose extraction errors out — the same shape as a
    /// scanned PDF whose OCR yields no text) contributes no member
    /// `partial_warnings`, so before the archive-level classification the
    /// outer result read as complete (parse_complete=1) and a same-path
    /// reimport replaced a known-complete index with the member's text gone.
    /// Requires 7z for the real extraction path (same gate as the sibling
    /// zip e2e above).
    #[test]
    #[ignore = "requires 7z (p7zip-full)"]
    fn archive_failed_member_classifies_partial_and_preserves_prior_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let make_zip = |zip_path: &Path, members: &[(&str, &[u8])]| {
            let staging = dir.path().join(format!("staging-{}", now()));
            fs::create_dir_all(&staging).unwrap();
            for (inner_name, bytes) in members {
                fs::write(staging.join(inner_name), bytes).unwrap();
            }
            let mut command = std::process::Command::new("7z");
            command
                .current_dir(&staging)
                .arg("a")
                .arg("-tzip")
                .arg(zip_path);
            for (inner_name, _) in members {
                command.arg(inner_name);
            }
            let out = command.output().expect("run 7z");
            let _ = fs::remove_dir_all(&staging);
            assert!(
                out.status.success(),
                "7z a failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let chunks_of = |l1: &L1Store, doc: i64| -> Vec<(i64, String)> {
            let conn = l1.conn.lock();
            let mut stmt = conn
                .prepare("SELECT ord,text FROM chunks WHERE document_id=?1 ORDER BY ord")
                .unwrap();
            stmt.query_map(params![doc], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };

        let l1 = mem();
        let cid = l1
            .create_collection("archive-failed-member", None, None)
            .unwrap();
        let text_member: &[u8] = "压缩包内完整文本 成员齐全时索引完整".as_bytes();
        // Corrupt PDF: extraction fails on every environment shape — with
        // pdftotext it errors on the non-PDF payload; without it the
        // missing-tool placeholder fires. Both are markdown=None + warning
        // on a body-expected kind, i.e. the failed-member classification.
        let broken_pdf: &[u8] = b"this is not a pdf payload";

        // First import of the complete archive at this path.
        let zip = dir.path().join("bundle.zip");
        make_zip(&zip, &[("notes.txt", text_member)]);
        let (j1, j1_id, _, out1) = run_one_import(&l1, cid, &zip);
        assert!(matches!(out1, ImportIngestOutcome::Completed));
        j1.finish(&j1_id).unwrap();
        let (doc_id, prior_complete, prior_warnings): (i64, i64, String) = l1
            .conn
            .lock()
            .query_row(
                "SELECT id,parse_complete,parse_warnings FROM documents WHERE path=?1",
                params![zip.to_string_lossy().as_ref()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            prior_complete, 1,
            "an archive whose members all extract must be recorded complete"
        );
        assert_eq!(prior_warnings, "[]", "{prior_warnings}");
        let prior_chunks = chunks_of(&l1, doc_id);
        assert!(!prior_chunks.is_empty());
        assert!(
            prior_chunks
                .iter()
                .any(|(_, text)| text.contains("成员齐全时索引完整")),
            "the complete index must contain the text member: {prior_chunks:?}"
        );

        // Same-path reimport whose archive now holds a FAILED member: the
        // archive-level partial classification must trip the downgrade
        // guard — the previous complete index and its chunks stay intact.
        make_zip(
            &zip,
            &[("notes.txt", text_member), ("broken.pdf", broken_pdf)],
        );
        let (j2, j2_id, item2, out2) = run_one_import(&l1, cid, &zip);
        assert!(
            matches!(out2, ImportIngestOutcome::Skipped),
            "an archive with a failed member must not replace a known-complete index"
        );
        j2.finish(&j2_id).unwrap();
        assert_eq!(chunks_of(&l1, doc_id), prior_chunks, "prior chunks kept");
        assert_eq!(doc_parse_warnings(&l1, &zip), "[]");
        let (item_state, item_error): (String, Option<String>) = l1
            .conn
            .lock()
            .query_row(
                "SELECT state,error FROM knowledge_import_items WHERE id=?1",
                params![item2],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(item_state, "skipped");
        assert!(
            item_error.unwrap_or_default().contains("complete index"),
            "the refusal reason must name the partial-over-complete guard"
        );

        // Fresh path: the FIRST import of a failed-member archive records the
        // member-prefixed failure, stamps completeness 0, and keeps the
        // readable member's chunks as the body.
        let failed_zip = dir.path().join("failed-member.zip");
        make_zip(
            &failed_zip,
            &[("notes.txt", text_member), ("broken.pdf", broken_pdf)],
        );
        let (j3, j3_id, _, out3) = run_one_import(&l1, cid, &failed_zip);
        assert!(matches!(out3, ImportIngestOutcome::Completed));
        j3.finish(&j3_id).unwrap();
        let warnings = doc_parse_warnings(&l1, &failed_zip);
        assert!(warnings.contains("broken.pdf:"), "{warnings}");
        assert!(warnings.contains("member extraction failed"), "{warnings}");
        let first_complete: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT parse_complete FROM documents WHERE path=?1",
                params![failed_zip.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            first_complete, 0,
            "an archive with a failed member must stamp parse_complete=0"
        );
        let failed_doc: i64 = l1
            .conn
            .lock()
            .query_row(
                "SELECT id FROM documents WHERE path=?1",
                params![failed_zip.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .unwrap();
        let failed_chunks = chunks_of(&l1, failed_doc);
        assert!(
            failed_chunks
                .iter()
                .any(|(_, text)| text.contains("成员齐全时索引完整")),
            "the readable member's content must remain indexed: {failed_chunks:?}"
        );
    }
}
