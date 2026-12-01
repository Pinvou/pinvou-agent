//! 统一内存设备 + vLLM 后端 + pinvou3-app 自身的健康/性能采样。
//!
//! 数据流：**按需采样**——前端在监控页面 mount 时启 1s interval 调
//! `get_monitor_snapshot`，离开页面就停。后端每次 command 直接跑一次
//! `sample_all`。设计目的：用户不在监控页面时**完全不跑 GPU 探测**
//! (nvidia-smi / Windows 性能计数器 / macOS ioreg)。
//! GPU util 峰值靠前端 5 个值滑窗 max（A+B）补足瞬时采样易错过推理峰的问题。
//!
//! 设计原则：**任何采样失败都 graceful degrade**——返回 None / OFFLINE，
//! 而不是 panic 或让上层崩。pinvou3 用户可能没装 nvidia-smi，可能没启 vLLM。
//!
//! 模块拆分（保持原 pub 面不变）：
//! - `self_metrics`：app 侧自测推理指标累加器（TTFT/TPS/tokens/KV）。
//! - `model_probe`：当前模型健康探测 + 本地 vLLM Prometheus metrics 解析
//!   （`VllmSnapshot` / `snapshot_for_model_config`）。
//! - 本 facade：系统资源采集（GPU/CPU/RAM）+ `sample_all` 聚合 + `MonitorState`。

mod cpu_math;
mod model_probe;
mod platform;
mod self_metrics;

// re-export 子模块 pub 面，保持 `crate::features::monitor::Foo` 调用路径不变。
pub use model_probe::{
    HealthStatus, MonitorDiagnostic, VllmSnapshot, VllmStatus, active_model_snapshot,
    adopts_probed_facts, resolve_served_model,
};
pub use self_metrics::{SelfMetrics, SelfPerfSnapshot};

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;

/// 单次完整采样结果。所有字段 `Option`——采集失败就为 None。
#[derive(Debug, Clone, Default, Serialize)]
pub struct MonitorSnapshot {
    pub gpu: Option<GpuSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<CpuSnapshot>,
    pub ram: Option<RamSnapshot>,
    pub vllm: Option<VllmSnapshot>,
    /// app 侧自测推理指标(TTFT / 生成速度 / 累计 tokens / KV)。与 vLLM `/metrics`
    /// 无关,任何后端(本地 vLLM / LM Studio / Ollama / 云端 API)都有值——TTFT/TPS
    /// 优先取引擎 TurnUsage 的权威计时,引擎未上报完整对时回落流式转发通路上的
    /// 墙钟重测。前端一律用这块显示这四项(vllm 块只剩队列/窗口/健康)。
    pub self_perf: SelfPerfSnapshot,
    pub app: AppSnapshot,
}

