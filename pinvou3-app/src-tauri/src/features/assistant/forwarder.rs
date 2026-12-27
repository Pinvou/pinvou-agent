//! Engine event forwarder: consumes the ACP event stream and converts it into
//! frontend chat events.
//!
//! The `spawn_event_forwarder` event loop extracted from engine.rs translates
//! engine AgentEvents one by one into Tauri emits + session state updates.
//! Child-task model recovery receipts are tracked by operation identity and
//! serialized to disk by an ordered background writer thread owned by this
//! forwarder, keeping the event loop off timeline write locks and synchronous
//! file IO. Imports and types from engine.rs are reused via `use super::*`.

use super::*;

use crate::features::assistant::engine_pool::{EnginePool, stamp_steer_generation};
use deepseek_tui::session_manager::SavedSession;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::mpsc::{self, Sender};

type RecoveryReceipt = deepseek_tui::core::events::RecoveryReceipt;
type ChildRecoveryKey = (String, String);
const MAX_SETTLED_CHILD_OPERATIONS: usize = 1024;
const MAX_PENDING_CHILD_OPERATIONS: usize = 256;
const MAX_REOPENABLE_ANONYMOUS: usize = 256;
const MAX_CHILD_RECOVERY_KEY_CHARS: usize = 128;
pub(super) const RECOVERY_PERSISTENCE_FLUSH_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(2);

/// Bound an agent/operation identity used as an in-memory map key. Long ids
/// keep a prefix plus a hash suffix so distinct huge keys stay distinct while
/// the index stays bounded.
fn bounded_identity_part(value: &str) -> String {
    if value.chars().count() <= MAX_CHILD_RECOVERY_KEY_CHARS {
        return value.to_string();
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    let prefix: String = value
        .chars()
        .take(MAX_CHILD_RECOVERY_KEY_CHARS - 17)
        .collect();
    format!("{prefix}:{:016x}", hasher.finish())
}

struct PendingChildRecovery {
    receipt: RecoveryReceipt,
    key: ChildRecoveryKey,
    anonymous: bool,
}

struct InsertWaitingOutcome {
    receipt: Option<RecoveryReceipt>,
    evicted_stopped: Vec<RecoveryReceipt>,
}

impl InsertWaitingOutcome {
    fn rejected() -> Self {
        Self {
            receipt: None,
            evicted_stopped: Vec::new(),
        }
    }
}

/// Waiting child recovery receipts keyed by `(agent_id, operation_id)` so two
/// concurrent operations on the same child agent never overwrite each other.
/// Receipts without an `operation_id` (tool/provider observer sites omit it)
/// get a best-effort per-agent synthesized identity stamped back onto the
/// receipt. Bounded tombstones are written ONLY for episode-final `recovered`
/// and `interrupted` receipt terminals and worker-terminal settlement
/// (`settle_agent_operations`), never for `cancelled`/`stopped` receipts
/// because CodeWhale can reopen the same `operation_id` after those.
#[derive(Default)]
struct ChildRecoveryReceipts {
    pending: BTreeMap<u64, PendingChildRecovery>,
    by_operation: HashMap<ChildRecoveryKey, u64>,
    by_agent: HashMap<String, BTreeSet<u64>>,
    next_pending_seq: u64,
    anonymous_counters: HashMap<String, u64>,
    /// Last non-tombstoning (`cancelled`/`stopped`) anonymous terminal per
    /// `(agent, turn)` so a genuine same-operation reopen reuses its card
    /// identity instead of minting a new synthetic id and leaving the closed
    /// card visible forever. Bounded at `MAX_REOPENABLE_ANONYMOUS` (256)
    /// entries; overflow evicts the smallest `(agent, turn)` key (not FIFO),
    /// and entries are consumed on reuse.
    reopenable_anonymous: BTreeMap<(String, Option<String>), (ChildRecoveryKey, u32)>,
    tombstones: BTreeMap<u64, ChildRecoveryKey>,
    tombstone_keys: HashSet<ChildRecoveryKey>,
    next_tombstone_seq: u64,
}

impl ChildRecoveryReceipts {
    fn new() -> Self {
        Self::default()
    }

    fn next_anonymous_identity(&mut self, agent_key: &str) -> String {
        loop {
            let counter = self
                .anonymous_counters
                .entry(agent_key.to_string())
                .or_default();
            *counter = counter.saturating_add(1);
            let candidate = format!("pinvou-anonymous-{}", *counter);
            let key = (agent_key.to_string(), candidate.clone());
            if !self.by_operation.contains_key(&key) && !self.tombstone_keys.contains(&key) {
                return candidate;
            }
        }
    }

    fn mark_settled_operation(&mut self, key: ChildRecoveryKey) {
        if !self.tombstone_keys.insert(key.clone()) {
            return;
        }
        let seq = self.next_tombstone_seq;
        self.next_tombstone_seq = self.next_tombstone_seq.saturating_add(1);
        self.tombstones.insert(seq, key);
        while self.tombstones.len() > MAX_SETTLED_CHILD_OPERATIONS {
            let Some((_, oldest)) = self.tombstones.pop_first() else {
                break;
            };
            self.tombstone_keys.remove(&oldest);
        }
    }

    fn remove_pending_seq(&mut self, seq: u64) -> Option<PendingChildRecovery> {
        let entry = self.pending.remove(&seq)?;
        self.by_operation.remove(&entry.key);
        if let Some(seqs) = self.by_agent.get_mut(&entry.key.0) {
            seqs.remove(&seq);
            if seqs.is_empty() {
                self.by_agent.remove(&entry.key.0);
            }
        }
        Some(entry)
    }

    /// Insert a new pending entry, returning `stopped` receipts for any
    /// oldest entries evicted by the pending cap so callers can close their
    /// live cards and persist the settlement instead of leaking them.
    fn insert_pending(
        &mut self,
        agent_key: String,
        key: ChildRecoveryKey,
        receipt: RecoveryReceipt,
        anonymous: bool,
    ) -> Vec<RecoveryReceipt> {
        let mut evicted_stopped = Vec::new();
        while self.pending.len() >= MAX_PENDING_CHILD_OPERATIONS {
            let Some(oldest_seq) = self.pending.keys().next().copied() else {
                break;
            };
            let Some(mut entry) = self.remove_pending_seq(oldest_seq) else {
                break;
            };
            entry.receipt.state = "stopped".into();
            entry.receipt.next_retry_at_ms = None;
            evicted_stopped.push(entry.receipt);
        }
        let seq = self.next_pending_seq;
        self.next_pending_seq = self.next_pending_seq.saturating_add(1);
        self.by_operation.insert(key.clone(), seq);
        self.by_agent.entry(agent_key).or_default().insert(seq);
        self.pending.insert(
            seq,
            PendingChildRecovery {
                receipt,
                key,
                anonymous,
            },
        );
        evicted_stopped
    }

    fn update_pending_receipt(
        &mut self,
        seq: u64,
        receipt: RecoveryReceipt,
    ) -> Option<RecoveryReceipt> {
        let entry = self.pending.get_mut(&seq)?;
        entry.receipt = receipt;
        Some(entry.receipt.clone())
    }

    /// Deterministic choice on `candidates` shared by anonymous continuation
    /// and settlement: highest `attempt <= receipt_attempt` (lowest seq on
    /// ties). Candidates strictly ahead of the receipt are never selected so
    /// an older terminal cannot close a newer active slot and suppress its
    /// later real settlement.
    fn select_anonymous_candidate(candidates: &[(u64, u32)], receipt_attempt: u32) -> Option<u64> {
        candidates
            .iter()
            .copied()
            .filter(|(_, attempt)| *attempt <= receipt_attempt)
            .min_by_key(|(seq, attempt)| (std::cmp::Reverse(*attempt), *seq))
            .map(|(seq, _)| seq)
    }

    /// Track a waiting child receipt under its operation identity. Missing
    /// `operation_id`s continue one existing same-turn anonymous candidate
    /// with `entry.attempt <= receipt.attempt`, chosen by the shared rule
    /// (covering same-attempt deadline extensions and unambiguous or ambiguous
    /// retries alike) instead of minting extra slots that one terminal cannot
    /// close. A fresh synthetic identity is minted only when no continuation
    /// candidate exists. Tombstoned operations (`recovered` or worker-terminal
    /// settlement) are rejected with `receipt: None`; rejection never inserts
    /// or evicts.
    fn insert_waiting(&mut self, mut receipt: RecoveryReceipt) -> InsertWaitingOutcome {
        let Some(agent_id) = receipt.agent_id.clone() else {
            return InsertWaitingOutcome::rejected();
        };
        let agent_key = bounded_identity_part(&agent_id);
        if let Some(operation_id) = receipt.operation_id.clone() {
            let key = (agent_key, bounded_identity_part(&operation_id));
            if self.tombstone_keys.contains(&key) {
                return InsertWaitingOutcome::rejected();
            }
            if let Some(&seq) = self.by_operation.get(&key) {
                return InsertWaitingOutcome {
                    receipt: self.update_pending_receipt(seq, receipt),
                    evicted_stopped: Vec::new(),
                };
            }
            let evicted_stopped = self.insert_pending(key.0.clone(), key, receipt.clone(), false);
            return InsertWaitingOutcome {
                receipt: Some(receipt),
                evicted_stopped,
            };
        }
        let candidates: Vec<(u64, u32)> = self
            .by_agent
            .get(&agent_key)
            .into_iter()
            .flatten()
            .filter_map(|&seq| {
                let entry = self.pending.get(&seq)?;
                (entry.anonymous
                    && entry.receipt.turn_id == receipt.turn_id
                    && entry.receipt.attempt <= receipt.attempt)
                    .then_some((seq, entry.receipt.attempt))
            })
            .collect();
        if let Some(seq) = Self::select_anonymous_candidate(&candidates, receipt.attempt) {
            if let Some(stamped_id) = self
                .pending
                .get(&seq)
                .and_then(|entry| entry.receipt.operation_id.clone())
            {
                receipt.operation_id = Some(stamped_id);
                return InsertWaitingOutcome {
                    receipt: self.update_pending_receipt(seq, receipt),
                    evicted_stopped: Vec::new(),
                };
            }
        }
        let reopen_key = (agent_key.clone(), receipt.turn_id.clone());
        let reopened =
            self.reopenable_anonymous
                .get(&reopen_key)
                .and_then(|(key, last_attempt)| {
                    (receipt.attempt > *last_attempt
                        && !self.by_operation.contains_key(key)
                        && !self.tombstone_keys.contains(key))
                    .then(|| key.clone())
                });
        if let Some(key) = reopened {
            self.reopenable_anonymous.remove(&reopen_key);
            let synthetic = key.1.clone();
            receipt.operation_id = Some(synthetic);
            let evicted_stopped = self.insert_pending(agent_key, key, receipt.clone(), true);
            return InsertWaitingOutcome {
                receipt: Some(receipt),
                evicted_stopped,
            };
        }
        let synthetic = self.next_anonymous_identity(&agent_key);
        receipt.operation_id = Some(synthetic.clone());
        let key = (agent_key.clone(), bounded_identity_part(&synthetic));
        let evicted_stopped = self.insert_pending(agent_key, key, receipt.clone(), true);
        InsertWaitingOutcome {
            receipt: Some(receipt),
            evicted_stopped,
        }
    }

    fn remember_reopenable_anonymous(
        &mut self,
        agent_key: String,
        turn_id: Option<String>,
        key: ChildRecoveryKey,
        attempt: u32,
    ) {
        self.reopenable_anonymous
            .insert((agent_key, turn_id), (key, attempt));
        while self.reopenable_anonymous.len() > MAX_REOPENABLE_ANONYMOUS {
            self.reopenable_anonymous.pop_first();
        }
    }

    /// Settle a non-waiting child receipt by removing the matching pending
    /// entry and stamping its identity onto the returned receipt. Round-final
    /// `recovered` and `interrupted` states write an operation tombstone:
    /// in pinned CodeWhale `interrupted` is round-final because the cached
    /// `OperationRecovery` budget is monotonic, so outer retry after non-429
    /// budget exhaustion immediately re-exhausts with `QuotaWindow` before
    /// any new HTTP attempt or `waiting` (`llm_client/mod.rs:1212-1244`,
    /// `client.rs:5221-5253`, `client.rs:5526-5535`), and other
    /// `interrupted` sites carry errors the outer loop aborts on.
    /// `cancelled` and `stopped` leave the operation admissible for reopening
    /// (genuine reopen after active timeout or transport stop with remaining
    /// budget); anonymous reopen reuses the same synthetic identity when the
    /// next waiting attempt advances on the same `(agent, turn)`.
    /// Anonymous terminals match only same-`turn_id` anonymous entries with
    /// `attempt <= receipt.attempt` by the shared selector and never create
    /// tombstones. Terminals with only ahead candidates or zero candidates
    /// return `None`: `upsertRecoveryNotice` in `model-recovery.js` matches
    /// cards strictly by `(agent_id, operation_id)`, while every anonymous
    /// `waiting` published here carries a synthetic `operation_id`, so an
    /// unstamped non-`recovered` terminal would create an orphan card and row
    /// (and an unstamped `recovered` an orphan row). Callers must skip both
    /// live publication and persistence when `None` is returned.
    fn settle_operation(&mut self, mut receipt: RecoveryReceipt) -> Option<RecoveryReceipt> {
        let Some(agent_id) = receipt.agent_id.clone() else {
            return Some(receipt);
        };
        let agent_key = bounded_identity_part(&agent_id);
        if let Some(operation_id) = receipt.operation_id.clone() {
            let key = (agent_key, bounded_identity_part(&operation_id));
            if let Some(&seq) = self.by_operation.get(&key) {
                let _ = self.remove_pending_seq(seq);
            }
            if matches!(receipt.state.as_str(), "recovered" | "interrupted") {
                self.mark_settled_operation(key);
            }
            return Some(receipt);
        }
        let candidates: Vec<(u64, u32)> = self
            .by_agent
            .get(&agent_key)
            .into_iter()
            .flatten()
            .filter_map(|&seq| {
                let entry = self.pending.get(&seq)?;
                (entry.anonymous && entry.receipt.turn_id == receipt.turn_id)
                    .then_some((seq, entry.receipt.attempt))
            })
            .collect();
        let seq = Self::select_anonymous_candidate(&candidates, receipt.attempt)?;
        let entry = self.remove_pending_seq(seq)?;
        if entry.anonymous && matches!(receipt.state.as_str(), "cancelled" | "stopped") {
            // Remember the settling TERMINAL's attempt as the reopen
            // threshold: the reuse guard admits `receipt.attempt >
            // last_attempt`, so storing the closed WAITING entry's attempt
            // would let a new-episode waiting at the terminal's own attempt
            // resurrect the closed card identity.
            self.remember_reopenable_anonymous(
                agent_key,
                entry.receipt.turn_id.clone(),
                entry.key.clone(),
                receipt.attempt,
            );
        }
        if let Some(synthetic) = entry.receipt.operation_id {
            receipt.operation_id = Some(synthetic);
        }
        Some(receipt)
    }

    /// Ordered live+persist publication batch for one `ModelRecovery` event.
    /// Evicted `stopped` receipts precede the new `waiting`; a suppressed
    /// anonymous terminal yields an empty batch so the caller loop performs
    /// neither `publish_recovery_receipt` (emit) nor writer `enqueue`.
    fn model_recovery_publications(&mut self, receipt: RecoveryReceipt) -> Vec<RecoveryReceipt> {
        if receipt.agent_id.is_none() {
            return vec![receipt];
        }
        if receipt.state == "waiting" {
            let outcome = self.insert_waiting(receipt);
            let mut publications = outcome.evicted_stopped;
            if let Some(receipt) = outcome.receipt {
                publications.push(receipt);
            }
            return publications;
        }
        self.settle_operation(receipt).into_iter().collect()
    }

    fn settle_agent_operations(
        &mut self,
        agent_id: &str,
        state: &'static str,
    ) -> Vec<RecoveryReceipt> {
        let agent_key = bounded_identity_part(agent_id);
        let seqs: Vec<u64> = self
            .by_agent
            .get(&agent_key)
            .map(|seqs| seqs.iter().copied().collect())
            .unwrap_or_default();
        let mut receipts = Vec::with_capacity(seqs.len());
        for seq in seqs {
            if let Some(entry) = self.remove_pending_seq(seq) {
                // Anonymous synthetic identities are never re-minted and are
                // never consulted by anonymous waiting admission, so keep the
                // bounded tombstone FIFO for named operations only.
                if !entry.anonymous {
                    self.mark_settled_operation(entry.key.clone());
                }
                self.reopenable_anonymous
                    .retain(|_, (key, _)| key != &entry.key);
                let mut receipt = entry.receipt;
                receipt.state = state.into();
                receipt.next_retry_at_ms = None;
                receipts.push(receipt);
            }
        }
        receipts
    }

    fn drain_stopped(&mut self) -> Vec<RecoveryReceipt> {
        let seqs: Vec<u64> = self.pending.keys().copied().collect();
        let mut receipts = Vec::with_capacity(seqs.len());
        for seq in seqs {
            if let Some(mut entry) = self.remove_pending_seq(seq) {
                entry.receipt.state = "stopped".into();
                entry.receipt.next_retry_at_ms = None;
                receipts.push(entry.receipt);
            }
        }
        receipts
    }

    fn pending_len(&self) -> usize {
        self.pending.len()
    }

    fn is_operation_settled(&self, agent_id: &str, operation_id: &str) -> bool {
        self.tombstone_keys.contains(&(
            bounded_identity_part(agent_id),
            bounded_identity_part(operation_id),
        ))
    }
}

enum RecoveryPersistenceJob {
    Receipt {
        receipt: RecoveryReceipt,
        /// Foreground turn group captured when the job was ADMITTED (the
        /// newest active turn queued for the session at that instant). The
        /// writer drains the queue asynchronously, and the forwarder's
        /// terminal handling (`finish_turn`) pops/advances the active-turn
        /// map independently before the flush; re-reading the map at write
        /// time could drop the receipt or attribute it to a newer turn.
        /// Child receipts stay on their stable `agent:<id>` group.
        foreground_turn_id: Option<String>,
    },
    Terminal {
        agent_id: String,
        status: &'static str,
    },
}

enum RecoveryWriterCommand {
    Job(RecoveryPersistenceJob),
    Flush(tokio::sync::oneshot::Sender<()>),
}

static SESSION_RECOVERY_WRITERS: std::sync::OnceLock<
    std::sync::Mutex<HashMap<String, Vec<tokio::sync::watch::Receiver<bool>>>>,
> = std::sync::OnceLock::new();

fn session_recovery_writers()
-> &'static std::sync::Mutex<HashMap<String, Vec<tokio::sync::watch::Receiver<bool>>>> {
    SESSION_RECOVERY_WRITERS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn recovery_writer_done(rx: &tokio::sync::watch::Receiver<bool>) -> bool {
    *rx.borrow() || rx.has_changed().is_err()
}

/// Await writers for `session_id` that are already draining after their sender
/// closed (abort/Drop or forwarder teardown), bounded by one shared budget.
/// Used by reclaim before `finish_turn`/`assistant_done` because an aborted
/// forwarder's detached `join()` does not itself make rows durable before
/// task reap. Writer threads never touch this registry lock.
pub(super) async fn flush_session_recovery_writers_bounded(
    session_id: &str,
    budget: std::time::Duration,
) -> bool {
    let receivers: Vec<tokio::sync::watch::Receiver<bool>> = {
        let mut map = session_recovery_writers()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut matched = Vec::new();
        map.retain(|key, list| {
            list.retain(|rx| !recovery_writer_done(rx));
            if key == session_id {
                matched = list.clone();
            }
            !list.is_empty()
        });
        matched
    };
    if receivers.is_empty() {
        return true;
    }
    let drain = async {
        for mut rx in receivers {
            let _ = rx.wait_for(|done| *done).await;
        }
    };
    if tokio::time::timeout(budget, drain).await.is_err() {
        eprintln!("[pinvou3-app] recovery writer drain timed out after {budget:?}");
        return false;
    }
    true
}

/// Single ordered writer for recovery timeline rows. The event loop only emits
/// live notices and enqueues rows; this dedicated blocking thread serializes
/// the global `scheduled_mutation` lock and file appends in FIFO order.
/// Durability before `assistant_done`/`chat:done` is provided by explicit
/// bounded flush barriers (`TurnComplete`, stream-stop `finalize` via
/// [`flush_async_bounded`](Self::flush_async_bounded), and reclaim's
/// [`flush_session_recovery_writers_bounded`]). Abort/Drop closes the sender
/// inline and hands `join()` to a detached teardown thread, which never blocks
/// a runtime worker and by itself does not guarantee durability before task
/// reap; the writer still signals `done` once its drain finishes so reclaim
/// can await it within a bounded budget.
struct RecoveryPersistence {
    sender: std::sync::Mutex<Option<Sender<RecoveryWriterCommand>>>,
    join: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    enqueue_error_logged: AtomicBool,
}

impl RecoveryPersistence {
    fn spawn(store: SessionStore, session_id: String) -> std::sync::Arc<Self> {
        Self::spawn_with(Some(session_id.clone()), move |job| match job {
            RecoveryPersistenceJob::Receipt {
                receipt,
                foreground_turn_id,
            } => {
                crate::features::assistant::timing::record_model_recovery_with_group(
                    &store,
                    &session_id,
                    &receipt,
                    foreground_turn_id.as_deref(),
                );
            }
            RecoveryPersistenceJob::Terminal { agent_id, status } => {
                crate::features::assistant::timing::record_agent_recovery_terminal(
                    &store,
                    &session_id,
                    &agent_id,
                    status,
                );
            }
        })
    }

    fn spawn_with<F>(session_id: Option<String>, mut persist: F) -> std::sync::Arc<Self>
    where
        F: FnMut(RecoveryPersistenceJob) + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel::<RecoveryWriterCommand>();
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        let join = match std::thread::Builder::new()
            .name("pinvou-recovery-persistence".into())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        RecoveryWriterCommand::Job(job) => persist(job),
                        RecoveryWriterCommand::Flush(reply) => {
                            let _ = reply.send(());
                        }
                    }
                }
                done_tx.send_replace(true);
            }) {
            Ok(handle) => Some(handle),
            Err(error) => {
                eprintln!("[pinvou3-app] failed to spawn recovery persistence writer: {error}");
                None
            }
        };
        if let (Some(sid), Some(_)) = (session_id, join.as_ref()) {
            let mut map = session_recovery_writers()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.entry(sid).or_default().push(done_rx);
            map.retain(|_, list| {
                list.retain(|rx| !recovery_writer_done(rx));
                !list.is_empty()
            });
        }
        std::sync::Arc::new(Self {
            sender: std::sync::Mutex::new(Some(sender)),
            join: std::sync::Mutex::new(join),
            enqueue_error_logged: AtomicBool::new(false),
        })
    }

    fn enqueue(&self, command: RecoveryWriterCommand) -> bool {
        let guard = self
            .sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sent = guard
            .as_ref()
            .is_some_and(|sender| sender.send(command).is_ok());
        if !sent
            && !self
                .enqueue_error_logged
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            eprintln!(
                "[pinvou3-app] recovery persistence writer enqueue failed; suppressing further enqueue errors for this writer"
            );
        }
        sent
    }

    fn enqueue_receipt(&self, receipt: &RecoveryReceipt) {
        self.enqueue_receipt_with_group(receipt, None);
    }

    fn enqueue_receipt_with_group(
        &self,
        receipt: &RecoveryReceipt,
        foreground_turn_id: Option<String>,
    ) {
        let _ = self.enqueue(RecoveryWriterCommand::Job(
            RecoveryPersistenceJob::Receipt {
                receipt: receipt.clone(),
                foreground_turn_id,
            },
        ));
    }

    fn enqueue_terminal(&self, agent_id: String, status: &'static str) {
        let _ = self.enqueue(RecoveryWriterCommand::Job(
            RecoveryPersistenceJob::Terminal { agent_id, status },
        ));
    }

    /// Unbounded queue barrier; production callers must use
    /// [`flush_async_bounded`](Self::flush_async_bounded) (or wrap this future
    /// in `tokio::time::timeout`) so a dead/slow disk never hangs terminal UI.
    async fn flush_async(&self) {
        let (reply, done) = tokio::sync::oneshot::channel();
        if self.enqueue(RecoveryWriterCommand::Flush(reply)) {
            let _ = done.await;
        }
    }

    async fn flush_async_bounded(&self, budget: std::time::Duration) {
        if tokio::time::timeout(budget, self.flush_async())
            .await
            .is_err()
        {
            eprintln!(
                "[pinvou3-app] recovery persistence flush timed out after {budget:?}; continuing to terminal emission"
            );
        }
    }
}

impl Drop for RecoveryPersistence {
    fn drop(&mut self) {
        // Close the queue first: the writer drains every accepted job in FIFO
        // order before `recv` returns `None`. Closing the sender is a cheap
        // non-blocking operation, so it may run inline (even on a runtime
        // worker); drain completion is signalled on `done_tx`.
        self.sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(handle) = self
            .join
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return;
        };
        // The join can block behind the timing-store mutation lock or
        // synchronous file IO. Drop may run on a tokio runtime worker when
        // the forwarder task is aborted (cancel/abort teardown), and a
        // synchronous join there stalls that worker for the whole drain.
        // Hand the wait to a dedicated blocking teardown thread instead;
        // dropping the JoinHandle on spawn failure detaches the writer
        // thread, which still drains every accepted job before exiting.
        let _ = std::thread::Builder::new()
            .name("pinvou-recovery-persistence-teardown".into())
            .spawn(move || {
                let _ = handle.join();
            });
    }
}

struct ChildRecoveryObservations<F: FnMut(&RecoveryReceipt)> {
    pending: ChildRecoveryReceipts,
    publish_stopped: F,
}

impl<F: FnMut(&RecoveryReceipt)> ChildRecoveryObservations<F> {
    fn publish_drained_stopped(&mut self) {
        for receipt in self.pending.drain_stopped() {
            (self.publish_stopped)(&receipt);
        }
    }

    /// Normal teardown: emit and enqueue stopped notices, then await a
    /// bounded flush of the ordered writer so remaining rows are durable
    /// before `assistant_done`/`chat:done` without hanging on a dead disk.
    async fn finalize(&mut self, persistence: &RecoveryPersistence) {
        self.publish_drained_stopped();
        persistence
            .flush_async_bounded(RECOVERY_PERSISTENCE_FLUSH_TIMEOUT)
            .await;
    }
}

impl<F: FnMut(&RecoveryReceipt)> Drop for ChildRecoveryObservations<F> {
    fn drop(&mut self) {
        // Reclaim can abort the forwarder without closing the event stream
        // normally. End its waiting notices without claiming the workers exited:
        // `publish_stopped` emits and enqueues `stopped` rows synchronously.
        // Dropping the last `RecoveryPersistence` afterwards only closes the
        // sender inline and hands `join()` to a detached teardown thread, so
        // durability before task reap relies on reclaim's bounded session
        // drain (`flush_session_recovery_writers_bounded`), not this drop.
        self.publish_drained_stopped();
    }
}

fn finish_child_recovery(
    observations: &mut ChildRecoveryReceipts,
    agent_id: &str,
    status: deepseek_tui::tools::subagent::AgentWorkerStatus,
) -> Vec<RecoveryReceipt> {
    use deepseek_tui::tools::subagent::AgentWorkerStatus as Status;
    if !status.is_terminal() {
        return Vec::new();
    }
    let state = match status {
        Status::Completed => "recovered",
        Status::Cancelled => "cancelled",
        _ => "stopped",
    };
    observations.settle_agent_operations(agent_id, state)
}

fn publish_model_recovery_event(
    app: &tauri::AppHandle,
    session_id: &str,
    receipt: &RecoveryReceipt,
) {
    let payload = json!({ "session_id": session_id, "error": "Rate limit exceeded: model recovery state changed", "model_recovery": receipt });
    let _ = app.emit("chat:transient_error", payload.clone());
    crate::features::remote_control::forward_app_event(app, "chat:transient_error", payload);
}

