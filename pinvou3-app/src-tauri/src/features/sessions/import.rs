// architecture-guard: allow-target-cfg -- the only #[cfg(target_os)] uses below gate POSIX-only test fixtures (unix symlinks and ':' filenames cannot be created on Windows); no production platform selection lives in this file.
//! 会话归档导入：把 `export_session` 产出的 tar.xz（或裸 session .json）
//! 重新装回会话存储，闭合导出/导入循环。
//!
//! 边界：
//! - 已存在的 session id 一律跳过，不做 id 重写——会话 id 被 artifacts
//!   目录、血缘（parent_session_id）、审计多处引用，改写会撕断一致性。
//! - manifest.json / container.json 仅作来源描述，不参与导入；未知成员
//!   静默忽略（向前兼容未来归档格式加成员）。
//! - artifact 成员路径在解析期整体校验（绝对路径 / `..` / 空分量 / 含 `:`
//!   分量 / 非常规文件），任一非法即拒绝整个归档，fail-closed；并施加单
//!   成员与总量字节上限。`:` 拒绝覆盖 Windows 盘符分量（`C:` 会被
//!   `PathBuf::push` 当 prefix 清空已拼路径，逃出 artifacts 目录落到该盘
//!   CWD）与 NTFS ADS 流名。
//! - artifacts 目录先建后用底座 [`deepseek_tui::session_export::
//!   session_artifacts_dir`] 校验：该 helper 是读侧语义（目录不存在返回
//!   `Ok(None)`），写侧必须先落目录再校验「无符号链接 + 规范化仍位于
//!   store 内」，否则新 id 的 artifacts 永远写不进去（review finding）。
//! - 记录 schema 以底座新建记录自带的 schema_version 为上限（运行时从
//!   [`deepseek_tui::session_manager::create_saved_session`] 探针读取，不
//!   本地镜像常量以免底座升版后漂移）：超限记录能导入却永远打不开，还会
//!   占住 id。
//! - `aux-` / `sched-` 记录拒绝导入：aux 是受限只读旁路、scheduled 运行
//!   记录依赖本机侧车（profile/最近运行），跨机导入没有意义。sched 用
//!   别名击穿安全的 [`super::validators::is_sched_session_id`]（大小写
//!   不敏感；round-36 minor 2 的同一口径——`SCHED-x` 落盘后会被大小写
//!   不敏感的调度门归为定时会话，从列表隐身又拒绝删除）。

// Hook-only imports (REPROBE_STAT_FAULTS below is `#[cfg(test)]`): keep the
// plain lib build free of unused imports.
#[cfg(test)]
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
#[cfg(test)]
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use chrono::Utc;
#[cfg(test)]
use parking_lot::Mutex;
use serde::Serialize;

use deepseek_tui::session_manager::SavedSession;

use super::SessionStore;

/// 单个归档成员的解压字节上限（512 MiB）：一个会话的 artifacts 集合在
/// 正常产品流程下远小于此；超限即视为异常输入，拒绝而不是静默截断。
const MAX_MEMBER_BYTES: u64 = 512 * 1024 * 1024;
/// 整个归档的解压总字节上限（2 GiB），防解压炸弹。
const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// xz 流解码字典上限（256 MiB）：`XzDecoder::new` 默认无上限（u64::MAX），
/// 字典按流头声明在首个块解码前整块分配，先于任何成员上限生效。
const MAX_XZ_DICTIONARY_BYTES: u64 = 256 * 1024 * 1024;
/// 解压流字节预算 = 总量上限 + 64 MiB 头/扩展/填充余量：tar-rs 在迭代器
/// 内部就把 'L'/'K'/'x' pax/GNU 扩展块经 `read_all` 读进内存（发生在任何
/// 成员上限生效之前），几百 KB 的构造归档借一条长名记录即可迫使多 GiB
/// 的 Vec 分配——与 xz 字典同一类「分配先于上限」。64 MiB 约容纳 6.4 万
/// 条扩展记录，只对恶意输入可见（合法归档的头开销在 KB 量级）。
const MAX_TAR_OVERHEAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: u64 = MAX_TOTAL_BYTES + MAX_TAR_OVERHEAD_BYTES;
/// 单个归档的成员数上限：总量账本按声明大小记账，海量零字节成员贡献
/// 0 却制造海量头解析与堆对象——几 MB 的归档即可让导入线程长时间满载。
/// 1 万成员（均值 200 KiB/成员）远超正常会话的 artifacts 规模。
const MAX_MEMBER_COUNT: usize = 10_000;
/// 成员缓冲预置容量上限：预置按头声明大小（钳到单成员上限），但头字段可
/// 被构造归档任意虚报——三条 ~513 MiB 的声明（总量仍在 2 GiB 账本内）会在
/// 读取任何字节之前逼出 ~1.5 GiB 的 Vec 预留。压到 8 MiB 后虚报的放大被
/// 钳死；真实大成员靠 `read_to_end` 的倍增增长（瞬时峰值 ~2×实际字节），
/// 仍在同一张账本之内。
const MAX_MEMBER_PRESIZE_BYTES: u64 = 8 * 1024 * 1024;
// 底座保留的 sessions 根文件名（`session_boot_owners.json` 注册表）：
// 拒绝语义（含大小写不敏感的别名口径，见
// `super::validators::RESERVED_SESSION_ID_STEMS` 与 `validate_session_id`）
// 统一由 validators 执行，本模块不再持有独立字面量以免两处漂移。

/// 解压流字节预算 reader：统计从解码器拉出的每个字节（tar 头、pax/GNU
/// 扩展块与填充都算），超预算即以 IO 错误终止，tar-rs 将其作为归档错误
/// 抛出、导入 fail-closed。
struct BudgetedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for BudgetedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "archive exceeds the decompressed-byte budget",
            ));
        }
        let n = self.inner.read(buf)?;
        if n as u64 > self.remaining {
            // 本次读取最多超出一个缓冲区；tar-rs 会因该错误中止解析，
            // 已流入的最后一个块不构成逃逸面。
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "archive exceeds the decompressed-byte budget",
            ));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionImportFailure {
    pub session_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SessionImportSummary {
    pub imported: Vec<String>,
    pub skipped_existing: Vec<String>,
    pub failed: Vec<SessionImportFailure>,
    /// 记录已落盘但 artifacts 落盘失败（磁盘满/路径异常等）：GUI 据此在
    /// toast 上区分「完整导入」与「缺 artifacts 的部分导入」。此前该失败
    /// 只写 stderr（打包产物里不可见），且重导入命中 skip-existing 后
    /// 缺失的 artifacts 不删会话就无法补齐。
    #[serde(default)]
    pub artifacts_failed: Vec<SessionImportFailure>,
}

#[derive(Debug)]
enum ImportOutcome {
    /// 记录落盘；`Err` 携带 artifacts 落盘失败的原因（记录导入成功但
    /// artifacts 缺失的部分导入，见 `SessionImportSummary::artifacts_failed`）。
    Imported(String, Option<anyhow::Error>),
    SkippedExisting(String),
    Failed(SessionImportFailure),
}

impl SessionStore {
    /// 从归档文件导入会话。`.json` 后缀按单条 session 记录读取，其余按
    /// `export_session` 的 tar.xz 归档读取。
    pub(crate) fn import_archive(&self, path: &Path) -> Result<SessionImportSummary> {
        // Import lane (review r10 P2): hold it across the whole import so two
        // concurrent imports never interleave probe → stage → commit. The r9
        // window-2 convergence argument ("the loser's staged bytes are
        // identical to the winner's, same-name atomic overwrite converges")
        // only holds when both imports come from the SAME archive; two
        // different archives carrying the same session id would both pass the
        // window-1 probe, stage disjoint bytes over the same artifact paths,
        // and the first record to persist would end up pointing at the second
        // archive's bytes (the later commit only re-checks presence, not
        // content ownership). Imports are rare user actions; serializing the
        // whole call is the honest cheap shape, and the lane is deliberately
        // NOT `scheduled_mutation` so ordinary session persists never wait on
        // a large archive's staging.
        let _import_lane = self.session_import_lane.lock();
        // Test-only barrier (review round-10 follow-up): the pin's fixed
        // sleep cannot prove the loser thread reached the lane — under CI
        // scheduling delay the loser could first run after the winner's
        // record commit and pass through a normal re-probe, so the pin would
        // pass even without this lane. When armed and targeting this archive
        // path, park after taking the lane and flip the boundary flag so the
        // test lands the winner deterministically first. Compiled out of
        // production.
        #[cfg(test)]
        {
            let gate_targets_this_call = crate::features::sessions::IMPORT_LANE_GATE_TARGET_FOR_TEST
                .lock()
                .expect("import lane gate target mutex")
                .as_deref() == Some(path);
            if gate_targets_this_call
                && crate::features::sessions::IMPORT_LANE_GATE_ARMED_FOR_TEST
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                crate::features::sessions::IMPORT_LANE_AT_LANE_FOR_TEST
                    .store(true, std::sync::atomic::Ordering::Release);
                while crate::features::sessions::IMPORT_LANE_GATE_ARMED_FOR_TEST
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    std::thread::yield_now();
                }
            }
        }
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            let mut summary = SessionImportSummary::default();
            // 上限在分配之前生效：take 限制读入字节，稀疏文件（truncate 出
            // 的巨文件）不会先整读进内存再被拒。容量按文件声明的长度预置
            // （钳到上限+1），避免 read_to_end 倍增扩容把峰值推到 ~1.5×。
            let file = std::fs::File::open(path).context("read session record")?;
            let declared = file.metadata().map(|meta| meta.len()).unwrap_or(0);
            // 预置与归档分支同一口径钳到预置上限（r7 minor）：稀疏文件可虚报
            // 逻辑长度，钳死「读取任何字节前」的预留放大。
            let mut bytes = Vec::with_capacity(
                declared
                    .min(MAX_MEMBER_BYTES + 1)
                    .min(MAX_MEMBER_PRESIZE_BYTES) as usize,
            );
            file.take(MAX_MEMBER_BYTES + 1)
                .read_to_end(&mut bytes)
                .with_context(|| format!("read {}", path.display()))?;
            if bytes.len() as u64 > MAX_MEMBER_BYTES {
                bail!("session record exceeds the {MAX_MEMBER_BYTES}-byte import cap");
            }
            let session: SavedSession = serde_json::from_slice(&bytes)
                .context("parse session record (expected a SavedSession JSON)")?;
            import_one_session(self, session, Vec::new(), &mut summary);
            return Ok(summary);
        }

        self.import_archive_stream_file(path, MAX_DECOMPRESSED_BYTES, MAX_MEMBER_COUNT)
    }

    /// tar.xz 归档流解析（生产路径 [`Self::import_archive`] 传模块常量；
    /// budget/count 参数化，测试以小预算钉住解压流记账——预算 reader 在
    /// 本函数内构造，拆掉它的回归在本测试下 RED，而不是只在机制单测下
    /// 存活）。
    fn import_archive_stream_file(
        &self,
        path: &Path,
        decompressed_budget: u64,
        member_count_cap: usize,
    ) -> Result<SessionImportSummary> {
        let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
        // 解码字典按流头声明在首个块解码前整块分配，`XzDecoder::new` 的默认
        // 上限是 u64::MAX（= 无上限）：一个 ~100 字节的构造 .xz 即可迫使
        // liblzma 预留最高 ~4 GiB 的 LZMA2 字典——发生在任何 tar 成员上限
        // 生效之前。256 MiB 上限对合法归档无感（exporter level-6 字典仅
        // 8 MiB），却把恶意输入的内存放大钳到与 tar 总量上限同一量级。
        // 解压流字节预算（[`BudgetedReader`]）同窗生效：tar-rs 在迭代器内
        // 部就把 pax/GNU 扩展块经 `read_all` 读进内存，任何成员上限都管
        // 不到这些字节，预算对从解码器拉出的每个字节记账。
        // 拼接多流 .xz 的说明（review r2 遗留项，判定不改）：加 CONCATENATED
        // 会让 liblzma 继续解码尾随流，但拼接两条**完整** tar 流时 tar 层在
        // 第一条流的归档结束标记（1024 零字节）就终止迭代，尾随流的成员
        // 在任何 flags 下都不可达——该 flag 对本导入器无可观察行为差，不引
        // 入无测试覆盖的解码路径。flags 保持 0。
        let stream = liblzma::stream::Stream::new_stream_decoder(MAX_XZ_DICTIONARY_BYTES, 0)
            .context("initialize xz decoder")?;
        let decoder = liblzma::read::XzDecoder::new_stream(file, stream);
        let mut archive = tar::Archive::new(BudgetedReader {
            inner: decoder,
            remaining: decompressed_budget,
        });

        let mut record: Option<SavedSession> = None;
        let mut artifacts: Vec<(String, Vec<u8>)> = Vec::new();
        let mut seen_artifact_folded: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut total_bytes: u64 = 0;
        let mut member_count: usize = 0;
        // 先于成员循环构造（r8）：早期 skip 探测命中时在循环内直接收工返回。
        let mut summary = SessionImportSummary::default();
        for entry in archive
            .entries()
            .context("read archive members (is this a tar.xz session archive?)")?
        {
            let entry = entry.context("read archive entry")?;
            member_count += 1;
            if member_count > member_count_cap {
                bail!("archive exceeds the {member_count_cap}-member import cap");
            }
            if !entry.header().entry_type().is_file() {
                // 目录/链接/设备成员一律拒绝：链接成员无法按内容校验，
                // 是经典的归档投毒面。
                bail!("archive contains a non-regular member; refusing to import");
            }
            // 非 UTF-8 成员名拒绝（而非 lossy 改名）：`to_string_lossy` 会把
            // 不同的非法字节名折叠成同一 U+FFFD 目标，第二个成员同名原子
            // 覆盖第一个（成员无声丢失）；导出预扫描的恒等性检查也追不到
            // 这种改名。解析期拒绝维持整档 fail-closed。
            let entry_path = entry.path()?;
            let Some(raw_name) = entry_path.to_str() else {
                bail!("archive member name is not valid UTF-8; refusing to import");
            };
            let member_name = raw_name.replace('\\', "/");
            let size = entry.size();
            total_bytes = total_bytes.saturating_add(size);
            if total_bytes > MAX_TOTAL_BYTES {
                bail!("archive exceeds the {MAX_TOTAL_BYTES}-byte total import cap");
            }
            // 容量按成员声明大小预置（钳到上限+1，再钳到预置上限），理由同
            // 上：避免倍增扩容的瞬时峰值超出 cap 本身 ~50%；预置上限防虚报
            // 头声明在读取任何字节前逼出大额预留（见 [`MAX_MEMBER_PRESIZE_BYTES`]）。
            let mut bytes = Vec::with_capacity(
                size.min(MAX_MEMBER_BYTES + 1).min(MAX_MEMBER_PRESIZE_BYTES) as usize,
            );
            entry
                .take(MAX_MEMBER_BYTES + 1)
                .read_to_end(&mut bytes)
                .with_context(|| format!("read member {}", display_member_name(&member_name)))?;
            if bytes.len() as u64 > MAX_MEMBER_BYTES {
                bail!(
                    "member {} exceeds the {MAX_MEMBER_BYTES}-byte import cap",
                    display_member_name(&member_name)
                );
            }
            match member_name.as_str() {
                "session.json" => {
                    // 格式 v1 恰有一个 session.json；第二个成员说明归档被
                    // 拼接/篡改，静默 last-wins 会让 manifest 声明的会话
                    // 无声丢失——fail-closed 拒绝。
                    if record.is_some() {
                        bail!("archive contains multiple session.json members; refusing to import");
                    }
                    let session: SavedSession = serde_json::from_slice(&bytes)
                        .context("parse session.json (expected a SavedSession JSON)")?;
                    // 早期 skip 探测（r8 minor）：exporter 把 session.json 放在
                    // 首个成员，id 已存在时（re-import 的常态）到此即可收工——
                    // 剩余成员的解压与 RAM 缓冲全部省去，不必等整个 2 GiB 上限
                    // 的归档读完才报 skipped_existing。仅在尚未缓冲任何 artifacts
                    // 时生效（敌意成员顺序则与现状一致，落到 store 层同一探测）；
                    // 探测前置条件与 import_one_session_inner 完全同序（id 合法、
                    // 非 aux/sched、非 code、schema 未超限），保证同一归档在两条
                    // 路径下分类一致；探测只认「确认存在」（三态里的 Ok(_)），
                    // NotFound/ stat 故障不在此早退，交 store 层按既有口径处理
                    // （Unknown 在持锁窗口内如实报错）。
                    if artifacts.is_empty() {
                        let early_id = &session.metadata.id;
                        if super::validators::validate_session_id(early_id).is_ok()
                            && !super::validators::is_aux_session_id(early_id)
                            && !super::validators::is_sched_session_id(early_id)
                            && !self.is_code_session(early_id)
                            && session.schema_version <= session_schema_version_ceiling()
                            && std::fs::metadata(
                                self.sessions_dir().join(format!("{early_id}.json")),
                            )
                            .is_ok()
                        {
                            summary.skipped_existing.push(early_id.clone());
                            return Ok(summary);
                        }
                    }
                    record = Some(session);
                }
                "manifest.json" | "container.json" => {}
                other => {
                    // artifacts 目录名折叠拼写必须精确：大小写不敏感文件系统
                    // （APFS/NTFS）上 `Artifacts/x` 与 `artifacts/x` 落在同一
                    // 目录，静默走未知成员忽略会让用户以为已归档的文件无声
                    // 消失——fail-closed 拒绝并指名成员。比较走与成员去重
                    // 同一张 `volume_fold_spelling`（r8）：NTFS $UpCase 还折叠
                    // ı→I、ſ→s，纯 ASCII 比较放得过 `artıfactſ/x`（NTFS 上与
                    // artifacts/x 同目录），让它掉进未知成员忽略被无声丢弃。
                    // 折叠相等但拼写不同的成员一律拒绝（跨机方向的过拒与
                    // `:` 分量拒绝同一 fail-closed 口径）。
                    let first_component = other.split('/').next().unwrap_or("");
                    if member_folded_spelling(first_component)
                        == member_folded_spelling("artifacts")
                        && first_component != "artifacts"
                    {
                        bail!(
                            "archive member {} spells the artifacts directory with a different case or folded spelling; refusing to import",
                            display_member_name(&member_name)
                        );
                    }
                    if let Some(relative) = other.strip_prefix("artifacts/") {
                        // 解析期校验、任一非法即拒绝整个归档：把坏成员留到
                        // 落盘期只会降级成「记录导入成功但 artifacts 静默
                        // 缺失」的 fail-open（review finding）。
                        validated_artifact_target(Path::new(""), relative).with_context(|| {
                            format!(
                                "archive member {} is not importable",
                                display_member_name(&member_name)
                            )
                        })?;
                        // 成员冲突 fail-closed（与 session.json 重复成员同一
                        // 口径）：重名成员经原子覆盖静默 last-wins；大小写/
                        // 折叠变体对（Notes/a.txt + notes/a.txt，含 ſ/K/ı 与
                        // 非 ASCII 大小写）在大小写不敏感文件系统（APFS/NTFS，
                        // 折叠语义见 `volume_fold_spelling`）上静默合并成一条
                        // ——两者都是无声丢失，拒绝并指名成员。折叠名进
                        // HashSet：O(1) 查重（r7 minor：每成员线性扫描 +
                        // 比较内分配在 1 万成员上限上是 ~5×10⁷ 次分配）。
                        let candidate_folded = member_folded_spelling(relative);
                        if !seen_artifact_folded.insert(candidate_folded) {
                            bail!(
                                "archive contains duplicate or case-variant artifact members (conflicts with {}); refusing to import",
                                display_member_name(&member_name)
                            );
                        }
                        artifacts.push((relative.to_string(), bytes));
                    }
                    // 其余未知成员忽略（向前兼容）。
                }
            }
        }

        let Some(session) = record else {
            bail!("archive has no session.json member");
        };
        import_one_session(self, session, artifacts, &mut summary);
        Ok(summary)
    }
}