#[derive(Debug, Clone, Serialize)]
pub struct GpuSnapshot {
    pub name: String,
    pub vram_used_mib: u64,
    pub vram_total_mib: u64,
    pub utilization_pct: u32,
    /// Windows / Intel fallback: CPU package load, used by the UI's "local processor" variant.
    pub processor_utilization_pct: Option<u32>,
    /// Windows / Intel fallback: shared GPU memory usage, in MiB.
    pub shared_memory_used_mib: Option<u64>,
    /// unified-memory 设备 VRAM 字段是 [N/A]，UI 切到温度+功耗显示。
    pub temperature_c: Option<u32>,
    pub power_w: Option<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuSnapshot {
    pub name: String,
    pub total_usage_pct: Option<f64>,
    /// Per-process CPU usage (from `process_usage_pct` in `cpu_math.rs`,
    /// fed by the platform samplers). `None` until the second
    /// sample, when the probe fails, or when the raw counter moves
    /// backwards (wraparound); an idle interval reports `Some(0.0)`.
    /// Process-wide across all threads (getrusage/GetProcessTimes/procfs
    /// all aggregate the whole process).
    pub process_usage_pct: Option<f64>,
    /// Parallelism available to this process
    /// (`std::thread::available_parallelism`: respects affinity masks and,
    /// on Linux, cgroup CPU quotas — it can be lower than the host's
    /// logical core count). Denominator for per-core normalization;
    /// `0` when probing fails.
    pub logical_processors: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct RamSnapshot {
    pub total_kib: u64,
    pub used_kib: u64, // total - available
    pub swap_total_kib: u64,
    pub swap_used_kib: u64,
}

/// 当前主机内存快照。
///
/// 监控页之外也有需要做资源准入的地方（例如模型商店启用第二个模型）。它们必须
/// 复用和监控页完全相同的 `MemAvailable` 口径，不能各自再解析一次 `/proc/meminfo`
/// 后得出两套“可用内存”。采样失败仍返回 `None`，调用方据此降级为保守提示。
pub fn current_ram_snapshot() -> Option<RamSnapshot> {
    platform::ram_snapshot()
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AppSnapshot {
    pub pinvou3_version: &'static str,
    pub session_uptime_secs: u64,
}

/// Monitor 状态——持有 session 起始时间 + app 侧自测指标累加器，sample 全部按需。
#[derive(Debug, Clone, Default)]
pub struct MonitorState {
    started_at: Option<Instant>,
    self_metrics: Arc<SelfMetrics>,
}

impl MonitorState {
    pub fn new() -> Self {
        Self {
            started_at: Some(Instant::now()),
            self_metrics: Arc::new(SelfMetrics::default()),
        }
    }

    pub fn session_uptime_secs(&self) -> u64 {
        self.started_at.map(|t| t.elapsed().as_secs()).unwrap_or(0)
    }

    /// forwarder 拿这个 Arc 往里写自测指标（`app.state::<MonitorState>().self_metrics()`）。
    pub fn self_metrics(&self) -> Arc<SelfMetrics> {
        self.self_metrics.clone()
    }
}

pub async fn sample_all(state: &MonitorState) -> MonitorSnapshot {
    sample_all_with_cpu(state, platform::cpu_snapshot()).await
}

async fn sample_all_with_cpu(state: &MonitorState, cpu: Option<CpuSnapshot>) -> MonitorSnapshot {
    // GPU 采样可能拉起 nvidia-smi 子进程（已带 GPU_PROBE_TIMEOUT 兜底），放到
    // blocking 池，避免 1s 一次的监控轮询占住 async worker；与 ram/vllm 并发
    // 采样，探测挂起时其余指标不再排队等它。预算是**单个候选进程**的：
    // Linux 最多 3 个候选逐个尝试，挂死时快照最长延迟约「候选数 × 预算」；
    // 挂起期间结果缓存互斥量被持有，后续轮询在 blocking 池里排队等它结束，
    // 拿到的是新采样而非缓存旧值。
    let gpu_task = tokio::task::spawn_blocking(gpu_snapshot);
    let ram = platform::ram_snapshot();
    // Active-model snapshot only. The removed `None` fallback re-probed through
    // `vllm_snapshot`, which hardcodes LocalVllm and therefore forces the "local"
    // target kind: whenever the active model is a remote/cloud entry whose probe
    // fails on a transport or non-success HTTP error, `active_model_snapshot`
    // returned `None` but the fallback returned `Some(Offline)` — a bogus "local
    // vLLM" card carrying the cloud model name (a missing key or 401/403 yields
    // an honest card instead; only a reachable keyless endpoint could look green).
    // Dropping it makes the monitor page agree with `get_backend_status` (the
    // chat live-dot), which already used `active_model_snapshot` alone, and
    // saves two `UserPrefs::load()` reads per poll.
    let vllm = active_model_snapshot().await;
    MonitorSnapshot {
        gpu: gpu_task.await.unwrap_or(None),
        cpu,
        ram,
        vllm,
        self_perf: state.self_metrics.snapshot(),
        app: AppSnapshot {
            pinvou3_version: env!("CARGO_PKG_VERSION"),
            session_uptime_secs: state.session_uptime_secs(),
        },
    }
}

/// 3 秒 TTL 的「保留上次好值」采样缓存，`OnceLock<Mutex<…>>` 模式下由
/// `gpu_snapshot` 与 macOS `ram_snapshot` 共用。TTL 窗口内直接返回缓存值；
/// 过期则调 `sample` 重采样并刷新时间戳。采样失败时保留上次成功值——避免
/// 监控页在「有效数据」与「不可用」之间闪烁（Windows 性能计数器偶发超时/
/// 无样本、vm_stat 偶发卡顿时 UI 不丢数据）。
struct TtlSnapshotCache<T> {
    sampled_at: Option<Instant>,
    value: Option<T>,
}

impl<T> Default for TtlSnapshotCache<T> {
    fn default() -> Self {
        Self {
            sampled_at: None,
            value: None,
        }
    }
}

impl<T: Clone> TtlSnapshotCache<T> {
    fn get_or_sample(&mut self, sample: impl FnOnce() -> Option<T>) -> Option<T> {
        if self
            .sampled_at
            .is_some_and(|sampled_at| sampled_at.elapsed() < Duration::from_secs(3))
        {
            return self.value.clone();
        }
        let value = sample();
        self.sampled_at = Some(Instant::now());
        if let Some(snapshot) = value {
            self.value = Some(snapshot.clone());
            Some(snapshot)
        } else {
            self.value.clone()
        }
    }
}

/// Return GPU telemetry: NVIDIA probe (nvidia-smi) first, then the platform
/// sampler (Windows performance counters / macOS ioreg IOAccelerator). The
/// probe may pull up a subprocess (bounded by `GPU_PROBE_TIMEOUT`), so the
/// result goes through the shared 3s TTL cache; a failed re-sample keeps the
/// last good snapshot (see [`TtlSnapshotCache`]).
fn gpu_snapshot() -> Option<GpuSnapshot> {
    static GPU_CACHE: OnceLock<Mutex<TtlSnapshotCache<GpuSnapshot>>> = OnceLock::new();
    let cache = GPU_CACHE.get_or_init(|| Mutex::new(TtlSnapshotCache::default()));
    let mut guard = cache.lock();
    guard.get_or_sample(|| nvidia_gpu_snapshot().or_else(platform::gpu_snapshot))
}

/// 子进程 GPU 探测的统一兜底预算（nvidia-smi / macOS ioreg / Windows 性能
/// 计数器探测）。驱动/CUDA 争用下这些探测可能挂死数秒到永远；上层
/// `gpu_snapshot` 已配 3s 结果缓存，探测失败/超时按「本机无数据」降级，
/// 缓存窗口内的后续轮询复用上次成功值。
pub(crate) const GPU_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// 调 `nvidia-smi` 查 GPU。本机没 NVIDIA/没装 nvidia-smi → None。
/// 桌面环境启动时 PATH 可能不含 nvidia-smi，加常见绝对路径 fallback。
fn nvidia_gpu_snapshot() -> Option<GpuSnapshot> {
    let args = [
        "--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw",
        "--format=csv,noheader,nounits",
    ];
    // Try platform-provided probe candidates in order.
    let out = crate::platform::os::nvidia_smi_candidates()
        .into_iter()
        .find_map(|candidate| {
            let mut command = crate::platform::process::HiddenCommand::new(candidate);
            command.args(args);
            crate::platform::process::output_with_timeout(command, GPU_PROBE_TIMEOUT)
                .ok()
                .filter(|o| o.status.success())
        })?;
    let line = std::str::from_utf8(&out.stdout).ok()?.lines().next()?;
    let parts: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
    if parts.len() < 6 {
        return None;
    }
    // unified-memory 设备（显存由驱动统一分配）`nvidia-smi` 返 `[N/A]`，
    // parse 失败时不要让整个 snapshot 丢失：单字段降级为 0/None。
    // UI 层检测 vram_total_mib == 0 切到温度+功耗显示。
    Some(GpuSnapshot {
        name: parts[0].to_string(),
        vram_used_mib: parts[1].parse().unwrap_or(0),
        vram_total_mib: parts[2].parse().unwrap_or(0),
        utilization_pct: parts[3].parse().unwrap_or(0),
        processor_utilization_pct: None,
        shared_memory_used_mib: None,
        temperature_c: parts[4].parse().ok(),
        power_w: parts[5].parse().ok(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sample_all_keeps_other_fields_when_cpu_snapshot_is_none() {
        // 该测试会经由 active_model_snapshot 读取宿主真实 prefs;一旦宿主
        // settings.json 存在带 credential_ref 的 active_model,无头测试进程会
        // 在 macOS 钥匙串授权弹窗上永久阻塞。用临时 PINVOU3_HOME 隔离,
        // 保证 prefs 为空、探测走纯本地快路径。
        let temp_home =
            std::env::temp_dir().join(format!("pinvou3-monitor-test-{}", std::process::id()));
        std::fs::create_dir_all(&temp_home).expect("create isolated PINVOU3_HOME");
        // Hold ENV_LOCK across the whole test: paths.rs requires the lock to
        // outlive the EnvVarGuard so the final restore stays serialized.
        let _env_lock = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _env_restore = crate::platform::paths::tests::EnvVarGuard::capture(&["PINVOU3_HOME"]);
        // SAFETY: holding platform::paths::tests::ENV_LOCK; in-process env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &temp_home) };

        let state = MonitorState::new();
        let snapshot = sample_all_with_cpu(&state, None).await;
        assert!(snapshot.cpu.is_none());
        assert_eq!(snapshot.self_perf.gen_tokens_total, 0);
        assert_eq!(snapshot.app.pinvou3_version, env!("CARGO_PKG_VERSION"));
    }
}