/// Emit the live recovery notice before enqueueing its durable timeline row.
/// The event loop never waits on the global timeline lock; the FIFO writer
/// keeps rows ordered and teardown flushes or joins it.
fn publish_recovery_receipt(
    app: &tauri::AppHandle,
    persistence: &RecoveryPersistence,
    session_id: &str,
    receipt: &RecoveryReceipt,
) {
    publish_model_recovery_event(app, session_id, receipt);
    // Capture the foreground turn group at ADMISSION time for a foreground
    // receipt; the writer runs asynchronously after the forwarder's terminal
    // handling may already have popped/advanced the active-turn map. Child
    // receipts (agent_id present) keep their own stable group.
    let foreground_turn_id = receipt
        .agent_id
        .is_none()
        .then(|| crate::features::assistant::timing::current_foreground_turn_id(session_id))
        .flatten();
    persistence.enqueue_receipt_with_group(receipt, foreground_turn_id);
}

/// Foreground receipts must belong to the turn this forwarder is displaying.
/// Child receipts persist under their own `agent:<id>` group and may carry the
/// origin turn id of an earlier/parallel turn, so the foreground turn filter
/// must not drop them.
fn model_recovery_is_for_current_turn(
    receipt: &RecoveryReceipt,
    current_turn_id: Option<&str>,
) -> bool {
    if receipt.agent_id.is_some() {
        return true;
    }
    !receipt
        .turn_id
        .as_deref()
        .is_some_and(|turn_id| current_turn_id != Some(turn_id))
}

/// Own persistence and notification on the blocking worker, rather than on
/// the cancellable forwarder awaiting it. Reclaim can retire queued saves;
/// once admitted, a save always publishes its exact durable revision before
/// the replacement engine can read its baseline.
fn persist_chat_snapshot(
    store: &SessionStore,
    session_id: &str,
    state: &ChatEngineState,
    writer_active: &AtomicBool,
    committed: impl FnOnce(&str, usize, usize),
) -> Result<Option<(SavedSession, Option<String>)>> {
    let mut revision = None;
    let saved = store.persist_chat_engine_state_with_commit(
        session_id,
        state,
        || writer_active.load(Ordering::Acquire),
        |saved| {
            revision = transcript_revision(&saved.messages).ok();
            if let Some(revision) = revision.as_deref() {
                committed(
                    revision,
                    saved.messages.len(),
                    count_context_updates(&saved.messages),
                );
            }
        },
    )?;
    Ok(saved.map(|saved| (saved, revision)))
}

/// [`persist_chat_snapshot`] for the optimistic admission fallback, which
/// has no engine snapshot: the revision-guarded display write and its
/// notification share one blocking transaction, and a writer retired before
/// admission is skipped — the reclaiming owner re-persists and publishes the
/// fallback itself.
fn persist_admitted_display_snapshot(
    store: &SessionStore,
    session_id: &str,
    baseline_revision: &str,
    display_message: Message,
    edit_last: bool,
    writer_active: &AtomicBool,
    committed: impl FnOnce(&str, usize, usize),
) -> Result<Option<(SavedSession, Option<String>)>> {
    let mut revision = None;
    let saved = store.persist_admitted_chat_display_with_commit(
        session_id,
        baseline_revision,
        display_message,
        edit_last,
        || writer_active.load(Ordering::Acquire),
        |saved| {
            revision = transcript_revision(&saved.messages).ok();
            if let Some(revision) = revision.as_deref() {
                committed(
                    revision,
                    saved.messages.len(),
                    count_context_updates(&saved.messages),
                );
            }
        },
    )?;
    Ok(saved.map(|saved| (saved, revision)))
}

/// Summary detail line for the persistent startup timeline describing a
/// terminal MCP session-boot receipt. `enabled_servers` counts only enabled
/// servers: disabled ones are configuration state, not boot participants, and
/// would make the `failed=` ratio unreadable. The startup channel redacts,
/// flattens, and bounds the returned string before writing, so this only
/// formats.
fn mcp_boot_summary_detail(
    session_id: &str,
    generation: u64,
    enabled_servers: usize,
    failure_count: usize,
) -> String {
    format!(
        "sid={session_id} generation={generation} servers={enabled_servers} failed={failure_count}"
    )
}

/// One startup-timeline detail line per failed server of a terminal MCP
/// session-boot event. A server counts as failed when it is enabled but did
/// not reach a ready connection; disabled servers are configuration state,
/// not boot failures. When the engine snapshot carries no error text the
/// reason is recorded as `unknown`; a server waiting on OAuth is flagged
/// `auth_required=true` so "needs login" stays distinguishable from "broken".
fn mcp_boot_failure_details(
    session_id: &str,
    generation: u64,
    snapshot: &deepseek_tui::mcp::McpManagerSnapshot,
) -> Vec<String> {
    snapshot
        .servers
        .iter()
        .filter(|server| server.enabled && !server.connected)
        .map(|server| {
            let auth_flag = if server.auth_required {
                " auth_required=true"
            } else {
                ""
            };
            format!(
                "sid={session_id} generation={generation} server={}{auth_flag} error={}",
                server.name,
                server.error.as_deref().unwrap_or("unknown"),
            )
        })
        .collect()
}

/// Volatility-stripped identity of a receipt's failure set: one
/// `(server, auth_required, error)` triple per enabled-but-unconnected
/// server. The engine stamps every receipt with a fresh generation, so the
/// rendered lines can never be compared across turns; the signature is what
/// actually identifies "the same failures again".
fn mcp_boot_failure_signature(
    snapshot: &deepseek_tui::mcp::McpManagerSnapshot,
) -> Vec<(String, bool, String)> {
    let mut signature: Vec<(String, bool, String)> = snapshot
        .servers
        .iter()
        .filter(|server| server.enabled && !server.connected)
        .map(|server| {
            (
                server.name.clone(),
                server.auth_required,
                server
                    .error
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
            )
        })
        .collect();
    // Sorted before the equality compare in `mcp_boot_persistence`, so only
    // content changes count as "changed" and trigger a re-persist. The engine
    // already orders its snapshot by server name; the sort here is a local
    // invariant that keeps the dedupe decision correct regardless of that
    // upstream ordering, instead of silently depending on it.
    signature.sort();
    signature
}

/// Decide what a terminal MCP session-boot receipt persists to the startup
/// timeline: `Some((summary line, per-server failure lines))` for a finished
/// boot whose failure set differs from `last_persisted_failure_set`, `None`
/// for progress events, for boots where every enabled server reached a ready
/// connection, and for receipts repeating the failure set that was already
/// persisted. The engine emits a terminal receipt on every real turn (the
/// turn registry refresh reconnects and re-reports), so without the dedupe a
/// session with one persistently broken server would append near-identical
/// lines to `startup.log` on every turn; a healthy boot clears the memory so
/// a later re-failure persists again. Unit-tested in isolation, and exercised
/// together with the persistence glue through
/// `record_mcp_session_boot` (see that function for the coverage boundary).
fn mcp_boot_persistence(
    session_id: &str,
    generation: u64,
    finished: bool,
    snapshot: &deepseek_tui::mcp::McpManagerSnapshot,
    last_persisted_failure_set: &mut Option<Vec<(String, bool, String)>>,
) -> Option<(String, Vec<String>)> {
    if !finished {
        return None;
    }
    let failure_set = mcp_boot_failure_signature(snapshot);
    if failure_set.is_empty() {
        // Healthy boot: forget the previously persisted failures so a later
        // re-failure of the same servers persists again.
        *last_persisted_failure_set = None;
        return None;
    }
    if last_persisted_failure_set.as_ref() == Some(&failure_set) {
        return None;
    }
    let failures = mcp_boot_failure_details(session_id, generation, snapshot);
    let enabled_servers = snapshot.servers.iter().filter(|s| s.enabled).count();
    *last_persisted_failure_set = Some(failure_set);
    Some((
        mcp_boot_summary_detail(session_id, generation, enabled_servers, failures.len()),
        failures,
    ))
}

/// The `Event::McpSessionBoot` arm's body: destructure the event and, for a
/// terminal receipt, decide whether it persists (`mcp_boot_persistence`) and
/// write it to the startup timeline (`persist_mcp_boot_receipt`). Takes the
/// whole event so the field forwarding the arm used to do by hand — the one
/// production step between the engine event and the persistence decision — is
/// part of this function and exercised against the real `startup.log` by
/// `mcp_boot_receipt_persists_through_the_startup_timeline`. The remaining
/// untested seam is the one-line `match` arm that hands the event over here.
fn record_mcp_session_boot(
    session_id: &str,
    event: &deepseek_tui::core::events::Event,
    last_persisted_failure_set: &mut Option<Vec<(String, bool, String)>>,
) {
    let Event::McpSessionBoot {
        generation,
        snapshot,
        finished,
        ..
    } = event
    else {
        // Unreachable from the only production call site (the arm
        // pre-matches the variant); surface future mis-wiring loudly in
        // debug builds instead of silently dropping the receipt.
        debug_assert!(
            false,
            "record_mcp_session_boot called with a non-McpSessionBoot event"
        );
        return;
    };
    // Same enabled-only denominator the persisted summary uses.
    let enabled_total = snapshot.servers.iter().filter(|s| s.enabled).count();
    if let Some((summary, failure_details)) = mcp_boot_persistence(
        session_id,
        *generation,
        *finished,
        snapshot,
        last_persisted_failure_set,
    ) {
        persist_mcp_boot_receipt(
            session_id,
            *generation,
            &summary,
            &failure_details,
            enabled_total,
        );
    } else {
        log::debug!(
            "[pinvou3][chat] mcp session boot sid={} generation={} finished={}",
            session_id,
            generation,
            finished
        );
    }
}

/// Turn a `mcp_boot_persistence` verdict into startup-timeline writes (the
/// persistence half of `record_mcp_session_boot`).
fn persist_mcp_boot_receipt(
    session_id: &str,
    generation: u64,
    summary: &str,
    failure_details: &[String],
    enabled_total: usize,
) {
    log::warn!(
        "[pinvou3][chat] mcp session boot sid={} generation={} failed={}/{}",
        session_id,
        generation,
        failure_details.len(),
        enabled_total
    );
    crate::platform::startup::mark_with_detail("rust", "mcp_session_boot:finished", summary);
    for detail in failure_details {
        crate::platform::startup::mark_with_detail(
            "rust",
            "mcp_session_boot:server_failed",
            detail,
        );
    }
}

/// Build the `chat:tool_end` payload emitted to Tauri and remote control.
///
/// `metadata` is forwarded verbatim, so a failed shell
/// (`ToolError::ExecutionFailed`) delivers its structured facts as a JSON
/// object. Frontend consumers currently read only
/// `task_id`/`backgrounded`/`status` and `safety_level`/`blocked`; this helper
/// guarantees event-payload delivery rather than a new shell-card UI.
fn tool_end_payload(
    session_id: &str,
    id: &str,
    name: &str,
    output: String,
    success: bool,
    metadata: Option<serde_json::Value>,
) -> serde_json::Value {
    json!({
        "session_id": session_id,
        "id": id,
        "name": name,
        "output": output,
        "success": success,
        "metadata": metadata,
    })
}