fn import_one_session(
    store: &SessionStore,
    session: SavedSession,
    artifacts: Vec<(String, Vec<u8>)>,
    summary: &mut SessionImportSummary,
) {
    match import_one_session_inner(store, session, artifacts) {
        ImportOutcome::Imported(id, artifacts_error) => {
            if let Some(error) = artifacts_error {
                summary.artifacts_failed.push(SessionImportFailure {
                    session_id: id.clone(),
                    // Boundary fold, same discipline as the two fail
                    // closures: artifact error chains embed canonicalized
                    // storage paths, and every outbound reason must leave
                    // with the storage prefix folded.
                    reason: crate::platform::paths::redact_storage_prefix(&format!("{error:#}")),
                });
            }
            summary.imported.push(id);
        }
        ImportOutcome::SkippedExisting(id) => summary.skipped_existing.push(id),
        ImportOutcome::Failed(failure) => summary.failed.push(failure),
    }
}

fn import_one_session_inner(
    store: &SessionStore,
    mut session: SavedSession,
    artifacts: Vec<(String, Vec<u8>)>,
) -> ImportOutcome {
    let id = session.metadata.id.clone();
    // Boundary fold: every Failed reason leaving either window (staging or
    // commit) passes through redact_storage_prefix once here, so no
    // formation site can embed the raw storage prefix (with the OS user
    // name) in an outbound reason — probe/re-probe, persist (save_session
    // _atomic's "write session {path}"), verify-staged, and any future
    // arm all fold at this single point.
    let fail = |reason: String| SessionImportFailure {
        session_id: id.clone(),
        reason: crate::platform::paths::redact_storage_prefix(&reason),
    };
    if let Err(reason) = super::validators::validate_session_id(&id) {
        return ImportOutcome::Failed(fail(format!("invalid session id: {reason:#}")));
    }
    if super::validators::is_aux_session_id(&id) || super::validators::is_sched_session_id(&id) {
        return ImportOutcome::Failed(fail(
            "aux / scheduled-run session records are not importable".to_string(),
        ));
    }
    // code 会话拒绝（fork 同口径，review r2）：其项目绑定与 checkpoint 台账
    // 活在 codex_acp sidecar，归档不携带、也不该被移植。同机残留 sidecar 时
    // 该谓词可探测（按 id 命中）→ 如实拒绝；跨机导入探测不到（sidecar 不
    // 存在）→ 历史以普通会话身份恢复，这是**既定的降级口径**而非泄漏：
    // 分支绑定/台账本就不在归档里，导入不凭空造一个。
    if store.is_code_session(&id) {
        return ImportOutcome::Failed(fail(
            "code-session records are not importable (their project binding and checkpoint ledger live in a sidecar that does not travel with the archive)".to_string(),
        ));
    }
    // 与 load_session_snapshot 同一上限（见模块文档的探针推导说明）。
    let schema_ceiling = session_schema_version_ceiling();
    if session.schema_version > schema_ceiling {
        return ImportOutcome::Failed(fail(format!(
            "session record schema v{} is newer than supported v{schema_ceiling}",
            session.schema_version
        )));
    }
    // 归档携带的是源机时间戳，而保留预算清扫按 `updated_at` 排序驱逐最旧
    // 记录（persist 随每次落盘运行）：一条旧备份在接近上限的 store 里会
    // 成为它自己那次落盘清扫的驱逐对象——summary 报「已导入」而列表里
    // 没有，重导入永远循环。`updated_at` 盖为导入时刻，让新导入以「最新
    // 活动」身份参与排序（与 fork 落盘时重盖双时间戳同口径）；`created_at`
    // 保留源值作血缘/展示。
    session.metadata.updated_at = Utc::now();
    // round-7 审 P-1:导入的记录来自外部文件，metadata.message_count 可能
    // 与 messages 漂移。全仓写入路径的口径都是 count == messages.len()
    // （update_messages/引擎持久化/admitted display/fork），在此补齐让
    // `durable_message_count` 的元数据投影对导入记录同样可信。
    session.metadata.message_count = session.messages.len();

    // 探测窗（窗 1）：三态存在性探测持有 scheduled_mutation，与删除/驱逐
    // （它们持同一把锁）互斥。（r9 重构：字节落盘移出锁窗——见
    // `commit_staged_import` 处的窗口论证；探测仍持锁，与并发导入的
    // persist 互斥。）锁不可重入（parking_lot），persist 直接走
    // `persist_then_reconcile` 而非 `save`。
    let record_path = store.sessions_dir().join(format!("{id}.json"));
    // 三态存在性探测（store.rs 的 doctrine：普通 `exists()` 会把 EACCES/EIO
    // 折叠成「不存在」，随后的原子落盘会静默覆盖一条活会话的记录——与
    // skip-existing 语义直接矛盾，`durable_session_record_is_absent` 的文档
    // 原文正是以本场景论证该口径）。仅真实 NotFound 视为可导入；元数据
    // 失败如实报错让用户重试，绝不写入。
    match std::fs::metadata(&record_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            // (folded at the fail closure — no per-site wrap needed)
            return ImportOutcome::Failed(fail(format!(
                "probe existing record {}: {error}",
                record_path.display()
            )));
        }
        Ok(_) => return ImportOutcome::SkippedExisting(id),
    }

    // artifacts 先落盘、记录后落盘：save 失败时若 artifacts 已完整写入，
    // 尽力回滚 artifacts 目录，不留「记录缺失但有 artifacts 目录」的半成品；
    // artifacts 本身就写了一半再失败的，不回滚（部分目录留给下次成功导入
    // 以原子覆盖补齐，`atomic_write_private` 同名覆盖语义保证无陈旧混合）。
    // 回滚只删除本次导入创建的会话目录：目录在导入前已存在（残缺删除的
    // 「记录缺失但有 artifacts 目录」残留）时不得整目录 `remove_dir_all`——
    // 那会连带清掉归档里根本没有的残留文件；此情形留下本次写入的文件，
    // 由下次成功导入按同名原子覆盖收敛到归档内容。
    // 记录落盘后 artifacts 再失败则保持导入成功，失败进 summary 的
    // artifacts_failed（GUI 据此区分部分导入）并记 stderr；归档里的原始
    // 文件仍在，id 已被占用，重新导入会走 skip 分支。
    let session_dir = store.sessions_dir().join(&id);
    let created_session_dir = !session_dir.exists();
    let artifacts_result = import_artifacts(store, &id, &artifacts);
    // 跨机恢复的产物指针重写（review r2 finding）：ArtifactRecord.storage_path
    // 是源机绝对路径，归档只打包 sessions/<id>/artifacts 布局——跨机恢复后
    // chips 照常渲染但每次打开都响亮失败。凡原路径按
    // `…/sessions/<id>/artifacts/<rel>` 布局折叠出 <rel>、且 <rel> 恰在本次
    // 恢复的成员集内、且原路径不在本机 store 内 → 重写到本机恢复位置（与
    // 实体真实落点一致）。工作区文件产物不重写：实体没跟来，保留原指针，
    // 点击失败为响亮 NotFound 而非指向错误实体的静默错绑定。仅当 artifacts
    // 落盘成功才重写（失败时实体缺失，重写会指向空洞）。落在记录 persist
    // 之前：落盘的记录从一开始就带本机指针。
    if artifacts_result.is_ok() && !artifacts.is_empty() && !session.artifacts.is_empty() {
        let root = store.sessions_dir();
        // helper 调用在此充当存在性 + canonical 包围校验的门（实体确已落进
        // 本机 store 的 sessions/<id>/artifacts）；返回的 canonical 目录本身
        // 不再用于拼指针（拼写与本机会话 compat join 一致，见下方赋值处）。
        if let Ok(Some(_)) = deepseek_tui::session_export::session_artifacts_dir(&root, &id) {
            let member_relatives: std::collections::HashSet<&str> = artifacts
                .iter()
                .map(|(relative, _)| relative.as_str())
                .collect();
            let source_layout = format!("/sessions/{id}/artifacts/");
            for record in &mut session.artifacts {
                let original = record.storage_path.to_string_lossy().replace('\\', "/");
                let Some(pos) = original.rfind(&source_layout) else {
                    continue;
                };
                let relative = &original[pos + source_layout.len()..];
                if relative.is_empty() || !member_relatives.contains(relative) {
                    continue;
                }
                if record.storage_path.starts_with(&root) {
                    // 同机往返：指针已指向本机实落点，保持。
                    continue;
                }
                // 指针拼写与本机会话的 compat join 拼法一致（root 直拼，非
                // canonicalize 的 verbatim 形）：`dir` 是读侧 confinement 的
                // canonical 返回（Windows 上带 `\\?\` 前缀 + 8.3 展开），照抄
                // 会让恢复记录里的指针与本机原生会话拼写不一致（r7 minor）；
                // 实体落点已由 session_artifacts_dir 的 canonical 包围校验
                // 保证，relative 又经解析期校验无 `..`/绝对分量，root 直拼
                // 与 dir 指向同一物理位置。
                record.storage_path = root.join(&id).join("artifacts").join(relative);
            }
        }
    }
    commit_staged_import(
        store,
        &session,
        &artifacts,
        artifacts_result,
        created_session_dir,
    )
}

/// 提交窗（窗 2，r9 重构）：重探 → 成员在场复核 → 记录 persist，整段持有
/// scheduled_mutation。字节落盘（每成员 write+fsync+rename，上限 2 GiB /
/// 1 万成员）已移到无锁窗——原单窗实现持锁横跨全部成员写入，大归档导入
/// 期间其他会话的每条消息 persist（同一把锁）全被冻结（r9 perf minor）。
/// 锁窗收窄后仍成立的不变式与收口：
/// - 探测→persist 的原子性由「窗 1 探测 + 窗 2 重探」拼接：暂存期间另一
///   并发导入可能已把同一 id 落盘，重探三态同口径，`Ok`/故障分别返回
///   skip/失败（输家的暂存文件与赢家内容逐字节一致，同名原子覆盖收敛，
///   不回滚——目录归赢家所有）。
/// - 「记录永不先于其成员落盘」由窗 2 的在场复核维持：无锁窗内成员被
///   外部删除（持锁删除者无法到达无记录会话，手动删除可以）时如实失败
///   并按 persist 失败口径回滚，而非把指针写进空洞记录。
/// - 删除/驱逐持同一把锁且都以记录存在为前提；探测窗已证实无记录，
///   无锁暂存窗内它们到不了本会话目录——原单窗锁防的「reclaim 清扫
///   remove_dir_all 刚写入的成员」场景需要记录先行存在，与探测结论矛盾。
/// Test-only re-probe fault injection (same `#[cfg(test)]` hook idiom as
/// store.rs's `PRE_RECORD_DELETE_FAULTS`): session id → `ErrorKind` the
/// commit-window re-probe reports instead of a real `metadata` call. A real
/// fault between staging and commit cannot be timed from outside the call,
/// so tests drive the non-NotFound arm (and pin its folded reason)
/// deterministically through this seam.
#[cfg(test)]
static REPROBE_STAT_FAULTS: LazyLock<Mutex<HashMap<String, std::io::ErrorKind>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
fn take_reprobe_stat_fault(id: &str) -> Option<std::io::ErrorKind> {
    REPROBE_STAT_FAULTS.lock().remove(id)
}

/// 回滚语义与原实现逐字一致：仅当本次导入创建的会话目录且 artifacts
/// 完整写入时才整目录删除。
fn commit_staged_import(
    store: &SessionStore,
    session: &SavedSession,
    artifacts: &[(String, Vec<u8>)],
    artifacts_result: Result<()>,
    created_session_dir: bool,
) -> ImportOutcome {
    let id = session.metadata.id.clone();
    // Boundary fold, same discipline as import_one_session_inner's fail
    // closure (full rationale there): every Failed reason leaving the
    // commit window passes through redact_storage_prefix once here; the
    // structural scan test pins every formation site.
    let fail = |reason: String| SessionImportFailure {
        session_id: id.clone(),
        reason: crate::platform::paths::redact_storage_prefix(&reason),
    };
    let record_path = store.sessions_dir().join(format!("{id}.json"));
    let session_dir = store.sessions_dir().join(&id);
    let mutation = store.scheduled_mutation.lock();
    let reprobe = std::fs::metadata(&record_path);
    #[cfg(test)]
    let reprobe = match take_reprobe_stat_fault(&id) {
        Some(kind) => Err(std::io::Error::new(
            kind,
            "injected re-probe stat fault before persist",
        )),
        None => reprobe,
    };
    match reprobe {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            if artifacts_result.is_ok() && created_session_dir {
                let _ = std::fs::remove_dir_all(&session_dir);
            }
            // (folded at the fail closure — no per-site wrap needed)
            return ImportOutcome::Failed(fail(format!(
                "re-probe existing record before persist {}: {error}",
                record_path.display()
            )));
        }
        Ok(_) => return ImportOutcome::SkippedExisting(id),
    }
    // 在场复核（仅完整暂存成功的路径）：暂存与提交窗之间成员可能被外部
    // 移除；用与 import_artifacts 同一 validated 拼法逐成员探测，缺失/故障
    // 即按 persist 失败口径回滚，绝不把指针写进空洞记录。
    if artifacts_result.is_ok() && !artifacts.is_empty() {
        let verify = || -> Result<()> {
            let dir = match deepseek_tui::session_export::session_artifacts_dir(
                &store.sessions_dir(),
                &id,
            ) {
                Ok(Some(dir)) => dir,
                Ok(None) => anyhow::bail!("staged artifacts dir vanished before persist"),
                Err(error) => {
                    anyhow::bail!("staged artifacts dir cannot be verified: {error:#}")
                }
            };
            for (relative, _) in artifacts {
                let target = validated_artifact_target(&dir, relative)?;
                std::fs::metadata(&target).with_context(|| {
                    format!(
                        "staged artifact {} vanished before persist",
                        target.display()
                    )
                })?;
            }
            Ok(())
        };
        if let Err(error) = verify() {
            if created_session_dir {
                let _ = std::fs::remove_dir_all(&session_dir);
            }
            return ImportOutcome::Failed(fail(format!("verify staged artifacts: {error:#}")));
        }
    }
    if let Err(error) = store.persist_then_reconcile(&*session, "session import") {
        if artifacts_result.is_ok() && created_session_dir {
            let _ = std::fs::remove_dir_all(&session_dir);
        }
        return ImportOutcome::Failed(fail(format!("persist session record: {error:#}")));
    }
    drop(mutation);
    if let Err(error) = &artifacts_result {
        eprintln!(
            "[sessions] import {}: session record imported but artifacts failed: {error:#}",
            id
        );
    }
    ImportOutcome::Imported(id, artifacts_result.err())
}

fn import_artifacts(store: &SessionStore, id: &str, artifacts: &[(String, Vec<u8>)]) -> Result<()> {
    if artifacts.is_empty() {
        return Ok(());
    }
    let root = store.sessions_dir();
    let session_dir = root.join(id);
    let candidate_dir = session_dir.join("artifacts");
    // 先建目录：session_artifacts_dir 是读侧语义（目录不存在返回 Ok(None)），
    // 不先落目录则新 id 的 artifacts 永远写不进去。建之前先拒符号链接
    // （create_dir_all 会跟随父链，与底座 exporter 的双层链接拒绝同口径）；
    // 建完再交给 helper 做规范化收敛校验（仍位于 store 内）。
    for candidate in [&session_dir, &candidate_dir] {
        if let Ok(meta) = std::fs::symlink_metadata(candidate) {
            anyhow::ensure!(
                !meta.file_type().is_symlink(),
                "{} is a symlink; refusing to import artifacts through it",
                candidate.display()
            );
        }
    }
    std::fs::create_dir_all(&candidate_dir)
        .with_context(|| format!("create {}", candidate_dir.display()))?;
    let Some(dir) = deepseek_tui::session_export::session_artifacts_dir(&root, id)? else {
        bail!("session artifacts dir unavailable for {id}");
    };
    for (relative, bytes) in artifacts {
        let target = validated_artifact_target(&dir, relative)?;
        // 逐级父目录拒绝符号链接：与底座 exporter 的逐条目纪律同口径
        // （exporter 对 symlink 子项直接跳过）。store 内被预先植入的
        // `artifacts/<sub>` → store 外目录的链接（例如残缺删除残留）否则
        // 会被 create_dir_all 跟随，把成员写到 store 之外。
        if let Some(parent) = target.parent() {
            let mut prefix = dir.to_path_buf();
            if let Ok(rel_parent) = parent.strip_prefix(&dir) {
                for component in rel_parent.components() {
                    prefix.push(component);
                    if let Ok(meta) = std::fs::symlink_metadata(&prefix) {
                        anyhow::ensure!(
                            !meta.file_type().is_symlink(),
                            "{} is a symlink; refusing to import artifacts through it",
                            prefix.display()
                        );
                    }
                }
            }
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
            // Reparse-point 收口（r8，与根目录的 canonicalize 包围校验同一
            // 教条）：上面的 symlink_metadata 在部分工具链上看不到 Windows
            // junction/reparse 目录（CodeWhale exporter 对根的注释原文）——
            // create_dir_all 会跟随它把父级解析到 store 之外。落盘前把父级
            // 经 canonicalize 重读，要求仍落在 canonical artifacts 目录之内，
            // 否则拒绝（fail-closed，与逐级链接拒绝同一失败面）。canonicalize
            // 本身的故障同样拒绝（r9 minor：`if let Ok` 折叠成跳过是
            // fail-open——竞态删除/异常 reparse 错误下包围校验会无声失效）。
            ensure_parent_resolves_inside_artifacts_dir(parent, &dir)?;
        }
        crate::platform::filesystem::atomic_write_private(&target, bytes)
            .with_context(|| format!("write artifact {}", target.display()))?;
    }
    Ok(())
}

/// Reparse-point 收口的单一入口（[`import_artifacts`] 每级父目录调用）：
/// 父目录经 canonicalize 重读后必须仍落在 canonical artifacts 目录之内。
/// canonicalize 故障即拒绝——刚 `create_dir_all` 成功的目录无法解析是
/// 异常态（竞态删除、异常 reparse 错误），跳过校验继续落盘正是
/// fail-open（r9 minor）；与逐级 symlink 拒绝同一失败面。
fn ensure_parent_resolves_inside_artifacts_dir(parent: &Path, dir: &Path) -> Result<()> {
    let parent_resolved = parent
        .canonicalize()
        .with_context(|| format!("resolve {}", parent.display()))?;
    let dir_resolved = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    anyhow::ensure!(
        parent_resolved.starts_with(&dir_resolved),
        "{} resolves outside the session artifacts dir; refusing to import artifacts through it",
        parent.display()
    );
    Ok(())
}

/// 导出前置校验（闭合导出→导入循环）：逐个 artifacts 文件按导入方的成员
/// 规则（[`validated_artifact_target`]）、恒等性（归一化后不得改变相对
/// 布局，即 POSIX 上文件名里的 `\` 会被导入方当分隔符改名）与同一张上限
/// 账本（单成员 [`MAX_MEMBER_BYTES`] / 总量 [`MAX_TOTAL_BYTES`] / 成员数
/// [`MAX_MEMBER_COUNT`]，会话记录本体计入同一张字节账本——导入侧把
/// session.json 也计入总量并受单成员上限）验证可往返。任一文件不满足即
/// 让导出失败并指名文件，用户改名/删减后重试——归档从此不会产出「导出
/// 成功、导入必拒」的产物（导入侧保持 fail-closed 不变）。遍历口径与
/// 底座 exporter 一致：跳过符号链接（exporter 也不打包）、仅收常规文件、
/// 目录递归；不可读目录/元数据失败与非 UTF-8 文件名不再静默跳过（否则
/// exporter 稍后以含混错误失败，问题定位丢上下文），而是并入问题清单。
/// 导出预扫描为导出器自产成员预留的账本余量：导入方对归档内**每个**成员
/// 记账（session.json + manifest.json + container.json + artifacts），而本
/// 预扫描只数 artifacts 文件与记录本体。container.json 内嵌整份会话
/// journal（由记录的 messages 投影而来，字节量 ≤ 记录本体），manifest.json
/// 内嵌元数据与成员索引（基数 + 每成员全名，见 GENERATED_MEMBER_BYTES_*，
/// 按实际成员数累计——平铺 1 MiB 在 1 万个长名成员下低估，r7 minor）。不
/// 预留的话，账本边缘的归档（≥9998 个 artifacts 文件，或 artifacts+记录
/// 恰低于总量而 artifacts+记录×2+索引超总量）仍会「导出成功、导入必拒」
/// ——正是本函数存在要堵的洞。
const GENERATED_MEMBER_COUNT: usize = 3;
/// manifest.json 成员索引的每成员字节余量：pretty JSON 的每条索引 ≈ 固定
/// 骨架 ~50 字节 + 全名（`artifacts/<relative>`）；取 64 字节对齐余量，
/// 按实际成员数累计（平铺 1 MiB 在 1 万个 255 字节长名下低估 ~2 MB——
/// 账本边缘的归档仍会「导出成功、导入必拒」，r7 minor）。元数据骨架的
/// 基数另计入 [`GENERATED_MEMBER_BYTES_BASE`]。
const GENERATED_MEMBER_BYTES_PER_ARTIFACT: u64 = 64;
const GENERATED_MEMBER_BYTES_BASE: u64 = 64 * 1024;