/// 后台 task：持续读 rx_event 转 Tauri emit。
///
/// 关键点：监听 `Event::ApprovalRequired` 并主动 `approve_tool_call`。
/// 注意底座语义：`auto_approve = true` 时 `registered_tool_approval_required`
/// 会直接**旁路**可绕过的 Required 审批、不发事件（turn_loop.rs，非绕过名单仅
/// rlm_eval / rlm / start_mcp_server）。因此本臂对普通会话只在 auto_approve 关闭的
/// 场景（例如定时任务按 profile）收到事件；普通会话仍沿用既有批准策略。
///
/// Plan ready 触发：监听 `update_plan` 工具结果 + TurnComplete，
/// 若 active session mode=Plan + 本 turn 调过 update_plan + plan 非空 →
/// 登记待决 plan（PlanPhase 已砍，不设 phase）+ emit `chat:plan_ready` 含 plan snapshot。
///
/// **多引擎并发**:每个 session 一个独立 engine + 一个独立 forwarder,所以这里捕获
/// 的 `session_id` 唯一标识本 forwarder 服务的 session。**所有 emit 的 payload 都带
/// `session_id`**,前端按它把事件分流到对应 session 的缓冲;TurnComplete 里的 mode
/// 判据(plan_ready)也全部基于本 `session_id`,不再读全局 `store.active_id()`
/// (并发下 active 会变,读全局会把判据算到错误 session 上)。返回 forwarder 的
/// `JoinHandle`,EnginePool 回收 session 时 `abort()` 它。
pub(crate) fn spawn_event_forwarder(
    app: AppHandle,
    handle: EngineHandle,
    store: SessionStore,
    bridge: Pinvou3Bridge,
    execution_workspace: PathBuf,
    instance_workspace_generation: Option<u64>,
    session_id: String,
    turn_events: broadcast::Sender<EngineTurnSignal>,
    scheduled_profile: Option<ScheduledRunProfile>,
    scheduled_base_total_tokens: Option<u64>,
    scheduled_unattended: Arc<AtomicBool>,
    turn_lifecycle: Arc<TurnLifecycle>,
    shell_manager: SharedShellManager,
    turn_shell_tasks: TurnShellTaskRegistry,
    steer_id_generation: u64,
    transcript_writer_active: Arc<AtomicBool>,
) -> tauri::async_runtime::JoinHandle<()> {
    let approve_handle = handle.clone();
    let plan_tracker: Arc<Mutex<TurnPlanTracker>> =
        Arc::new(Mutex::new(TurnPlanTracker::default()));
    let shell_output = crate::features::assistant::shell_output::ShellOutputMonitor::spawn(
        app.clone(),
        &shell_manager,
        session_id.clone(),
    );
    tauri::async_runtime::spawn(async move {
        let mut tool_inputs: std::collections::HashMap<String, (String, serde_json::Value)> =
            std::collections::HashMap::new();
        // This instance's emitting workspace generation (reviews JensenChen28 5764675531 and zhuowp
        // 5766212059/5766526920, semantics per round-4 P2 sub-gap a): the forwarder runs one task per engine
        // incarnation, and **at spawn time** the caller captures that instance's identity generation at the same
        // synchronous point that pins `engine_config.workspace`, passing it in
        // with spawn (parameter, signature above). The async body must not read `workspace_generation`
        // live — the task's first execution may already be past the rebind bind-commit-point
        // generation advance, and a live read then would stamp the directory-A cold-start instance with generation B,
        // letting card raises and decisions pass the atomic comparison and write the old directory's grants/denials into new-generation memory. The card-raise
        // registration (ApprovalRequired → record) carries the passed-in identity generation; decision writes do the
        // atomic invalidation comparison against the card's registered generation (remember_grant/denial): the old instance's cards are refused
        // whole under the new generation (fail-safe re-ask), while the new instance's (new cwd) cards carry
        // the advanced generation and land as usual.
        let mut turn_tracker = TurnCompletionTracker::default();
        let mut scheduled_engine_total_tokens = 0_u64;
        let mut scheduled_persistence_error: Option<String> = None;
        // The snapshot is Arc-shared: the full transcript carried by the
        // SessionUpdated event is no longer deep-copied just to retain the
        // terminal snapshot; TurnComplete only clones the Arc.
        let mut latest_chat_engine_state: Option<Arc<ChatEngineState>> = None;
        let mut chat_persistence_error: Option<String> = None;
        // Transcript revision cache of the last successfully persisted
        // snapshot: Some only while "the latest snapshot persisted cleanly
        // and no newer snapshot has arrived since". The terminal arm uses it
        // to detect that the terminal persist would write content identical
        // to the last per-message persist, skip the duplicate write, and
        // reuse the revision (see the TurnComplete arm); any newer snapshot,
        // persist failure, or hash failure clears it.
        let mut last_persisted_chat_revision: Option<String> = None;
        let mut active_transcript_seen = false;
        // Last parent-request input the engine reported for the live turn,
        // from this session's most recent parent `TurnUsage` event.
        // `TurnComplete` usage is the billing aggregate
        // (`TurnContext::add_usage` sums input_tokens over every request of
        // the turn), so the frontend usage meter must skip it on
        // multi-request turns and needs the per-request value to stay live:
        // chat:usage fires once per turn, and any tool call of that turn
        // latches the bridge's cumulative-input guard until the next send —
        // without this field the meter only ever refreshed through a
        // compaction. Parent requests are told apart from the other
        // TurnUsage producers by `request_ms`: the parent emission always
        // sets `Some`, while reviewer consults and programmatic REPL-child
        // folds set `None` — and either can be the LAST TurnUsage of a
        // normally-completing turn (an inline REPL FINAL fold breaks right
        // after its fold; a guardian review of the final tool batch is left
        // last by the terminal step-loop breaks; a cancel landing in the
        // same window does the same on any turn), so the tracker must ignore
        // them and keep the last parent value. Subagent usage rides
        // SubAgentMailbox, never TurnUsage.
        let mut latest_reported_input_tokens: Option<u32> = None;
        // A typed preflight rejection completes the admitted lifecycle without
        // changing engine history. Preserve that distinction through
        // `chat:done` so the UI rolls back its optimistic edit.
        let mut active_operation_rejected = false;
        // app 侧自测推理指标累加器(TTFT/生成速度/累计tokens/KV)。try_state:headless
        // harness / 测试可能没 manage MonitorState,拿不到就整块跳过,不 panic。
        let self_metrics = app
            .try_state::<crate::features::monitor::MonitorState>()
            .map(|s| s.self_metrics());
        // Manual-compaction in-flight flag (review #484 round-18 M2): compact_now
        // sets it at enqueue; this forwarder clears it on terminal compaction
        // events (the Started arm re-sets it idempotently). Compaction takes no
        // turn reservation, so the turn-side busy probe cannot see it — the event
        // source must do this teardown, or align's busy fence would misjudge forever.
        // try_state: headless harness / tests may not manage EnginePool — skip when
        // absent; engine reclamation also removes the entry, leaving no sticky busy
        // flag (same defensive shape as self_metrics above).
        let engine_pool = app
            .try_state::<EnginePool>()
            .map(|pool| pool.inner().clone());
        let mut current_turn_id: Option<String> = None;
        let recovery_persistence = RecoveryPersistence::spawn(store.clone(), session_id.clone());
        let stop_app = app.clone();
        let stop_persistence = recovery_persistence.clone();
        let stop_session_id = session_id.clone();
        let mut child_recovery_observations = ChildRecoveryObservations {
            pending: ChildRecoveryReceipts::new(),
            publish_stopped: move |receipt| {
                publish_recovery_receipt(&stop_app, &stop_persistence, &stop_session_id, receipt);
            },
        };
        let mut startup_first_output_recorded = false;
        // Dedupe memory for MCP boot receipts: the engine re-reports on every
        // real turn, so only failure-set changes are persisted (see
        // `mcp_boot_persistence`). The memory lives per forwarder task, i.e.
        // per engine incarnation: an evicted or rebuilt engine starts with a
        // fresh forwarder, so a persistent failure re-persists once per engine
        // rebuild (bounded per lifecycle), not per turn.
        let mut last_mcp_boot_failure_set: Option<Vec<(String, bool, String)>> = None;
        #[cfg(feature = "benchmark-hooks")]
        let mut first_delta_done: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        #[cfg(feature = "benchmark-hooks")]
        let mut benchmark_tool_started_at: std::collections::HashMap<
            String,
            std::time::Instant,
        > = std::collections::HashMap::new();
        let mut rx = handle.rx_event.write().await;
        while let Some(event) = rx.recv().await {
            match event {
                Event::TurnStarted {
                    turn_id,
                    submission_id,
                    ..
                } => {
                    startup_first_output_recorded = false;
                    // New turn owns the occupancy window: a turn where the
                    // provider never reported usage must not inherit the
                    // previous turn's value (the payload field stays null and
                    // the frontend keeps its last good number).
                    latest_reported_input_tokens = None;
                    // Publish admission from the authoritative engine event,
                    // before this serial forwarder can observe any delta or
                    // terminal event for the same turn. Reclaim uses the same
                    // emission gate, so it cannot overtake this pair.
                    let admitted =
                        turn_lifecycle.emit_started_admission(&app, &session_id, turn_id.clone());
                    // 消费 pending_cancel（无论 admitted 与否，防止跨轮泄漏）。
                    // The engine has already installed this turn's bound
                    // token before `TurnStarted` runs; if a cancel armed its
                    // marker earlier, the replayed cancel now hits this
                    // turn's active token.
                    // pending_cancel carries the arming-time epoch, steer
                    // disposition mode, and submission correlation token:
                    // only an arriving `TurnStarted` that echoes the armed
                    // submission token consumes the replay here — a stale arm
                    // from another submission can never match (#254), and
                    // the arming-time epoch is deliberately not consulted,
                    // because an unrelated autonomous turn can run its full
                    // start→terminal lifecycle inside the target's
                    // submit→TurnStarted window and advance the epoch before
                    // the target's own echo arrives (issue #254 review
                    // round). The replay must call cancel_with_mode with the
                    // arming-time mode — the mode-less cancel() hard-codes
                    // StopDropInbox and would lose ⚡'s keepInbox semantics on
                    // the replay path. The host app stamps every
                    // submitted op with a correlation id — echoed back
                    // verbatim by the foundation — and leaves
                    // runtime self-started turns (idle sub-agent completion /
                    // shell wake / goal continuation) untagged, so a
                    // self-started follow-up whose `TurnStarted` overtakes
                    // the submitted turn's can neither consume the replay nor
                    // redirect its cancel onto itself; the replay stays armed
                    // until the submitted turn's own `TurnStarted` arrives.
                    let pending_cancel =
                        turn_lifecycle.take_pending_cancel(submission_id.as_deref());
                    if !admitted {
                        continue;
                    }
                    if let Some((_, mode)) = pending_cancel {
                        // Replay bound to the engine slot's turn identity
                        // (issue #254): by the time `TurnStarted` arrives the
                        // engine has installed this turn's fresh token, so
                        // the replay hits exactly this turn's active token.
                        // If the engine self-started yet another turn inside
                        // this narrow window (a self-started continuation
                        // chain), the slot identity no longer matches,
                        // `cancel_turn` returns false and the replay is
                        // dropped wholesale — the old turn's stop does not
                        // chase the newer turn, and no steer disposition or
                        // cancel reason is published for it either.
                        let replayed = approve_handle.cancel_turn(
                            &turn_id,
                            deepseek_tui::core::engine::CancelReason::User,
                            mode,
                        );
                        if !replayed {
                            // Arbitration, not failure: the slot moved on to
                            // a newer turn, which is the designed wholesale
                            // drop — debug-level so field logs stay quiet.
                            log::debug!(
                                "[pinvou3][chat] stop replay dropped: slot no longer holds turn {turn_id} (sid={session_id})"
                            );
                        }
                    }
                    active_transcript_seen = false;
                    active_operation_rejected = false;
                    chat_persistence_error = None;
                    current_turn_id = Some(turn_id.clone());
                    if let Err(error) = turn_shell_tasks.bind_or_prepare_turn(&turn_id).await {
                        log::error!(
                            "[pinvou3][chat] failed to bind shell task scope sid={} turn={}: {error:#}",
                            session_id,
                            turn_id
                        );
                    }
                    let _ = turn_events.send(turn_tracker.on_started(turn_id));
                    // 本轮起始打点(TTFT 起点)。底座已发此事件,原先落 `_` 被忽略。
                    if let Some(m) = &self_metrics {
                        m.on_turn_started(&session_id);
                    }
                    #[cfg(feature = "benchmark-hooks")]
                    if crate::features::assistant::timing::eval_observation_enabled(&session_id) {
                        crate::features::assistant::timing::record_engine_turn_started(&session_id);
                    }
                }
                Event::MessageDelta { content, .. } => {
                    if !content.is_empty() && !startup_first_output_recorded {
                        crate::features::assistant::timing::record_first_output(&session_id);
                        startup_first_output_recorded = true;
                    }
                    #[cfg(feature = "benchmark-hooks")]
                    if crate::features::assistant::timing::eval_observation_enabled(&session_id) {
                        crate::features::assistant::timing::record_first_message_delta(&session_id);
                        if let Some(turn_id) = &current_turn_id {
                            if first_delta_done.insert(turn_id.clone()) {
                                crate::features::assistant::timing::record_milestone(
                                    &session_id,
                                    "first_delta",
                                );
                            }
                        }
                    }
                    if let Some(m) = &self_metrics {
                        m.on_message_delta(&session_id, content.chars().count());
                    }
                    crate::features::memory::append_turn_assistant(&session_id, &content);
                    let payload = json!({ "session_id": session_id, "text": content });
                    let _ = app.emit("chat:delta", payload.clone());
                    crate::features::remote_control::forward_app_event(&app, "chat:delta", payload);
                }
                Event::ThinkingStarted { index } => {
                    let payload = json!({ "session_id": session_id, "index": index });
                    let _ = app.emit("chat:reasoning_start", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:reasoning_start",
                        payload,
                    );
                }
                Event::ThinkingDelta { index, content } => {
                    // 只转发底座已经识别为 ThinkingDelta 的独立思考内容。普通
                    // MessageDelta 不做启发式猜测，避免把最终回答误折叠成思考。
                    let payload =
                        json!({ "session_id": session_id, "index": index, "text": content });
                    let _ = app.emit("chat:reasoning_delta", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:reasoning_delta",
                        payload,
                    );
                }
                Event::ThinkingComplete { index } => {
                    let payload = json!({ "session_id": session_id, "index": index });
                    let _ = app.emit("chat:reasoning_done", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:reasoning_done",
                        payload,
                    );
                }
                Event::ToolCallStarted { id, name, input } => {
                    #[cfg(feature = "benchmark-hooks")]
                    if crate::features::assistant::timing::eval_observation_enabled(&session_id) {
                        benchmark_tool_started_at.insert(id.clone(), std::time::Instant::now());
                        crate::features::assistant::timing::record_tool_started(&session_id, &name);
                        crate::features::assistant::timing::record_milestone_meta(
                            &session_id,
                            "tool_call_started",
                            json!({ "tool_name": &name, "tool_id": &id }),
                        );
                    }
                    if let Some(m) = &self_metrics {
                        m.on_tool(&session_id); // 本轮有工具 → 收尾跳过 TTFT/TPS(D2)
                    }
                    crate::features::memory::record_turn_tool_start(&session_id, &name, &input);
                    shell_output.tool_started(&id, &name, &input);
                    tool_inputs.insert(id.clone(), (name.clone(), input.clone()));
                    let payload =
                        json!({ "session_id": session_id, "id": id, "name": name, "args": input });
                    let _ = app.emit("chat:tool_start", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:tool_start",
                        payload,
                    );
                }
                Event::ToolCallComplete { id, name, result } => {
                    #[cfg(feature = "benchmark-hooks")]
                    if crate::features::assistant::timing::eval_observation_enabled(&session_id) {
                        let elapsed_ms = benchmark_tool_started_at.remove(&id).map(|started| {
                            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
                        });
                        crate::features::assistant::timing::record_milestone_meta(
                            &session_id,
                            "tool_call_completed",
                            json!({
                                "tool_name": &name,
                                "tool_id": &id,
                                "elapsed_ms": elapsed_ms,
                            }),
                        );
                    }
                    // 携带 metadata：失败工具保留结构化字段，前端也据此识别
                    // careful hook 拦截 (safety_level=="dangerous")。
                    let (output, success, metadata) = tool_call_result_parts(result);
                    #[cfg(feature = "benchmark-hooks")]
                    if crate::features::assistant::timing::eval_observation_enabled(&session_id) {
                        crate::features::assistant::timing::record_tool_completed(
                            &session_id,
                            &name,
                            success,
                        );
                    }
                    let background_task_id =
                        if crate::features::assistant::shell_output::is_shell_execution_tool(&name)
                            && metadata
                                .as_ref()
                                .and_then(|value| value.get("status"))
                                .and_then(serde_json::Value::as_str)
                                == Some("Running")
                        {
                            metadata
                                .as_ref()
                                .and_then(|value| value.get("task_id"))
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        } else {
                            None
                        };
                    if let (Some(turn_id), Some(task_id)) =
                        (current_turn_id.as_deref(), background_task_id.as_deref())
                    {
                        if !turn_shell_tasks.register_task(turn_id, task_id) {
                            log::warn!(
                                "[pinvou3][chat] shell task has no root-turn scope sid={} turn={} task={}",
                                session_id,
                                turn_id,
                                task_id
                            );
                        }
                    }
                    shell_output.tool_completed(&id, background_task_id.as_deref());
                    let tracked_input = tool_inputs
                        .remove(&id)
                        .map(|(_, input)| input)
                        .unwrap_or(serde_json::Value::Null);
                    if success {
                        if let Some(profile) = scheduled_profile.as_ref() {
                            let artifact_store = store.clone();
                            let artifact_session_id = session_id.clone();
                            let artifact_workspace = profile.workspace.clone();
                            let artifact_name = name.clone();
                            let artifact_input = tracked_input.clone();
                            let artifact_output = output.clone();
                            match tokio::task::spawn_blocking(move || {
                                persist_successful_tool_artifact(
                                    &artifact_store,
                                    &artifact_session_id,
                                    &artifact_workspace,
                                    &artifact_name,
                                    &artifact_input,
                                    &artifact_output,
                                )
                            })
                            .await
                            {
                                Ok(Ok(_)) => {}
                                Ok(Err(error)) => eprintln!(
                                    "[pinvou3-app] scheduled artifact persistence skipped: {error:#}"
                                ),
                                Err(error) => eprintln!(
                                    "[pinvou3-app] scheduled artifact persistence task failed: {error}"
                                ),
                            }
                        }
                    }
                    crate::features::memory::record_turn_tool_complete(
                        &session_id,
                        &name,
                        &tracked_input,
                        success,
                    );
                    // Plan 类工具结果：标记 + 缓存 snapshot（两层）+ 实时 emit 给前端 chip 进度区
                    if success
                        && (name == "update_plan"
                            || name == "checklist_write"
                            || name == "todo_write")
                    {
                        let mut tracker = plan_tracker.lock();
                        tracker.plan_tool_used = true;
                        // 上游格式："Plan/Todo ... updated: ...\n{json}"——切第一个 '\n' 后是 json
                        if let Some(json_part) = output.find('\n').map(|i| &output[i + 1..]) {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(json_part) {
                                if name == "update_plan" {
                                    tracker.last_plan_snapshot = Some(v);
                                } else {
                                    tracker.last_todos_snapshot = Some(v);
                                }
                            }
                        }
                        // emit chat:plan_snapshot 实时更新 chip 进度——跟 plan_ready 解耦,
                        // 后者是状态转移信号(Planning→Ready 弹卡片),这个是数据更新信号(刷新 chip)。
                        // **只 emit 本次工具改的那个 snapshot**,另一个置 null——这样前端只更新对应
                        // 的时间戳,pickProgressItems 才能正确按时间挑最新的(否则两个 ts 总相等)。
                        let (plan_emit, todos_emit) = if name == "update_plan" {
                            (tracker.last_plan_snapshot.clone(), None)
                        } else {
                            (None, tracker.last_todos_snapshot.clone())
                        };
                        drop(tracker);
                        let payload = json!({
                            "session_id": session_id,
                            "plan_snapshot": plan_emit,
                            "todos_snapshot": todos_emit,
                        });
                        let _ = app.emit("chat:plan_snapshot", payload.clone());
                        crate::features::remote_control::forward_app_event(
                            &app,
                            "chat:plan_snapshot",
                            payload,
                        );
                    }
                    let payload =
                        tool_end_payload(&session_id, &id, &name, output, success, metadata);
                    // request_user_input 收口：submit/cancel 已由底座转为工具结果。
                    if name == "request_user_input" {
                        crate::features::assistant::pending_user_input::clear(&session_id, &id);
                    }
                    let _ = app.emit("chat:tool_end", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:tool_end",
                        payload,
                    );
                }
                Event::UserInputRequired { id, request } => {
                    if scheduled_profile.is_some() && scheduled_unattended.load(Ordering::Acquire) {
                        // 定时任务没有前台操作者；不能把底座卡在等待输入的超时上。
                        let h = approve_handle.clone();
                        tokio::spawn(async move {
                            if let Err(error) = h.cancel_user_input(id).await {
                                eprintln!(
                                    "[pinvou3-app] cancel scheduled user input failed: {error:#}"
                                );
                            }
                        });
                    } else if crate::features::assistant::windowless_host::is_windowless_host() {
                        // round-11 review: the same funnel as the ApprovalRequired windowless arm
                        // above — a windowless host (headless / benchmark / evaluation
                        // boot lane) has no one to answer a typed ask, so registering a pending entry and
                        // emitting an input-confirmation event would only pin the unattended task to the whole-task timeout (run
                        // reports timeout instead of an explainable result). Semantics per safety-modes §5
                        // "windowless host deterministic decline": the base funnels the cancellation into a
                        // tool result, the model can reroute and continue, and the task completes (the fail-safe
                        // direction). No pending registration, no event: a confirmation card no one can answer
                        // must not be minted.
                        eprintln!(
                            "[pinvou3-app] declining user input id={} (windowless host has no input consumer)",
                            id
                        );
                        let h = approve_handle.clone();
                        tokio::spawn(async move {
                            if let Err(error) = h.cancel_user_input(id).await {
                                eprintln!(
                                    "[pinvou3-app] windowless user-input decline failed: {error:#}"
                                );
                            }
                        });
                    } else {
                        // 普通对话继续交给前端或远程控制端处理。登记 pending，
                        // 供前端 remount 后经 get_pending_user_inputs 恢复确认卡。
                        let payload = json!({
                            "session_id": session_id,
                            "id": id,
                            "questions": request.questions,
                        });
                        crate::features::assistant::pending_user_input::record(
                            &session_id,
                            &id,
                            payload["questions"].clone(),
                        );
                        let _ = app.emit("chat:user_input_required", payload.clone());
                        crate::features::remote_control::forward_app_event(
                            &app,
                            "chat:user_input_required",
                            payload,
                        );
                        // Raise a desktop notification while the task parks in
                        // the background waiting for a reply (mutable in
                        // Settings); the unattended scheduled branch already
                        // cancelled the input above, so it never gets here.
                        crate::features::assistant::engine_support::maybe_notify_input_needed(
                            &app,
                            &session_id,
                            &id,
                        );
                    }
                }
                Event::SessionUpdated {
                    session_id: event_session_id,
                    messages,
                    system_prompt,
                    model,
                    workspace,
                } => {
                    if event_session_id != session_id {
                        let mismatch = format!(
                            "Engine session id mismatch: expected {session_id}, got {event_session_id}"
                        );
                        if scheduled_profile.is_some() {
                            scheduled_persistence_error = Some(mismatch);
                        } else {
                            chat_persistence_error = Some(mismatch);
                        }
                        continue;
                    }
                    if let Some(profile) = scheduled_profile.as_ref() {
                        let state = ScheduledEngineState {
                            messages,
                            system_prompt,
                            model,
                            mode: profile.execution_mode(),
                            token_accounting: ScheduledTokenAccounting::PreservePersisted,
                        };
                        let store_for_save = store.clone();
                        let session_for_save = session_id.clone();
                        match tokio::task::spawn_blocking(move || {
                            store_for_save.persist_scheduled_engine_state(&session_for_save, state)
                        })
                        .await
                        {
                            Ok(Ok(_)) => scheduled_persistence_error = None,
                            Ok(Err(error)) => {
                                scheduled_persistence_error = Some(format!("{error:#}"));
                            }
                            Err(error) => {
                                scheduled_persistence_error = Some(format!(
                                    "scheduled transcript persistence task failed: {error}"
                                ));
                            }
                        }
                    } else {
                        let (messages, matched_active_rule) =
                            turn_lifecycle.sanitize_messages(messages);
                        active_transcript_seen |= matched_active_rule;
                        let state = Arc::new(ChatEngineState {
                            messages,
                            system_prompt,
                            model,
                            workspace,
                        });
                        // Invalidate the revision cache before persisting:
                        // the latest content is not durable yet, and the
                        // stale cache must not let the terminal arm mistake
                        // it for "the latest snapshot is already persisted".
                        last_persisted_chat_revision = None;
                        latest_chat_engine_state = Some(Arc::clone(&state));
                        let store_for_save = store.clone();
                        let session_for_save = session_id.clone();
                        let app_for_save = app.clone();
                        let writer_for_save = transcript_writer_active.clone();
                        match tokio::task::spawn_blocking(move || {
                            persist_chat_snapshot(
                                &store_for_save,
                                &session_for_save,
                                &state,
                                &writer_for_save,
                                |revision, message_count, context_updates_total| {
                                    emit_transcript_committed(
                                        &app_for_save,
                                        &session_for_save,
                                        revision.to_owned(),
                                        "engine_state_update",
                                        message_count,
                                        context_updates_total,
                                    );
                                },
                            )
                        })
                        .await
                        {
                            Ok(Ok(Some((_, revision)))) => {
                                chat_persistence_error = None;
                                // The revision is computed once for this
                                // persist and cached for the terminal arm to
                                // reuse (on Err the cache stays None and the
                                // terminal arm falls back to the original
                                // persist path), so identical content is not
                                // hashed a second time.
                                last_persisted_chat_revision = revision;
                            }
                            // A retired writer must neither persist nor
                            // notify: the session is being reclaimed and its
                            // replacement owns the transcript now.
                            Ok(Ok(None)) => continue,
                            Ok(Err(error)) => {
                                chat_persistence_error = Some(format!("{error:#}"));
                            }
                            Err(error) => {
                                chat_persistence_error = Some(format!(
                                    "chat transcript persistence task failed: {error}"
                                ));
                            }
                        }
                    }
                }
                Event::ApprovalRequired {
                    id,
                    tool_name,
                    description,
                    input,
                    approval_key,
                    approval_grouping_key,
                    intent_summary,
                    approval_force_prompt,
                } => {
                    // 多智能体会话与普通对话共用同一套审批语义（ADR-0006）：
                    // 只有无人值守的初始定时执行使用任务保存的批准策略；
                    // All other sessions go through the tri-mode interactive approval surface (silent approval / hard-deny / card).
                    if scheduled_profile.is_some() && scheduled_unattended.load(Ordering::Acquire) {
                        let should_approve = scheduled_tool_should_auto_approve(
                            scheduled_profile.as_ref(),
                            approval_force_prompt,
                        );
                        eprintln!(
                            "[pinvou3-app] {} tool {} id={}",
                            if should_approve {
                                "auto-approving"
                            } else {
                                "denying"
                            },
                            tool_name,
                            id
                        );
                        let h = approve_handle.clone();
                        let id_clone = id.clone();
                        tokio::spawn(async move {
                            let result = if should_approve {
                                h.approve_tool_call(id_clone).await
                            } else {
                                h.deny_tool_call(id_clone).await
                            };
                            if let Err(e) = result {
                                eprintln!(
                                    "[pinvou3-app] scheduled approval decision failed: {e:#}"
                                );
                            }
                        });
                    } else if crate::features::assistant::windowless_host::is_windowless_host() {
                        // Review P2: windowless hosts (`pinvou agent run` / benchmark /
                        // evaluation boot lanes) have no decision consumer — no window, no approval surface,
                        // while the shared pool's turn posture (auto-approve) + storage arming would raise the
                        // promptable surfaces (repo-law hold / typed ask / sandbox escalation /
                        // execpolicy denial escalation / force_prompt hold) as interactive approvals.
                        // A card no one can answer pins the task to the deadline. The semantic choice (same
                        // direction as safety-modes §3.4 "deterministic allow/deny never raises a card"):
                        // deterministic decline — the tool does not run, the model sees the denial and can
                        // reroute, and the task completes. Declining is the fail-safe direction
                        // (granting would equal silently executing work nobody approved); a force_prompt
                        // hold also declines — it asks for a human, and there is none here.
                        // No pending registration, no approval event: a card no one can answer must not be minted,
                        // and the decline enters the transcript only through the engine's own tool denial. Unattended
                        // scheduled runs keep the task-preservation arm above (non-force tools
                        // can still be deterministically allowed), so this arm sits after it.
                        eprintln!(
                            "[pinvou3-app] declining tool {} id={} (windowless host has no approval consumer)",
                            tool_name, id
                        );
                        let h = approve_handle.clone();
                        let id_clone = id.clone();
                        tokio::spawn(async move {
                            if let Err(error) = h.deny_tool_call(id_clone).await {
                                eprintln!("[pinvou3-app] windowless decline failed: {error:#}");
                            }
                        });
                    } else {
                        use crate::features::assistant::pending_approvals::{
                            ApprovalSurfaceDecision, approval_surface_decision,
                        };
                        let mode_state = store.mode_state(&session_id);
                        // Branch order (see the approval_surface_decision docs):
                        // denial cache (exact key) > Plan defense > grant cache (grouping key)
                        // > tri-mode stance. The grant/denial read paths carry the session dimension — the caches are
                        // session-level memory and must not allow/implicate across sessions.
                        let decision = approval_surface_decision(
                            mode_state.mode,
                            mode_state.ask_on_guardrail,
                            approval_force_prompt,
                            crate::features::assistant::pending_approvals::session_granted(
                                &session_id,
                                &approval_grouping_key,
                            ),
                            crate::features::assistant::pending_approvals::session_denied(
                                &session_id,
                                &approval_key,
                            ),
                        );
                        match decision {
                            ApprovalSurfaceDecision::ApproveSilently => {
                                eprintln!(
                                    "[pinvou3-app] session-granted auto-approving tool {} id={}",
                                    tool_name, id
                                );
                                let h = approve_handle.clone();
                                let id_clone = id.clone();
                                tokio::spawn(async move {
                                    if let Err(error) = h.approve_tool_call(id_clone).await {
                                        eprintln!(
                                            "[pinvou3-app] granted approval decision failed: {error:#}"
                                        );
                                    }
                                });
                                // No event: a silent approval has no card to raise, and ToolCallStarted already showed the call.
                            }
                            ApprovalSurfaceDecision::Deny(reason) => {
                                eprintln!(
                                    "[pinvou3-app] denying tool {} id={} reason={}",
                                    tool_name,
                                    id,
                                    reason.reason_key()
                                );
                                let h = approve_handle.clone();
                                let id_clone = id.clone();
                                tokio::spawn(async move {
                                    if let Err(error) = h.deny_tool_call(id_clone).await {
                                        eprintln!(
                                            "[pinvou3-app] guardrail deny decision failed: {error:#}"
                                        );
                                    }
                                });
                                // Hard-deny notice: reason is a stable English key (reason_key); the frontend
                                // i18n maps the copy from it. No raw input, keeping sensitive arguments out of the event stream.
                                // The payload goes through the single constructor (pending_approvals); its field set is pinned.
                                let payload = crate::features::assistant::pending_approvals::guardrail_denied_payload(
                                    &session_id,
                                    &tool_name,
                                    reason.reason_key(),
                                );
                                let _ = app.emit("chat:guardrail_denied", payload.clone());
                                // Platform app-event bus (JensenChen28 6345685640 decision): the
                                // approval-flow forwards ride the generic publisher composed with
                                // the remote transport at lib.rs, keeping delivery/allowlist policy
                                // in features/remote_control instead of a new direct feature edge.
                                crate::platform::app_events::forward_app_event(
                                    &app,
                                    "chat:guardrail_denied",
                                    payload,
                                );
                            }
                            ApprovalSurfaceDecision::ShowCard => {
                                // Register as pending, for decide_approval to settle and for the frontend to restore the card on remount.
                                // The event payload is constructed from the same source as the registry (single constructor + key-set pin,
                                // round-8 L3-F2) — field drift is no longer a two-place hand sync.
                                let pending = crate::features::assistant::pending_approvals::PendingApproval {
                                    approval_id: id.clone(),
                                    tool_name: tool_name.clone(),
                                    description: description.clone(),
                                    input: input.clone(),
                                    intent_summary: intent_summary.clone(),
                                    approval_key: approval_key.clone(),
                                    approval_grouping_key: approval_grouping_key.clone(),
                                    force_prompt: approval_force_prompt,
                                    created_at_ms: crate::features::assistant::pending_approvals::now_ms(),
                                    // record stamps the registered generation via the third argument: this instance's
                                    // emitting workspace generation snapshotted at spawn; the construction side leaves it empty.
                                    request_workspace_generation: None,
                                };
                                crate::features::assistant::pending_approvals::record(
                                    &session_id,
                                    pending.clone(),
                                    instance_workspace_generation,
                                );
                                let payload = crate::features::assistant::pending_approvals::approval_required_payload(&session_id, &pending);
                                let _ = app.emit("chat:approval_required", payload.clone());
                                // Platform app-event bus — same seam as the guardrail-deny forward above.
                                crate::platform::app_events::forward_app_event(
                                    &app,
                                    "chat:approval_required",
                                    payload,
                                );
                            }
                        }
                    }
                    // 不重复 emit chat:tool_start —— 上游 ToolCallStarted（带完整 input）
                    // 已先于 ApprovalRequired fire，前端已收到正确的 args。
                    // 之前在此 emit 会用 args=null 覆盖前端 toolMeta，导致产物路径丢失。
                }
                // Main-side cleanup: CodeWhale-native workflow events are
                // managed by the foundation itself; the app only consumes the
                // generic subagent events (AgentSpawned no longer registers a
                // role).
                Event::AgentSpawned { .. } => {}
                // Mid-turn inject delivery confirmation (P0-A): after the
                // engine appends the steer message to the transcript it emits
                // SteerCommitted (carrying the enqueue-time steer_id), which
                // the frontend uses to turn the matching queued chip into a
                // bubble; SteerDropped is only emitted when the engine drops
                // it. The frontend no longer guesses via
                // chat:transcript_committed + load_session message counting.
                // The raw id is stamped with this engine build's steer-id
                // generation — the same stamp `EnginePool::steer` puts on the
                // id it returned — because the foundation's ordinal ids reset
                // on engine rebuild and must stay unambiguous per session
                // (see stamp_steer_generation in engine_pool.rs).
                Event::SteerCommitted { steer_id } => {
                    let steer_id = stamp_steer_generation(steer_id_generation, &steer_id);
                    // Cross-session steered delivery finalizes in-flight only
                    // on commit (done marker + spool removal — closes the
                    // post-steer-Ok loss window). Fanned out through the
                    // steer_outcomes hook; assistant never depends back on
                    // the consumer feature. The hook runs INLINE on this
                    // event loop and performs bounded spool IO (two capped
                    // reads + marker write + removal, ~µs–ms on a healthy
                    // fs) before the emit — accepted: steer terminals are
                    // rare and one forwarder per engine keeps the stall
                    // scoped to that engine.
                    crate::features::assistant::steer_outcomes::resolve_steer_outcome(
                        &steer_id, true,
                    );
                    let payload = json!({
                        "session_id": session_id,
                        "steer_id": steer_id,
                    });
                    let _ = app.emit("chat:steer_committed", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:steer_committed",
                        payload,
                    );
                }
                Event::SteerDropped { steer_id } => {
                    let steer_id = stamp_steer_generation(steer_id_generation, &steer_id);
                    // The engine dropped the steer: revoke the in-flight
                    // registration; the message stays queued for redelivery.
                    crate::features::assistant::steer_outcomes::resolve_steer_outcome(
                        &steer_id, false,
                    );
                    let payload = json!({
                        "session_id": session_id,
                        "steer_id": steer_id,
                    });
                    let _ = app.emit("chat:steer_dropped", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:steer_dropped",
                        payload,
                    );
                }
                Event::WorkflowUi { .. } => {}
                Event::AgentProgress {
                    owner_session_id,
                    id,
                    status,
                    activity,
                    ..
                } if owner_session_id == session_id => {
                    let receipts = finish_child_recovery(
                        &mut child_recovery_observations.pending,
                        &id,
                        activity.worker_status,
                    );
                    let worker_status = deepseek_tui::tools::subagent::agent_worker_status_name(
                        activity.worker_status,
                    );
                    let payload = json!({
                        "session_id": session_id,
                        "agent_id": &id,
                        "status": status,
                        // 结构化生命周期态（与 worker ledger 同一词表）：展示层
                        // 不得从自由文本 progress 短语反推状态，否则台账令牌与
                        // 实时短语互相覆盖，运行中子智能体的状态标签来回闪烁。
                        "worker_status": worker_status,
                    });
                    // Web 端没有 chat:tool_start 的子智能体等价事件， bridge 靠该进展
                    // 文本调度 shell 快照轮询（发现子 agent 的后台任务），必须转发。
                    // Emit progress before persistence so the event loop never
                    // stalls on the global timeline lock or file IO.
                    let _ = app.emit("multiagent:agent_progress", payload.clone());
                    let _ = crate::features::remote_control::forward_app_event(
                        &app,
                        "multiagent:agent_progress",
                        payload,
                    );
                    for receipt in &receipts {
                        publish_recovery_receipt(&app, &recovery_persistence, &session_id, receipt);
                    }
                    if !receipts.is_empty() {
                        recovery_persistence.enqueue_terminal(id.clone(), worker_status);
                    }
                }
                Event::AgentProgress { .. } => {}
                // mailbox 信封同时维护 Shell scope 与通用子智能体审计。
                Event::SubAgentMailbox {
                    owner_session_id,
                    message,
                    ..
                } if owner_session_id == session_id => {
                    use deepseek_tui::tools::subagent::{AgentWorkerStatus, MailboxMessage as MM};
                    // 审计是应用账本：绑了项目目录的原生代码会话写会话私有目录，
                    // 不污染用户项目；其余会话账本根与执行根相同，行为不变。
                    let ws = bridge.audit_workspace(&session_id, &execution_workspace);
                    let terminal_status = match &message {
                        MM::Completed { .. } => Some(AgentWorkerStatus::Completed),
                        MM::Failed { .. } => Some(AgentWorkerStatus::Failed),
                        MM::Interrupted { .. } => Some(AgentWorkerStatus::Interrupted),
                        MM::Cancelled { .. } => Some(AgentWorkerStatus::Cancelled),
                        _ => None,
                    };
                    if let Some(status) = terminal_status {
                        let agent_id = message.agent_id().to_string();
                        let receipts = finish_child_recovery(
                            &mut child_recovery_observations.pending,
                            &agent_id,
                            status,
                        );
                        for receipt in &receipts {
                            publish_recovery_receipt(
                                &app,
                                &recovery_persistence,
                                &session_id,
                                receipt,
                            );
                        }
                        if !receipts.is_empty() {
                            recovery_persistence.enqueue_terminal(
                                agent_id.clone(),
                                deepseek_tui::tools::subagent::agent_worker_status_name(status),
                            );
                        }
                    }
                    match message {
                        MM::Started { agent_id, .. } => {
                            if let Some(turn_id) = current_turn_id.as_deref() {
                                turn_shell_tasks.register_agent(turn_id, &agent_id);
                            }
                        }
                        MM::ChildSpawned {
                            parent_id,
                            child_id,
                        } => {
                            if !turn_shell_tasks.register_child_agent(&parent_id, &child_id) {
                                log::warn!(
                                    "[pinvou3][chat] child agent has no parent shell scope sid={} parent={} child={}",
                                    session_id,
                                    parent_id,
                                    child_id
                                );
                            }
                        }
                        MM::TokenUsage {
                            agent_id, usage, ..
                        } => {
                            crate::features::assistant::audit::append(
                                &ws,
                                "token",
                                &agent_id,
                                json!({
                                    "agent_id": agent_id,
                                    "input": usage.input_tokens,
                                    "output": usage.output_tokens,
                                }),
                            );
                        }
                        MM::ToolCallStarted {
                            agent_id,
                            tool_name,
                            step,
                        } => {
                            let payload = json!({
                                "session_id": session_id,
                                "agent_id": agent_id,
                                "status": format!("🔧 {tool_name} (step {step})"),
                                // 与 AgentProgress 臂同词表：工具执行中。经
                                // agent_worker_status_name 派生而非手写字面量，
                                // 底座改词表时两臂一起变而非静默分叉。
                                "worker_status": deepseek_tui::tools::subagent::agent_worker_status_name(
                                    AgentWorkerStatus::RunningTool,
                                ),
                            });
                            // 同 AgentProgress：Web 端靠它发现子 agent 的后台 shell 任务。
                            let _ = app.emit("multiagent:agent_progress", payload.clone());
                            let _ = crate::features::remote_control::forward_app_event(
                                &app,
                                "multiagent:agent_progress",
                                payload,
                            );
                        }
                        MM::Completed { agent_id, summary } => {
                            turn_shell_tasks.complete_agent(&agent_id);
                            crate::features::assistant::audit::append(
                                &ws,
                                "agent_done",
                                &agent_id,
                                json!({
                                    "agent_id": agent_id,
                                    "summary": crate::platform::strings::truncate_utf8(&summary, 600),
                                }),
                            );
                        }
                        MM::Failed { agent_id, error } => {
                            turn_shell_tasks.complete_agent(&agent_id);
                            crate::features::assistant::audit::append(
                                &ws,
                                "agent_failed",
                                &agent_id,
                                json!({
                                    "agent_id": agent_id,
                                    "error": crate::platform::strings::truncate_utf8(&error, 600),
                                }),
                            );
                        }
                        MM::Cancelled { agent_id } => {
                            turn_shell_tasks.complete_agent(&agent_id);
                        }
                        MM::Interrupted { agent_id, .. } => {
                            // CodeWhale 当前不保留可原位恢复的 live task；中断后只能基于
                            // checkpoint 重新派发，因此它对本轮 Shell scope 同样是终态。
                            turn_shell_tasks.complete_agent(&agent_id);
                        }
                        _ => {}
                    }
                }
                Event::SubAgentMailbox { .. } => {}
                Event::AgentComplete {
                    owner_session_id,
                    id,
                    result,
                } if owner_session_id == session_id => {
                    let failed = result.contains(r#""event":"subagent.failed""#);
                    let payload = json!({
                        "session_id": session_id,
                        "agent_id": id,
                        "failed": failed,
                    });
                    let _ = app.emit("multiagent:agent_complete", payload);
                }
                Event::AgentComplete { .. } => {}
                Event::TurnComplete {
                    usage,
                    status,
                    error,
                    tool_catalog,
                    turn_id: _,
                    submission_id: _,
                    compaction_id: _,
                    base_url: _,
                    // CodeWhale#142 adds the terminal error's producer
                    // source; the forwarder surfaces only usage/status/error.
                    error_source: _,
                } => {
                    #[cfg(not(feature = "benchmark-hooks"))]
                    let _ = &tool_catalog;
                    #[cfg(feature = "benchmark-hooks")]
                    let authorized_tool_catalog = crate::features::assistant::timing::eval_observation_enabled(&session_id)
                        .then(|| {
                            tool_catalog.as_ref().and_then(|catalog| {
                                serde_json::to_vec(catalog).ok().map(|catalog_json| {
                                    crate::features::assistant::timing::ToolCatalogSummary::from_serialized_catalog(
                                        catalog.len(),
                                        &catalog_json,
                                    )
                                })
                            })
                        })
                        .flatten();
                    let shell_turn_id = current_turn_id.clone();
                    #[cfg(feature = "benchmark-hooks")]
                    if let Some(turn_id) = shell_turn_id.as_ref() {
                        first_delta_done.remove(turn_id);
                    }
                    let shell_interrupted = status == TurnOutcomeStatus::Interrupted;
                    let operation_rejected = std::mem::take(&mut active_operation_rejected);
                    let mut shell_cleanup_failed = false;
                    let mut terminal_status = status;
                    // The chat:done error text goes through the same Rust
                    // redaction layer (one line of defense shared with the
                    // Error event's transient/fatal paths).
                    let mut terminal_error =
                        error.map(|error| crate::platform::credential_store::redact_secret(&error));
                    if let Some(base_total_tokens) = scheduled_base_total_tokens {
                        scheduled_engine_total_tokens = scheduled_engine_total_tokens
                            .saturating_add(u64::from(usage.input_tokens))
                            .saturating_add(u64::from(usage.output_tokens));
                        let store_for_save = store.clone();
                        let session_for_save = session_id.clone();
                        match tokio::task::spawn_blocking(move || {
                            store_for_save.persist_scheduled_token_total(
                                &session_for_save,
                                base_total_tokens,
                                scheduled_engine_total_tokens,
                            )
                        })
                        .await
                        {
                            Ok(Ok(_)) => {}
                            Ok(Err(save_error)) => {
                                scheduled_persistence_error = Some(format!("{save_error:#}"));
                            }
                            Err(join_error) => {
                                scheduled_persistence_error = Some(format!(
                                    "scheduled token persistence task failed: {join_error}"
                                ));
                            }
                        }
                        if let Some(save_error) = scheduled_persistence_error.take() {
                            terminal_status = TurnOutcomeStatus::Failed;
                            terminal_error = Some(match terminal_error {
                                Some(engine_error) => format!(
                                    "{engine_error}; scheduled conversation persistence failed: {save_error}"
                                ),
                                None => format!(
                                    "Scheduled conversation persistence failed: {save_error}"
                                ),
                            });
                        }
                    } else {
                        let terminal_save = if operation_rejected {
                            // Rejection must win over both an engine snapshot
                            // and the optimistic admission fallback.
                            None
                        } else if active_transcript_seen {
                            // The terminal snapshot shares one Arc with the
                            // last SessionUpdated persist, so its content can
                            // no longer change; a revision-cache hit means
                            // this exact content already persisted cleanly and
                            // another load→serialize→write would be pure
                            // duplication. Skip the write and re-emit the
                            // terminal_fallback event with the cached revision
                            // (payload identical to the original path, event
                            // sequence unchanged); on a cache miss (the last
                            // persist/hash failed) keep the original terminal
                            // persist retry, still mapping a failure to the
                            // Failed terminal state.
                            match last_persisted_chat_revision.take() {
                                Some(revision) => {
                                    let (message_count, context_updates_total) =
                                        latest_chat_engine_state.as_ref().map_or((0, 0), |state| {
                                            (
                                                state.messages.len(),
                                                count_context_updates(&state.messages),
                                            )
                                        });
                                    emit_transcript_committed(
                                        &app,
                                        &session_id,
                                        revision,
                                        "terminal_fallback",
                                        message_count,
                                        context_updates_total,
                                    );
                                    None
                                }
                                None => latest_chat_engine_state.clone().map(|state| {
                                    let store_for_save = store.clone();
                                    let session_for_save = session_id.clone();
                                    let app_for_save = app.clone();
                                    let writer_for_save = transcript_writer_active.clone();
                                    tokio::task::spawn_blocking(move || {
                                        persist_chat_snapshot(
                                            &store_for_save,
                                            &session_for_save,
                                            &state,
                                            &writer_for_save,
                                            |revision, message_count, context_updates_total| {
                                                emit_transcript_committed(
                                                    &app_for_save,
                                                    &session_for_save,
                                                    revision.to_owned(),
                                                    "terminal_fallback",
                                                    message_count,
                                                    context_updates_total,
                                                );
                                            },
                                        )
                                    })
                                }),
                            }
                        } else {
                            turn_lifecycle.active_transcript_fallback().map(|fallback| {
                                let store_for_save = store.clone();
                                let session_for_save = session_id.clone();
                                let app_for_save = app.clone();
                                let writer_for_save = transcript_writer_active.clone();
                                tokio::task::spawn_blocking(move || {
                                    persist_admitted_display_snapshot(
                                        &store_for_save,
                                        &session_for_save,
                                        &fallback.baseline_revision,
                                        fallback.display_message,
                                        fallback.operation == TranscriptOperation::EditLast,
                                        &writer_for_save,
                                        |revision, message_count, context_updates_total| {
                                            emit_transcript_committed(
                                                &app_for_save,
                                                &session_for_save,
                                                revision.to_owned(),
                                                "terminal_fallback",
                                                message_count,
                                                context_updates_total,
                                            );
                                        },
                                    )
                                })
                            })
                        };
                        if let Some(save_task) = terminal_save {
                            match save_task.await {
                                // Both save arms published their durable
                                // revision on the blocking worker.
                                Ok(Ok(Some(_))) => {
                                    chat_persistence_error = None;
                                }
                                // The retired writer published nothing: the
                                // reclaiming owner emits the terminal now.
                                Ok(Ok(None)) => continue,
                                Ok(Err(save_error)) => {
                                    chat_persistence_error = Some(format!("{save_error:#}"));
                                }
                                Err(join_error) => {
                                    chat_persistence_error = Some(format!(
                                        "chat transcript persistence task failed: {join_error}"
                                    ));
                                }
                            }
                        }
                        if let Some(save_error) = chat_persistence_error.take() {
                            terminal_status = TurnOutcomeStatus::Failed;
                            terminal_error = Some(match terminal_error {
                                Some(engine_error) => format!(
                                    "{engine_error}; chat conversation persistence failed: {save_error}"
                                ),
                                None => {
                                    format!("Chat conversation persistence failed: {save_error}")
                                }
                            });
                        }
                    }
                    // TurnComplete closes the snapshot ownership window. Edit
                    // preflight rejection has no TurnStarted, so retaining a
                    // prior turn's state here could otherwise make that later
                    // rejection repersist a stale snapshot.
                    active_transcript_seen = false;
                    latest_chat_engine_state = None;
                    // The revision cache belongs to the same turn's
                    // ownership window as the snapshot; clear it together so
                    // a later turn cannot misread "the latest snapshot is
                    // already persisted".
                    last_persisted_chat_revision = None;
                    // Keep the shell scope cancellable throughout persistence.
                    // Final cleanup runs before terminal admission is claimed;
                    // Engine reclaim can therefore still win an await race and
                    // close the same scope without leaving the UI permanently
                    // busy. The cleanup itself executes on blocking workers.
                    if let Some(turn_id) = shell_turn_id.as_deref() {
                        match turn_shell_tasks
                            .finalize_turn(turn_id, shell_interrupted)
                            .await
                        {
                            Ok(report) => {
                                if !report.killed.is_empty() {
                                    log::info!(
                                        "[pinvou3][chat] finalized {} interrupted shell task(s) sid={} turn={}",
                                        report.killed.len(),
                                        session_id,
                                        turn_id
                                    );
                                }
                                if let Some(cleanup_error) = report.failure_summary() {
                                    shell_cleanup_failed = true;
                                    log::error!(
                                        "[pinvou3][chat] shell cleanup remained incomplete sid={} turn={}: {}",
                                        session_id,
                                        turn_id,
                                        cleanup_error
                                    );
                                }
                            }
                            Err(error) => {
                                log::error!(
                                    "[pinvou3][chat] failed to finalize shell task scope sid={} turn={}: {error:#}",
                                    session_id,
                                    turn_id
                                );
                                shell_cleanup_failed = true;
                            }
                        }
                    }
                    // Persistence above can change the authoritative outcome and
                    // may await. Claim only after that result is known, but before
                    // every completion-only side effect below. If reclaim won
                    // during the await, this late TurnComplete is discarded.
                    let Some(_) = turn_lifecycle.claim_terminal_with_admission(&app, &session_id)
                    else {
                        continue;
                    };
                    // 单独发 usage 给前端 token 进度条
                    let payload = json!({
                        "session_id": session_id,
                        // Billing aggregate summed over the turn's requests;
                        // consumers that must not see the overshooting sum read
                        // context_input_tokens instead. Kept byte-identical for
                        // self_metrics, scheduled-run totals and remote stats.
                        "input_tokens": usage.input_tokens,
                        "output_tokens": usage.output_tokens,
                        "context_window": bridge.usage_context_window(),
                        // Last reported parent-request input = real context
                        // occupancy at turn end (see the tracker declaration);
                        // null when the provider never reported usage.
                        "context_input_tokens": latest_reported_input_tokens,
                    });
                    let _ = app.emit("chat:usage", payload.clone());
                    crate::features::remote_control::forward_app_event(&app, "chat:usage", payload);
                    // app 侧自测:用精确 usage 收尾本轮。部分远端模型会流式返回文本,
                    // 但最终 usage.output_tokens 为 0,因此不能用 output_tokens 门控收尾。
                    if let Some(m) = &self_metrics {
                        m.on_turn_complete(
                            &session_id,
                            usage.input_tokens,
                            usage.output_tokens,
                            usage.prompt_cache_hit_tokens,
                            usage.prompt_cache_miss_tokens,
                        );
                    }
                    // turn end:取出 tracker 快照,然后重置(下个 turn 重新累积)。
                    // 用独立 block 把 parking_lot guard 的生命周期限死在这里:下方
                    // H1 harness 段有 .await(spawn_blocking),guard 是 !Send,若跨
                    // await 会让整个 forwarder future 变 !Send(tauri::spawn 要求 Send)。
                    let (plan_used, plan_snapshot, todos_snapshot) = {
                        let mut tracker = plan_tracker.lock();
                        let plan_used = tracker.plan_tool_used;
                        let plan_snapshot = tracker.last_plan_snapshot.take();
                        let todos_snapshot = tracker.last_todos_snapshot.take();
                        *tracker = TurnPlanTracker::default();
                        (plan_used, plan_snapshot, todos_snapshot)
                    };

                    // Drain the background recovery-receipt write queue before
                    // finalizing the authoritative timeline and emitting
                    // chat:done: the frontend terminal event re-reads the whole
                    // timeline; a timeout only degrades to a log and must never
                    // block the terminal notification on a wedged disk.
                    recovery_persistence
                        .flush_async_bounded(RECOVERY_PERSISTENCE_FLUSH_TIMEOUT)
                        .await;
                    // 先完成权威时间线，再发 chat:done。前端终态事件会据此重新
                    // 读取整份时间线，补齐后台运行/页面恢复期间漏掉的本地事件。
                    // 收尾只走 observation 版一次:tool_calls/catalog 摘要随
                    // assistant_done 落盘;若先前再用 usage 版收尾会先 pop 掉
                    // 队首活跃轮,排队双轮场景错配下一轮的时间线。
                    let status_text = format!("{terminal_status:?}");
                    let timing_usage = Some(crate::features::assistant::timing::TurnUsage {
                        input_tokens: u64::from(usage.input_tokens),
                        output_tokens: u64::from(usage.output_tokens),
                        cache_hit_tokens: u64::from(usage.prompt_cache_hit_tokens.unwrap_or(0)),
                        cache_miss_tokens: u64::from(usage.prompt_cache_miss_tokens.unwrap_or(0)),
                        cache_write_tokens: u64::from(usage.prompt_cache_write_tokens.unwrap_or(0)),
                        reasoning_tokens: u64::from(usage.reasoning_tokens.unwrap_or(0)),
                        // 与 chat:usage 同一来源：代码页 hydration 回填用量 chip 分母。
                        context_window: u64::from(bridge.usage_context_window()),
                    });
                    #[cfg(feature = "benchmark-hooks")]
                    if crate::features::assistant::timing::eval_observation_enabled(&session_id) {
                        crate::features::assistant::timing::finish_turn_with_observation(
                            &session_id,
                            &status_text,
                            terminal_error.as_deref(),
                            timing_usage,
                            authorized_tool_catalog,
                        );
                    } else {
                        crate::features::assistant::timing::finish_turn_with_usage(
                            &session_id,
                            &status_text,
                            terminal_error.as_deref(),
                            timing_usage,
                        );
                    }
                    #[cfg(not(feature = "benchmark-hooks"))]
                    crate::features::assistant::timing::finish_turn_with_usage(
                        &session_id,
                        &status_text,
                        terminal_error.as_deref(),
                        timing_usage,
                    );

                    {
                        // 多引擎:mode 判据基于本 forwarder 的 session_id,不读全局 active。
                        let active_id = session_id.clone();
                        let state = store.mode_state(&active_id);

                        // ── plan_ready 触发(Plan + 调过 plan 类工具) ──
                        // 底座式:Plan 模式调过 update_plan = 出方案 → 弹决策卡。不再设 phase
                        // (已砍 PlanPhase),mode 留 Plan 直到用户 accept/discard 切 Yolo。
                        // 修订(还在 Plan 时再调 update_plan)天然幂等:再弹一张新卡。
                        if plan_used && state.mode == SerializableMode::Plan {
                            if let Some(plan_id) = current_turn_id.clone() {
                                if let Some(mode_state) =
                                    store.register_pending_plan(&active_id, plan_id.clone())
                                {
                                    let payload = json!({
                                        "session_id": active_id.clone(),
                                        "plan_id": plan_id,
                                        "plan_snapshot": plan_snapshot.clone(),
                                        "todos_snapshot": todos_snapshot.clone(),
                                        "mode_state": mode_state,
                                    });
                                    let _ = app.emit("chat:plan_ready", payload.clone());
                                    crate::features::remote_control::forward_app_event(
                                        &app,
                                        "chat:plan_ready",
                                        payload,
                                    );
                                }
                            }
                        }

                        // Publish the claimed
                        // terminal first so a concurrent Engine eviction cannot
                        // abort this forwarder and leave the frontend permanently
                        // busy. Reclaim now observes the lifecycle as terminal and
                        // cannot publish a conflicting Interrupted outcome.
                        //
                        // P0-B: finish_terminal_emission must run before the
                        // emit so that when chat:done arrives the reserve gate
                        // is already reopened (contract: chat:done ⇒ slot
                        // released) and the frontend's interruptAndSend needs
                        // no fixed sleep. The generation is read before finish
                        // (it returns to None afterwards). The emit stays
                        // before the harness await: the harness section can be
                        // interrupted by engine eviction, and the terminal
                        // must go out first or the frontend stays busy
                        // forever.
                        let generation = turn_lifecycle.current_turn_generation().unwrap_or(0);
                        turn_lifecycle.finish_terminal_emission();
                        emit_chat_terminal(
                            &app,
                            &session_id,
                            generation,
                            terminal_status,
                            terminal_error.clone(),
                            shell_cleanup_failed,
                            operation_rejected,
                        );

                        // ── [回归底座式] M2 自驱 + M3 文本兜底已彻底砍掉 ──
                        // M2:执行不自动续跑,回底座由用户驱动。M3(Plan 写了方案没调
                        // update_plan 的救援)放弃不做:底座 update_plan→plan_ready→方案卡
                        // 这条链已可靠,漏的少数"光说不出卡"由 composer chip 手切 + plan_stuck
                        // 卡兜底,不值得用噪音判据再造一层。
                    }
                    if crate::features::memory::memory_enabled() {
                        // Round-15 MAJOR-4: the capture is still taken so it
                        // does not accumulate in the process-level store, but
                        // the review below is gated on memory_review_in_scope
                        // — aux side-chat turns must never reach it.
                        let capture = crate::features::memory::take_turn_capture(&session_id);
                        if should_spawn_memory_review(true, &session_id, capture.is_some()) {
                            if let Some(capture) = capture {
                                let app_clone = app.clone();
                                let bridge_clone = bridge.clone();
                                let sid_clone = session_id.clone();
                                tauri::async_runtime::spawn(async move {
                                    match crate::features::memory::review_turn_candidates_with_llm(
                                        &bridge_clone,
                                        &capture,
                                        &sid_clone,
                                    )
                                    .await
                                    {
                                        Ok(outcome) => {
                                            let mut events = outcome.events;
                                            events.extend(outcome.pending.into_iter().filter_map(
                                                |item| {
                                                    (item.status == "pending_confirm").then(|| {
                                                        crate::features::memory::MemoryWriteEvent {
                                                            kind: item.kind,
                                                            action: "pending".to_string(),
                                                            id: item.id,
                                                            text: item.content,
                                                        }
                                                    })
                                                },
                                            ));
                                            if !events.is_empty() {
                                                let _ = app_clone.emit(
                                                    "chat:memory_write",
                                                    json!({
                                                        "session_id": sid_clone,
                                                        "events": events,
                                                    }),
                                                );
                                                match crate::features::memory::runtime_snapshot(
                                                    &sid_clone,
                                                ) {
                                                    Ok(snapshot) => {
                                                        let _ = app_clone.emit(
                                                        "chat:memory",
                                                        json!({
                                                            "session_id": sid_clone,
                                                            "items": snapshot.items,
                                                            "runtime_path": snapshot.runtime_path,
                                                        }),
                                                    );
                                                    }
                                                    Err(err) => eprintln!(
                                                        "[pinvou3-app] refresh memory runtime after review failed for session {sid_clone}: {err}"
                                                    ),
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            eprintln!(
                                                "[pinvou3-app] memory llm review failed for session {sid_clone}: {err:#}"
                                            );
                                        }
                                    }
                                });
                            }
                        }
                    }
                    maybe_notify_task_completed(
                        &app,
                        &session_id,
                        current_turn_id.take(),
                        terminal_status,
                        terminal_error.as_deref(),
                    );
                    if let Some(signal) = turn_tracker.on_terminal(terminal_status, terminal_error)
                    {
                        let _ = turn_events.send(signal);
                    }
                }
                Event::CompactionStarted {
                    id, message, auto, ..
                } => {
                    // Idempotently re-set the in-flight flag (review #484 round-18 M2): already
                    // set at enqueue; covers auto-compaction paths bypassing pool.compact_now.
                    if let Some(pool) = &engine_pool {
                        pool.set_compaction_in_flight(&session_id, true);
                    }
                    let payload = json!({ "session_id": session_id, "phase": "start", "id": id, "auto": auto, "message": message });
                    let _ = app.emit("chat:compaction", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:compaction",
                        payload,
                    );
                }
                Event::CompactionCompleted {
                    id,
                    message,
                    auto,
                    messages_before,
                    messages_after,
                    post_input_tokens,
                    ..
                } => {
                    let payload = json!({
                        "session_id": session_id,
                        "phase": "done",
                        "id": id,
                        "auto": auto,
                        "message": message,
                        "messages_before": messages_before,
                        "messages_after": messages_after,
                        // Conservative post-compaction context estimate for refreshing the
                        // usage chip before the next authoritative chat:usage event.
                        "post_tokens": post_input_tokens,
                    });
                    let _ = app.emit("chat:compaction", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:compaction",
                        payload,
                    );
                    // Compaction does not call start_turn, and its TurnComplete carries zero
                    // usage. Persist this estimate separately so hydration does not restore
                    // the stale pre-compaction value.
                    if let Some(tokens) = post_input_tokens.filter(|tokens| *tokens > 0) {
                        crate::features::assistant::timing::record_context_snapshot(
                            &session_id,
                            tokens,
                            u64::from(bridge.usage_context_window()),
                        );
                    }
                    // Compaction terminal state: release the in-flight flag (review #484
                    // round-18 M2), through which align's busy fence sees the recovery.
                    if let Some(pool) = &engine_pool {
                        pool.set_compaction_in_flight(&session_id, false);
                    }
                }
                Event::CompactionCancelled { id, message, auto } => {
                    // Cancellation is a terminal compaction phase just like done/fail.
                    // Forward the stable id so both UI lanes can settle the exact
                    // in-flight card instead of leaving the manual compact action locked.
                    // Terminal state: synchronously release the in-flight flag
                    // (review #484 round-18 M2).
                    if let Some(pool) = &engine_pool {
                        pool.set_compaction_in_flight(&session_id, false);
                    }
                    let payload = json!({
                        "session_id": session_id,
                        "phase": "cancel",
                        "id": id,
                        "auto": auto,
                        "message": message,
                    });
                    let _ = app.emit("chat:compaction", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:compaction",
                        payload,
                    );
                }
                Event::CompactionFailed { id, message, auto } => {
                    // A terminal failure likewise releases the in-flight flag
                    // (review #484 round-18 M2).
                    if let Some(pool) = &engine_pool {
                        pool.set_compaction_in_flight(&session_id, false);
                    }
                    let payload = json!({ "session_id": session_id, "phase": "fail", "id": id, "auto": auto, "message": message });
                    let _ = app.emit("chat:compaction", payload.clone());
                    crate::features::remote_control::forward_app_event(
                        &app,
                        "chat:compaction",
                        payload,
                    );
                }
                Event::Error { envelope, .. } => {
                    // Edit preflight failures are non-terminal advisories until
                    // the paired TurnComplete, but their typed code tells the
                    // terminal path not to persist the optimistic fallback.
                    if !envelope.recoverable && envelope.code.starts_with("edit_last_turn_") {
                        active_operation_rejected = true;
                    }
                    // 可恢复错误(如 SSE idle timeout、瞬态工具失败)turn 不会结束——
                    // 引擎会 retry / 继续跑后续步骤。绝不能发 chat:done,否则前端
                    // setBusy(false) 把"思考中"指示器掐掉,而引擎还在干活,看着像卡死
                    // (且会误触发 flush/closeBubble/plan_phase 收尾)。只飘个 advisory。
                    // 仅 recoverable==false(致命)才是真结束 → chat:done。
                    if envelope.recoverable {
                        // Error text crosses the webview boundary through
                        // the Rust redaction layer first (Bearer/sk-/long
                        // random tokens); the frontend's
                        // redactTechnicalDetail is the second line, but the
                        // Rust pass guarantees the first-hand text is
                        // already redacted before persistence/screenshots.
                        // The structured code/category are passed through
                        // untouched so the frontend can retain controlled
                        // error semantics beyond string classification (the
                        // streaming path currently emits mostly the generic
                        // "transient", which alone must not drive
                        // model-service classification).
                        let payload = json!({
                            "session_id": session_id,
                            "error": crate::platform::credential_store::redact_secret(&envelope.message),
                            "code": envelope.code,
                            "category": envelope.category.to_string(),
                        });
                        let _ = app.emit("chat:transient_error", payload.clone());
                        crate::features::remote_control::forward_app_event(
                            &app,
                            "chat:transient_error",
                            payload,
                        );
                    } else {
                        // 底座在致命 Error 后仍会发权威 TurnComplete(Failed)。这里只缓存
                        // 文本；完成、持久化和 chat:done 全部由 TurnComplete 单点处理。
                        turn_tracker.on_fatal_error(
                            crate::platform::credential_store::redact_secret(&envelope.message),
                        );
                    }
                }
                Event::TurnUsage {
                    usage,
                    duration_ms,
                    first_token_ms,
                    request_ms,
                    ..
                } => {
                    // 常规构建也消费引擎计时字段。监控 TTFT/TPS 以引擎为权威源
                    // (first_token_ms 从请求派发点起表,含真实网络首字节),并附
                    // 该调用的 output_tokens:TPS 分子与生成窗口按调用严格配对,
                    // 无工具多调用轮(续跑/reprompt)逐条累加。墙钟 Instant 重测
                    // 含转发/分发延迟,仅作引擎未上报完整对时的回落。
                    // benchmark-hooks 的 eval 里程碑照旧,与 self_metrics 互不影响。
                    // Per-request occupancy bookkeeping for the usage meter:
                    // keep the freshest reported PARENT input (parent-only via
                    // `request_ms` — the consult/fold producers set None and
                    // can outlast the parent stream at turn end), and a
                    // zero/absent report must not clobber an earlier value.
                    if usage.input_tokens > 0 && request_ms.is_some() {
                        latest_reported_input_tokens = Some(usage.input_tokens);
                    }
                    if let Some(m) = &self_metrics {
                        m.on_engine_usage(
                            &session_id,
                            first_token_ms,
                            request_ms,
                            usage.output_tokens,
                        );
                    }
                    #[cfg(feature = "benchmark-hooks")]
                    if crate::features::assistant::timing::eval_observation_enabled(&session_id) {
                        // benchmark-core's stable product contract predates the
                        // v0.9.12 event rename. Prefer the whole-request clock and
                        // fall back to stream duration only for emitters that cannot
                        // measure dispatch; TTFT remains honestly optional.
                        let request_duration_ms = request_ms.unwrap_or(duration_ms);
                        crate::features::assistant::timing::record_milestone_meta(
                            &session_id,
                            "model_request_metric",
                            json!({
                                "request_duration_ms": request_duration_ms,
                                "ttft_ms": first_token_ms,
                                "stream_duration_ms": duration_ms,
                                "input_tokens": usage.input_tokens,
                                "output_tokens": usage.output_tokens,
                                "cache_hit_tokens": usage.prompt_cache_hit_tokens,
                                "cache_miss_tokens": usage.prompt_cache_miss_tokens,
                            }),
                        );
                    }
                    #[cfg(not(feature = "benchmark-hooks"))]
                    let _ = duration_ms;
                }
                Event::ToolGateDecision {
                    agent_id,
                    tool_id,
                    tool_name,
                    gate,
                    decision,
                    risk,
                    reason,
                } => {
                    // These receipts are deliberately emitted only for decisions a
                    // person would otherwise never see. Keep them user-visible in
                    // both desktop and remote lanes; the foundation already bounds
                    // and strips controls from `reason`, and the host redacts secrets
                    // once more before crossing the WebView boundary.
                    let payload = json!({
                        "session_id": session_id,
                        "agent_id": agent_id,
                        "tool_id": tool_id,
                        "tool_name": tool_name,
                        "gate": gate.as_str(),
                        "decision": decision.as_str(),
                        "risk": risk,
                        "reason": crate::platform::credential_store::redact_secret(&reason),
                    });
                    // Desktop-only lane: "chat:tool_gate_decision" is not in
                    // the Web access event policy, so forwarding it would only
                    // produce rejected-event log spam when a WebUI client is
                    // connected.
                    let _ = app.emit("chat:tool_gate_decision", payload);
                }
                // v0.9.12 events with no Pinvou host projection. Keep these arms
                // explicit: adding another foundation event must fail this match at
                // compile time instead of disappearing into a catch-all.
                Event::MessageStarted { .. }
                | Event::MessageComplete { .. }
                | Event::ToolCallHeartbeat
                | Event::ToolRequestSnapshot { .. }
                | Event::RouteDispatched { .. }
                | Event::GoalUpdated { .. }
                | Event::GoalContinuationWaiting { .. }
                | Event::GoalContinuationWaitEnded { .. }
                | Event::PurgeStarted { .. }
                | Event::PurgeCompleted { .. }
                | Event::PurgeFailed { .. }
                | Event::SubAgentFollowUp { .. }
                | Event::AgentList { .. }
                | Event::RequestManifestReady { .. }
                | Event::PauseEvents { .. }
                | Event::ResumeEvents
                | Event::ElevationRequired { .. }
                | Event::LspRepairUpdate { .. }
                | Event::AdvisoryNote { .. }
                | Event::PrefixCacheChange { .. } => {}
                // Connector readiness is owned by Pinvou's marketplace state. The
                // Engine event is intentionally observed only for diagnostics until
                // that UI adopts the generation-based v0.9.12 snapshot protocol.
                // The terminal boot receipt is additionally persisted through
                // the startup timeline (`~/.pinvou3/logs/startup.log`) so it
                // stays visible independent of the rotating app log.
                // The engine re-reports the receipt on every real turn; only a
                // changed failure set is persisted.
                Event::McpSessionBoot { .. } => {
                    record_mcp_session_boot(&session_id, &event, &mut last_mcp_boot_failure_set);
                }
                Event::ToolProjectionWarning {
                    provider,
                    omitted_tool_count,
                    ..
                } => {
                    log::warn!(
                        "[pinvou3][chat] provider {} omitted {} incompatible tools for sid={}",
                        provider,
                        omitted_tool_count,
                        session_id
                    );
                }
                Event::ModelRecovery { receipt } => {
                    if !model_recovery_is_for_current_turn(&receipt, current_turn_id.as_deref()) {
                        continue;
                    }
                    // A suppressed unmatched anonymous terminal yields an
                    // empty batch, skipping both live emit and writer enqueue.
                    for receipt in child_recovery_observations
                        .pending
                        .model_recovery_publications(receipt)
                    {
                        publish_recovery_receipt(
                            &app,
                            &recovery_persistence,
                            &session_id,
                            &receipt,
                        );
                    }
                }
                Event::Status { message } => {
                    log::debug!(
                        "[pinvou3][chat] engine status sid={}: {}",
                        session_id,
                        message
                    );
                }
            }
        }
        let stopped_error = "Engine event stream stopped before a terminal event".to_string();
        let mut shell_cleanup_failed = false;
        {
            // The stream can stop before `TurnStarted` bound the provisional
            // submission scope; close the active scope too, otherwise the next
            // `prepare_turn` keeps bailing on "scope already active".
            let finalize = match current_turn_id.as_deref() {
                Some(turn_id) => turn_shell_tasks.finalize_turn(turn_id, true).await,
                None => turn_shell_tasks.finalize_active_scope(true).await,
            };
            match finalize {
                Ok(report) => {
                    if let Some(error) = report.failure_summary() {
                        shell_cleanup_failed = true;
                        log::error!(
                            "[pinvou3][chat] shell cleanup remained incomplete after event stream stop sid={} turn={:?}: {}",
                            session_id,
                            current_turn_id,
                            error
                        );
                    }
                }
                Err(error) => {
                    shell_cleanup_failed = true;
                    log::error!(
                        "[pinvou3][chat] failed to close shell task scope after event stream stop sid={} turn={:?}: {error:#}",
                        session_id,
                        current_turn_id
                    );
                }
            }
        }
        // 事件流中断/停止不经过 TurnComplete：清掉本轮 self_metrics 打点与 memory
        // turn capture，否则 inflight / turn_capture_store 会按 session 永久驻留。
        if let Some(m) = &self_metrics {
            m.on_turn_aborted(&session_id);
        }
        crate::features::memory::discard_turn_capture(&session_id);
        // Settle remaining child waits to `stopped` and flush the writer
        // BEFORE finish_reclaimed_lifecycle_turn writes assistant_done and
        // emits chat:done (which re-reads the authoritative timeline).
        child_recovery_observations
            .finalize(&recovery_persistence)
            .await;
        match finish_reclaimed_lifecycle_turn(
            &turn_lifecycle,
            &app,
            &store,
            &session_id,
            TurnOutcomeStatus::Failed,
            Some(stopped_error.clone()),
            shell_cleanup_failed,
            active_operation_rejected,
        )
        .await
        {
            Some(EmittedTerminal {
                turn_id: Some(turn_id),
            }) => {
                let _ = turn_events.send(EngineTurnSignal::Terminal {
                    turn_id,
                    status: TurnOutcomeStatus::Failed,
                    error: Some(stopped_error),
                });
            }
            Some(EmittedTerminal { turn_id: None }) | None => {
                let _ = turn_events.send(EngineTurnSignal::ForwarderStopped {
                    error: stopped_error,
                });
            }
        }
        eprintln!(
            "[pinvou3-app] event forwarder stopped for session {session_id} (engine shut down?)"
        );
    })
}

/// Whether a finished turn of this session may feed the global memory review
/// pipeline. Aux side-chat turns are excluded (PR #433 round-15 MAJOR-4):
/// auto-applied review candidates write into the global memory profile, and
/// `render_memory_block()` injects that profile into *every* session's
/// runtime prompt, main tasks included — so reviewing aux Q&A would
/// re-route it (quoted main-task excerpts included) back into the main
/// task's context, making the "answers never enter the main task's context"
/// isolation promise only softly true. It would also cost a hidden extra LLM
/// review call per aux turn and emit `chat:memory_write` / `chat:memory`
/// events no first-party consumer handles for aux sessions. The turn capture
/// itself is still taken at the call site so it does not accumulate in the
/// process-level store.
fn memory_review_in_scope(session_id: &str) -> bool {
    crate::features::sessions::aux_side_effect_exclusion(session_id)
}

/// The full "spawn the memory review for this turn" decision, centralized so
/// it is unit-testable without an AppHandle (round-16 B6): memory must be
/// enabled, the session must be in scope (never aux — round-15 MAJOR-4), and
/// there must be a capture to review. The call site delegates to this so the
/// wiring and the tested decision are the same expression.
fn should_spawn_memory_review(enabled: bool, session_id: &str, capture_present: bool) -> bool {
    enabled && memory_review_in_scope(session_id) && capture_present
}

#[cfg(test)]
#[path = "forwarder_native_tests.rs"]
mod native_tests;

#[cfg(test)]
mod tests {
    use super::{memory_review_in_scope, should_spawn_memory_review};
    use std::sync::{Arc, Mutex};

    fn recovery_receipt(
        agent: Option<&str>,
        operation: Option<&str>,
        turn: Option<&str>,
        state: &str,
    ) -> super::RecoveryReceipt {
        super::RecoveryReceipt {
            agent_id: agent.map(str::to_string),
            operation_id: operation.map(str::to_string),
            turn_id: turn.map(str::to_string),
            attempt: 1,
            max_attempts: 20,
            next_retry_at_ms: Some(1_900_000_000_000),
            state: state.into(),
        }
    }

    fn job_label(job: &super::RecoveryPersistenceJob) -> (String, String) {
        match job {
            super::RecoveryPersistenceJob::Receipt { receipt, .. } => (
                receipt.agent_id.clone().unwrap_or_default(),
                receipt.state.clone(),
            ),
            super::RecoveryPersistenceJob::Terminal { agent_id, status } => {
                (agent_id.clone(), (*status).to_string())
            }
        }
    }

    #[test]
    fn model_recovery_child_terminal_closes_only_that_live_observation() {
        use deepseek_tui::tools::subagent::AgentWorkerStatus as Status;
        let mut observations = super::ChildRecoveryReceipts::new();
        let receipt = recovery_receipt(Some("child-a"), Some("operation-a"), None, "waiting");
        assert!(
            observations
                .insert_waiting(receipt.clone())
                .receipt
                .is_some()
        );
        let mut second = receipt;
        second.agent_id = Some("child-b".into());
        assert!(observations.insert_waiting(second).receipt.is_some());
        assert!(
            super::finish_child_recovery(&mut observations, "child-a", Status::Running).is_empty()
        );
        let terminal =
            super::finish_child_recovery(&mut observations, "child-a", Status::Cancelled);
        assert_eq!(terminal.len(), 1);
        let terminal = &terminal[0];
        assert_eq!(terminal.state, "cancelled");
        assert_eq!(terminal.operation_id.as_deref(), Some("operation-a"));
        assert_eq!(terminal.attempt, 1);
        assert!(terminal.next_retry_at_ms.is_none());
        assert_eq!(observations.pending_len(), 1);
        assert!(
            observations
                .by_operation
                .contains_key(&("child-b".to_string(), "operation-a".to_string(),))
        );
        assert!(
            super::finish_child_recovery(&mut observations, "child-a", Status::Completed)
                .is_empty()
        );
        let stopped = super::finish_child_recovery(&mut observations, "child-b", Status::Failed);
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].state, "stopped");
        assert!(stopped[0].next_retry_at_ms.is_none());
        assert_eq!(observations.pending_len(), 0);
        // The settled operation is tombstoned, so its late waiting replay is
        // rejected instead of reinserting a bogus stopped notice.
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    Some("child-b"),
                    Some("operation-a"),
                    None,
                    "waiting",
                ))
                .receipt
                .is_none()
        );
    }

    #[test]
    fn concurrent_child_recovery_operations_same_agent_are_all_settled() {
        use deepseek_tui::tools::subagent::AgentWorkerStatus as Status;
        let mut observations = super::ChildRecoveryReceipts::new();
        let base = recovery_receipt(Some("child-a"), Some("operation-1"), None, "waiting");
        let mut second = base.clone();
        second.operation_id = Some("operation-2".into());
        second.attempt = 2;
        assert!(observations.insert_waiting(base.clone()).receipt.is_some());
        assert!(
            observations
                .insert_waiting(second.clone())
                .receipt
                .is_some()
        );
        assert_eq!(
            observations.pending_len(),
            2,
            "same agent must not overwrite concurrent operations"
        );
        // The worker terminal settles every live operation for the agent.
        let settled = super::finish_child_recovery(&mut observations, "child-a", Status::Cancelled);
        assert_eq!(settled.len(), 2);
        assert_eq!(settled[0].operation_id.as_deref(), Some("operation-1"));
        assert_eq!(settled[0].state, "cancelled");
        assert_eq!(settled[1].operation_id.as_deref(), Some("operation-2"));
        assert_eq!(settled[1].state, "cancelled");
        assert!(
            settled
                .iter()
                .all(|receipt| receipt.next_retry_at_ms.is_none())
        );
        assert_eq!(observations.pending_len(), 0);
        // Both operations are tombstoned; a late waiting replay is rejected.
        assert!(observations.insert_waiting(base.clone()).receipt.is_none());
        assert!(
            observations
                .insert_waiting(second.clone())
                .receipt
                .is_none()
        );
        assert_eq!(observations.pending_len(), 0);
        // Operation-scoped tombstones do not suppress a later operation on the
        // same agent.
        let next_operation =
            recovery_receipt(Some("child-a"), Some("operation-3"), None, "waiting");
        assert!(
            observations
                .insert_waiting(next_operation)
                .receipt
                .is_some()
        );
        assert_eq!(observations.pending_len(), 1);
    }

    #[test]
    fn anonymous_child_operations_get_distinct_identities_and_settle() {
        use deepseek_tui::tools::subagent::AgentWorkerStatus as Status;
        // An anonymous waiting at a lower attempt than the sole in-flight
        // candidate cannot be a continuation of that candidate, so it mints
        // a distinct synthetic identity and both stay pending.
        let mut concurrent_agent = super::ChildRecoveryReceipts::new();
        let mut base = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        base.attempt = 2;
        let first = concurrent_agent
            .insert_waiting(base.clone())
            .receipt
            .expect("first anonymous waiting inserts");
        let first_id = first.operation_id.clone().expect("synthetic id stamped");
        assert!(
            !first_id.is_empty() && first_id.chars().count() <= super::MAX_CHILD_RECOVERY_KEY_CHARS
        );
        let mut concurrent = base.clone();
        concurrent.attempt = 1;
        let concurrent = concurrent_agent
            .insert_waiting(concurrent)
            .receipt
            .expect("concurrent anonymous waiting inserts");
        let concurrent_id = concurrent
            .operation_id
            .clone()
            .expect("synthetic id stamped");
        assert_ne!(first_id, concurrent_id);
        assert_eq!(concurrent_agent.pending_len(), 2);
        let settled =
            super::finish_child_recovery(&mut concurrent_agent, "child-a", Status::Cancelled);
        assert_eq!(settled.len(), 2);
        assert_eq!(settled[0].operation_id.as_deref(), Some(first_id.as_str()));
        assert_eq!(
            settled[1].operation_id.as_deref(),
            Some(concurrent_id.as_str())
        );
        assert!(settled.iter().all(|receipt| receipt.state == "cancelled"));
        assert_eq!(concurrent_agent.pending_len(), 0);

        // An increasing attempt updates the same anonymous operation, and a
        // terminal receipt without operation_id settles and stamps it.
        let mut observations = super::ChildRecoveryReceipts::new();
        let first = observations
            .insert_waiting(recovery_receipt(
                Some("child-b"),
                None,
                Some("turn-2"),
                "waiting",
            ))
            .receipt
            .expect("anonymous waiting inserts");
        let synthetic_id = first.operation_id.clone().expect("synthetic id stamped");
        let mut retry = recovery_receipt(Some("child-b"), None, Some("turn-2"), "waiting");
        retry.attempt = 2;
        retry.next_retry_at_ms = Some(1_900_000_000_999);
        let retry = observations
            .insert_waiting(retry)
            .receipt
            .expect("retry updates anonymous operation");
        assert_eq!(retry.operation_id.as_deref(), Some(synthetic_id.as_str()));
        assert_eq!(retry.attempt, 2);
        assert_eq!(observations.pending_len(), 1);
        let mut terminal = recovery_receipt(Some("child-b"), None, Some("turn-2"), "recovered");
        terminal.attempt = 2;
        terminal.next_retry_at_ms = None;
        let terminal = observations
            .settle_operation(terminal)
            .expect("matched anonymous terminal is publishable");
        assert_eq!(
            terminal.operation_id.as_deref(),
            Some(synthetic_id.as_str())
        );
        assert_eq!(observations.pending_len(), 0);
        // Anonymous settlements never write tombstones for synthetic ids.
        assert!(!observations.is_operation_settled("child-b", &synthetic_id));
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    Some("child-b"),
                    None,
                    Some("turn-2"),
                    "waiting"
                ))
                .receipt
                .is_some()
        );
    }

    #[test]
    fn insert_waiting_without_child_agent_is_rejected() {
        let mut observations = super::ChildRecoveryReceipts::new();
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    None,
                    Some("operation-a"),
                    Some("turn-1"),
                    "waiting",
                ))
                .receipt
                .is_none()
        );
        assert_eq!(observations.pending_len(), 0);
    }

    #[test]
    fn operation_scoped_tombstone_allows_new_operations_same_agent() {
        let mut observations = super::ChildRecoveryReceipts::new();
        let settled = observations
            .settle_operation(recovery_receipt(
                Some("child-a"),
                Some("operation-1"),
                None,
                "recovered",
            ))
            .expect("named terminal is always publishable");
        assert_eq!(settled.operation_id.as_deref(), Some("operation-1"));
        assert!(observations.is_operation_settled("child-a", "operation-1"));
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    Some("child-a"),
                    Some("operation-1"),
                    None,
                    "waiting",
                ))
                .receipt
                .is_none()
        );
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    Some("child-a"),
                    Some("operation-2"),
                    None,
                    "waiting",
                ))
                .receipt
                .is_some()
        );
        assert!(!observations.is_operation_settled("child-a", "operation-2"));
    }

    #[test]
    fn tombstone_eviction_is_bounded_and_reopens_only_evicted_operation() {
        let mut observations = super::ChildRecoveryReceipts::new();
        for index in 0..=super::MAX_SETTLED_CHILD_OPERATIONS {
            let operation = format!("operation-{index}");
            assert!(
                observations
                    .settle_operation(recovery_receipt(
                        Some("child-a"),
                        Some(&operation),
                        None,
                        "recovered",
                    ))
                    .is_some()
            );
        }
        assert!(!observations.is_operation_settled("child-a", "operation-0"));
        assert!(observations.is_operation_settled(
            "child-a",
            &format!("operation-{}", super::MAX_SETTLED_CHILD_OPERATIONS)
        ));
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    Some("child-a"),
                    Some("operation-0"),
                    None,
                    "waiting",
                ))
                .receipt
                .is_some()
        );
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    Some("child-a"),
                    Some(&format!(
                        "operation-{}",
                        super::MAX_SETTLED_CHILD_OPERATIONS
                    )),
                    None,
                    "waiting",
                ))
                .receipt
                .is_none()
        );
        assert_eq!(observations.pending_len(), 1);
    }

    #[test]
    fn pending_map_and_key_lengths_are_bounded() {
        let mut observations = super::ChildRecoveryReceipts::new();
        let long_agent = "a".repeat(4096);
        let long_operation = "b".repeat(4096);
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    Some(&long_agent),
                    Some(&long_operation),
                    None,
                    "waiting",
                ))
                .receipt
                .is_some()
        );
        let agent_key = super::bounded_identity_part(&long_agent);
        let operation_key = super::bounded_identity_part(&long_operation);
        assert!(agent_key.chars().count() <= super::MAX_CHILD_RECOVERY_KEY_CHARS);
        assert!(operation_key.chars().count() <= super::MAX_CHILD_RECOVERY_KEY_CHARS);
        assert_ne!(
            super::bounded_identity_part(&long_agent),
            super::bounded_identity_part(&format!("{long_agent}x"))
        );
        assert!(
            observations
                .by_operation
                .contains_key(&(agent_key, operation_key))
        );

        let mut filled = super::ChildRecoveryReceipts::new();
        let mut evicted_total = Vec::new();
        for index in 0..super::MAX_PENDING_CHILD_OPERATIONS + 5 {
            let operation = format!("operation-{index}");
            let outcome = filled.insert_waiting(recovery_receipt(
                Some("child-a"),
                Some(&operation),
                None,
                "waiting",
            ));
            assert!(outcome.receipt.is_some());
            evicted_total.extend(outcome.evicted_stopped);
        }
        assert_eq!(
            evicted_total.len(),
            5,
            "overflow must emit stopped receipts for each evicted pending operation"
        );
        for (index, evicted) in evicted_total.iter().enumerate() {
            assert_eq!(
                evicted.operation_id.as_deref(),
                Some(format!("operation-{index}").as_str())
            );
            assert_eq!(evicted.state, "stopped");
            assert!(evicted.next_retry_at_ms.is_none());
        }
        assert_eq!(filled.pending_len(), super::MAX_PENDING_CHILD_OPERATIONS);
        let first_key = (
            super::bounded_identity_part("child-a"),
            super::bounded_identity_part("operation-0"),
        );
        let last_operation = format!("operation-{}", super::MAX_PENDING_CHILD_OPERATIONS + 4);
        let last_key = (
            super::bounded_identity_part("child-a"),
            super::bounded_identity_part(&last_operation),
        );
        assert!(!filled.by_operation.contains_key(&first_key));
        assert!(filled.by_operation.contains_key(&last_key));
    }

    #[test]
    fn cancelled_and_stopped_receipts_allow_same_operation_reopen() {
        for reopen_state in ["cancelled", "stopped"] {
            let mut observations = super::ChildRecoveryReceipts::new();
            let op = format!("op-reopen-{reopen_state}");
            let mut first = recovery_receipt(Some("child-a"), Some(&op), Some("turn-1"), "waiting");
            first.attempt = 1;
            let first_out = observations.insert_waiting(first);
            assert!(first_out.receipt.is_some());
            assert!(first_out.evicted_stopped.is_empty());

            let mut end =
                recovery_receipt(Some("child-a"), Some(&op), Some("turn-1"), reopen_state);
            end.attempt = 2;
            end.next_retry_at_ms = None;
            let settled = observations
                .settle_operation(end)
                .expect("named reopen terminal is publishable");
            assert_eq!(settled.operation_id.as_deref(), Some(op.as_str()));
            assert_eq!(observations.pending_len(), 0);
            assert!(
                !observations.is_operation_settled("child-a", &op),
                "{reopen_state} must not tombstone an operation that can reopen"
            );

            for attempt in [3, 4] {
                let mut waiting =
                    recovery_receipt(Some("child-a"), Some(&op), Some("turn-1"), "waiting");
                waiting.attempt = attempt;
                let outcome = observations.insert_waiting(waiting);
                let receipt = outcome.receipt.expect("reopened waiting must be admitted");
                assert_eq!(receipt.attempt, attempt);
                assert_eq!(receipt.state, "waiting");
            }
            assert_eq!(
                observations.pending_len(),
                1,
                "reopened attempts must update the same operation slot"
            );
            let pending_entry = observations
                .pending
                .values()
                .next()
                .expect("one pending entry");
            assert_eq!(pending_entry.receipt.attempt, 4);
            assert_eq!(pending_entry.receipt.state, "waiting");
        }
    }

    #[test]
    fn interrupted_and_recovered_still_tombstone_late_waiting_on_same_operation() {
        use deepseek_tui::tools::subagent::AgentWorkerStatus as Status;

        for tombstone_source in ["recovered", "interrupted", "worker-terminal"] {
            let mut observations = super::ChildRecoveryReceipts::new();
            let op = format!("op-final-{tombstone_source}");
            assert!(
                observations
                    .insert_waiting(recovery_receipt(
                        Some("child-a"),
                        Some(&op),
                        Some("turn-1"),
                        "waiting",
                    ))
                    .receipt
                    .is_some()
            );
            if tombstone_source != "worker-terminal" {
                assert!(
                    observations
                        .settle_operation(recovery_receipt(
                            Some("child-a"),
                            Some(&op),
                            Some("turn-1"),
                            tombstone_source,
                        ))
                        .is_some()
                );
            } else {
                let settled =
                    super::finish_child_recovery(&mut observations, "child-a", Status::Failed);
                assert_eq!(settled.len(), 1);
            }
            assert_eq!(observations.pending_len(), 0);
            assert!(observations.is_operation_settled("child-a", &op));
            assert!(
                observations
                    .insert_waiting(recovery_receipt(
                        Some("child-a"),
                        Some(&op),
                        Some("turn-1"),
                        "waiting",
                    ))
                    .receipt
                    .is_none(),
                "late waiting after {tombstone_source} must be rejected"
            );
            let next_op = format!("{op}-next");
            assert!(
                observations
                    .insert_waiting(recovery_receipt(
                        Some("child-a"),
                        Some(&next_op),
                        Some("turn-1"),
                        "waiting",
                    ))
                    .receipt
                    .is_some(),
                "a new operation_id on the same agent must remain admissible"
            );
        }
    }

    #[test]
    fn anonymous_retry_deterministically_updates_lowest_seq_exact_candidate() {
        // Seeded concurrent anonymous entries A (older seq) and B at attempt 1:
        // an ambiguous continuation updates ONE chosen existing entry by the
        // deterministic rule (lowest seq on tied attempt; never minting a new
        // slot that a single terminal could never close) and never stamps B's
        // id on A's chosen slot.
        let mut seeded = super::ChildRecoveryReceipts::new();
        let id_a = seeded.next_anonymous_identity("child-a");
        let id_b = seeded.next_anonymous_identity("child-a");
        let key_a = ("child-a".to_string(), id_a.clone());
        let key_b = ("child-a".to_string(), id_b.clone());
        let mut sa = recovery_receipt(Some("child-a"), Some(&id_a), Some("turn-1"), "waiting");
        sa.next_retry_at_ms = Some(1_900_000_000_111);
        let mut sb = recovery_receipt(Some("child-a"), Some(&id_b), Some("turn-1"), "waiting");
        sb.next_retry_at_ms = Some(1_900_000_000_333);
        seeded.insert_pending("child-a".into(), key_a.clone(), sa, true);
        seeded.insert_pending("child-a".into(), key_b.clone(), sb, true);
        assert_eq!(seeded.pending_len(), 2);
        assert_ne!(id_a, id_b);

        let mut retry_a = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        retry_a.attempt = 2;
        retry_a.next_retry_at_ms = Some(1_900_000_000_444);
        let outcome = seeded.insert_waiting(retry_a);
        let retry_receipt = outcome.receipt.expect("retry admitted");
        assert_eq!(
            retry_receipt.operation_id.as_deref(),
            Some(id_a.as_str()),
            "tie on attempt 1 breaks by lowest seq (A) and stamps A's own synthetic id"
        );
        assert_ne!(retry_receipt.operation_id.as_deref(), Some(id_b.as_str()));
        let a_entry = seeded
            .by_operation
            .get(&key_a)
            .and_then(|seq| seeded.pending.get(seq))
            .expect("A remains pending under its own key");
        assert_eq!(a_entry.receipt.attempt, 2);
        assert_eq!(a_entry.receipt.next_retry_at_ms, Some(1_900_000_000_444));
        assert_eq!(a_entry.receipt.operation_id.as_deref(), Some(id_a.as_str()));
        let b_entry = seeded
            .by_operation
            .get(&key_b)
            .and_then(|seq| seeded.pending.get(seq))
            .expect("B remains pending under its own key");
        assert_eq!(b_entry.receipt.attempt, 1);
        assert_eq!(b_entry.receipt.next_retry_at_ms, Some(1_900_000_000_333));
        assert_eq!(b_entry.receipt.operation_id.as_deref(), Some(id_b.as_str()));
        assert_eq!(b_entry.key, key_b);
        assert_eq!(
            seeded.pending_len(),
            2,
            "ambiguous retry mints no extra slot"
        );
        assert_eq!(
            seeded.by_operation.len(),
            2,
            "pending and by_operation bijection holds"
        );
        for (state, attempt) in [("interrupted", 2), ("recovered", 1)] {
            let mut terminal = recovery_receipt(Some("child-a"), None, Some("turn-1"), state);
            terminal.attempt = attempt;
            let settled = seeded
                .settle_operation(terminal)
                .expect("seeded candidate matches a stamped terminal");
            assert!(settled.operation_id.is_some());
        }
        assert_eq!(seeded.pending_len(), 0, "both slots close without orphans");

        // Pure `insert_waiting` flow: A advances to attempt 2, then B at
        // attempt 1 has no `attempt <= 1` continuation candidate so it gets a
        // distinct id; an ambiguous attempt-2 retry updates one existing slot
        // (unique exact A) without touching or cross-stamping B, and both
        // slots close on their terminals.
        let mut observations = super::ChildRecoveryReceipts::new();
        let mut a1 = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        a1.next_retry_at_ms = Some(1_900_000_000_111);
        let flow_a_id = observations
            .insert_waiting(a1)
            .receipt
            .and_then(|r| r.operation_id)
            .expect("A gets synthetic id");
        let mut a2 = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        a2.attempt = 2;
        assert_eq!(
            observations
                .insert_waiting(a2)
                .receipt
                .and_then(|r| r.operation_id)
                .as_deref(),
            Some(flow_a_id.as_str())
        );
        let mut b1 = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        b1.next_retry_at_ms = Some(1_900_000_000_333);
        let flow_b_id = observations
            .insert_waiting(b1)
            .receipt
            .and_then(|r| r.operation_id)
            .expect("B gets synthetic id");
        assert_ne!(flow_a_id, flow_b_id);
        let mut a_retry2 = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        a_retry2.attempt = 2;
        let ambiguous = observations.insert_waiting(a_retry2).receipt.unwrap();
        assert_eq!(ambiguous.operation_id.as_deref(), Some(flow_a_id.as_str()));
        assert_ne!(ambiguous.operation_id.as_deref(), Some(flow_b_id.as_str()));
        assert_eq!(observations.pending_len(), 2);
        let b_entry = observations
            .by_operation
            .get(&("child-a".to_string(), flow_b_id.clone()))
            .and_then(|seq| observations.pending.get(seq))
            .expect("B untouched by A's retry");
        assert_eq!(b_entry.receipt.attempt, 1);
        assert_eq!(b_entry.receipt.next_retry_at_ms, Some(1_900_000_000_333));

        for (expected_remaining, attempt) in [(1, 2), (0, 1)] {
            let mut receipt = recovery_receipt(Some("child-a"), None, Some("turn-1"), "recovered");
            receipt.attempt = attempt;
            let terminal = observations
                .settle_operation(receipt)
                .expect("each terminal closes one stamped slot");
            assert!(terminal.operation_id.is_some());
            assert_eq!(observations.pending_len(), expected_remaining);
        }
        assert!(observations.tombstone_keys.is_empty());
    }

    #[test]
    fn anonymous_cross_turn_terminal_does_not_settle_other_turn_entry() {
        let mut observations = super::ChildRecoveryReceipts::new();
        let first = observations
            .insert_waiting(recovery_receipt(
                Some("child-a"),
                None,
                Some("turn-1"),
                "waiting",
            ))
            .receipt
            .unwrap();
        let synthetic_id = first.operation_id.clone().unwrap();
        for state in ["recovered", "stopped"] {
            let terminal = observations.settle_operation(recovery_receipt(
                Some("child-a"),
                None,
                Some("turn-3"),
                state,
            ));
            assert!(
                terminal.is_none(),
                "cross-turn anonymous terminal must be suppressed, not published unstamped"
            );
            let publications = observations.model_recovery_publications(recovery_receipt(
                Some("child-a"),
                None,
                Some("turn-3"),
                state,
            ));
            assert!(
                publications.is_empty(),
                "suppression skips both live publish and writer enqueue batch"
            );
            assert_eq!(observations.pending_len(), 1);
        }
        assert!(
            observations
                .by_operation
                .values()
                .any(
                    |seq| observations.pending[seq].receipt.operation_id.as_deref()
                        == Some(synthetic_id.as_str())
                ),
            "turn-1 anonymous entry must remain pending"
        );
        assert!(!observations.is_operation_settled("child-a", &synthetic_id));
        assert!(observations.tombstone_keys.is_empty());
    }

    #[test]
    fn anonymous_same_attempt_deadline_extension_updates_in_place() {
        let mut observations = super::ChildRecoveryReceipts::new();
        let first = observations
            .insert_waiting(recovery_receipt(
                Some("child-a"),
                None,
                Some("turn-1"),
                "waiting",
            ))
            .receipt
            .unwrap();
        let synthetic_id = first.operation_id.clone().unwrap();
        let mut extension = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        extension.next_retry_at_ms = Some(1_900_000_060_000);
        let updated = observations.insert_waiting(extension).receipt.unwrap();
        assert_eq!(updated.operation_id.as_deref(), Some(synthetic_id.as_str()));
        assert_eq!(updated.next_retry_at_ms, Some(1_900_000_060_000));
        assert_eq!(observations.pending_len(), 1);
    }

    #[test]
    fn unmatched_anonymous_terminal_mints_no_key_and_no_tombstone() {
        let mut observations = super::ChildRecoveryReceipts::new();
        let terminal = observations.settle_operation(recovery_receipt(
            Some("child-a"),
            None,
            Some("turn-1"),
            "stopped",
        ));
        assert!(terminal.is_none());
        let publications = observations.model_recovery_publications(recovery_receipt(
            Some("child-a"),
            None,
            Some("turn-1"),
            "stopped",
        ));
        assert!(publications.is_empty());
        assert_eq!(observations.pending_len(), 0);
        assert!(observations.anonymous_counters.is_empty());
        assert!(observations.tombstone_keys.is_empty());
        assert!(!observations.is_operation_settled("child-a", "pinvou-anonymous-1"));

        // Named terminals are never suppressed, even when unmatched.
        let named = observations
            .settle_operation(recovery_receipt(
                Some("child-a"),
                Some("named-unmatched"),
                Some("turn-1"),
                "stopped",
            ))
            .expect("unmatched named stopped terminal still passes through");
        assert_eq!(named.operation_id.as_deref(), Some("named-unmatched"));
        assert!(!observations.is_operation_settled("child-a", "named-unmatched"));
    }

    #[test]
    fn anonymous_2_1_2_sequence_and_stamped_terminals_close_deterministically() {
        use deepseek_tui::tools::subagent::AgentWorkerStatus as Status;

        // Direct insert_waiting sequence A(2), B(1), C(2): B(1) mints a new
        // entry because A(2) is ahead of attempt 1; C(2) updates A's slot.
        let mut flow = super::ChildRecoveryReceipts::new();
        let mut ids = Vec::new();
        for attempt in [2, 1, 2] {
            let mut waiting = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            waiting.attempt = attempt;
            let published = flow.model_recovery_publications(waiting);
            assert_eq!(published.len(), 1);
            ids.push(published[0].operation_id.clone().unwrap());
        }
        assert_eq!(flow.pending_len(), 2);
        assert_eq!(ids[0], ids[2]);
        assert_ne!(ids[0], ids[1]);
        let mut seen_terminal_ids = Vec::new();
        for attempt in [1, 2] {
            let mut stopped = recovery_receipt(Some("child-a"), None, Some("turn-1"), "stopped");
            stopped.attempt = attempt;
            stopped.next_retry_at_ms = None;
            let published = flow.model_recovery_publications(stopped);
            assert_eq!(published.len(), 1);
            assert!(published[0].operation_id.is_some());
            assert_eq!(published[0].state, "stopped");
            seen_terminal_ids.push(published[0].operation_id.clone().unwrap());
        }
        seen_terminal_ids.sort();
        let mut expected_ids = ids[..2].to_vec();
        expected_ids.sort();
        assert_eq!(seen_terminal_ids, expected_ids);
        assert_eq!(flow.pending_len(), 0);

        // Literal three live slots A(2), B(1), C(2) on one turn:
        // stopped(attempt=1) closes unique exact B (-2); a second behind
        // stopped(attempt=1) is suppressed because only attempt-2 candidates
        // remain; then two stopped(attempt=2) close A(-1) then C(-3) by
        // deterministic lowest-seq tie-break among equal attempts.
        let mut seeded = super::ChildRecoveryReceipts::new();
        for (attempt, id) in [
            (2, "pinvou-anonymous-1"),
            (1, "pinvou-anonymous-2"),
            (2, "pinvou-anonymous-3"),
        ] {
            let mut receipt =
                recovery_receipt(Some("child-a"), Some(id), Some("turn-1"), "waiting");
            receipt.attempt = attempt;
            seeded.insert_pending(
                "child-a".into(),
                ("child-a".into(), id.into()),
                receipt,
                true,
            );
        }
        for (attempt, expected) in [
            (1, Some("pinvou-anonymous-2")),
            (1, None),
            (2, Some("pinvou-anonymous-1")),
            (2, Some("pinvou-anonymous-3")),
        ] {
            let mut stopped = recovery_receipt(Some("child-a"), None, Some("turn-1"), "stopped");
            stopped.attempt = attempt;
            let settled = seeded.settle_operation(stopped);
            assert_eq!(
                settled.as_ref().and_then(|r| r.operation_id.as_deref()),
                expected
            );
            if let Some(settled) = settled {
                assert_eq!(settled.state, "stopped");
            }
        }
        assert_eq!(seeded.pending_len(), 0);
        assert!(
            super::finish_child_recovery(&mut seeded, "child-a", Status::Completed).is_empty(),
            "worker terminal has nothing left to close"
        );
    }

    #[test]
    fn anonymous_candidate_selection_never_closes_candidates_ahead_of_terminal() {
        // All candidates ahead of receipt.attempt: suppress regardless of
        // insertion order or sole-candidate status; no victim slot is removed.
        for entries in [
            [("synthetic-a", 4u32), ("synthetic-b", 3u32)],
            [("synthetic-b", 3u32), ("synthetic-a", 4u32)],
        ] {
            let mut observations = super::ChildRecoveryReceipts::new();
            for (id, attempt) in entries.iter() {
                let mut receipt =
                    recovery_receipt(Some("child-a"), Some(id), Some("turn-1"), "waiting");
                receipt.attempt = *attempt;
                observations.insert_pending(
                    "child-a".into(),
                    ("child-a".into(), (*id).to_string()),
                    receipt,
                    true,
                );
            }
            let mut terminal = recovery_receipt(Some("child-a"), None, Some("turn-1"), "stopped");
            terminal.attempt = 1;
            assert!(observations.settle_operation(terminal).is_none());
            assert_eq!(observations.pending_len(), 2);
        }

        // Non-exact `<=` rule still picks highest qualifying attempt: B(2)
        // beats C(1) when terminal attempt is 3 and A(4) is ahead.
        let mut non_exact = super::ChildRecoveryReceipts::new();
        for (id, attempt) in [
            ("synthetic-a", 4u32),
            ("synthetic-b", 2u32),
            ("synthetic-c", 1u32),
        ] {
            let mut receipt =
                recovery_receipt(Some("child-a"), Some(id), Some("turn-1"), "waiting");
            receipt.attempt = attempt;
            non_exact.insert_pending(
                "child-a".into(),
                ("child-a".into(), id.to_string()),
                receipt,
                true,
            );
        }
        let mut three = recovery_receipt(Some("child-a"), None, Some("turn-1"), "stopped");
        three.attempt = 3;
        let chosen = non_exact.settle_operation(three).unwrap();
        assert_eq!(chosen.operation_id.as_deref(), Some("synthetic-b"));

        // A behind terminal on a newer active slot is suppressed, leaving the
        // victim's subsequent real `recovered` able to close its own card.
        let mut sole = super::ChildRecoveryReceipts::new();
        let mut ahead = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        ahead.attempt = 5;
        let ahead_id = sole.insert_waiting(ahead).receipt.unwrap().operation_id;
        let mut behind_terminal =
            recovery_receipt(Some("child-a"), None, Some("turn-1"), "cancelled");
        behind_terminal.attempt = 2;
        assert!(sole.settle_operation(behind_terminal).is_none());
        assert_eq!(sole.pending_len(), 1);
        let mut recovered = recovery_receipt(Some("child-a"), None, Some("turn-1"), "recovered");
        recovered.attempt = 5;
        let closed = sole.settle_operation(recovered).unwrap();
        assert_eq!(closed.operation_id, ahead_id);
        assert_eq!(closed.state, "recovered");
        assert_eq!(sole.pending_len(), 0);
    }

    #[test]
    fn sequential_anonymous_episodes_leave_no_orphan_or_reused_cards_or_pending() {
        // Model real `upsertRecoveryNotice` item retention: items stay in
        // `items` after terminals (`recovered` becomes hidden rather than
        // deleted), and a reused `(agent_id, operation_id)` mutates the old
        // item in place rather than appending a fresh card.
        let mut observations = super::ChildRecoveryReceipts::new();
        let mut items = Vec::<(String, String, String)>::new();
        let apply = |batch: Vec<super::RecoveryReceipt>,
                     items: &mut Vec<(String, String, String)>| {
            for receipt in batch {
                let agent = receipt.agent_id.clone().unwrap();
                let operation = receipt
                    .operation_id
                    .clone()
                    .expect("child publication must carry an operation_id");
                if receipt.state == "waiting" {
                    if let Some(existing) = items
                        .iter_mut()
                        .find(|(a, o, _)| a == &agent && o == &operation)
                    {
                        existing.2 = "waiting".into();
                    } else {
                        items.push((agent, operation, "waiting".into()));
                    }
                } else {
                    let existing = items
                        .iter_mut()
                        .find(|(a, o, _)| a == &agent && o == &operation)
                        .expect("terminal must match an existing card, never create an orphan");
                    existing.2 = if receipt.state == "recovered" {
                        "hidden".into()
                    } else {
                        "closed".into()
                    };
                }
            }
        };
        let active_waits = |items: &Vec<(String, String, String)>| {
            items
                .iter()
                .filter(|(_, _, state)| state == "waiting")
                .count()
        };

        for _ in 0..2 {
            let batch = observations.model_recovery_publications(recovery_receipt(
                Some("child-a"),
                None,
                Some("turn-1"),
                "waiting",
            ));
            apply(batch, &mut items);
        }
        assert_eq!(observations.pending_len(), 1);
        assert_eq!(items.len(), 1);

        for attempt in [2, 3, 4] {
            let mut waiting = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            waiting.attempt = attempt;
            apply(
                observations.model_recovery_publications(waiting),
                &mut items,
            );
        }
        assert_eq!(observations.pending_len(), 1);

        // Distinct turn adds a second concurrent anonymous slot.
        let mut other_turn = recovery_receipt(Some("child-a"), None, Some("turn-2"), "waiting");
        other_turn.attempt = 1;
        apply(
            observations.model_recovery_publications(other_turn),
            &mut items,
        );
        assert_eq!(observations.pending_len(), 2);
        assert_eq!(items.len(), 2);

        for (turn, attempt) in [("turn-1", 4), ("turn-2", 1)] {
            let mut stopped = recovery_receipt(Some("child-a"), None, Some(turn), "stopped");
            stopped.attempt = attempt;
            apply(
                observations.model_recovery_publications(stopped),
                &mut items,
            );
        }
        assert_eq!(observations.pending_len(), 0);
        assert_eq!(active_waits(&items), 0);
        // Both closed items remain retained in `items` like the real frontend.
        assert_eq!(items.len(), 2);

        // A later episode must mint a NEW synthetic id, not hijack either
        // retained closed item in place.
        let mut third = recovery_receipt(Some("child-a"), None, Some("turn-3"), "waiting");
        third.attempt = 1;
        apply(observations.model_recovery_publications(third), &mut items);
        assert_eq!(
            items.len(),
            3,
            "new episode appends a fresh card, never overwrites an old one"
        );
        assert_eq!(active_waits(&items), 1);

        let remaining = super::finish_child_recovery(
            &mut observations,
            "child-a",
            deepseek_tui::tools::subagent::AgentWorkerStatus::Cancelled,
        );
        apply(remaining, &mut items);
        assert_eq!(observations.pending_len(), 0);
        assert_eq!(active_waits(&items), 0);
        assert!(observations.by_agent.is_empty());
    }

    #[test]
    fn anonymous_identity_avoids_explicit_and_tombstone_collisions_and_stays_monotonic() {
        let mut observations = super::ChildRecoveryReceipts::new();
        assert!(
            observations
                .insert_waiting(recovery_receipt(
                    Some("child-a"),
                    Some("pinvou-anonymous-1"),
                    Some("turn-1"),
                    "waiting",
                ))
                .receipt
                .is_some()
        );
        let mut anon = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        anon.attempt = 3;
        // Explicit named entry is not anonymous; counter starts at 1 and skips
        // the live explicit `pinvou-anonymous-1` to mint `-2`.
        let first_anon = observations.insert_waiting(anon).receipt.unwrap();
        assert_eq!(
            first_anon.operation_id.as_deref(),
            Some("pinvou-anonymous-2")
        );
        assert_eq!(observations.pending_len(), 2);
        assert_eq!(observations.by_operation.len(), 2);

        // Tombstone collision: reserve `-3` via a named `recovered` terminal
        // without a pending entry, then force another mint on a different turn.
        let _ = observations.settle_operation(recovery_receipt(
            Some("child-a"),
            Some("pinvou-anonymous-3"),
            Some("turn-1"),
            "recovered",
        ));
        let mut next_turn = recovery_receipt(Some("child-a"), None, Some("turn-2"), "waiting");
        next_turn.attempt = 1;
        let second_anon = observations.insert_waiting(next_turn).receipt.unwrap();
        assert_eq!(
            second_anon.operation_id.as_deref(),
            Some("pinvou-anonymous-4")
        );

        // Removing all pending entries never resets the per-agent counter, so
        // later episodes never re-mint ids of closed non-tombstoned cards.
        let pending_seqs: Vec<u64> = observations.by_agent["child-a"].iter().copied().collect();
        assert_eq!(pending_seqs.len(), 3);
        for seq in pending_seqs {
            observations.remove_pending_seq(seq);
        }
        assert!(observations.by_agent.is_empty());
        assert_eq!(observations.anonymous_counters.get("child-a"), Some(&4));
        let next = observations
            .insert_waiting(recovery_receipt(
                Some("child-a"),
                None,
                Some("turn-3"),
                "waiting",
            ))
            .receipt
            .unwrap();
        assert_eq!(next.operation_id.as_deref(), Some("pinvou-anonymous-5"));
    }

    #[test]
    fn anonymous_cancelled_or_stopped_reopen_reuses_card_and_new_episode_mints_fresh() {
        for state in ["cancelled", "stopped"] {
            let mut observations = super::ChildRecoveryReceipts::new();
            let mut first = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            first.attempt = 1;
            let first_id = observations
                .insert_waiting(first)
                .receipt
                .and_then(|r| r.operation_id)
                .expect("initial anonymous waiting");
            let mut end = recovery_receipt(Some("child-a"), None, Some("turn-1"), state);
            end.attempt = 2;
            let settled = observations
                .settle_operation(end)
                .expect("anonymous reopenable terminal is publishable");
            assert_eq!(settled.operation_id.as_deref(), Some(first_id.as_str()));
            assert_eq!(observations.pending_len(), 0);

            let mut reopen = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            reopen.attempt = 3;
            let reopened = observations
                .insert_waiting(reopen)
                .receipt
                .expect("genuine reopen admitted");
            assert_eq!(
                reopened.operation_id.as_deref(),
                Some(first_id.as_str()),
                "{state} reopen must reuse the retained card identity"
            );
            assert_eq!(observations.pending_len(), 1);

            let mut recovered =
                recovery_receipt(Some("child-a"), None, Some("turn-1"), "recovered");
            recovered.attempt = 4;
            assert_eq!(
                observations
                    .settle_operation(recovered)
                    .and_then(|r| r.operation_id)
                    .as_deref(),
                Some(first_id.as_str())
            );

            let mut fresh = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            fresh.attempt = 1;
            let fresh_id = observations
                .insert_waiting(fresh)
                .receipt
                .and_then(|r| r.operation_id)
                .expect("new episode admitted");
            assert_ne!(
                fresh_id, first_id,
                "a new episode resetting attempt must not reuse the closed card"
            );
        }
    }

    #[test]
    fn anonymous_cancelled_or_stopped_reopen_requires_strictly_higher_attempt() {
        for state in ["cancelled", "stopped"] {
            let mut observations = super::ChildRecoveryReceipts::new();
            let mut first = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            first.attempt = 2;
            let first_id = observations
                .insert_waiting(first)
                .receipt
                .and_then(|r| r.operation_id)
                .expect("initial anonymous waiting");
            let mut end = recovery_receipt(Some("child-a"), None, Some("turn-1"), state);
            end.attempt = 3;
            let settled = observations
                .settle_operation(end)
                .expect("anonymous reopenable terminal is publishable");
            assert_eq!(settled.operation_id.as_deref(), Some(first_id.as_str()));
            assert_eq!(observations.pending_len(), 0);

            // Reopen reuse is gated on `receipt.attempt > last_attempt`; the
            // SAME attempt N must therefore mint a fresh identity instead of
            // resurrecting the closed card.
            let mut same = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            same.attempt = 2;
            let same_id = observations
                .insert_waiting(same)
                .receipt
                .and_then(|r| r.operation_id)
                .expect("same-attempt waiting still admitted");
            assert_ne!(
                same_id, first_id,
                "{state} same-attempt waiting must mint a fresh identity, not reuse the closed card"
            );
            assert_eq!(observations.pending_len(), 1);

            // Close the fresh slot without re-arming the reopen entry
            // (`recovered` is not a reopenable terminal) so the LOWER attempt
            // below still sees the remembered attempt N.
            let mut recovered =
                recovery_receipt(Some("child-a"), None, Some("turn-1"), "recovered");
            recovered.attempt = 3;
            assert_eq!(
                observations
                    .settle_operation(recovered)
                    .and_then(|r| r.operation_id)
                    .as_deref(),
                Some(same_id.as_str())
            );
            assert_eq!(observations.pending_len(), 0);

            // A LOWER attempt (N-1) is stale relative to the remembered
            // terminal and must also mint a fresh identity.
            let mut lower = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            lower.attempt = 1;
            let lower_id = observations
                .insert_waiting(lower)
                .receipt
                .and_then(|r| r.operation_id)
                .expect("lower-attempt waiting still admitted");
            assert_ne!(
                lower_id, first_id,
                "{state} lower-attempt waiting must mint a fresh identity, not reuse the closed card"
            );
            assert_eq!(observations.pending_len(), 1);
        }
    }

    #[test]
    fn anonymous_reopen_threshold_is_the_terminal_attempt() {
        for state in ["cancelled", "stopped"] {
            let mut observations = super::ChildRecoveryReceipts::new();
            let mut first = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            first.attempt = 2;
            let first_id = observations
                .insert_waiting(first)
                .receipt
                .and_then(|r| r.operation_id)
                .expect("initial anonymous waiting");
            let mut end = recovery_receipt(Some("child-a"), None, Some("turn-1"), state);
            end.attempt = 3;
            let settled = observations
                .settle_operation(end)
                .expect("anonymous reopenable terminal is publishable");
            assert_eq!(settled.operation_id.as_deref(), Some(first_id.as_str()));
            assert_eq!(observations.pending_len(), 0);

            // The remembered threshold is the TERMINAL's attempt (3), not the
            // closed WAITING entry's attempt (2): the reuse guard admits
            // `receipt.attempt > last_attempt`, so a new-episode waiting AT
            // the terminal attempt must mint a fresh identity instead of
            // resurrecting the closed card.
            let mut equal = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
            equal.attempt = 3;
            let equal_id = observations
                .insert_waiting(equal)
                .receipt
                .and_then(|r| r.operation_id)
                .expect("terminal-attempt waiting still admitted");
            assert_ne!(
                equal_id, first_id,
                "{state} waiting at the terminal attempt must mint a fresh identity, not reuse the closed card"
            );
            assert_eq!(observations.pending_len(), 1);
        }
    }

    #[test]
    fn anonymous_worker_settlement_does_not_create_anonymous_tombstones() {
        let mut observations = super::ChildRecoveryReceipts::new();
        let mut waiting = recovery_receipt(Some("child-a"), None, Some("turn-1"), "waiting");
        waiting.attempt = 1;
        observations.insert_waiting(waiting);
        let terminal = observations
            .settle_operation(recovery_receipt(
                Some("other"),
                Some("named-op"),
                Some("turn-1"),
                "recovered",
            ))
            .expect("named terminal passes through");
        assert_eq!(terminal.operation_id.as_deref(), Some("named-op"));
        let settled = observations.settle_agent_operations("child-a", "stopped");
        assert_eq!(settled.len(), 1);
        assert!(
            observations.tombstone_keys.len() == 1
                && !observations.is_operation_settled("child-a", "pinvou-anonymous-1"),
            "worker-terminal anonymous settlement must not create an anonymous tombstone"
        );
    }

    #[test]
    fn anonymous_turn_id_none_matches_only_none_and_foreground_passes_through() {
        let mut observations = super::ChildRecoveryReceipts::new();
        let mut waiting = recovery_receipt(Some("child-a"), None, None, "waiting");
        waiting.attempt = 1;
        let id = observations
            .insert_waiting(waiting)
            .receipt
            .and_then(|r| r.operation_id)
            .expect("anonymous waiting with no turn id");
        let looked_up = observations.settle_operation(recovery_receipt(
            Some("child-a"),
            None,
            Some("turn-1"),
            "recovered",
        ));
        assert!(looked_up.is_none());
        let settled = observations
            .settle_operation(recovery_receipt(Some("child-a"), None, None, "recovered"))
            .expect("same None turn id settles");
        assert_eq!(settled.operation_id.as_deref(), Some(id.as_str()));

        let foreground = recovery_receipt(None, None, Some("turn-2"), "waiting");
        let published = observations.model_recovery_publications(foreground.clone());
        assert_eq!(published.len(), 1);
        assert!(published[0].agent_id.is_none());
        assert_eq!(published[0].turn_id.as_deref(), Some("turn-2"));
        assert_eq!(published[0].state, "waiting");
    }

    #[test]
    fn model_recovery_publications_preserve_cap_eviction_order() {
        let mut observations = super::ChildRecoveryReceipts::new();
        for index in 0..super::MAX_PENDING_CHILD_OPERATIONS {
            let op = format!("op-{index}");
            let batch = observations.model_recovery_publications(recovery_receipt(
                Some("child-a"),
                Some(&op),
                Some("turn-1"),
                "waiting",
            ));
            assert_eq!(batch.len(), 1);
            assert_eq!(batch[0].state, "waiting");
        }
        let overflow = observations.model_recovery_publications(recovery_receipt(
            Some("child-a"),
            Some("op-overflow"),
            Some("turn-1"),
            "waiting",
        ));
        assert_eq!(overflow.len(), 2);
        assert_eq!(overflow[0].operation_id.as_deref(), Some("op-0"));
        assert_eq!(overflow[0].state, "stopped");
        assert!(overflow[0].next_retry_at_ms.is_none());
        assert_eq!(overflow[1].operation_id.as_deref(), Some("op-overflow"));
        assert_eq!(overflow[1].state, "waiting");
        assert_eq!(
            observations.pending_len(),
            super::MAX_PENDING_CHILD_OPERATIONS
        );
        assert_eq!(
            observations.by_operation.len(),
            super::MAX_PENDING_CHILD_OPERATIONS
        );
    }

    #[test]
    fn model_recovery_filter_applies_only_to_foreground_turns() {
        let foreground_stale =
            recovery_receipt(None, Some("operation-a"), Some("old-turn"), "waiting");
        assert!(!super::model_recovery_is_for_current_turn(
            &foreground_stale,
            Some("live-turn")
        ));
        let foreground_current =
            recovery_receipt(None, Some("operation-a"), Some("live-turn"), "waiting");
        assert!(super::model_recovery_is_for_current_turn(
            &foreground_current,
            Some("live-turn")
        ));
        let foreground_no_turn = recovery_receipt(None, Some("operation-a"), None, "waiting");
        assert!(super::model_recovery_is_for_current_turn(
            &foreground_no_turn,
            Some("live-turn")
        ));
        let child_origin_turn = recovery_receipt(
            Some("child-a"),
            Some("operation-a"),
            Some("old-turn"),
            "waiting",
        );
        assert!(super::model_recovery_is_for_current_turn(
            &child_origin_turn,
            Some("live-turn")
        ));
        assert!(super::model_recovery_is_for_current_turn(
            &child_origin_turn,
            None
        ));
    }

    #[tokio::test]
    async fn model_recovery_forwarder_abort_settles_only_waiting_children() {
        use deepseek_tui::tools::subagent::AgentWorkerStatus as Status;

        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (stopped_tx, mut stopped_rx) = tokio::sync::mpsc::unbounded_channel();
        let observer = tokio::spawn(async move {
            let mut observations = super::ChildRecoveryObservations {
                pending: super::ChildRecoveryReceipts::new(),
                publish_stopped: |receipt: &super::RecoveryReceipt| {
                    let _ = stopped_tx.send(receipt.clone());
                },
            };
            let waiting = {
                let mut receipt = recovery_receipt(
                    Some("waiting-child"),
                    Some("waiting-operation"),
                    None,
                    "waiting",
                );
                receipt.attempt = 3;
                receipt
            };
            let mut second_waiting = waiting.clone();
            second_waiting.agent_id = Some("waiting-child-2".into());
            second_waiting.operation_id = Some("waiting-operation-2".into());
            let mut completed = waiting.clone();
            completed.agent_id = Some("completed-child".into());
            completed.operation_id = Some("completed-operation".into());
            assert!(
                observations
                    .pending
                    .insert_waiting(waiting)
                    .receipt
                    .is_some()
            );
            assert!(
                observations
                    .pending
                    .insert_waiting(completed)
                    .receipt
                    .is_some()
            );
            assert_eq!(
                super::finish_child_recovery(
                    &mut observations.pending,
                    "completed-child",
                    Status::Completed,
                )
                .len(),
                1
            );
            assert!(
                observations
                    .pending
                    .insert_waiting(second_waiting)
                    .receipt
                    .is_some()
            );
            let _ = ready_tx.send(());
            std::future::pending::<()>().await;
        });

        ready_rx.await.unwrap();
        observer.abort();
        assert!(observer.await.unwrap_err().is_cancelled());
        let first = stopped_rx.try_recv().unwrap();
        assert_eq!(first.agent_id.as_deref(), Some("waiting-child"));
        assert_eq!(first.operation_id.as_deref(), Some("waiting-operation"));
        assert_eq!(first.state, "stopped");
        assert_eq!(first.attempt, 3);
        assert_eq!(first.max_attempts, 20);
        assert!(first.next_retry_at_ms.is_none());
        let second = stopped_rx.try_recv().unwrap();
        assert_eq!(second.agent_id.as_deref(), Some("waiting-child-2"));
        assert_eq!(second.operation_id.as_deref(), Some("waiting-operation-2"));
        assert_eq!(second.state, "stopped");
        assert!(stopped_rx.try_recv().is_err());
    }

    #[test]
    fn tool_end_payload_emits_failed_error_metadata_as_object() {
        use deepseek_tui::tools::spec::ToolError;

        let metadata = serde_json::json!({
            "exit_code": 7,
            "status": "Failed",
            "sandboxed": false,
        });
        let (output, success, attached) = super::super::tool_call_result_parts(Err(
            ToolError::execution_failed_with_metadata("shell failed", metadata.clone()),
        ));
        let payload =
            super::tool_end_payload("session-1", "tool-1", "shell", output, success, attached);
        assert_eq!(payload["session_id"], "session-1");
        assert_eq!(payload["id"], "tool-1");
        assert_eq!(payload["name"], "shell");
        assert_eq!(payload["output"], "Failed to execute tool: shell failed");
        assert_eq!(payload["success"], serde_json::Value::Bool(false));
        assert!(
            payload["metadata"].is_object(),
            "chat:tool_end metadata must be a JSON object: {payload}"
        );
        assert_eq!(payload["metadata"], metadata);
    }

    #[test]
    fn tool_end_payload_success_path_is_unchanged() {
        use deepseek_tui::tools::spec::ToolResult;

        let metadata = serde_json::json!({
            "status": "Completed",
            "exit_code": 0,
        });
        let result = ToolResult::success("done").with_metadata(metadata.clone());
        let (output, success, attached) = super::super::tool_call_result_parts(Ok(result));
        let payload =
            super::tool_end_payload("session-1", "tool-2", "shell", output, success, attached);
        assert_eq!(
            payload,
            serde_json::json!({
                "session_id": "session-1",
                "id": "tool-2",
                "name": "shell",
                "output": "done",
                "success": true,
                "metadata": metadata,
            })
        );
    }

    #[tokio::test]
    async fn ordered_recovery_persistence_serializes_receipts_and_terminals() {
        let sunk = Arc::new(Mutex::new(Vec::<super::RecoveryPersistenceJob>::new()));
        let sink = sunk.clone();
        let writer = super::RecoveryPersistence::spawn_with(None, move |job| {
            sink.lock().unwrap().push(job);
        });
        let waiting = recovery_receipt(Some("child-a"), Some("op-1"), None, "waiting");
        let recovered = recovery_receipt(Some("child-a"), Some("op-1"), None, "recovered");
        writer.enqueue_receipt(&waiting);
        writer.enqueue_receipt(&recovered);
        writer.enqueue_terminal("child-a".into(), "cancelled");
        writer.flush_async().await;
        {
            let jobs = sunk.lock().unwrap();
            let labels: Vec<_> = jobs.iter().map(job_label).collect();
            assert_eq!(
                labels,
                vec![
                    ("child-a".to_string(), "waiting".to_string()),
                    ("child-a".to_string(), "recovered".to_string()),
                    ("child-a".to_string(), "cancelled".to_string()),
                ]
            );
        }
        drop(writer);
        // All jobs were already drained by the flush above; the background
        // teardown thread only closes and joins the writer.
        assert_eq!(sunk.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn abort_during_await_keeps_emitted_notice_and_queued_receipt() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (job_tx, job_rx) = std::sync::mpsc::channel::<super::RecoveryPersistenceJob>();
        let writer = super::RecoveryPersistence::spawn_with(None, move |job| {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            let _ = job_tx.send(job);
        });
        let notices = Arc::new(Mutex::new(Vec::<super::RecoveryReceipt>::new()));
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let task_writer = writer.clone();
        let task_notices = notices.clone();
        let waiting = recovery_receipt(
            Some("child-waiting"),
            Some("waiting-operation"),
            None,
            "waiting",
        );
        let task = tokio::spawn(async move {
            task_notices.lock().unwrap().push(waiting.clone());
            task_writer.enqueue_receipt(&waiting);
            let _ = ready_tx.send(());
            task_writer.flush_async().await;
        });
        ready_rx.await.unwrap();
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(notices.lock().unwrap().len(), 1);
        release_tx.send(()).unwrap();
        // The aborted task's queued receipt still drains before teardown.
        writer.flush_async().await;
        let job = job_rx
            .try_recv()
            .expect("queued receipt drains after abort");
        assert_eq!(
            job_label(&job),
            ("child-waiting".to_string(), "waiting".to_string())
        );
        drop(writer);
        assert!(job_rx.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn abort_does_not_block_concurrent_workers_on_the_persistence_drain() {
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (drained_tx, drained_rx) = std::sync::mpsc::channel::<()>();
        let writer = super::RecoveryPersistence::spawn_with(None, move |_job| {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            let _ = drained_tx.send(());
        });
        let waiting = recovery_receipt(Some("child-blocked"), Some("op-blocked"), None, "waiting");
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        // The forwarder task owns the only Arc: aborting it drops the last
        // handle (and the writer) on whichever worker polls the abort.
        let task = tokio::spawn(async move {
            writer.enqueue_receipt(&waiting);
            let _ = ready_tx.send(());
            std::future::pending::<()>().await;
        });
        ready_rx.await.unwrap();
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();

        let started = std::time::Instant::now();
        task.abort();
        let joined = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        let elapsed = started.elapsed();
        // Always release the blocked writer before asserting so a failing
        // run cannot leave the writer thread parked forever.
        let released = joined.is_ok();
        release_tx.send(()).unwrap();
        tokio::task::spawn_blocking(move || drained_rx.recv().unwrap())
            .await
            .unwrap();
        assert!(
            released,
            "aborting the forwarder must not block the runtime worker on the persistence drain"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "abort teardown must return promptly, took {elapsed:?}"
        );
        let cancelled = joined.unwrap().unwrap_err();
        assert!(cancelled.is_cancelled());
    }

    #[tokio::test]
    async fn finalize_awaits_stopped_receipt_persistence_without_drop_duplicates() {
        let sunk = Arc::new(Mutex::new(Vec::<super::RecoveryPersistenceJob>::new()));
        let notices = Arc::new(Mutex::new(Vec::<super::RecoveryReceipt>::new()));
        let sink = sunk.clone();
        let writer = super::RecoveryPersistence::spawn_with(None, move |job| {
            sink.lock().unwrap().push(job);
        });
        let publish_writer = writer.clone();
        let publish_notices = notices.clone();
        let mut observations = super::ChildRecoveryObservations {
            pending: super::ChildRecoveryReceipts::new(),
            publish_stopped: move |receipt: &super::RecoveryReceipt| {
                publish_notices.lock().unwrap().push(receipt.clone());
                publish_writer.enqueue_receipt(receipt);
            },
        };
        let waiting = recovery_receipt(Some("child-a"), Some("op-a"), None, "waiting");
        assert!(
            observations
                .pending
                .insert_waiting(waiting.clone())
                .receipt
                .is_some()
        );
        writer.enqueue_receipt(&waiting);
        observations.finalize(&writer).await;
        assert_eq!(notices.lock().unwrap().len(), 1);
        assert_eq!(notices.lock().unwrap()[0].state, "stopped");
        {
            let jobs = sunk.lock().unwrap();
            let labels: Vec<_> = jobs.iter().map(job_label).collect();
            assert_eq!(
                labels,
                vec![
                    ("child-a".to_string(), "waiting".to_string()),
                    ("child-a".to_string(), "stopped".to_string()),
                ]
            );
        }
        drop(observations);
        assert_eq!(notices.lock().unwrap().len(), 1);
        drop(writer);
        assert_eq!(sunk.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn drop_emits_stopped_in_deterministic_arrival_order_through_writer() {
        let sunk = Arc::new(Mutex::new(Vec::<super::RecoveryPersistenceJob>::new()));
        let notices = Arc::new(Mutex::new(Vec::<super::RecoveryReceipt>::new()));
        let sink = sunk.clone();
        let writer = super::RecoveryPersistence::spawn_with(None, move |job| {
            sink.lock().unwrap().push(job);
        });
        let publish_writer = writer.clone();
        let publish_notices = notices.clone();
        let mut observations = super::ChildRecoveryObservations {
            pending: super::ChildRecoveryReceipts::new(),
            publish_stopped: move |receipt: &super::RecoveryReceipt| {
                publish_notices.lock().unwrap().push(receipt.clone());
                publish_writer.enqueue_receipt(receipt);
            },
        };
        let waiting_b = recovery_receipt(Some("child-b"), Some("op-b"), None, "waiting");
        let waiting_a = recovery_receipt(Some("child-a"), Some("op-a"), None, "waiting");
        assert!(
            observations
                .pending
                .insert_waiting(waiting_b.clone())
                .receipt
                .is_some()
        );
        writer.enqueue_receipt(&waiting_b);
        assert!(
            observations
                .pending
                .insert_waiting(waiting_a.clone())
                .receipt
                .is_some()
        );
        writer.enqueue_receipt(&waiting_a);
        drop(observations);
        writer.flush_async().await;
        drop(writer);
        let noticed: Vec<_> = notices
            .lock()
            .unwrap()
            .iter()
            .map(|receipt| {
                (
                    receipt.agent_id.clone().unwrap_or_default(),
                    receipt.state.clone(),
                )
            })
            .collect();
        assert_eq!(
            noticed,
            vec![
                ("child-b".to_string(), "stopped".to_string()),
                ("child-a".to_string(), "stopped".to_string()),
            ]
        );
        let labels: Vec<_> = sunk.lock().unwrap().iter().map(job_label).collect();
        assert_eq!(
            labels,
            vec![
                ("child-b".to_string(), "waiting".to_string()),
                ("child-a".to_string(), "waiting".to_string()),
                ("child-b".to_string(), "stopped".to_string()),
                ("child-a".to_string(), "stopped".to_string()),
            ]
        );
    }

    #[test]
    fn recovery_persistence_writes_timeline_in_order() {
        crate::platform::test_support::with_temp_home("forwarder-recovery-writer", || {
            let home = crate::platform::paths::pinvou3_home();
            let store =
                super::SessionStore::boot_with_scheduled_root(home.join("scheduled")).unwrap();
            let session = store
                .create_new("recovery-writer".into(), None, home)
                .unwrap();
            let session_id = session.metadata.id;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let writer = super::RecoveryPersistence::spawn(store.clone(), session_id.clone());
                let waiting = recovery_receipt(Some("child-a"), Some("op-1"), None, "waiting");
                let recovered = recovery_receipt(Some("child-a"), Some("op-1"), None, "recovered");
                writer.enqueue_receipt(&waiting);
                writer.enqueue_receipt(&recovered);
                writer.enqueue_terminal("child-a".into(), "cancelled");
                writer.flush_async().await;
                let observed: Vec<_> =
                    crate::features::assistant::timing::read_timeline(&session_id)
                        .unwrap()
                        .into_iter()
                        .filter(|row| row.event.starts_with("model_recovery"))
                        .map(|row| (row.turn_id, row.event))
                        .collect();
                assert_eq!(
                    observed,
                    vec![
                        ("agent:child-a".to_string(), "model_recovery".to_string()),
                        ("agent:child-a".to_string(), "model_recovery".to_string()),
                        (
                            "agent:child-a".to_string(),
                            "model_recovery_terminal".to_string(),
                        ),
                    ]
                );
            });
            crate::features::assistant::timing::clear_session(&session_id);
        });
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_recovery_writer_bounded_drain_times_out_then_completes() {
        static NEXT_DRAIN_TEST_ID: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let unique = NEXT_DRAIN_TEST_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let session_id = format!("drain-signal-{}-{unique}", std::process::id());
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (drained_tx, drained_rx) = std::sync::mpsc::channel::<()>();
        let writer =
            super::RecoveryPersistence::spawn_with(Some(session_id.clone()), move |_job| {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                let _ = drained_tx.send(());
            });
        writer.enqueue_receipt(&recovery_receipt(
            Some("child-a"),
            Some("op-blocked"),
            None,
            "waiting",
        ));
        tokio::task::spawn_blocking(move || started_rx.recv())
            .await
            .unwrap()
            .unwrap();
        // Drop the writer Arc so its sender closes; the writer thread is still
        // blocked on `release_rx` and cannot signal `done` yet.
        drop(writer);
        let drained_while_blocked = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::flush_session_recovery_writers_bounded(
                &session_id,
                std::time::Duration::from_millis(100),
            ),
        )
        .await
        .expect("bounded session drain must return promptly while writer is blocked");
        assert!(
            !drained_while_blocked,
            "blocked writer must cause the bounded session drain to take its timeout branch"
        );

        release_tx.send(()).unwrap();
        tokio::task::spawn_blocking(move || drained_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let drained_after_release = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::flush_session_recovery_writers_bounded(
                &session_id,
                std::time::Duration::from_secs(2),
            ),
        )
        .await
        .expect("released writer drain must finish within outer budget");
        assert!(
            drained_after_release,
            "session drain after writer release must observe completion"
        );
    }

    #[test]
    fn none_admitted_group_job_persisted_after_turn_b_starts_skips_timeline() {
        crate::platform::test_support::with_temp_home("forwarder-none-group-writer", || {
            let home = crate::platform::paths::pinvou3_home();
            let store =
                super::SessionStore::boot_with_scheduled_root(home.join("scheduled")).unwrap();
            let session = store
                .create_new("recovery-none-group".into(), None, home)
                .unwrap();
            let session_id = session.metadata.id;
            let captured_at_admission =
                crate::features::assistant::timing::current_foreground_turn_id(&session_id);
            assert_eq!(captured_at_admission, None);
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_stack_size(16 * 1024 * 1024)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                // Admission captures `None` (e.g. active-turn lookup missed at
                // admission). Simulate a queued writer job that only reaches
                // the timeline store AFTER turn B has started.
                let (job_tx, job_rx) = std::sync::mpsc::channel::<()>();
                let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
                let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
                let store_for_writer = store.clone();
                let sid_for_writer = session_id.clone();
                let writer =
                    super::RecoveryPersistence::spawn_with(Some(session_id.clone()), move |job| {
                        if let super::RecoveryPersistenceJob::Receipt {
                            receipt,
                            foreground_turn_id,
                        } = job
                        {
                            if receipt.state == "admission-barrier" {
                                let _ = started_tx.send(());
                                let _ = release_rx.recv();
                            } else {
                                let _ = job_tx.send(());
                            }
                            crate::features::assistant::timing::record_model_recovery_with_group(
                                &store_for_writer,
                                &sid_for_writer,
                                &receipt,
                                foreground_turn_id.as_deref(),
                            );
                        }
                    });
                let mut barrier =
                    recovery_receipt(Some("child-barrier"), Some("barrier"), None, "waiting");
                barrier.state = "admission-barrier".into();
                writer.enqueue_receipt(&barrier);
                tokio::task::spawn_blocking(move || started_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                // Job admitted with `None` foreground group before turn B starts.
                let foreground = recovery_receipt(None, Some("fg-op"), None, "interrupted");
                writer.enqueue_receipt_with_group(&foreground, captured_at_admission);
                // Turn B starts before the writer thread is released.
                let turn_b = crate::features::assistant::timing::start_turn(&session_id);
                release_tx.send(()).unwrap();
                writer
                    .flush_async_bounded(std::time::Duration::from_secs(5))
                    .await;
                drop(writer);
                assert!(
                    job_rx
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .is_ok()
                );
                let rows: Vec<_> = crate::features::assistant::timing::read_timeline(&session_id)
                    .unwrap()
                    .into_iter()
                    .filter(|row| row.event == "model_recovery")
                    .collect();
                assert!(
                    rows.iter().all(|row| row.turn_id != turn_b),
                    "None admission group must never attach to turn B: {rows:?}"
                );
                assert!(
                    !rows.iter().any(|row| row
                        .model_recovery
                        .as_ref()
                        .is_some_and(|r| r.operation_id.as_deref() == Some("fg-op"))),
                    "None foreground admission group must write no foreground row"
                );
            });
            crate::features::assistant::timing::clear_session(&session_id);
        });
    }

    /// Round-15 MAJOR-4: aux sessions are out of scope for the global memory
    /// review; every other session class keeps the existing behavior.
    #[test]
    fn memory_review_skips_aux_sessions_only() {
        assert!(!memory_review_in_scope(
            "aux-019f8e2a-7b1c-7d3e-8f4a-5b6c7d8e9f0a"
        ));
        assert!(!memory_review_in_scope(
            "AUX-019F8E2A-7B1C-7D3E-8F4A-5B6C7D8E9F0A"
        ));
        assert!(memory_review_in_scope(
            "019f8e2a-7b1c-7d3e-8f4a-5b6c7d8e9f0a"
        ));
        assert!(memory_review_in_scope(
            "sched-019f8e2a-7b1c-7d3e-8f4a-5b6c7d8e9f0a"
        ));
    }

    /// Round-16 B6: the spawn decision the call site delegates to, exercised
    /// as one composition — an aux session must never reach the review even
    /// with memory enabled and a capture present. Weakening any conjunct
    /// (dropping the scope gate, the enabled gate, or the capture gate)
    /// flips one of these assertions; the call site calls this exact
    /// function, so the wiring and the tested decision cannot drift apart.
    #[test]
    fn memory_review_spawn_decision_keeps_aux_out_when_enabled_with_capture() {
        assert!(!should_spawn_memory_review(
            true,
            "aux-019f8e2a-7b1c-7d3e-8f4a-5b6c7d8e9f0a",
            true
        ));
        assert!(!should_spawn_memory_review(
            true,
            "AUX-019F8E2A-7B1C-7D3E-8F4A-5B6C7D8E9F0A",
            true
        ));
        assert!(should_spawn_memory_review(
            true,
            "019f8e2a-7b1c-7d3e-8f4a-5b6c7d8e9f0a",
            true
        ));
        assert!(!should_spawn_memory_review(
            false,
            "019f8e2a-7b1c-7d3e-8f4a-5b6c7d8e9f0a",
            true
        ));
        assert!(!should_spawn_memory_review(
            true,
            "019f8e2a-7b1c-7d3e-8f4a-5b6c7d8e9f0a",
            false
        ));
    }
}

#[cfg(test)]
mod transcript_commit_tests {
    use super::{persist_admitted_display_snapshot, persist_chat_snapshot};
    use crate::features::sessions::{ChatEngineState, SessionStore, transcript_revision};
    use crate::platform::paths::tests::{ENV_LOCK, EnvVarGuard};
    use deepseek_tui::models::{ContentBlock, Message};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn message(role: &str, text: &str) -> Message {
        Message {
            role: role.into(),
            content: vec![ContentBlock::Text {
                text: text.into(),
                cache_control: None,
            }],
        }
    }

    #[tokio::test]
    // Keep the test home isolated until both the detached writer and baseline
    // reader finish; neither worker tries to acquire ENV_LOCK.
    #[allow(clippy::await_holding_lock)]
    async fn aborted_forwarder_still_notifies_an_admitted_runtime_append() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _restore = EnvVarGuard::capture(&["PINVOU3_HOME"]);
        let tmp = tempfile::tempdir().unwrap();
        // SAFETY: all test home mutations use ENV_LOCK.
        unsafe { std::env::set_var("PINVOU3_HOME", tmp.path()) };
        let store = SessionStore::boot_with_scheduled_root(tmp.path().join("scheduled")).unwrap();
        let session = store
            .create_new("/model".into(), None, tmp.path().into())
            .unwrap();
        let id = session.metadata.id;
        let mut messages = vec![
            message("user", "synthetic task"),
            message("assistant", "synthetic answer"),
        ];
        store.update_messages(&id, messages.clone()).unwrap();
        let terminal_revision = transcript_revision(&messages).unwrap();
        let mut runtime = message(
            "user",
            "<codewhale:runtime_event kind=\"mcp_boot_failed\" visibility=\"internal\">\nSynthetic startup receipt\n</codewhale:runtime_event>",
        );
        runtime.content.push(ContentBlock::Text {
            text: "<turn_meta>\nInput provenance: runtime (non-authoritative)\n</turn_meta>".into(),
            cache_control: None,
        });
        messages.push(runtime);
        let state = ChatEngineState {
            messages: messages.clone(),
            system_prompt: None,
            model: "/model".into(),
            workspace: tmp.path().into(),
        };
        let active = Arc::new(AtomicBool::new(true));
        let (written_tx, written_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (notified_tx, notified_rx) = tokio::sync::oneshot::channel();
        let worker_store = store.clone();
        let worker_id = id.clone();
        let worker_active = active.clone();
        let forwarder = tokio::spawn(async move {
            tokio::task::spawn_blocking(move || {
                persist_chat_snapshot(
                    &worker_store,
                    &worker_id,
                    &state,
                    &worker_active,
                    |revision, count, _context_updates_total| {
                        written_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        notified_tx.send((revision.to_owned(), count)).unwrap();
                    },
                )
            })
            .await
        });
        written_rx.await.unwrap();
        // The worker already committed under the mutation gate. Reclaim
        // aborts its async waiter but must not split write from notification.
        active.store(false, Ordering::Release);
        forwarder.abort();
        assert!(forwarder.await.unwrap_err().is_cancelled());
        let (baseline_tx, mut baseline_rx) = tokio::sync::oneshot::channel();
        let baseline_store = store.clone();
        let baseline_id = id.clone();
        let reader = tokio::task::spawn_blocking(move || {
            baseline_tx
                .send(baseline_store.load_for_engine_spawn(&baseline_id).unwrap())
                .unwrap();
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut baseline_rx)
                .await
                .is_err()
        );
        release_tx.send(()).unwrap();
        let marker = notified_rx.await.unwrap();
        let baseline = baseline_rx.await.unwrap();
        reader.await.unwrap();
        assert_eq!(
            marker,
            (transcript_revision(&messages).unwrap(), messages.len())
        );
        assert_ne!(marker.0, terminal_revision);
        assert_eq!(baseline.messages, messages);
        assert_eq!(store.load(&id).unwrap().messages, messages);
        // The same strict equality the frontend uses now succeeds.
        assert_eq!(marker.0, transcript_revision(&baseline.messages).unwrap());

        // The replacement's later turn must survive a queued old snapshot.
        let mut replacement_messages = messages.clone();
        replacement_messages.push(message("user", "synthetic next task"));
        let replacement_revision = store
            .compare_and_swap_messages(&id, &marker.0, replacement_messages.clone())
            .unwrap();
        let stale = ChatEngineState {
            messages,
            system_prompt: None,
            model: "/model".into(),
            workspace: tmp.path().into(),
        };
        assert!(
            persist_chat_snapshot(&store, &id, &stale, &active, |_, _, _| panic!(
                "retired writer emitted"
            ))
            .unwrap()
            .is_none()
        );
        assert_eq!(store.load(&id).unwrap().messages, replacement_messages);
        // The revision check refuses a stale CAS before the overwrite guard
        // runs; a CAS at the current revision that drops every message must
        // be refused by the truncating-overwrite guard itself.
        assert!(
            store
                .compare_and_swap_messages(&id, &marker.0, vec![])
                .is_err()
        );
        assert!(
            store
                .compare_and_swap_messages(&id, &replacement_revision, vec![])
                .is_err()
        );
        assert_eq!(
            transcript_revision(&store.load(&id).unwrap().messages).unwrap(),
            replacement_revision
        );
    }

    #[test]
    fn display_fallback_publishes_in_transaction_and_refuses_retired_writers() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _restore = EnvVarGuard::capture(&["PINVOU3_HOME"]);
        let tmp = tempfile::tempdir().unwrap();
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_HOME", tmp.path()) };
        let store = SessionStore::boot_with_scheduled_root(tmp.path().join("scheduled")).unwrap();
        let session = store
            .create_new("/model".into(), None, tmp.path().into())
            .unwrap();
        let id = session.metadata.id;
        let messages = vec![
            message("user", "synthetic task"),
            message("assistant", "synthetic answer"),
        ];
        store.update_messages(&id, messages.clone()).unwrap();
        let baseline = transcript_revision(&messages).unwrap();

        // Retired before admission: nothing persists, nothing notifies.
        assert!(
            persist_admitted_display_snapshot(
                &store,
                &id,
                &baseline,
                message("user", "synthetic next task"),
                false,
                &AtomicBool::new(false),
                |_, _, _| panic!("retired fallback writer emitted"),
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(store.load(&id).unwrap().messages, messages);

        // Admitted: the write and its marker land together.
        let mut marker = None;
        let (saved, revision) = persist_admitted_display_snapshot(
            &store,
            &id,
            &baseline,
            message("user", "synthetic next task"),
            false,
            &AtomicBool::new(true),
            |revision, count, _context_updates_total| marker = Some((revision.to_owned(), count)),
        )
        .unwrap()
        .unwrap();
        let mut appended = messages.clone();
        appended.push(message("user", "synthetic next task"));
        let appended_revision = transcript_revision(&appended).unwrap();
        assert_eq!(saved.messages, appended);
        assert_eq!(revision.as_deref(), Some(appended_revision.as_str()));
        assert_eq!(marker, Some((appended_revision.clone(), appended.len())));
        assert_eq!(store.load(&id).unwrap().messages, appended);

        // A stale baseline is a no-op that still publishes the durable
        // revision, so the caller only ever learns the revision on disk.
        let mut marker = None;
        let (_, revision) = persist_admitted_display_snapshot(
            &store,
            &id,
            &baseline,
            message("user", "synthetic stale task"),
            false,
            &AtomicBool::new(true),
            |revision, count, _context_updates_total| marker = Some((revision.to_owned(), count)),
        )
        .unwrap()
        .unwrap();
        assert_eq!(revision.as_deref(), Some(appended_revision.as_str()));
        assert_eq!(marker, Some((appended_revision, appended.len())));
        assert_eq!(store.load(&id).unwrap().messages, appended);
    }

    /// The committed callback's context_update total must come from the
    /// persisted messages via `count_context_updates` — zeroing the pass-through
    /// (or dropping it from a persist arm) would silently blind the frontend's
    /// authoritative resync while every unit test of the counter itself stays
    /// green (review r2 M1 wiring pin).
    #[test]
    fn persist_snapshot_forwards_context_update_total() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _restore = EnvVarGuard::capture(&["PINVOU3_HOME"]);
        let tmp = tempfile::tempdir().unwrap();
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_HOME", tmp.path()) };
        let store = SessionStore::boot_with_scheduled_root(tmp.path().join("scheduled")).unwrap();
        let session = store
            .create_new("/model".into(), None, tmp.path().into())
            .unwrap();
        let id = session.metadata.id;
        let drift = "<context_update>\nSession context changed since it was pinned; the pinned system prompt is unchanged. Delta (+ added, - removed):\n- stale line\n</context_update>";
        let messages = vec![
            message("user", "synthetic task"),
            message("user", drift),
            message("assistant", "synthetic answer"),
        ];
        store.update_messages(&id, messages.clone()).unwrap();
        let active = AtomicBool::new(true);
        let state = ChatEngineState {
            messages,
            system_prompt: None,
            model: "/model".into(),
            workspace: tmp.path().into(),
        };
        let mut observed = None;
        persist_chat_snapshot(
            &store,
            &id,
            &state,
            &active,
            |revision, count, context_updates_total| {
                observed = Some((revision.to_owned(), count, context_updates_total));
            },
        )
        .unwrap()
        .expect("persist succeeds");
        let (revision, count, total) = observed.expect("committed callback must fire");
        assert_eq!(count, 3);
        assert_eq!(total, 1, "exactly the canonical drift delta must count");
        assert!(!revision.is_empty());
        // A transcript without a drift delta reports zero — the counter is the
        // canonical-shape count, not a message tally.
        let plain = ChatEngineState {
            messages: vec![message("user", "synthetic task")],
            system_prompt: None,
            model: "/model".into(),
            workspace: tmp.path().into(),
        };
        let mut plain_total = None;
        persist_chat_snapshot(
            &store,
            &id,
            &plain,
            &active,
            |_, _, context_updates_total| {
                plain_total = Some(context_updates_total);
            },
        )
        .unwrap()
        .expect("plain persist succeeds");
        assert_eq!(plain_total, Some(0));
    }

    /// Every `emit_transcript_committed` call site must forward the computed
    /// `context_updates_total` rather than discard it: the frontend's
    /// authoritative resync trusts that field, and an arm that renames the
    /// callback parameter to `_...` / emits a literal 0 blinds the resync for
    /// that arm's commits while every counter unit test stays green (r8:
    /// mutation-proven unpinned for three of the five arms; the helper-level
    /// pin above only covers `persist_chat_snapshot` itself). Anchored on the
    /// per-arm origin string (unique in production source) with a window that
    /// must carry the parameter name as the emitted argument.
    fn assert_commit_arm_forwards_total(source: &str, origin: &str, label: &str) {
        let mut cursor = 0;
        let mut arms = 0;
        while let Some(found) = source[cursor..].find(origin) {
            let start = cursor + found;
            let window_end = (start + origin.len() + 400).min(source.len());
            let window = &source[start..window_end];
            assert!(
                // 两种合法转发形态：闭包参数直传（`context_updates_total,`）
                // 或原地重算（`count_context_updates(...)`，reclaimed 臂）。
                window.contains("context_updates_total,")
                    || window.contains("count_context_updates("),
                "{label}: the {origin} commit arm must forward the computed context_updates_total"
            );
            assert!(
                !window.contains("_context_updates_total"),
                "{label}: the {origin} commit arm must not discard the total into an ignored parameter"
            );
            assert!(
                !window.contains("context_updates_total: 0"),
                "{label}: the {origin} commit arm must not emit a hardcoded zero total"
            );
            arms += 1;
            cursor = start + origin.len();
        }
        assert!(
            arms > 0,
            "{label}: expected at least one {origin} commit arm"
        );
    }

    #[test]
    fn all_transcript_commit_arms_forward_the_computed_total() {
        // Forwarder: slice at the first test module (the anchors below also
        // appear in this test module's own string literals, and the guard must
        // bite on the real emit sites only). Engine: searched whole — its
        // first cfg(test) block sits BEFORE the reclaimed-fallback arm, and the
        // origin literal is unique to the production emit site.
        let forwarder = include_str!("forwarder.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let engine = include_str!("engine.rs");
        // mid-turn engine_state_update arm + both terminal_fallback persist
        // callbacks + the terminal cache-hit re-emit all carry the same origin
        // string in forwarder.rs; the reclaimed-fallback arm lives in engine.rs.
        // Anchors include the emit-literal quote+comma so prose comments that
        // mention the origin name are not mistaken for arms.
        assert_commit_arm_forwards_total(forwarder, "\"engine_state_update\",", "forwarder");
        assert_commit_arm_forwards_total(forwarder, "\"terminal_fallback\",", "forwarder");
        assert_commit_arm_forwards_total(engine, "\"reclaimed_fallback\",", "engine");
    }

    #[test]
    fn failed_runtime_snapshot_does_not_publish_a_commit() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _restore = EnvVarGuard::capture(&["PINVOU3_HOME"]);
        let tmp = tempfile::tempdir().unwrap();
        // SAFETY: ENV_LOCK held.
        unsafe { std::env::set_var("PINVOU3_HOME", tmp.path()) };
        let store = SessionStore::boot_with_scheduled_root(tmp.path().join("scheduled")).unwrap();
        let state = ChatEngineState {
            messages: vec![],
            system_prompt: None,
            model: "/model".into(),
            workspace: tmp.path().into(),
        };
        assert!(
            persist_chat_snapshot(
                &store,
                "missing",
                &state,
                &AtomicBool::new(true),
                |_, _, _| panic!("failed writer emitted")
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod transcript_persist_pins {
    //! The forwarder is the only place the engine's writer flag reaches the
    //! save arms, and `transcript_commit_tests` drives the persist helpers
    //! directly with their own flags — a regression that hands an arm a
    //! fresh always-true atomic would ship green. Pin the plumbing instead.

    /// The production `spawn_event_forwarder` body with line comments
    /// stripped first, then closed `/* … */` spans removed with
    /// nesting-depth tracking (newline count preserved; an unterminated
    /// `/*` is kept verbatim), so prose that mentions a needle verbatim
    /// cannot satisfy a pin in either comment kind.
    pub(super) fn forwarder_body() -> String {
        forwarder_body_from_src(include_str!("forwarder.rs"))
    }

    /// [`forwarder_body`] against a caller-supplied source, so the strip
    /// caliber itself is testable against mutated sources.
    fn forwarder_body_from_src(src: &str) -> String {
        let signature = "pub(crate) fn spawn_event_forwarder(";
        let start = src.find(signature).expect("the forwarder fn must exist");
        let rest = &src[start + signature.len()..];
        let end = ["\nfn ", "\npub(crate) fn ", "\npub fn ", "\n#[cfg(test)]"]
            .iter()
            .filter_map(|marker| rest.find(marker))
            .min()
            .map_or(src.len(), |offset| start + signature.len() + offset);
        let without_line_comments = src[start..end]
            .split('\n')
            .map(|line| {
                line.split("//")
                    .next()
                    .expect("split always yields one item")
            })
            .collect::<Vec<_>>()
            .join("\n");
        strip_block_comments(&without_line_comments)
    }

    /// Newline-preserving removal of closed `/* … */` spans, tracking
    /// nesting depth: Rust block comments nest, so a span's balancing
    /// close is the `*/` that returns the depth to zero, not the first
    /// `*/` seen (review JensenChen28 4525154638, same scanner class as
    /// the shared `comment_filtered`). Runs after the line-comment pass,
    /// so a `//`-commented-out `/*` marker cannot make this eat live
    /// code; the needle set of every pin below lives in code, never in a
    /// block comment.
    fn strip_block_comments(src: &str) -> String {
        let mut out = String::with_capacity(src.len());
        let mut rest = src;
        while let Some(open) = rest.find("/*") {
            let after_open = &rest[open + 2..];
            let mut depth = 1usize;
            let mut scan = 0usize;
            let mut close_end = None;
            while depth > 0 {
                let next_open = after_open[scan..].find("/*").map(|rel| scan + rel);
                let next_close = after_open[scan..].find("*/").map(|rel| scan + rel);
                match (next_open, next_close) {
                    (Some(open_at), Some(close_at)) if open_at < close_at => {
                        depth += 1;
                        scan = open_at + 2;
                    }
                    (_, Some(close_at)) => {
                        depth -= 1;
                        if depth == 0 {
                            close_end = Some(close_at + 2);
                        } else {
                            scan = close_at + 2;
                        }
                    }
                    (Some(open_at), None) => {
                        depth += 1;
                        scan = open_at + 2;
                    }
                    (None, None) => break,
                }
            }
            match close_end {
                Some(end) => {
                    out.push_str(&rest[..open]);
                    let inner = &after_open[..end - 2];
                    for _ in 0..inner.matches('\n').count() {
                        out.push('\n');
                    }
                    rest = &after_open[end..];
                }
                None => {
                    // Unterminated block: keep it verbatim, scan past the marker.
                    out.push_str(&rest[..open + 2]);
                    rest = after_open;
                }
            }
        }
        out.push_str(rest);
        out
    }

    /// Review 5764675531 (P2-a) as tightened by 5766477612 / 5766212059 /
    /// 5766526920 (P2-b): the pending-approval card must be stamped with the
    /// EMITTING INSTANCE's workspace generation, and that identity must be
    /// CAPTURED AT THE SPAWN SITE — the same await-free sync block that
    /// resolves the roots and fixes `engine_config.workspace` in
    /// `AppEngine::spawn_for_session` — then handed into this forwarder as a
    /// spawn parameter. The async body must NOT re-read
    /// `workspace_generation`: its first execution may already be past a
    /// rebind's binding-commit advance, so a current-read would stamp a
    /// cold-started A-directory instance with the B generation, pass the
    /// decision-time comparison, and let A-directory memory land in the B
    /// era. Mutation: moving the capture back into this async body (the
    /// defect shape) fails the no-current-read assert and the engine-side
    /// spawn-site anchor; dropping the parameter breaks the signature and
    /// record asserts (store-side behavioral coverage in
    /// pending_approvals::forkguard_pending_card_stamps_emitting_instance_generation
    /// and forkguard_coldstart_identity_survives_rebind_before_first_mint).
    #[test]
    fn approval_card_stamps_the_spawn_captured_instance_generation() {
        let body = forwarder_body();
        let flattened: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        // The identity arrives as a spawn parameter, never as a body read:
        // the async body must contain no `workspace_generation(` call at all
        // (`instance_workspace_generation` alone does not match this needle,
        // the `::` guard keeps the parameter name from satisfying it).
        assert_eq!(
            flattened.matches("::workspace_generation(").count(),
            0,
            "the forwarder async body must not re-read the session generation; \
             the identity is captured at the spawn site and passed in"
        );
        assert!(
            flattened.contains("instance_workspace_generation:Option<u64>,"),
            "the forwarder must receive the spawn-site captured identity as a parameter"
        );
        assert_eq!(
            flattened.matches("instance_workspace_generation").count(),
            2,
            "the parameter appears exactly twice: signature and record argument"
        );
        assert!(
            flattened.contains("record(&session_id,pending.clone(),instance_workspace_generation,"),
            "the pending card must be stamped with the spawn-captured instance generation"
        );
    }

    /// Engine-side anchor for the same review chain (P2-b as tightened by
    /// the second round, reviews 5768924092 / 5768948485 P2-a): the
    /// identity capture must go through the detect-retry protocol
    /// (`pending_approvals::capture_workspace_identity`) — a single
    /// `workspace_generation(` read is forbidden because the generation
    /// store lock and the SessionStore roots lock share no critical
    /// section, so a rebind commit on another thread can tear a lone
    /// read pair into "A-directory runtime + B-generation stamp". The
    /// helper call must sit in `AppEngine::spawn_for_session`'s await-free
    /// sync block, materialized after the workspace is fixed
    /// (`let workspace = engine_config.workspace.clone()`) and before the
    /// engine/forwarder spawns, must compare against the roots that fed
    /// `engine_config.workspace` (`identity_expected_roots`), and its
    /// generation must flow into `spawn_event_forwarder`. Mutation:
    /// replacing the helper call with a direct `workspace_generation(`
    /// read fails the no-single-read assert; deleting the capture (or
    /// moving it anywhere after the spawn) fails the ordering anchors;
    /// the protocol semantics live in pending_approvals' behavioral tests.
    #[test]
    fn spawn_site_captures_instance_identity_next_to_workspace_fixation() {
        let src = include_str!("engine.rs");
        let signature = "pub(crate) async fn spawn_for_session(";
        let start = src.find(signature).expect("spawn_for_session must exist");
        let rest = &src[start + signature.len()..];
        let end = [
            "\n    pub async fn ",
            "\n    pub fn ",
            "\n    pub(crate) async fn ",
            "\n    pub(crate) fn ",
        ]
        .iter()
        .filter_map(|marker| rest.find(marker))
        .min()
        .map_or(src.len(), |offset| start + signature.len() + offset);
        let body: String = src[start..end]
            .split('\n')
            .map(|line| {
                line.split("//")
                    .next()
                    .expect("split always yields one item")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let flattened: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        // No direct single generation read may survive in the spawn body:
        // the capture must run the detect-retry protocol instead (the `::`
        // guard keeps the `instance_workspace_generation` parameter name
        // from satisfying the needle).
        assert_eq!(
            flattened.matches("::workspace_generation(").count(),
            0,
            "spawn_for_session must not single-read workspace_generation; \
             the identity capture must go through the detect-retry protocol"
        );
        let capture = "crate::features::assistant::pending_approvals::capture_workspace_identity(";
        assert_eq!(
            flattened.matches(capture).count(),
            1,
            "spawn_for_session must capture the instance identity through the \
             detect-retry helper exactly once"
        );
        assert!(
            flattened.contains("&Some(identity_expected_roots)"),
            "the protocol must compare against the roots that fed \
             engine_config.workspace (both tear directions rejected)"
        );
        let fixation = flattened
            .find("letworkspace=engine_config.workspace.clone();")
            .expect("workspace fixation must be materialized in spawn_for_session");
        let engine_spawn = flattened
            .find("lethandle=spawn_engine(engine_config,&dt_config);")
            .expect("the engine spawn must stay in the sync block");
        let capture_at = flattened
            .find(capture)
            .expect("the capture statement must exist");
        assert!(
            fixation < capture_at && capture_at < engine_spawn,
            "the identity capture must sit between workspace fixation and the \
             engine spawn (one await-free sync block)"
        );
        assert!(
            flattened.contains("workspace.clone(),instance_workspace_generation,"),
            "the captured identity must be handed to the forwarder spawn"
        );
        // The whole capture..spawn tail must be await-free so the capture
        // and the workspace fixation are one atomic snapshot.
        let tail = &flattened[fixation..engine_spawn];
        assert!(
            !tail.contains(".await"),
            "no await may interleave workspace fixation, the identity capture, \
             and the spawns"
        );
    }

    #[test]
    fn every_save_arm_moves_a_clone_of_the_engine_writer_flag() {
        let body = forwarder_body();
        assert!(
            body.contains("transcript_writer_active: Arc<AtomicBool>,"),
            "the forwarder must take the engine's writer flag"
        );
        // Mid-turn engine snapshot, terminal engine snapshot, and the
        // admission fallback each clone the parameter — never a fresh atomic.
        assert_eq!(
            body.matches("let writer_for_save = transcript_writer_active.clone();")
                .count(),
            3,
            "every save arm must clone the engine's writer flag"
        );
        assert_eq!(
            body.matches("&writer_for_save,").count(),
            3,
            "every save arm must hand its clone to the persist helper"
        );
        assert_eq!(
            body.matches("persist_chat_snapshot(").count(),
            2,
            "both engine snapshot arms must persist through persist_chat_snapshot"
        );
        assert_eq!(
            body.matches("persist_admitted_display_snapshot(").count(),
            1,
            "the admission fallback must persist through persist_admitted_display_snapshot"
        );
        assert!(
            !body.contains("AtomicBool::new("),
            "no save arm may mint its own writer flag"
        );
        assert!(
            !body.contains(".persist_admitted_chat_display(")
                && !body.contains(".persist_chat_engine_state"),
            "the forwarder must not bypass the commit-callback helpers"
        );
    }

    #[test]
    fn nested_block_commented_forwarder_body_keeps_no_needle_alive() {
        // Nesting depth (review JensenChen28 4525154638, same scanner class
        // as the shared comment_filtered): Rust block comments nest, so the
        // first `*/` must not close the outer span — a compiling mutation
        // wrapping the persist plumbing in an outer comment with an inner
        // `/* … */` would otherwise keep the needle alive past the inner
        // close.
        let mutated = "pub(crate) fn spawn_event_forwarder(\n    transcript_writer_active: Arc<AtomicBool>,\n) {\n    /* outer\n    /* inner */\n    let writer_for_save = transcript_writer_active.clone();\n    */\n}\n\n#[cfg(test)]";
        let body = forwarder_body_from_src(mutated);
        assert!(
            !body.contains("let writer_for_save = transcript_writer_active.clone();"),
            "a needle behind a nested block-comment span must be removed",
        );
        assert!(
            !body.contains("*/"),
            "the balancing close must be consumed with the span",
        );
    }

    #[test]
    fn engine_usage_wiring_feeds_self_metrics_once() {
        // 监控 TTFT/TPS 的引擎计时接线只有这一处。self_metrics 的单元测试只覆盖
        // 累加器本体——换位突变(request_ms 当 ttft)或删掉整行调用都让它们全绿,
        // 故在此钉死调用形状(参数顺序 = 引擎字段顺序 + per-call 输出 tokens)。
        // 去空白后匹配且不依赖尾逗号:rustfmt 把超宽调用折成多行,或将来折回
        // 单行(尾逗号消失)都不影响判定。
        let body = forwarder_body();
        let flattened: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(
            flattened
                .matches(
                    "m.on_engine_usage(&session_id,first_token_ms,request_ms,usage.output_tokens"
                )
                .count(),
            1,
            "TurnUsage must feed SelfMetrics exactly once, args in engine field order + per-call output_tokens"
        );
    }
}

#[cfg(test)]
mod usage_occupancy_pins {
    //! The chat page's usage meter receives `chat:usage` exactly once per
    //! turn (TurnComplete), and its cumulative-input guard skips that event
    //! on every tool-using turn. The per-request `context_input_tokens`
    //! field is therefore the only live occupancy source, so its plumbing —
    //! tracker refresh on TurnUsage, reset on TurnStarted, payload emission
    //! on TurnComplete — is pinned here (same source-pin approach as the
    //! other forwarder wiring pins above; no test drives the event loop,
    //! and the comment stripper keeps prose mentions from satisfying a
    //! needle).

    #[test]
    fn turn_usage_tracks_the_freshest_reported_parent_input() {
        let flattened: String = super::transcript_persist_pins::forwarder_body()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert_eq!(
            flattened
                .matches(
                    "ifusage.input_tokens>0&&request_ms.is_some(){latest_reported_input_tokens=Some(usage.input_tokens);}"
                )
                .count(),
            1,
            "TurnUsage must refresh the occupancy tracker exactly once, gated to parent requests (`request_ms` is Some) and zero-guarded so an unreported call cannot clobber an earlier value"
        );
        // The TurnStarted arm owns the reset: a turn whose provider never
        // reported usage must emit a null field, not the previous turn's
        // value. The arm-scoped count alone cannot see a reset drifting into
        // ANOTHER arm, so first pin the whole-body count, then scope it to
        // exactly the TurnStarted arm (same arm-boundary caliber as
        // input_notification_pins).
        let reset = "latest_reported_input_tokens=None;";
        assert_eq!(
            flattened.matches(reset).count(),
            1,
            "the occupancy reset must exist exactly once in the whole forwarder body (a second reset anywhere is a semantics change)"
        );
        let arm_marker = "Event::TurnStarted{";
        let arm_start = flattened
            .find(arm_marker)
            .expect("the TurnStarted arm must exist");
        let body_at = arm_start + arm_marker.len();
        let arm_end = flattened[body_at..]
            .find("Event::")
            .map_or(flattened.len(), |offset| body_at + offset);
        assert_eq!(
            flattened[arm_start..arm_end].matches(reset).count(),
            1,
            "exactly the TurnStarted arm may reset the occupancy tracker"
        );
    }

    #[test]
    fn turn_complete_payload_carries_the_occupancy_field_without_touching_billing() {
        let flattened: String = super::transcript_persist_pins::forwarder_body()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert_eq!(
            flattened
                .matches(r#""context_input_tokens":latest_reported_input_tokens,"#)
                .count(),
            1,
            "chat:usage must carry the per-request occupancy exactly once, sourced from the tracker"
        );
        // The billing aggregate keeps feeding self_metrics: swapping it for
        // the tracker would silently reshape scheduled-run totals and remote
        // stats (turn.usage stays the summed billing view everywhere else).
        assert!(
            flattened.contains("m.on_turn_complete(&session_id,usage.input_tokens"),
            "self_metrics must keep consuming the billing aggregate, not the occupancy tracker"
        );
    }
}

#[cfg(test)]
mod input_notification_pins {
    //! The input-needed desktop notification rides the interactive
    //! `UserInputRequired` arm only. Deleting the call leaves every suite
    //! green (`dead_code` is allowed and no test drives the forwarder's
    //! event loop), so the wiring shape is pinned here — same reasoning as
    //! `transcript_persist_pins` above, reusing its comment-stripped fn-body
    //! extraction (test code is cut off, so the pin cannot match itself).

    #[test]
    fn interactive_input_arm_fires_the_desktop_notification_once() {
        // Match after comment-stripping and whitespace removal: prose mentions
        // of the call shape must not satisfy the pin, and rustfmt wrapping must
        // not matter (same approach as engine_usage_wiring_feeds_self_metrics_once).
        let flattened: String = super::transcript_persist_pins::forwarder_body()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let call = "engine_support::maybe_notify_input_needed(";
        assert_eq!(
            flattened.matches(call).count(),
            1,
            "exactly the interactive UserInputRequired arm must fire the input-needed notification"
        );
        let call_at = flattened.find(call).expect("count above proves presence");
        // Argument order is semantics: (&app, &session_id, &id) — keys are
        // filed as (session, input), and swapping arguments would silently
        // lose the per-session dedup pruning. Matched after whitespace
        // removal, without relying on a trailing comma: rustfmt wrapping or
        // collapsing to one line (which drops the trailing comma) must not
        // change the verdict.
        let after_args = &flattened[call_at + call.len()..];
        assert!(
            after_args.starts_with("&app,&session_id,&id,)")
                || after_args.starts_with("&app,&session_id,&id)"),
            "the wiring must pass (&app, &session_id, &id) — argument order is the dedup semantics",
        );
        let arm_start = flattened[..call_at]
            .rfind("Event::UserInputRequired")
            .expect("the notification call must live inside the UserInputRequired arm");
        let arm_end = flattened[call_at..]
            .find("Event::")
            .map_or(flattened.len(), |offset| call_at + offset);
        let arm = &flattened[arm_start..arm_end];
        // The unattended leg cancels the input first; the attended leg emits
        // first and notifies second: the two legs are mutually exclusive, and
        // the notification must not fall into the unattended leg (an order
        // swap turns this pin red).
        let cancel_at = arm
            .find("cancel_user_input(")
            .expect("the unattended leg must cancel the parked input");
        let emit_at = arm
            .find(r#"emit("chat:user_input_required""#)
            .expect("the attended leg must emit to the frontend");
        let call_in_arm = call_at - arm_start;
        assert!(
            cancel_at < emit_at && emit_at < call_in_arm,
            "the unattended cancel must precede the attended emit, and the notification must follow it inside the same arm"
        );
    }
}

#[cfg(test)]
mod mcp_boot_persistence_tests {
    use super::{mcp_boot_failure_details, mcp_boot_persistence, mcp_boot_summary_detail};
    use deepseek_tui::mcp::{McpManagerSnapshot, McpServerCapabilityMetadata, McpServerSnapshot};

    fn server(
        name: &str,
        enabled: bool,
        connected: bool,
        error: Option<&str>,
    ) -> McpServerSnapshot {
        McpServerSnapshot {
            name: name.to_string(),
            enabled,
            required: false,
            transport: "stdio".to_string(),
            command_or_url: format!("/usr/bin/{name}"),
            connect_timeout: 10,
            execute_timeout: 60,
            read_timeout: 30,
            connected,
            error: error.map(str::to_string),
            auth_required: false,
            capability_metadata: McpServerCapabilityMetadata::NotObserved,
            tools: Vec::new(),
            resources: Vec::new(),
            prompts: Vec::new(),
        }
    }

    fn snapshot(servers: Vec<McpServerSnapshot>) -> McpManagerSnapshot {
        McpManagerSnapshot {
            config_path: std::path::PathBuf::from("/tmp/mcp.json"),
            config_exists: true,
            reload_required: false,
            servers,
        }
    }

    #[test]
    fn failed_servers_are_listed_with_engine_reported_reasons() {
        let snap = snapshot(vec![
            server("fs", true, true, None),
            server("git", true, false, Some("connection refused")),
        ]);
        assert_eq!(
            mcp_boot_failure_details("sess-1", 7, &snap),
            vec!["sid=sess-1 generation=7 server=git error=connection refused"]
        );
    }

    #[test]
    fn enabled_server_without_error_text_is_reported_as_unknown() {
        let snap = snapshot(vec![server("search", true, false, None)]);
        assert_eq!(
            mcp_boot_failure_details("sess-1", 3, &snap),
            vec!["sid=sess-1 generation=3 server=search error=unknown"]
        );
    }

    #[test]
    fn connected_and_disabled_servers_are_not_boot_failures() {
        let snap = snapshot(vec![
            server("fs", true, true, None),
            server("off", false, false, Some("disabled")),
        ]);
        assert!(mcp_boot_failure_details("sess-1", 1, &snap).is_empty());
    }

    #[test]
    fn summary_detail_counts_enabled_and_failed_servers() {
        assert_eq!(
            mcp_boot_summary_detail("sess-1", 9, 5, 2),
            "sid=sess-1 generation=9 servers=5 failed=2"
        );
    }

    #[test]
    fn auth_required_failures_are_flagged_as_needing_login() {
        let mut pending = server("git", true, false, Some("oauth pending"));
        pending.auth_required = true;
        let snap = snapshot(vec![pending]);
        assert_eq!(
            mcp_boot_failure_details("sess-1", 4, &snap),
            vec!["sid=sess-1 generation=4 server=git auth_required=true error=oauth pending"]
        );
    }

    #[test]
    fn only_terminal_boots_with_failures_are_persisted() {
        let failed = snapshot(vec![server("git", true, false, Some("connection refused"))]);
        let healthy = snapshot(vec![server("fs", true, true, None)]);
        let mut last = None;

        // Progress receipts and finished healthy boots are not persisted.
        assert_eq!(
            mcp_boot_persistence("sess-1", 1, false, &failed, &mut last),
            None
        );
        assert_eq!(
            mcp_boot_persistence("sess-1", 2, true, &healthy, &mut last),
            None
        );

        // A finished boot with failures persists one summary + one line per failure.
        let (summary, details) = mcp_boot_persistence("sess-1", 3, true, &failed, &mut last)
            .expect("terminal failure must persist");
        assert_eq!(summary, "sid=sess-1 generation=3 servers=1 failed=1");
        assert_eq!(
            details,
            vec!["sid=sess-1 generation=3 server=git error=connection refused"]
        );
    }

    #[test]
    fn a_changed_failure_set_persists_again() {
        let failed = snapshot(vec![server("git", true, false, Some("connection refused"))]);
        let mut pending = server("git", true, false, Some("oauth pending"));
        pending.auth_required = true;
        let mut last = None;
        assert!(mcp_boot_persistence("sess-1", 1, true, &failed, &mut last).is_some());
        // Different server set, auth flag, or error text is a state change.
        assert!(mcp_boot_persistence("sess-1", 2, true, &failed, &mut last).is_none());
        assert!(
            mcp_boot_persistence("sess-1", 3, true, &snapshot(vec![pending]), &mut last).is_some()
        );
    }

    #[test]
    fn recovery_resets_the_dedupe_memory() {
        let failed = snapshot(vec![server("git", true, false, Some("connection refused"))]);
        let healthy = snapshot(vec![server("git", true, true, None)]);
        let mut last = None;
        assert!(mcp_boot_persistence("sess-1", 1, true, &failed, &mut last).is_some());
        assert_eq!(
            mcp_boot_persistence("sess-1", 2, true, &healthy, &mut last),
            None
        );
        assert!(last.is_none(), "a healthy boot must reset the memory");
        // A re-failure after recovery is a state change and persists again.
        assert!(mcp_boot_persistence("sess-1", 3, true, &failed, &mut last).is_some());
    }

    #[test]
    fn summary_denominator_counts_only_enabled_servers() {
        let snap = snapshot(vec![
            server("fs", true, true, None),
            server("git", true, false, Some("connection refused")),
            server("off1", false, false, Some("disabled")),
            server("off2", false, false, Some("disabled")),
        ]);
        let mut last = None;
        let (summary, details) = mcp_boot_persistence("sess-1", 5, true, &snap, &mut last)
            .expect("failure must persist");
        assert_eq!(
            summary, "sid=sess-1 generation=5 servers=2 failed=1",
            "disabled servers are configuration, not boot participants"
        );
        assert_eq!(details.len(), 1);
    }

    #[test]
    fn identical_failure_set_in_different_order_persists_once() {
        let mut alpha = server("alpha", true, false, Some("down"));
        alpha.auth_required = true;
        let beta = server("beta", true, false, Some("port changed"));
        // The engine's snapshot iterates a HashMap, so a config swap can hand
        // back the same failure set in a different order.
        let first = snapshot(vec![alpha.clone(), beta.clone()]);
        let second = snapshot(vec![beta, alpha]);
        let mut last = None;
        assert!(mcp_boot_persistence("sess-1", 1, true, &first, &mut last).is_some());
        assert!(
            mcp_boot_persistence("sess-1", 2, true, &second, &mut last).is_none(),
            "an order-only change must not re-persist"
        );
    }

    /// The arm's body, driven end to end: a terminal failure receipt must land in
    /// the real `startup.log` (summary + per-server lines), and a repeated receipt
    /// must add nothing. The test calls the arm's body (`record_mcp_session_boot`)
    /// with real `Event::McpSessionBoot` values, so swapping the decision, the
    /// persistence glue, or the event destructuring/forwarding — or breaking the
    /// hand-off between them — turns this red. The only wiring outside its reach
    /// is the one-line `match` arm that hands the event to that function.
    #[test]
    fn mcp_boot_receipt_persists_through_the_startup_timeline() {
        use crate::platform::paths::tests::{ENV_LOCK, EnvVarGuard, unique_suffix};
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Restores the host's PINVOU3_HOME (present or absent) on drop, panic paths included.
        let _env = EnvVarGuard::capture(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-fwd-timeline-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // SAFETY: holding platform::paths::tests::ENV_LOCK; env writes serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        crate::platform::startup::init();
        let log_path = tmp.join("logs").join("startup.log");

        let boot_event = |generation: u64| {
            let snap = snapshot(vec![
                server("fs", true, true, None),
                server("git", true, false, Some("connection refused")),
                server("off", false, false, Some("disabled")),
            ]);
            deepseek_tui::core::events::Event::McpSessionBoot {
                generation,
                snapshot: snap,
                connecting: Vec::new(),
                finished: true,
            }
        };
        let mut last = None;
        super::record_mcp_session_boot("sess-tl", &boot_event(4), &mut last);
        let log = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            log.contains("mcp_session_boot:finished | sid=sess-tl generation=4 servers=2 failed=1"),
            "summary line missing from the timeline: {log}"
        );
        assert!(
            log.contains("mcp_session_boot:server_failed | sid=sess-tl generation=4 server=git error=connection refused"),
            "failure line missing from the timeline: {log}"
        );

        // The dedupe contract holds through the real sink: a repeat writes nothing.
        let before = std::fs::read(&log_path).unwrap();
        super::record_mcp_session_boot("sess-tl", &boot_event(5), &mut last);
        assert_eq!(std::fs::read(&log_path).unwrap(), before);
    }
}