/// 成员名的卷拼写折叠（与 `volume_fold_spelling` 同一语义，慢路径包装）：
/// 导入方/导出预扫描的重名折叠必须覆盖 NTFS `$UpCase`（ſ→s、K→k、ı→I）
/// 与 APFS 的 Unicode 简单折叠，纯 ASCII 折叠会把 `IŞIK.md`/`ışık.md` 这类
/// 变体对放进大小写不敏感卷上静默合并（r7 minor）。跨机方向的过拒（ext4
/// 上可共存的变体对被指名拒绝）与 `:`/尾点拒绝同一 fail-closed 口径。
/// 成员名的展示转义（r9 minor）：pax 长名可携带 `\n`/控制字符，逐字内插
/// 进 bail 消息会把任意换行注入 toast/日志（多行伪装、日志拼接）。仅做
/// 控制字符转义（`\u{XXXX}`），文件名本体原样保留供用户定位成员。
fn display_member_name(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_control() {
            escaped.push_str(&format!("\\u{{{:04X}}}", ch as u32));
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

fn member_folded_spelling(relative: &str) -> String {
    crate::platform::os::volume_fold_spelling(relative)
}

/// `artifacts_dir = None`（`include_artifacts=false` 的精简导出）时跳过
/// 目录遍历，只做记录本体账本——精简归档仍含 session.json + container.json，
/// 单成员/总量上限的镜像对它同样适用（r7 minor 5）。
pub(crate) fn ensure_artifacts_exportable(
    artifacts_dir: Option<&Path>,
    record_bytes: u64,
    manifest_metadata_bytes: u64,
) -> Result<()> {
    ensure_artifacts_exportable_with(
        artifacts_dir,
        record_bytes,
        manifest_metadata_bytes,
        MAX_TOTAL_BYTES,
        MAX_MEMBER_COUNT,
    )
}

/// 参数化上限的预扫描本体（r9：元数据副本入账的可测性——生产上限
/// 2 GiB 无法在测试内顶到，与导入侧「参数化生产函数」同一课）。
fn ensure_artifacts_exportable_with(
    artifacts_dir: Option<&Path>,
    record_bytes: u64,
    manifest_metadata_bytes: u64,
    max_total_bytes: u64,
    max_member_count: usize,
) -> Result<()> {
    fn walk(
        dir: &Path,
        relative: &str,
        problems: &mut Vec<String>,
        total_bytes: &mut u64,
        member_count: &mut usize,
        manifest_bytes: &mut u64,
        seen_folded: &mut std::collections::HashSet<String>,
        max_total_bytes: u64,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            problems.push(format!(
                "artifacts/{relative}: directory cannot be read (fix its permissions and retry the export)"
            ));
            return;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            // 非 UTF-8 文件名如实上报：exporter 按同样的 lossy 改名去打开
            // 原始路径会以裸 NotFound 失败，问题不在场时无从定位。
            let raw_name = entry.file_name();
            let Some(child) = raw_name.to_str() else {
                let parent = if relative.is_empty() {
                    "artifacts".to_string()
                } else {
                    format!("artifacts/{relative}")
                };
                problems.push(format!(
                    "{parent}/<non-UTF-8 name>: file name is not valid UTF-8 (rename this file and retry the export)"
                ));
                continue;
            };
            let child_relative = if relative.is_empty() {
                child.to_string()
            } else {
                format!("{relative}/{child}")
            };
            let path = dir.join(child);
            if file_type.is_dir() {
                walk(
                    &path,
                    &child_relative,
                    problems,
                    total_bytes,
                    member_count,
                    manifest_bytes,
                    seen_folded,
                    max_total_bytes,
                );
            } else if file_type.is_file() {
                *member_count += 1;
                // 与导入方同一张字节账本：单成员 512 MiB / 总量 2 GiB 的
                // 上限不镜像的话，大文件会话会「导出成功、导入必拒」——
                // 恰好违反本函数存在的目的（review finding）。超单成员
                // 上限的文件不再累计（导入侧也是按头记账先拒）。
                let Ok(meta) = entry.metadata() else {
                    problems.push(format!(
                        "artifacts/{child_relative}: file metadata cannot be read (fix its permissions and retry the export)"
                    ));
                    continue;
                };
                if meta.len() > MAX_MEMBER_BYTES {
                    problems.push(format!(
                        "artifacts/{child_relative}: member exceeds the {MAX_MEMBER_BYTES}-byte import cap (remove or split this file and retry the export)"
                    ));
                    continue;
                }
                *total_bytes = total_bytes.saturating_add(meta.len());
                if *total_bytes > max_total_bytes {
                    problems.push(format!(
                        "artifacts/{child_relative}: artifacts exceed the {max_total_bytes}-byte total import cap (remove or thin this session's artifacts and retry the export)"
                    ));
                    continue;
                }
                // 与导入方同一归一化：`\` → `/`。恒等性要求归一化不引入
                // 新的分量（否则导入会静默改名换布局）。
                let normalized = child_relative.replace('\\', "/");
                let raw_components = Path::new(&child_relative).components().count();
                let normalized_components = normalized.split('/').count();
                let validation = validated_artifact_target(Path::new(""), &normalized)
                    .map(|_| ())
                    .and_then(|()| {
                        if raw_components == normalized_components {
                            Ok(())
                        } else {
                            bail!(
                                "member path {child_relative:?} would be renamed to {normalized:?} on import"
                            )
                        }
                    });
                if let Err(reason) = validation {
                    problems.push(format!(
                        "artifacts/{child_relative}: {reason} (rename or remove this file and retry the export)"
                    ));
                }
                // 大小写/折叠变体对检测：大小写敏感文件系统（ext4）上
                // `Notes/a.txt` 与 `notes/a.txt`（含 ſ/K/ı 与非 ASCII 大小写
                // 变体）可以共存并通过上面的单文件校验，导入方现在对折叠
                // 变体对 fail-closed（同一张折叠口径），导出侧必须先行指名，
                // 维持「导出必可导入」不变式。
                let normalized_folded = member_folded_spelling(&normalized);
                if !seen_folded.insert(normalized_folded) {
                    problems.push(format!(
                        "artifacts/{child_relative}: another artifact file differs only by name case (the importer refuses ambiguous case-variant members); rename one of the two files and retry the export"
                    ));
                }
                // manifest 成员索引按实际全名累计（`artifacts/<relative>` +
                // 固定骨架），长名/海量成员的索引不再被平铺余量低估。
                *manifest_bytes = manifest_bytes.saturating_add(
                    (child_relative.len() as u64 + "artifacts/".len() as u64)
                        .saturating_add(GENERATED_MEMBER_BYTES_PER_ARTIFACT),
                );
            }
        }
    }
    let mut problems = Vec::new();
    let mut total_bytes = 0u64;
    let mut member_count = 0usize;
    let mut manifest_bytes = 0u64;
    // 记录本体计入同一张账本：不镜像的话「artifacts 恰低于总量 + 多 MB
    // 记录」或超大记录仍会导出成功、导入必拒。
    if record_bytes > MAX_MEMBER_BYTES {
        problems.push(format!(
            "session record exceeds the {MAX_MEMBER_BYTES}-byte import cap (shrink the conversation record and retry the export)"
        ));
    }
    // 同一张账本，含导出器自产成员的预留（见 GENERATED_* 常量）：
    // session.json（记录本体）+ container.json（journal ≤ 记录本体）+
    // manifest.json 索引基数（每成员全名余量在 walk 中累计、walk 后并入）。
    total_bytes = total_bytes
        .saturating_add(record_bytes)
        .saturating_add(record_bytes)
        .saturating_add(GENERATED_MEMBER_BYTES_BASE)
        // manifest.json 内嵌整份 SessionMetadata（底座 ArchiveManifest 的
        // session 字段克隆）：标题等无界字符串在**这份副本**里的字节不随
        // record_bytes 入账（container ≤ record 只覆盖 journal 投影），
        // 必须按序列化长度显式记账，否则超长标题的近上限归档仍会
        // 「导出成功、导入必拒」（r9 minor）。
        .saturating_add(manifest_metadata_bytes);
    let mut seen_folded = std::collections::HashSet::new();
    if let Some(artifacts_dir) = artifacts_dir {
        walk(
            artifacts_dir,
            "",
            &mut problems,
            &mut total_bytes,
            &mut member_count,
            &mut manifest_bytes,
            &mut seen_folded,
            max_total_bytes,
        );
    }
    // manifest 索引余量在 walk 后并入总账本再对总量上限复核：按实际成员
    // 全名累计，长名/海量成员不再被平铺余量低估（r7 minor）。仅总量维度
    // 需要这次收尾复核——单成员维度 manifest 不参与。
    total_bytes = total_bytes.saturating_add(manifest_bytes);
    if total_bytes > max_total_bytes && problems.is_empty() {
        problems.push(format!(
            "artifacts/: archive ledger (artifacts + record + the archive's own members) exceeds the {max_total_bytes}-byte total import cap (remove or thin this session's artifacts and retry the export)"
        ));
    }
    if member_count.saturating_add(GENERATED_MEMBER_COUNT) > max_member_count {
        problems.push(format!(
            "artifacts/: more than {} files exceed the member-count import cap once the archive's own members are counted (thin this session's artifacts and retry the export)",
            max_member_count - GENERATED_MEMBER_COUNT
        ));
    }
    if problems.is_empty() {
        return Ok(());
    }
    bail!(
        "session artifacts contain files that cannot be restored from the archive:\n{}",
        problems.join("\n")
    )
}

/// artifact 成员相对路径校验：拒绝绝对路径、`..`、空分量与含 `:` 的分量
/// （Windows 盘符 prefix 分量会被 `PathBuf::push` 清空已拼路径——
/// `artifacts/C:/evil` 逃出 artifacts 目录；同一检查顺带拒绝 NTFS ADS）；
/// 另拒含 NUL 的分量（tar pax 扩展名可携带，`to_string_lossy` 原样保留，
/// 落盘时才被 std 拒绝——提前拒绝以维持「解析期 fail-closed」口径）、
/// 超 255 字节的分量（ext4/APFS/NTFS 的分量长度上限，超限只会把失败从
/// 解析期推迟到落盘期），以及以尾点/尾空格结尾的分量——Win32 落盘时
/// 剥离尾点/尾空格，`notes.` 会与 `notes` 静默合并成同名覆盖（第二个
/// 成员 wins），这是唯一「导出成功、导入静默改名合并」的形态；POSIX 上
/// 这类名字合法但极罕见，导出预扫描共享本校验，会先行指名并给出改名
/// 指引。已知残留（Windows-only、失败路径响亮）：`CON`/`COM1` 等保留
/// 设备名不做本地镜像校验——落盘期 std 写入失败如实进 artifacts_failed，
/// 且 POSIX 会话里这些是合法文件名，提前拒绝反而破坏既有导出。
/// 返回目标是 artifacts 目录下的既定路径。
fn validated_artifact_target(artifacts_dir: &Path, relative: &str) -> Result<std::path::PathBuf> {
    let normalized = relative.replace('\\', "/");
    if normalized.is_empty() || normalized.starts_with('/') {
        bail!("invalid artifact member path: {relative:?}");
    }
    let mut target = artifacts_dir.to_path_buf();
    for component in normalized.split('/') {
        if component.is_empty()
            || component == "."
            || component == ".."
            || component.contains(':')
            || component.contains('\0')
            || component.len() > 255
            || component.ends_with('.')
            || component.ends_with(' ')
        {
            bail!("invalid artifact member path: {relative:?}");
        }
        target.push(component);
    }
    Ok(target)
}

/// 底座当前 schema 上限：从底座新建记录的 `schema_version` 探针读取
/// （引擎写入即盖此值），不本地镜像常量——底座升版时本检查自动跟随，
/// 不会出现「新版导出被旧上限误拒」的漂移。
fn session_schema_version_ceiling() -> u32 {
    deepseek_tui::session_manager::create_saved_session(
        &[],
        "import-schema-probe",
        Path::new(""),
        0,
        None,
    )
    .schema_version
}

#[cfg(test)]
mod tests {
    use super::super::{SessionImportFailure, SessionImportSummary};
    use super::{
        GENERATED_MEMBER_COUNT, ImportOutcome, MAX_MEMBER_BYTES, MAX_MEMBER_COUNT, MAX_TOTAL_BYTES,
        REPROBE_STAT_FAULTS, SessionStore, commit_staged_import, ensure_artifacts_exportable,
        ensure_artifacts_exportable_with, ensure_parent_resolves_inside_artifacts_dir,
        import_artifacts, validated_artifact_target,
    };
    use deepseek_tui::models::{ContentBlock, Message, Role};

    use super::session_schema_version_ceiling;

    /// 与 features::sessions::tests::isolated_store 同一隔离模式
    /// （test_support::locked_env 串行化 PINVOU3_HOME；守卫持锁到测试结束）。
    fn isolated_store() -> (
        SessionStore,
        std::sync::MutexGuard<'static, ()>,
        crate::platform::test_support::EnvRestore,
    ) {
        let (lock, env) = crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-import-test-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: test_support::locked_env 持锁；env 写入进程内串行。
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        (
            SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot"),
            lock,
            env,
        )
    }

    fn turn_prompt(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: text.to_string(),
                cache_control: None,
            }],
        }
    }

    fn assistant_text(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: text.to_string(),
                cache_control: None,
            }],
        }
    }

    /// 在源会话 artifacts 目录落一个真实文件（供导出/导入往返）。
    fn seed_artifact(store: &SessionStore, id: &str, name: &str, content: &[u8]) {
        let dir = store
            .sessions_dir()
            .join(id)
            .join("artifacts")
            .join("reports");
        std::fs::create_dir_all(&dir).expect("mkdir artifacts");
        std::fs::write(dir.join(name), content).expect("write artifact");
    }

    fn write_json_record(store: &SessionStore, id: &str) -> std::path::PathBuf {
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let mut session = store.load(&source.metadata.id).expect("load");
        session.messages = vec![turn_prompt("裸记录导入"), assistant_text("回复")];
        session.metadata.id = id.into();
        let path = std::env::temp_dir().join(format!(
            "pinvou3-import-{}-{}.json",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::write(&path, serde_json::to_vec(&session).expect("to_json")).expect("write json");
        path
    }

    /// 打包一个内存 tar.xz（成员按 (name, bytes) 顺序写入）。
    fn build_archive(members: &[(&str, &[u8])]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "pinvou3-import-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let file = std::fs::File::create(&path).expect("create archive");
        let encoder = liblzma::write::XzEncoder::new(file, 1);
        let mut builder = tar::Builder::new(encoder);
        for (name, bytes) in members {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            builder
                .append_data(&mut header, name, *bytes)
                .expect("append member");
        }
        builder
            .into_inner()
            .expect("finish archive")
            .finish()
            .expect("finish xz");
        path
    }

    /// 手工 ustar 头写入成员（tar::Builder 拒绝 `..` 成员名，恶意样例必须
    /// 绕过它的清洗直接构造）：name + 声明 size + payload 原样拼装。
    fn archive_with_raw_member(name: &str, payload: &[u8]) -> std::path::PathBuf {
        archive_with_raw_member_bytes(name.as_bytes(), payload)
    }

    /// 同上，但成员名按原始字节写入（非 UTF-8 名称样例走这条）。
    fn archive_with_raw_member_bytes(name: &[u8], payload: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "pinvou3-import-raw-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name);
        // size 字段：offset 124，11 位八进制 + NUL。
        let size_field = format!("{:011o}\0", payload.len());
        header[124..124 + size_field.len()].copy_from_slice(size_field.as_bytes());
        header[156] = b'0'; // typeflag: regular file
        // checksum：chksum 字段（148..156）先整体置空格求和，再写 6 位八进制
        // + NUL + 空格。
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&b| b as u32).sum();
        let chksum = format!("{:06o}\0 ", sum);
        header[148..156].copy_from_slice(chksum.as_bytes());

        let file = std::fs::File::create(&path).expect("create archive");
        let mut encoder = liblzma::write::XzEncoder::new(file, 1);
        use std::io::Write;
        encoder.write_all(&header).expect("write header");
        encoder.write_all(payload).expect("write payload");
        // 数据补齐到 512 边界后写两块全零 EOF。
        let padding = (512 - payload.len() % 512) % 512;
        encoder
            .write_all(&vec![0u8; padding])
            .expect("write padding");
        encoder.write_all(&[0u8; 1024]).expect("write EOF blocks");
        encoder.finish().expect("finish xz");
        path
    }

    /// 声明超大 size 的头（无真实数据）——总量上限在读取前按头大小记账即
    /// bail，用最小构造验证炸弹拒绝。
    fn archive_with_lying_header(name: &str, declared_size: u64) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "pinvou3-import-liar-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        let size_field = format!("{:011o}\0", declared_size);
        header[124..124 + size_field.len()].copy_from_slice(size_field.as_bytes());
        header[156] = b'0';
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&b| b as u32).sum();
        let chksum = format!("{:06o}\0 ", sum);
        header[148..156].copy_from_slice(chksum.as_bytes());
        let file = std::fs::File::create(&path).expect("create archive");
        let mut encoder = liblzma::write::XzEncoder::new(file, 1);
        use std::io::Write;
        encoder.write_all(&header).expect("write header");
        encoder.write_all(&[0u8; 1024]).expect("write EOF blocks");
        encoder.finish().expect("finish xz");
        path
    }

    #[test]
    fn import_round_trips_export_and_skips_existing_id_with_artifacts() {
        let (store, _lock, _env) = isolated_store();
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let mut session = store.load(&source.metadata.id).expect("load");
        session.messages = vec![turn_prompt("导入往返"), assistant_text("回复")];
        store.save(&session).expect("seed messages");
        seed_artifact(
            &store,
            &source.metadata.id,
            "summary.md",
            b"# roundtrip payload",
        );

        let archive = std::env::temp_dir().join(format!(
            "pinvou3-import-roundtrip-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        store
            .export_archive(&source.metadata.id, &archive, true)
            .expect("export");

        // 同 id 已存在 → 跳过，不重复导入。
        let summary = store.import_archive(&archive).expect("import");
        assert!(summary.imported.is_empty(), "id already exists");
        assert_eq!(summary.skipped_existing, vec![source.metadata.id.clone()]);

        // 删源后重导 → 装回（记录 + artifacts 实体都要回来）。
        store.delete(&source.metadata.id).expect("delete source");
        let summary = store.import_archive(&archive).expect("re-import");
        assert_eq!(summary.imported, vec![source.metadata.id.clone()]);
        let restored = store.load(&source.metadata.id).expect("restored");
        assert_eq!(restored.messages.len(), 2);
        let restored_artifact = store
            .sessions_dir()
            .join(&source.metadata.id)
            .join("artifacts")
            .join("reports")
            .join("summary.md");
        assert_eq!(
            std::fs::read(&restored_artifact).expect("read restored artifact"),
            b"# roundtrip payload",
            "artifacts must land for a fresh id (regression: dead import path)"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// Round-10 P2 (review JensenChen28, artifact staging commit race): two
    /// concurrent imports of DIFFERENT archives carrying the same session id
    /// used to interleave probe → stage → commit — both passed the window-1
    /// probe, both staged their bytes over the same artifact paths, and the
    /// first record to persist ended up pointing at the second archive's
    /// bytes (the window-2 re-probe checks presence, not content ownership;
    /// the r9 "loser bytes are identical to the winner's" convergence only
    /// holds within one archive). The import lane serializes whole imports;
    /// this pin drives the interleaving deterministically: hold the lane,
    /// spawn the second import (it must block before probing), land the
    /// first archive's stage+record through the raw legs while the lane is
    /// held, release — and the loser must come out skipped_existing with the
    /// winner's bytes intact on disk.
    #[test]
    fn concurrent_imports_serialize_per_archive_lane() {
        let (store, _lock, _env) = isolated_store();
        let store = std::sync::Arc::new(store);
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = source.metadata.id.clone();
        let mut session = store.load(&id).expect("load");
        session.messages = vec![turn_prompt("并发导入"), assistant_text("回复")];
        store.save(&session).expect("seed messages");
        seed_artifact(&store, &id, "summary.md", b"winner bytes");

        let dir = std::env::temp_dir();
        let archive_a = dir.join(format!(
            "pinvou3-import-lane-a-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let archive_b = dir.join(format!(
            "pinvou3-import-lane-b-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        store
            .export_archive(&id, &archive_a, true)
            .expect("export a");
        // Second archive, SAME id, DIFFERENT artifact bytes: the r9
        // byte-identical convergence does not apply to this pair.
        seed_artifact(&store, &id, "summary.md", b"loser bytes");
        store
            .export_archive(&id, &archive_b, true)
            .expect("export b");

        // Race window: no record on disk, so both imports would pass the
        // window-1 probe if they were free to run.
        store.delete(&id).expect("delete source");

        let store_for_thread = std::sync::Arc::clone(&store);
        let archive_b_for_thread = archive_b.clone();
        // Deterministic barrier (review round-10 follow-up): arm the gate for
        // THIS archive path, then wait until the loser signals it is parked
        // on the lane — a fixed sleep cannot prove the loser reached the lane
        // before the winner's record lands, and a delayed loser would re-probe
        // normally and pass the pin even without the lane.
        use crate::features::sessions::{
            IMPORT_LANE_AT_LANE_FOR_TEST, IMPORT_LANE_GATE_ARMED_FOR_TEST,
            IMPORT_LANE_GATE_TARGET_FOR_TEST,
        };
        use std::sync::atomic::Ordering;
        *IMPORT_LANE_GATE_TARGET_FOR_TEST
            .lock()
            .expect("gate target mutex") = Some(archive_b_for_thread.clone());
        IMPORT_LANE_GATE_ARMED_FOR_TEST.store(true, Ordering::Release);
        let outcome = std::thread::spawn(move || {
            store_for_thread
                .import_archive(&archive_b_for_thread)
                .expect("import b")
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !IMPORT_LANE_AT_LANE_FOR_TEST.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "the loser never reached the lane"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // The parked loser HOLDS the lane: this ownership assert is what
        // makes a lane-less mutant red (without the lane the gate still
        // parks the loser, but nothing is held and try_lock succeeds).
        assert!(
            store.session_import_lane.try_lock().is_none(),
            "the parked loser must be holding the import lane"
        );

        // The winner lands its stage + record while the lane is held — the
        // same legs the commit window uses, invoked raw to stand in for an
        // import that already holds the lane.
        super::import_artifacts(
            &store,
            &id,
            &[("reports/summary.md".to_string(), b"winner bytes".to_vec())],
        )
        .expect("stage winner artifacts");
        // `session` was captured before the race-window delete: it is the
        // record the winning import would have persisted.
        store.save(&session).expect("persist winner record");

        IMPORT_LANE_GATE_ARMED_FOR_TEST.store(false, Ordering::Release);
        let summary_b = outcome.join().expect("loser thread join");
        assert_eq!(
            summary_b.skipped_existing,
            vec![id.clone()],
            "the loser must skip on the re-probe instead of staging over the winner"
        );
        assert!(
            summary_b.imported.is_empty(),
            "the loser must not import over the winner"
        );
        let artifact_path = store
            .sessions_dir()
            .join(&id)
            .join("artifacts")
            .join("reports")
            .join("summary.md");
        assert_eq!(
            std::fs::read(&artifact_path).expect("read artifact"),
            b"winner bytes",
            "the record must never point at the other archive's bytes"
        );
        let _ = std::fs::remove_file(&archive_a);
        let _ = std::fs::remove_file(&archive_b);
    }

    #[test]
    fn import_rejects_malicious_artifact_member_paths() {
        let (store, _lock, _env) = isolated_store();
        for member in [
            "artifacts/../escape.json",
            "artifacts/C:/evil.exe",
            "artifacts/x:stream.txt",
            // 反斜杠归一化（`\`→`/`）后同样落入 `..` 拒绝：POSIX 上合法的
            // 单文件名会被导入当分隔符改名，Windows 上本就是分隔符。
            "artifacts\\..\\escape.json",
        ] {
            // tar::Builder 会清洗 `..` 成员名，恶意样例走裸头构造（解析期
            // 校验在 session.json 缺失检查之前，单坏成员即可触发拒绝）。
            let archive = archive_with_raw_member(member, b"payload");
            let error = store
                .import_archive(&archive)
                .expect_err(&format!("{member} must reject the whole archive"));
            assert!(
                format!("{error:#}").contains("invalid artifact member path"),
                "{member}: {error:#}"
            );
            // fail-closed：拒绝后不得有任何记录落盘。
            assert!(
                !store.sessions_dir().join("escape.json").exists(),
                "traversal member must not write outside the artifacts dir"
            );
        }
    }

    #[test]
    fn import_rejects_non_regular_members() {
        let (store, _lock, _env) = isolated_store();
        let path = std::env::temp_dir().join(format!(
            "pinvou3-import-dirmember-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let file = std::fs::File::create(&path).expect("create archive");
        let encoder = liblzma::write::XzEncoder::new(file, 1);
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_size(0);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "artifacts", std::io::empty())
            .expect("append dir member");
        builder
            .into_inner()
            .expect("finish")
            .finish()
            .expect("finish xz");

        let error = store
            .import_archive(&path)
            .expect_err("dir member must fail");
        assert!(format!("{error:#}").contains("non-regular"), "{error:#}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn import_enforces_total_cap_by_declared_size() {
        let (store, _lock, _env) = isolated_store();
        // 声明 3 GiB 的头，无数据：总量记账在读取前按头大小即 bail。
        let archive = archive_with_lying_header("bomb.bin", 3 * 1024 * 1024 * 1024);
        let error = store
            .import_archive(&archive)
            .expect_err("declared-size bomb must fail the total cap");
        assert!(
            format!("{error:#}").contains("total import cap"),
            "{error:#}"
        );
        let _ = std::fs::remove_file(&archive);
    }

    #[test]
    fn import_refuses_reserved_and_class_prefixed_ids() {
        let (store, _lock, _env) = isolated_store();
        // aux- 前缀。
        let path = write_json_record(&store, "aux-import1");
        let summary = store.import_archive(&path).expect("import aux record");
        assert!(summary.imported.is_empty());
        assert!(
            summary.failed[0].reason.contains("not importable"),
            "{}",
            summary.failed[0].reason
        );
        // sched- 大小写变体：is_sched_session_id 的别名击穿口径必须拒绝
        // （case-sensitive starts_with 会放行成列表隐身 + 删除被拒的幽灵记录）。
        let path = write_json_record(&store, "SCHED-import1");
        let summary = store.import_archive(&path).expect("import SCHED record");
        assert!(
            summary
                .failed
                .iter()
                .any(|f| f.reason.contains("not importable"))
        );
        // 底座保留名：导入会覆盖 boot-owners 注册表，必须按非法 id 拒绝。
        let path = write_json_record(&store, "session_boot_owners");
        let summary = store
            .import_archive(&path)
            .expect("import reserved-stem record");
        assert!(
            summary.failed.iter().any(|f| f.reason.contains("reserved")),
            "{:?}",
            summary.failed
        );
        // 大小写变体同样拒绝：charset 允许大写，而注册表文件名在大小写
        // 不敏感文件系统（APFS/NTFS）上与 `SESSION_BOOT_OWNERS.json` 是
        // 同一文件——精确匹配会放行变体覆盖注册表（sched-/aux- 同一口径）。
        let path = write_json_record(&store, "SESSION_BOOT_OWNERS");
        let summary = store
            .import_archive(&path)
            .expect("import reserved-stem case variant");
        assert!(
            summary.failed.iter().any(|f| f.reason.contains("reserved")),
            "{:?}",
            summary.failed
        );
        // `checkpoints` stem：`sessions/checkpoints/` 是全部会话共享的崩溃
        // 恢复检查点存储目录（底座自身 reclaim 清扫都专门避开它）；放行则
        // 导入记录把共享目录当 artifacts 目录落盘，随后的删除/驱逐
        // `remove_dir_all` 会清掉所有会话的检查点。大小写变体同口径。
        for variant in ["checkpoints", "CHECKPOINTS"] {
            let path = write_json_record(&store, variant);
            let summary = store
                .import_archive(&path)
                .expect("import checkpoints-stem record");
            assert!(
                summary.failed.iter().any(|f| f.reason.contains("reserved")),
                "{variant}: {:?}",
                summary.failed
            );
        }
    }

    /// 单成员上限按实际字节执行（头可谎报小、流不可谎报短——`take()` 截断
    /// 后按读到的真实长度记账）：512 MiB+1 的零字节成员 xz 压缩后极小，
    /// 构造廉价，读侧按实际长度 bail。
    /// 口径说明：fixture 的声明大小 == 实际大小（都是 cap+1）并非疏漏——
    /// tar-rs 的成员 reader 按头声明大小截界（pax/GNU size 同步施加于读与
    /// 跳过），「声明小、实际大」的成员经由 tar-rs 不可构造；能到达读侧的
    /// 最坏形态就是「声明 > cap、读满 cap+1 即 bail」，而只要把这里的
    /// actual-bytes bail 换成任何声明大小检查，本测试的
    /// `contains("exceeds the")` 就抓不到 cap 错误（mutation 已验证 RED）。
    #[test]
    fn import_enforces_per_member_cap_by_actual_bytes() {
        let (store, _lock, _env) = isolated_store();
        let payload = vec![0u8; MAX_MEMBER_BYTES as usize + 1];
        let archive = archive_with_raw_member("bomb.bin", &payload);
        let error = store
            .import_archive(&archive)
            .expect_err("actual-bytes bomb must fail the member cap");
        assert!(format!("{error:#}").contains("exceeds the"), "{error:#}");
        let _ = std::fs::remove_file(&archive);
    }

    /// 格式 v1 恰有一个 session.json：第二个成员说明归档被拼接/篡改，
    /// 静默 last-wins 会让 manifest 声明的会话无声丢失，必须拒绝。
    #[test]
    fn import_rejects_duplicate_session_json_members() {
        let (store, _lock, _env) = isolated_store();
        let first = write_json_record(&store, "dupsession1");
        let second = write_json_record(&store, "dupsession2");
        let archive = build_archive(&[
            ("session.json", &std::fs::read(&first).expect("read first")),
            (
                "session.json",
                &std::fs::read(&second).expect("read second"),
            ),
        ]);
        let error = store
            .import_archive(&archive)
            .expect_err("duplicate session.json must fail closed");
        assert!(
            format!("{error:#}").contains("multiple session.json"),
            "{error:#}"
        );
        assert!(
            !store.sessions_dir().join("dupsession1.json").exists(),
            "nothing may persist from a rejected archive"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// 重名 artifacts 成员 fail-closed（与 session.json 重复同一口径）：静默
    /// last-wins 是无声丢失。解析期拒绝 → 整档拒绝、零落盘。
    #[test]
    fn import_rejects_duplicate_artifact_members() {
        let (store, _lock, _env) = isolated_store();
        let record = write_json_record(&store, "dupartifact1");
        let archive = build_archive(&[
            (
                "session.json",
                &std::fs::read(&record).expect("read record"),
            ),
            ("artifacts/a.txt", b"first"),
            ("artifacts/a.txt", b"second"),
        ]);
        let error = store
            .import_archive(&archive)
            .expect_err("duplicate artifact member must fail closed");
        assert!(
            format!("{error:#}").contains("duplicate or case-variant artifact members"),
            "{error:#}"
        );
        assert!(
            !store.sessions_dir().join("dupartifact1.json").exists(),
            "nothing may persist from a rejected archive"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// 大小写变体对 fail-closed：大小写敏感文件系统上两类文件名都能通过
    /// 单成员校验，但大小写不敏感目标（APFS/NTFS）会静默合并成一条——
    /// 与导出预扫描的变体对检测同口径（导出指名、导入拒绝）。
    #[test]
    fn import_rejects_case_variant_artifact_members() {
        let (store, _lock, _env) = isolated_store();
        let record = write_json_record(&store, "casevariant1");
        let archive = build_archive(&[
            (
                "session.json",
                &std::fs::read(&record).expect("read record"),
            ),
            ("artifacts/Reports/a.txt", b"one"),
            ("artifacts/reports/a.txt", b"two"),
        ]);
        let error = store
            .import_archive(&archive)
            .expect_err("case-variant artifact members must fail closed");
        assert!(
            format!("{error:#}").contains("duplicate or case-variant artifact members"),
            "{error:#}"
        );
        assert!(
            !store.sessions_dir().join("casevariant1.json").exists(),
            "nothing may persist from a rejected archive"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// 非 ASCII 折叠变体对 fail-closed（r8）：`ı/İ`、`ſ/s` 这类 NTFS $UpCase
    /// 折叠对是 `volume_fold_spelling` 升级存在的理由——ASCII 折叠放得过
    /// 它们，`ışık.md`/`IŞIK.md` 在 NTFS/APFS 上会静默合并。此测试是折叠
    /// 升级的专属回归钉：把 `member_folded_spelling` 退回纯 ASCII 折叠时
    /// 上面的 ASCII 变体对照样合并（该测试仍绿），只有本测试会红。
    /// ext4 上两类文件名可共存，fixture 可真实构造；折叠卷上跳过（与
    /// `export_prescan_names_case_variant_artifact_pairs` 同款响度跳过）。
    #[test]
    fn import_rejects_non_ascii_case_variant_artifact_members() {
        let (store, _lock, _env) = isolated_store();
        let record = write_json_record(&store, "foldedcase1");
        let dir = std::env::temp_dir().join(format!(
            "pinvou3-foldcase-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        let a = dir.join("ışık.md");
        let b = dir.join("IŞIK.md");
        let a_canonical = std::fs::canonicalize(&a).ok();
        let b_canonical = std::fs::canonicalize(&b).ok();
        if a_canonical.is_some() && a_canonical == b_canonical {
            eprintln!(
                "skipped import_rejects_non_ascii_case_variant_artifact_members: the local volume folds the non-ASCII case pair, the fixture cannot exist"
            );
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        std::fs::write(&a, b"one").expect("write fixture a");
        std::fs::write(&b, b"two").expect("write fixture b");
        let archive = build_archive(&[
            (
                "session.json",
                &std::fs::read(&record).expect("read record"),
            ),
            ("artifacts/ışık.md", b"one"),
            ("artifacts/IŞIK.md", b"two"),
        ]);
        let error = store
            .import_archive(&archive)
            .expect_err("non-ASCII case-variant artifact members must fail closed");
        assert!(
            format!("{error:#}").contains("duplicate or case-variant artifact members"),
            "{error:#}"
        );
        assert!(
            !store.sessions_dir().join("foldedcase1.json").exists(),
            "nothing may persist from a rejected archive"
        );
        let _ = std::fs::remove_file(&archive);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// artifacts 目录名的折叠拼写别名（`artıfactſ`——NTFS $UpCase 下与
    /// `artifacts` 同目录）必须拒绝而非掉进未知成员忽略被无声丢弃（r8）。
    /// 与成员对的折叠比较同一张 `volume_fold_spelling` 口径。
    #[test]
    fn import_rejects_folded_spelling_artifacts_directory_alias() {
        let (store, _lock, _env) = isolated_store();
        let record = write_json_record(&store, "foldalias1");
        let archive = build_archive(&[
            (
                "session.json",
                &std::fs::read(&record).expect("read record"),
            ),
            ("artıfactſ/escape.md", b"payload"),
        ]);
        let error = store
            .import_archive(&archive)
            .expect_err("folded-spelling artifacts directory alias must be refused");
        assert!(
            format!("{error:#}").contains("different case or folded spelling"),
            "{error:#}"
        );
        assert!(
            !store.sessions_dir().join("foldalias1.json").exists(),
            "nothing may persist from a rejected archive"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// 早期 skip 探测的行为钉（r8）：id 已存在时，session.json（exporter 的
    /// 首个成员）解析完即可收工——后续成员根本不读。用「record 的
    /// session.json + 第二个 session.json」做可观察探针：早退生效 →
    /// skipped_existing（第二个成员从未被读）；早退被拆掉 → 重复成员
    /// fail-closed 拒绝，本测试转红。
    #[test]
    fn import_skips_existing_id_before_reading_later_members() {
        let (store, _lock, _env) = isolated_store();
        let record = write_json_record(&store, "earlyskip1");
        let bytes = std::fs::read(&record).expect("read record");
        // 先导入一次让 id 真正落在 store 里（skip 语义的前提），随后用
        // 「同 id session.json + 第二个 session.json」做可观察探针。
        let first = build_archive(&[("session.json", &bytes)]);
        let first_summary = store
            .import_archive(&first)
            .expect("first import must land the record");
        assert!(
            first_summary.imported.iter().any(|id| id == "earlyskip1"),
            "fixture precondition: {first_summary:?}"
        );
        let _ = std::fs::remove_file(&first);
        let archive = build_archive(&[("session.json", &bytes), ("session.json", &bytes)]);
        let summary = store
            .import_archive(&archive)
            .expect("existing id must skip before later members are read");
        assert!(
            summary.skipped_existing.iter().any(|id| id == "earlyskip1"),
            "the existing id must be reported skipped: {summary:?}"
        );
        assert!(
            summary.imported.is_empty() && summary.failed.is_empty(),
            "skip must not touch other classifications: {summary:?}"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// code 会话记录拒绝（fork 同口径，review r2）：id 命中 codex sidecar
    /// 谓词（同机残留）时如实拒绝；跨机导入探测不到 sidecar，历史以普通
    /// 会话身份恢复——既定降级口径（见 import_one_session_inner 的注释）。
    #[test]
    fn import_rejects_code_session_records_when_sidecar_present() {
        let (store, _lock, _env) = isolated_store();
        let record = write_json_record(&store, "codesession1");
        let code_id = "codesession1".to_string();
        let predicate: crate::features::sessions::CodeSessionPredicate =
            std::sync::Arc::new(move |id: &str| id == code_id);
        store.set_code_session_predicate(predicate);
        let summary = store
            .import_archive(&record)
            .expect("bare-json import reports per-record outcome");
        assert!(
            summary
                .failed
                .iter()
                .any(|f| f.reason.contains("code-session records are not importable")),
            "{summary:?}"
        );
        assert!(!store.sessions_dir().join("codesession1.json").exists());
    }

    /// 跨机恢复的产物指针重写：记录里的 ArtifactRecord.storage_path 是源机
    /// 绝对路径（`/other-home/.../sessions/<id>/artifacts/reports/x.md`），
    /// 恢复后必须重写到本机恢复位置；同机往返（指针已在 store 内）保持原值。
    #[test]
    fn import_rebases_artifact_storage_paths_to_local_store() {
        use deepseek_tui::artifacts::{ArtifactKind, ArtifactRecord};

        let (store, _lock, _env) = isolated_store();
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let sid = source.metadata.id.clone();
        let mut session = store.load(&sid).expect("load");
        session.messages = vec![turn_prompt("指针重写"), assistant_text("回复")];
        // 源机形态：storage_path 指向「另一台机器」的 store 布局。
        let foreign_root = std::env::temp_dir().join(format!(
            "pinvou3-foreign-home-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let foreign_path = foreign_root
            .join("sessions")
            .join(&sid)
            .join("artifacts")
            .join("reports")
            .join("x.md");
        session.artifacts.push(ArtifactRecord {
            id: "artifact-1".into(),
            kind: ArtifactKind::ToolOutput,
            session_id: sid.clone(),
            tool_call_id: "call-1".into(),
            tool_name: "shell".into(),
            created_at: chrono::Utc::now(),
            byte_size: 9,
            preview: String::new(),
            storage_path: foreign_path.clone(),
        });
        store.save(&session).expect("seed record");
        seed_artifact(&store, &sid, "x.md", b"payload-9");

        let archive = std::env::temp_dir().join(format!(
            "pinvou3-import-rebase-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        store
            .export_archive(&sid, &archive, true)
            .expect("export with artifacts");

        // 跨机口径：删源（本机记录与实体都删）后重导。
        store.delete(&sid).expect("delete source");
        let summary = store.import_archive(&archive).expect("re-import");
        assert_eq!(summary.imported, vec![sid.clone()]);

        let restored = store.load(&sid).expect("restored");
        assert_eq!(restored.artifacts.len(), 1, "{:?}", restored.artifacts);
        let expected = store
            .sessions_dir()
            .join(&sid)
            .join("artifacts")
            .join("reports")
            .join("x.md");
        assert_eq!(
            restored.artifacts[0].storage_path, expected,
            "指针必须重写到本机恢复位置（跨机 chips 才能打开）"
        );
        assert_ne!(restored.artifacts[0].storage_path, foreign_path);
        let _ = std::fs::remove_file(&archive);
        let _ = std::fs::remove_dir_all(&foreign_root);
    }

    /// 导出预扫描的大小写变体对检测：ext4 上可共存的 `Reports/` 与 `reports/`
    /// 同名文件会让导入 fail-closed（成员整路径大小写折叠后重名），导出侧
    /// 必须先行指名（「导出必可导入」不变式）。大小写不敏感卷（NTFS/APFS
    /// 默认）上两个目录名折叠进同一条目，变体对在盘面上不可构造——探测
    /// 折叠即自跳过（与本文件 chmod/root 前提自跳过同一口径）；折叠谓语
    /// 本身由 `import_rejects_case_variant_artifact_members` 平台无关地钉住。
    #[test]
    fn export_prescan_names_case_variant_artifact_pairs() {
        let (store, _lock, _env) = isolated_store();
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let base = store
            .sessions_dir()
            .join(&source.metadata.id)
            .join("artifacts");
        std::fs::create_dir_all(base.join("Reports")).expect("mkdir Reports");
        std::fs::create_dir_all(base.join("reports")).expect("mkdir reports");
        let reports_canonical =
            std::fs::canonicalize(base.join("Reports")).expect("canonicalize Reports");
        let variant_canonical =
            std::fs::canonicalize(base.join("reports")).expect("canonicalize reports");
        if reports_canonical == variant_canonical {
            // 大小写不敏感卷：fixture 前提（变体对可共存）不成立，跳过。
            eprintln!(
                "skipped export_prescan_names_case_variant_artifact_pairs: the local volume folds name case, a case-variant directory pair cannot exist"
            );
            return;
        }
        std::fs::write(base.join("Reports/a.txt"), b"one").expect("write");
        std::fs::write(base.join("reports/a.txt"), b"two").expect("write");
        let archive = std::env::temp_dir().join(format!(
            "pinvou3-export-casepair-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let error = store
            .export_archive(&source.metadata.id, &archive, true)
            .expect_err("case-variant pair must fail the export");
        assert!(
            format!("{error:#}").contains("differs only by name case"),
            "{error:#}"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// 产线侧 serde pin（与 projects.rs 的 RebindWorkspaceReport 同款）：
    /// wire 字段必须是 snake_case——未来给 summary 加
    /// `rename_all = "camelCase"` 会让 SettingsView 读到的 skipped_existing
    /// 变 undefined，toast 静默全零而所有套件保持绿。
    #[test]
    fn session_import_summary_serializes_snake_case_wire_fields() {
        let summary = SessionImportSummary {
            imported: vec!["a".into()],
            skipped_existing: vec!["b".into()],
            failed: vec![SessionImportFailure {
                session_id: "c".into(),
                reason: "boom".into(),
            }],
            artifacts_failed: vec![SessionImportFailure {
                session_id: "d".into(),
                reason: "disk full".into(),
            }],
        };
        let value = serde_json::to_value(&summary).expect("serialize");
        assert_eq!(value["imported"], serde_json::json!(["a"]));
        assert_eq!(value["skipped_existing"], serde_json::json!(["b"]));
        assert_eq!(value["failed"][0]["session_id"], "c");
        assert_eq!(value["artifacts_failed"][0]["session_id"], "d");
        assert_eq!(value["artifacts_failed"][0]["reason"], "disk full");
    }

    /// 记录落盘但 artifacts 失败的部分导入必须出现在
    /// `artifacts_failed`（而非只写 stderr）：GUI 据此区分完整/部分导入。
    /// 预植 `artifacts/reports` 指向 store 外的符号链接（残缺删除残留的
    /// 形态），逐级父目录链接拒绝应拦住成员落盘。
    #[cfg(not(target_os = "windows"))]
    #[test]
    fn import_reports_artifacts_failure_and_refuses_parent_symlinks() {
        let (store, _lock, _env) = isolated_store();

        // store 外目标目录 + sessions/<victim>/artifacts/reports → 外部的
        // 符号链接（记录不存在，导入按全新 id 走）。
        let outside = std::env::temp_dir().join(format!(
            "pinvou3-import-outside-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&outside).expect("mkdir outside");
        let victim = format!(
            "victim-{}-symlink",
            crate::platform::paths::tests::unique_suffix()
        );
        let artifacts_dir = store.sessions_dir().join(&victim).join("artifacts");
        std::fs::create_dir_all(&artifacts_dir).expect("mkdir artifacts");
        std::os::unix::fs::symlink(&outside, artifacts_dir.join("reports")).expect("symlink");

        // 归档：记录 + artifacts/reports/evil.txt 成员。
        let record = write_json_record(&store, &victim);
        let record_bytes = std::fs::read(&record).expect("read record");
        let archive = build_archive(&[
            ("session.json", &record_bytes),
            ("artifacts/reports/evil.txt", b"payload".as_slice()),
        ]);

        let summary = store.import_archive(&archive).expect("import completes");
        assert!(
            summary.imported.contains(&victim),
            "record itself lands: {:?}",
            summary.imported
        );
        assert!(
            !summary.artifacts_failed.is_empty(),
            "artifacts failure must surface in the summary: {:?}",
            summary.artifacts_failed
        );
        assert!(
            !outside.join("evil.txt").exists(),
            "symlinked parent must not leak the member outside the store"
        );
        let _ = std::fs::remove_file(&archive);
        let _ = std::fs::remove_file(&record);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// 导出前置校验（M4 修复）：`:` 是 macOS/Linux 合法文件名字符（Windows
    /// 无法创建，故 POSIX-only 测试），exporter 不校验文件名、导入侧
    /// fail-closed——带 `:` 的 artifacts 文件必须让导出先行失败并指名，
    /// 归档永不产出「导出成功、导入必拒」的产物；不含该文件时导出照常。
    #[cfg(not(target_os = "windows"))]
    #[test]
    fn export_refuses_artifact_names_that_cannot_round_trip() {
        let (store, _lock, _env) = isolated_store();
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        seed_artifact(&store, &source.metadata.id, "ok.md", b"fine");
        let archive = std::env::temp_dir().join(format!(
            "pinvou3-export-prescan-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        store
            .export_archive(&source.metadata.id, &archive, true)
            .expect("clean artifacts export fine");
        let _ = std::fs::remove_file(&archive);

        seed_artifact(&store, &source.metadata.id, "weird:name.txt", b"colon");
        let error = store
            .export_archive(&source.metadata.id, &archive, true)
            .expect_err("':'-named artifact must fail the export");
        assert!(
            format!("{error:#}").contains("cannot be restored"),
            "{error:#}"
        );
        assert!(
            format!("{error:#}").contains("weird:name.txt"),
            "the offending file must be named: {error:#}"
        );
        // 不带 artifacts 的精简导出同样过账本扫描（walk 跳过、记录本体照记，r7 minor 5），照常成功。
        let summary_only = std::env::temp_dir().join(format!(
            "pinvou3-export-prescan2-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        store
            .export_archive(&source.metadata.id, &summary_only, false)
            .expect("record-only export unaffected");
        let _ = std::fs::remove_file(&archive);
        let _ = std::fs::remove_file(&summary_only);
    }

    #[test]
    fn import_rejects_future_schema_versions() {
        let (store, _lock, _env) = isolated_store();
        let path = write_json_record(&store, "importschema1");
        let mut session: deepseek_tui::session_manager::SavedSession =
            serde_json::from_slice(&std::fs::read(&path).expect("read json")).expect("parse");
        session.schema_version = session_schema_version_ceiling() + 1;
        std::fs::write(&path, serde_json::to_vec(&session).expect("to_json")).expect("write");

        let summary = store.import_archive(&path).expect("import future schema");
        assert!(summary.imported.is_empty());
        assert!(
            summary.failed[0].reason.contains("newer than supported"),
            "{}",
            summary.failed[0].reason
        );
        // id 未被占用（不留下永远打不开的记录）。
        assert!(!store.sessions_dir().join("importschema1.json").exists());
    }

    #[test]
    fn validated_artifact_target_rejects_traversal_forms() {
        let base = std::path::Path::new("/tmp/whatever/artifacts");
        for bad in [
            "../escape",
            "/absolute",
            "a//b",
            "a/./b",
            "C:/evil",
            "C:evil",
            "a/b:c",
            "",
            "a/",
            // NUL 可经 pax 扩展名存活到 lossy 字符串（tar-rs 的 pax 解析只按
            // \n/= 切分），拖到落盘期才被 std 拒绝会把失败从解析期推迟成
            // 「记录已落、artifacts 缺失」的部分导入——解析期拒绝。
            "a\0b",
            // 255 字节是 ext4/APFS/NTFS 的单分量长度上限，超限只会把同名
            // 失败推迟到落盘期（ENAMETOOLONG）。
            "a/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            // Win32 落盘剥离尾点/尾空格：`notes.` 与 `notes` 静默合并成同名
            // 覆盖（第二成员 wins）——解析期拒绝（POSIX 上合法但极罕见，
            // 导出预扫描共享本校验并指名给出改名指引）。
            "notes.",
            "notes ",
            "a/notes.",
        ] {
            assert!(
                validated_artifact_target(base, bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        let ok = validated_artifact_target(base, "reports/summary.md").expect("valid path");
        assert_eq!(ok, base.join("reports").join("summary.md"));
    }

    /// 归档携带源机时间戳而保留清扫按 `updated_at` 排序驱逐：导入必须把
    /// `updated_at` 盖为导入时刻（否则旧备份在接近上限的 store 里会被自己
    /// 那次落盘清扫驱逐——报「已导入」而列表没有，重导入永远循环），
    /// `created_at` 保留源值作血缘/展示。
    #[test]
    fn import_stamps_updated_at_for_retention_ordering() {
        let (store, _lock, _env) = isolated_store();
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let mut session = store.load(&source.metadata.id).expect("load");
        session.messages = vec![turn_prompt("旧备份"), assistant_text("回复")];
        session.metadata.id = "oldbackup1".into();
        let old_created = chrono::Utc::now() - chrono::Duration::days(90);
        session.metadata.created_at = old_created;
        session.metadata.updated_at = old_created;
        let path = std::env::temp_dir().join(format!(
            "pinvou3-import-oldts-{}-{}.json",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::write(&path, serde_json::to_vec(&session).expect("to_json")).expect("write json");
        let import_started_at = chrono::Utc::now();

        let summary = store
            .import_archive(&path)
            .expect("import old-dated record");
        assert_eq!(summary.imported, vec!["oldbackup1".to_string()]);
        let _ = std::fs::remove_file(&path);

        let imported = store.load("oldbackup1").expect("load imported");
        assert_eq!(
            imported.metadata.created_at, old_created,
            "created_at keeps the source value (lineage/display)"
        );
        assert!(
            imported.metadata.updated_at >= import_started_at,
            "updated_at must be stamped at import time so retention orders the fresh import as newest: got {}",
            imported.metadata.updated_at
        );
    }

    /// 裸 .json 分支与归档成员同受 512 MiB 上限约束：`take(cap+1)` 在分配
    /// 前生效（稀疏/truncate 的巨文件不会先整读进内存再被拒）。
    #[test]
    fn import_enforces_bare_json_member_cap() {
        let (store, _lock, _env) = isolated_store();
        let path = std::env::temp_dir().join(format!(
            "pinvou3-import-bigjson-{}-{}.json",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::write(&path, vec![b' '; MAX_MEMBER_BYTES as usize + 1]).expect("write big json");
        let error = store
            .import_archive(&path)
            .expect_err("oversized bare record must fail the member cap");
        assert!(format!("{error:#}").contains("import cap"), "{error:#}");
        let _ = std::fs::remove_file(&path);
    }

    /// 导出前置校验必须镜像导入方的字节上限（单成员 512 MiB）：否则大文件
    /// 会话「导出成功、导入必拒」，恰好违反预扫描存在的目的（与成员名校验
    /// 同一函数内的同一张账本；总量腿共享同一累计器）。
    #[test]
    fn export_refuses_oversized_artifacts() {
        let (store, _lock, _env) = isolated_store();
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        seed_artifact(&store, &source.metadata.id, "ok.md", b"fine");
        let archive = std::env::temp_dir().join(format!(
            "pinvou3-export-big-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        // 512 MiB+1 的零字节文件在磁盘上压缩前即超导入单成员上限；导入侧
        // 会整档拒绝（读侧按实际字节 bail）。
        seed_artifact(
            &store,
            &source.metadata.id,
            "huge.bin",
            &vec![0u8; MAX_MEMBER_BYTES as usize + 1],
        );
        let error = store
            .export_archive(&source.metadata.id, &archive, true)
            .expect_err("oversized artifact must fail the export");
        assert!(
            format!("{error:#}").contains("cannot be restored"),
            "{error:#}"
        );
        assert!(
            format!("{error:#}").contains("huge.bin")
                && format!("{error:#}").contains("import cap"),
            "the offending file and the cap must be named: {error:#}"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// 解压流字节预算（review MAJOR 修复）：tar-rs 在迭代器内部就把
    /// pax/GNU 扩展块经 `read_all` 读进内存，任何成员上限都管不到这些
    /// 字节——预算 reader 对从解码器拉出的每个字节记账，超限即 fail-closed。
    /// 用小预算构造（真实上限 2 GiB + 64 MiB 无法在测试里合法越顶）。
    #[test]
    fn import_enforces_decompressed_byte_budget() {
        let (store, _lock, _env) = isolated_store();
        let archive = build_archive(&[
            ("manifest.json", &[0u8; 800].as_slice()),
            ("container.json", &[0u8; 800].as_slice()),
        ]);
        let error = store
            .import_archive_stream_file(&archive, 1024, MAX_MEMBER_COUNT)
            .expect_err("decompressed stream over budget must fail");
        assert!(
            format!("{error:#}").contains("decompressed-byte budget"),
            "{error:#}"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// Member-count cap: the size ledger books each member by its declared
    /// size, so masses of zero-byte members contribute 0 while forcing
    /// massive header parsing — archives beyond [`MAX_MEMBER_COUNT`] are
    /// rejected whole. The fixture carries `session.json` (the record body
    /// counts into the same counter): if the counter missed the record
    /// body, exactly 10,000 artifacts would equal the cap and the archive
    /// would pass — this test turns red on that (a counter-range mutation
    /// previously stayed green; the cap pin only pinned the comparison
    /// shape, not the range).
    #[test]
    fn import_enforces_member_count_cap() {
        let (store, _lock, _env) = isolated_store();
        let record_path = write_json_record(&store, "capover1");
        let record = std::fs::read(&record_path).expect("read session record");
        let _ = std::fs::remove_file(&record_path);
        let names: Vec<String> = (0..MAX_MEMBER_COUNT)
            .map(|index| format!("artifacts/f{index}.txt"))
            .collect();
        let mut members: Vec<(&str, &[u8])> = vec![("session.json", &record)];
        members.extend(names.iter().map(|name| (name.as_str(), b"x".as_slice())));
        assert_eq!(
            members.len(),
            MAX_MEMBER_COUNT + 1,
            "the fixture must sit one member past the cap"
        );
        let archive = build_archive(&members);
        let error = store
            .import_archive(&archive)
            .expect_err("member-count bomb must fail the archive");
        assert!(
            format!("{error:#}").contains("member import cap"),
            "{error:#}"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// Cap boundary pin: exactly [`MAX_MEMBER_COUNT`] members must import
    /// successfully (production uses the inclusive `>` comparison).
    /// Hardening it so a `>=` mutation cannot silently tighten the cap by 1
    /// while every existing test stays green (the over-cap test uses
    /// cap+1, which is red under both mutations).
    #[test]
    fn import_accepts_exactly_member_count_cap() {
        let (store, _lock, _env) = isolated_store();
        let record_path = write_json_record(&store, "capedge1");
        let record = std::fs::read(&record_path).expect("read session record");
        let _ = std::fs::remove_file(&record_path);
        let mut members: Vec<(&str, &[u8])> = vec![("session.json", &record)];
        let artifacts: Vec<String> = (1..MAX_MEMBER_COUNT)
            .map(|index| format!("artifacts/f{index}.txt"))
            .collect();
        for name in &artifacts {
            members.push((name.as_str(), b"x".as_slice()));
        }
        assert_eq!(
            members.len(),
            MAX_MEMBER_COUNT,
            "the fixture must sit exactly on the cap"
        );
        let archive = build_archive(&members);
        let summary = store
            .import_archive(&archive)
            .expect("exactly-cap archive must import");
        assert_eq!(summary.imported, vec!["capedge1".to_string()]);
        assert!(
            summary.failed.is_empty(),
            "no member may fail at the exact cap: {:?}",
            summary.failed
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// skip 探测是三态的（store.rs doctrine）：`exists()` 会把 EACCES/EIO
    /// 折叠成「不存在」，随后的原子落盘会静默覆盖一条活会话的记录——
    /// 元数据失败必须进 failed 让用户重试，绝不写入。
    #[cfg(unix)]
    #[test]
    fn import_reports_stat_fault_instead_of_overwriting_existing_record() {
        use std::os::unix::fs::PermissionsExt;
        let (store, _lock, _env) = isolated_store();
        let first = write_json_record(&store, "probeio1");
        let summary = store.import_archive(&first).expect("first import lands");
        assert_eq!(summary.imported, vec!["probeio1".to_string()]);
        let _ = std::fs::remove_file(&first);
        // 同 id 的第二次导入素材先备好（0o000 下 store 无法再写盘）。
        let second = write_json_record(&store, "probeio1");

        let sessions_dir = store.sessions_dir();
        let original = std::fs::metadata(&sessions_dir)
            .expect("stat sessions dir")
            .permissions()
            .mode();
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(0o000))
            .expect("chmod sessions dir");
        // root 下 chmod 不拦截（探针仍成功）：本测试的平台前提不成立，跳过
        // （响亮跳过——静默 return 会让 root 化 CI 把零覆盖误读成绿）。
        if std::fs::metadata(sessions_dir.join("probeio1.json")).is_ok() {
            std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(original))
                .expect("restore permissions");
            eprintln!(
                "skipped import_reports_stat_fault_instead_of_overwriting_existing_record: running as root, the 0o000 precondition does not hold"
            );
            return;
        }
        let summary = store.import_archive(&second).expect("summary returned");
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(original))
            .expect("restore permissions");

        assert!(
            summary.imported.is_empty(),
            "stat fault must not overwrite the live record: {:?}",
            summary.imported
        );
        assert!(
            summary.skipped_existing.is_empty(),
            "stat fault is not a skip either: {:?}",
            summary.skipped_existing
        );
        assert!(
            summary.failed[0].reason.contains("probe existing record"),
            "{}",
            summary.failed[0].reason
        );
        // The failure reason leaves only after the redact_storage_prefix
        // fold: the raw home prefix (with the OS user name) must not reach
        // the summary/toast (same discipline as tasks.rs).
        assert!(
            summary.failed[0].reason.contains("~/.pinvou3/"),
            "reason must be storage-prefix folded: {}",
            summary.failed[0].reason
        );
        assert!(
            !summary.failed[0].reason.contains("pinvou3-import-test-"),
            "reason must not leak the raw home prefix: {}",
            summary.failed[0].reason
        );
        // 活记录原样（未被归档副本覆盖）。
        let live = store.load("probeio1").expect("live record intact");
        assert_eq!(live.messages.len(), 2);
        let _ = std::fs::remove_file(&second);
    }

    /// The non-NotFound leg of the commit-window re-probe (injected seam —
    /// the real window cannot be timed from outside the call): the archive
    /// must roll back whole into `failed`, never persist, and the reason
    /// must leave through the fail closure's boundary fold — the raw home
    /// prefix (with the OS user name) must not reach the summary (same pin
    /// as the window-minus-1 probe leg).
    #[test]
    fn import_reports_folded_reason_on_reprobe_stat_fault_before_persist() {
        let (store, _lock, _env) = isolated_store();
        let record_path = write_json_record(&store, "reprobefault1");
        let record = std::fs::read(&record_path).expect("read session record");
        let _ = std::fs::remove_file(&record_path);
        let archive = build_archive(&[("session.json", &record)]);
        // Panic-safety drain (same hygiene as the id queue's
        // ClearIdQueueOnDrop): an injected leftover must not outlive this
        // test when an assertion panics.
        struct TakeReprobeFaultOnDrop;
        impl Drop for TakeReprobeFaultOnDrop {
            fn drop(&mut self) {
                REPROBE_STAT_FAULTS.lock().remove("reprobefault1");
            }
        }
        let _fault_guard = TakeReprobeFaultOnDrop;
        REPROBE_STAT_FAULTS.lock().insert(
            "reprobefault1".to_string(),
            std::io::ErrorKind::PermissionDenied,
        );
        let summary = store.import_archive(&archive).expect("summary returned");
        assert!(
            summary.imported.is_empty(),
            "a re-probe fault must not persist the record: {:?}",
            summary.imported
        );
        assert_eq!(summary.failed.len(), 1, "{:?}", summary.failed);
        let reason = &summary.failed[0].reason;
        assert!(
            reason.contains(
                "re-probe existing record before persist ~/.pinvou3/sessions/reprobefault1.json"
            ),
            "reason must be storage-prefix folded: {reason}"
        );
        assert!(
            !reason.contains("pinvou3-import-test-"),
            "reason must not leak the raw home prefix: {reason}"
        );
        assert!(
            store.load("reprobefault1").is_err(),
            "no record may land past a re-probe stat fault"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// Structural fold guard (same source-scan shape as
    /// app/commands/memory.rs): every production `SessionImportFailure`
    /// formation site in this file must route its reason through
    /// `redact_storage_prefix` inside its literal — a future raw-reason arm
    /// turns red in CI, so "every arm, now and in the future, folds at the
    /// boundary" no longer relies on convention (R2 SHOULD-4; also closes
    /// the previously disclosed artifacts_failed pinned-by-construction
    /// gap). Scan assumption: the brace matcher counts raw `{`/`}` bytes
    /// and is not string/comment aware, so a formation literal whose
    /// strings or comments carry an unbalanced brace would shift the match
    /// window — keep literals brace-balanced (today's three are).
    #[test]
    fn import_failure_formation_sites_fold_the_storage_prefix() {
        let source = include_str!("import.rs");
        // A Windows checkout (autocrlf) turns the include_str! text CRLF —
        // normalize line endings before scanning so multi-line markers and
        // byte offsets agree under both checkouts (a checkout dependency
        // that actually redded the windows regression leg once).
        let source = source.replace("\r\n", "\n");
        let production = source
            .split_once("#[cfg(test)]\nmod tests")
            .expect("the tests module marker must exist")
            .0;
        let mut sites = Vec::new();
        let mut cursor = 0;
        while let Some(found) = production[cursor..].find("SessionImportFailure {") {
            let at = cursor + found;
            // Skip the struct definition itself (`pub struct
            // SessionImportFailure {`); count formation sites only (the
            // push literal and the two fail closures).
            if !production[..at].ends_with("struct ") {
                sites.push(at);
            }
            cursor = at + "SessionImportFailure {".len();
        }
        assert_eq!(
            sites.len(),
            3,
            "expected exactly the three production formation sites \
             (artifacts_failed + the two fail closures); update this guard \
             when the boundary itself changes: {sites:?}"
        );
        for &at in &sites {
            let block = &production[at..];
            let open = block.find('{').expect("the literal opens");
            let bytes = block.as_bytes();
            let mut depth = 0usize;
            let mut close = None;
            for (index, &byte) in bytes.iter().enumerate().skip(open) {
                match byte {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(index);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let close = close.expect("the literal must close");
            assert!(
                block[open..=close].contains("redact_storage_prefix"),
                "the SessionImportFailure site at byte {at} must fold its \
                 reason through redact_storage_prefix at the boundary"
            );
        }
    }

    /// 非 UTF-8 成员名拒绝（而非 lossy 改名）：不同的非法字节名经
    /// `to_string_lossy` 会折叠成同一 U+FFFD 目标，第二个成员同名原子
    /// 覆盖第一个（成员无声丢失）。
    #[cfg(unix)]
    #[test]
    fn import_rejects_non_utf8_member_names() {
        let (store, _lock, _env) = isolated_store();
        let archive = archive_with_raw_member_bytes(b"artifacts/\xFF\xFEbad.txt", b"payload");
        let error = store
            .import_archive(&archive)
            .expect_err("non-UTF-8 member name must fail the archive");
        assert!(
            format!("{error:#}").contains("not valid UTF-8"),
            "{error:#}"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// artifacts 目录名大小写必须精确：大小写不敏感文件系统（APFS/NTFS）
    /// 上 `Artifacts/x` 与 `artifacts/x` 落在同一目录，静默未知成员忽略会
    /// 让用户以为已归档的文件无声消失。
    #[test]
    fn import_rejects_case_variant_artifacts_directory() {
        let (store, _lock, _env) = isolated_store();
        for member in ["Artifacts/x.txt", "ARTIFACTS/x.txt"] {
            let archive = build_archive(&[(member, b"payload".as_slice())]);
            let error = store
                .import_archive(&archive)
                .expect_err("case-variant artifacts dir must fail the archive");
            assert!(
                format!("{error:#}").contains("different case"),
                "{member}: {error:#}"
            );
            let _ = std::fs::remove_file(&archive);
        }
    }

    /// Win32 尾点/尾空格剥离成员在解析期拒绝：`notes.` 落盘会与 `notes`
    /// 静默合并成同名覆盖。
    #[test]
    fn import_rejects_win32_tail_stripping_member_names() {
        let (store, _lock, _env) = isolated_store();
        for member in ["artifacts/notes.", "artifacts/notes "] {
            let archive = build_archive(&[(member, b"payload".as_slice())]);
            let error = store
                .import_archive(&archive)
                .expect_err("tail-dot/space member must fail the archive");
            assert!(
                format!("{error:#}").contains("invalid artifact member path"),
                "{member}: {error:#}"
            );
            let _ = std::fs::remove_file(&archive);
        }
    }

    /// 导出预扫描把记录本体计入同一张账本（导入侧把 session.json 计入
    /// 总量并受单成员上限）：不镜像的话超大记录仍会「导出成功、导入必拒」。
    #[test]
    fn export_prescan_counts_record_bytes_against_the_same_ledger() {
        let (_store, _lock, _env) = isolated_store();
        let dir = std::env::temp_dir().join(format!(
            "pinvou3-import-prescan-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir empty artifacts dir");
        // 单成员腿：记录本体超 512 MiB 上限（数值即可，无需落大文件）。
        let error = ensure_artifacts_exportable(Some(&dir), MAX_MEMBER_BYTES + 1, 0)
            .expect_err("oversized record must fail the pre-scan");
        assert!(
            format!("{error:#}").contains("session record exceeds"),
            "{error:#}"
        );
        // 总量腿：记录顶到总量上限 + 任一 artifact 文件即超 2 GiB 总账。
        std::fs::write(dir.join("small.txt"), b"x").expect("seed tiny artifact");
        let error = ensure_artifacts_exportable(Some(&dir), MAX_TOTAL_BYTES, 0)
            .expect_err("record at total cap leaves no room for artifacts");
        assert!(
            format!("{error:#}").contains("total import cap"),
            "{error:#}"
        );
        // 干净目录 + 适中记录照常放行（预扫描未误伤正常会话）。
        std::fs::remove_file(dir.join("small.txt")).expect("cleanup");
        ensure_artifacts_exportable(Some(&dir), 1024, 0).expect("clean pre-scan passes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 导出账本按档案实际携带的字节记账（r8 M3）：exporter 把 journal 长齐
    /// 后的内存会话 `to_string_pretty` 成 session.json，而 on-disk 记录可能
    /// 是无 journal 的裸导入产物（归档 ≈ 3× on-disk 而账本只记 2× → 导出
    /// 成功、导入必拒）。源码钉：`ensure_artifacts_exportable` 的 record_bytes
    /// 实参必须来自内存会话的序列化长度，不得回退为 on-disk stat。定位用
    /// 调用名 + 参数区（r9：实参换行由 rustfmt 决定，整行 needle 会随
    /// 重排失配——教训与 fork-guard 指纹层一致）。
    #[test]
    fn export_ledger_books_the_archived_serialization_length() {
        let source = include_str!("store.rs");
        let at = source
            .find("super::import::ensure_artifacts_exportable(")
            .unwrap_or_else(|| panic!("the export pre-scan call must exist"));
        let args_window = &source[at..at.saturating_add(400)];
        assert!(
            args_window.contains("artifacts_dir.as_deref()")
                && args_window.contains("record_bytes")
                && args_window.contains("manifest_metadata_bytes"),
            "the pre-scan call must book record bytes and the manifest metadata copy: {args_window:?}"
        );
        // r9：调用与 record 序列化之间插入了 manifest 元数据记账块
        // （manifest_metadata_bytes），窗口放宽到 1400 字符以覆盖。
        let window = &source[at.saturating_sub(1400)..at];
        assert!(
            window.contains("serde_json::to_string_pretty(&session)"),
            "the export ledger must book the archived serialization length, not the on-disk stat"
        );
        assert!(
            !window.contains("record_bytes = std::fs::metadata"),
            "the on-disk stat must not feed the ledger (journal-grown records archive ~2x larger)"
        );
    }

    /// 导出预扫描不再静默跳过不可读目录与非 UTF-8 文件名（exporter 稍后
    /// 会以含混错误失败，问题不在场时无从定位）。
    #[cfg(unix)]
    #[test]
    fn export_prescan_reports_unreadable_dirs_and_non_utf8_names() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        let (store, _lock, _env) = isolated_store();
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let artifacts = store
            .sessions_dir()
            .join(&source.metadata.id)
            .join("artifacts");
        std::fs::create_dir_all(&artifacts).expect("mkdir artifacts");
        let archive = std::env::temp_dir().join(format!(
            "pinvou3-prescan-utf8-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let non_utf8_name = std::ffi::OsStr::from_bytes(b"bad\xFFname.txt");
        // This leg's platform premise is a filesystem that accepts
        // arbitrary-byte names: ext4 accepts, while APFS/macOS and
        // name-restricting Linux filesystems (vfat/exFAT/NTFS-3G) reject
        // the name with EILSEQ or EINVAL. When the premise does not hold,
        // skip this leg loudly (same discipline as the root probe below);
        // the unreadable-dir leg keeps running.
        let non_utf8_seeded = match std::fs::write(artifacts.join(non_utf8_name), b"x") {
            Ok(()) => true,
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EINVAL) | Some(libc::EILSEQ)
                ) =>
            {
                eprintln!(
                    "skipped export_prescan_reports_unreadable_dirs_and_non_utf8_names (non-UTF-8 leg): the filesystem rejects non-UTF-8 names ({}), the platform precondition does not hold",
                    error
                );
                false
            }
            Err(error) => panic!("write non-utf8 artifact: {error}"),
        };
        if non_utf8_seeded {
            let error = store
                .export_archive(&source.metadata.id, &archive, true)
                .expect_err("non-UTF-8 artifact name must fail the export");
            assert!(
                format!("{error:#}").contains("not valid UTF-8"),
                "{error:#}"
            );
            let _ = std::fs::remove_file(&archive);
        }

        // 不可读子目录：预扫描必须指名，而非静默跳过。
        let locked = artifacts.join("locked");
        std::fs::create_dir_all(&locked).expect("mkdir locked");
        if non_utf8_seeded {
            std::fs::remove_file(artifacts.join(non_utf8_name)).expect("remove non-utf8 artifact");
        }
        let original = std::fs::metadata(&locked)
            .expect("stat")
            .permissions()
            .mode();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("chmod locked");
        if std::fs::read_dir(&locked).is_ok() {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(original))
                .expect("restore permissions");
            eprintln!(
                "skipped export_prescan_reports_unreadable_dirs_and_non_utf8_names (unreadable-dir leg): running as root, the 0o000 precondition does not hold"
            );
            return;
        }
        let error = store
            .export_archive(&source.metadata.id, &archive, true)
            .expect_err("unreadable dir must fail the pre-scan");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(original))
            .expect("restore permissions");
        assert!(format!("{error:#}").contains("cannot be read"), "{error:#}");
    }

    /// 导出预扫描镜像导入方的成员数上限：超限会话导出先行失败并指名。
    #[test]
    fn export_prescan_mirrors_member_count_cap() {
        let (store, _lock, _env) = isolated_store();
        let source = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let dir = store
            .sessions_dir()
            .join(&source.metadata.id)
            .join("artifacts");
        std::fs::create_dir_all(&dir).expect("mkdir artifacts");
        for index in 0..=MAX_MEMBER_COUNT {
            std::fs::write(dir.join(format!("f{index}.txt")), b"x").expect("seed artifact");
        }
        let archive = std::env::temp_dir().join(format!(
            "pinvou3-prescan-count-{}-{}.tar.xz",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let error = store
            .export_archive(&source.metadata.id, &archive, true)
            .expect_err("member-count bomb must fail the export");
        assert!(
            format!("{error:#}").contains("member-count import cap"),
            "{error:#}"
        );
        let _ = std::fs::remove_file(&archive);
    }

    /// The export prescan's member-count boundary is likewise an inclusive
    /// `>`: the existing export pin uses an over-shape at ledger cap+4, so
    /// a `>=` mutation stayed green (the same blind spot as the import
    /// side before its exact-cap pin). Pin both arms on the parameterized
    /// seam with a small cap — exactly `cap - GENERATED` artifacts must
    /// pass (the exporter's own members fill up the rest), and one more
    /// must be rejected.
    #[test]
    fn export_prescan_member_count_boundary_is_inclusive() {
        let base = std::env::temp_dir().join(format!(
            "pinvou3-export-pin-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let artifacts = base.join("artifacts");
        std::fs::create_dir_all(&artifacts).expect("mkdir artifacts");
        for index in 0..3 {
            std::fs::write(artifacts.join(format!("f{index}.txt")), b"x").expect("seed artifact");
        }
        let cap = 3 + GENERATED_MEMBER_COUNT;
        ensure_artifacts_exportable_with(Some(&artifacts), 64, 64, MAX_TOTAL_BYTES, cap)
            .expect("exactly (cap - GENERATED_MEMBER_COUNT) artifacts must pass the prescan");
        std::fs::write(artifacts.join("f3.txt"), b"x").expect("seed the 4th artifact");
        let error =
            ensure_artifacts_exportable_with(Some(&artifacts), 64, 64, MAX_TOTAL_BYTES, cap)
                .expect_err("one artifact past the inclusive cap must fail the prescan");
        assert!(format!("{error:#}").contains("member-count"), "{error:#}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Reparse-point 收口 helper 的直接单测（r9 minor）：canonicalize 故障
    /// 必须拒绝（fail-closed），不得折叠成跳过校验——原 `if let Ok` 实现
    /// 在父级无法解析时静默放行，包围校验失效。
    #[test]
    fn parent_containment_check_fails_closed_on_resolve_faults() {
        let base = std::env::temp_dir().join(format!(
            "pinvou3-import-contain-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let artifacts = base.join("sessions").join("sid1").join("artifacts");
        let inside = artifacts.join("sub");
        std::fs::create_dir_all(&inside).expect("mkdir inside");
        // 目录内父级放行。
        ensure_parent_resolves_inside_artifacts_dir(&inside, &artifacts)
            .expect("parent inside the artifacts dir must pass");
        // store 外父级拒绝。
        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).expect("mkdir outside");
        let error = ensure_parent_resolves_inside_artifacts_dir(&outside, &artifacts)
            .expect_err("parent outside the artifacts dir must be refused");
        assert!(
            format!("{error:#}").contains("resolves outside"),
            "{error:#}"
        );
        // canonicalize 故障（父级不存在——create_dir_all 与校验之间的竞态
        // 删除形态）拒绝而非跳过。
        let vanished = artifacts.join("race-deleted");
        let error = ensure_parent_resolves_inside_artifacts_dir(&vanished, &artifacts)
            .expect_err("unresolvable parent must be refused, not skipped");
        assert!(format!("{error:#}").contains("resolve"), "{error:#}");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 导出账本为 manifest.json 内嵌的整份元数据副本显式记账（r9 minor）：
    /// 标题无上界，>64 KiB 标题的副本字节不被 base 余量覆盖——近上限归档
    /// 仍会「导出成功、导入必拒」。参数化上限：不含元数据记账的旧账本
    /// 放行的字节组合，含记账的新账本必须拒绝。
    #[test]
    fn export_ledger_books_the_manifest_metadata_copy() {
        let dir = std::env::temp_dir().join(format!(
            "pinvou3-import-meta-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir empty artifacts dir");
        let (record, metadata, cap) = (460_000u64, 100_000u64, 1_000_000u64);
        // 旧账本口径（record×2 + base = 984_000 < 1_000_000）：放行。
        ensure_artifacts_exportable_with(Some(&dir), record, 0, cap, MAX_MEMBER_COUNT)
            .expect("ledger without the metadata term passes this combination");
        // 含元数据记账（+100_000 = 1_084_000）：必须拒绝。
        let error =
            ensure_artifacts_exportable_with(Some(&dir), record, metadata, cap, MAX_MEMBER_COUNT)
                .expect_err("metadata copy bytes must be booked against the ledger");
        assert!(
            format!("{error:#}").contains("total import cap"),
            "{error:#}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 提交窗重探（r9 锁窗重构）：暂存期间另一导入已落盘同一 id（赢家）
    /// 时，提交必须返回 skip-existing 且不得改写赢家记录。
    #[test]
    fn commit_staged_import_skips_when_record_appeared_after_staging() {
        let (store, _lock, _env) = isolated_store();
        let winner_archive = write_json_record(&store, "commitrace1");
        store.import_archive(&winner_archive).expect("winner lands");
        // 输家：同一 id、不同标题（改写标记）。
        let created = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create scratch");
        let mut session = store.load(&created.metadata.id).expect("load scratch");
        session.metadata.id = "commitrace1".into();
        session.metadata.title = "loser-staged".into();
        let outcome = commit_staged_import(&store, &session, &[], Ok(()), false);
        assert!(
            matches!(&outcome, ImportOutcome::SkippedExisting(id) if id == "commitrace1"),
            "{outcome:?}"
        );
        let winner = store.load("commitrace1").expect("winner intact");
        assert_ne!(
            winner.metadata.title, "loser-staged",
            "commit must not overwrite the record that won the race"
        );
    }

    /// 提交窗在场复核（r9 锁窗重构）：暂存与提交窗之间成员被外部移除时，
    /// 提交必须失败并按 persist 失败口径回滚，不得把指针写进空洞记录。
    #[test]
    fn commit_staged_import_fails_and_rolls_back_when_staged_member_vanishes() {
        let (store, _lock, _env) = isolated_store();
        let created = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create scratch");
        let mut session = store.load(&created.metadata.id).expect("load scratch");
        session.metadata.id = "commitvani1".into();
        // 暂存两个成员后移除其一（模拟无锁窗内的外部删除）。
        let artifacts = vec![
            ("kept.txt".to_string(), b"stay".to_vec()),
            ("vanished.txt".to_string(), b"gone".to_vec()),
        ];
        import_artifacts(&store, "commitvani1", &artifacts).expect("stage members");
        let session_dir = store.sessions_dir().join("commitvani1");
        std::fs::remove_file(session_dir.join("artifacts").join("vanished.txt"))
            .expect("remove member");
        let outcome = commit_staged_import(&store, &session, &artifacts, Ok(()), true);
        match &outcome {
            ImportOutcome::Failed(failure) => {
                assert!(failure.reason.contains("vanished"), "{:#}", failure.reason);
            }
            other => panic!("commit must fail on a vanished member, got {other:?}"),
        }
        assert!(
            !store.sessions_dir().join("commitvani1.json").exists(),
            "record must not persist when a staged member vanished"
        );
        assert!(
            !session_dir.exists(),
            "session dir created this run must be rolled back"
        );
    }

    /// 成员名控制字符转义（r9 minor）：pax 长名可携带 `\n`，逐字内插会把
    /// 任意换行注入 toast/日志；bail 消息里的成员名必须是转义形。
    #[test]
    fn import_error_messages_escape_control_chars_in_member_names() {
        let name = "artifacts/dup\nx.txt";
        let archive = build_archive(&[(name, b"first".as_slice()), (name, b"second".as_slice())]);
        let (store, _lock, _env) = isolated_store();
        let error = store
            .import_archive(&archive)
            .expect_err("duplicate members must fail the archive");
        let text = format!("{error:#}");
        assert!(
            text.contains("conflicts with artifacts/dup\\u{000A}x.txt"),
            "member name must be escaped in the message: {text:?}"
        );
        assert!(
            !text.contains('\n'),
            "control chars must not inject raw newlines into messages: {text:?}"
        );
    }
}
