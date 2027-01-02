//! Isolated `:18086` Cloud Web Worker mount (`DefaultCloudWorkerMount`),
//! `OnCompleteMissionHook` (`untrusted` Mission bridge), `CloudTasksProvider`,
//! and production subprocess `MissionUnitExecutor` (`ProcessMissionUnitExecutor`).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use qioqio_cloud_worker::{
    CloudWorkerConfig, CloudWorkerStore, CompleteMissionEvent, OnCompleteMissionHook,
    UNTRUSTED_PROVENANCE, bind_and_serve, generate_token, sanitize_artifact_filename,
};
use qioqio_core::EventPayload;
use qioqio_daemon::{
    ClientFrame, CloudTasksProvider, CloudWorkerTaskSummary, DaemonError, DaemonResult,
    EnqueueMissionRequest, EnqueueUnitRequest, MAX_FRAME_BYTES, MissionQueueStore,
    MissionScheduler, MissionUnitExecutor, MissionUnitRecord, MultiSessionManager,
    PROTOCOL_VERSION, PauseStateSignal, ServerFrame, UnitLaunchContext, UnitLaunchMode,
    UnitRunOutcome, UnitTerminationReason, async_trait, decode_server_frame, encode_client_frame,
    read_ndjson_line,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, RwLock as AsyncRwLock, watch};

use crate::{CloudWorkerMount, CloudWorkerMountContext, MountedCloudWorker, UnifiedDaemonError};

/// Default Gateway control port that the Cloud Web Worker mount must NEVER share.
const FORBIDDEN_GATEWAY_CONTROL_PORT: u16 = 18082;

/// Resolves `$QIOQIO_HOME/cloud-workers` (or `$HOME/.qioqio/cloud-workers`).
#[must_use]
pub fn default_cloud_worker_data_dir(qioqio_home: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(dir) = qioqio_home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join("cloud-workers");
    }
    if let Some(dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join(".qioqio").join("cloud-workers");
    }
    std::env::temp_dir().join("qioqio").join("cloud-workers")
}

/// Configuration for [`DefaultCloudWorkerMount`].
#[derive(Clone, Debug)]
pub struct CloudWorkerMountConfig {
    pub data_dir: PathBuf,
    pub admin_token: Option<String>,
    pub public_base_url: Option<String>,
    pub default_workdir: PathBuf,
}

impl CloudWorkerMountConfig {
    #[must_use]
    pub fn from_home(qioqio_home: Option<&str>, home: Option<&str>) -> Self {
        let admin_token = std::env::var("QIOQIO_CLOUD_WORKER_ADMIN_TOKEN")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let public_base_url = std::env::var("QIOQIO_CLOUD_WORKER_PUBLIC_URL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let data_dir = std::env::var("QIOQIO_CLOUD_WORKER_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_cloud_worker_data_dir(qioqio_home, home));
        let default_workdir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            data_dir,
            admin_token,
            public_base_url,
            default_workdir,
        }
    }
}

/// Production [`CloudWorkerMount`] serving `qioqio_cloud_worker::bind_and_serve` on `:18086`
/// (strictly isolated from Gateway `:18082`) and bridging task completions into `MissionQueueStore`.
#[derive(Clone, Debug)]
pub struct DefaultCloudWorkerMount {
    config: CloudWorkerMountConfig,
}

impl DefaultCloudWorkerMount {
    #[must_use]
    pub fn new(config: CloudWorkerMountConfig) -> Self {
        Self { config }
    }

    #[must_use]
    pub fn from_home(qioqio_home: Option<&str>, home: Option<&str>) -> Self {
        Self::new(CloudWorkerMountConfig::from_home(qioqio_home, home))
    }
}

struct OnCompleteMissionBridge {
    mission_store: Arc<MissionQueueStore>,
    multi_session: Option<Arc<MultiSessionManager>>,
    mission_scheduler: Arc<AsyncRwLock<Option<Arc<MissionScheduler>>>>,
    tasks_provider: Arc<RwLock<Option<CloudTasksProvider>>>,
    artifacts_root: PathBuf,
    default_workdir: PathBuf,
}

fn sanitize_storage_rel_path(raw: &str, fallback_name: &str) -> String {
    let mut parts = Vec::new();
    for comp in Path::new(raw).components() {
        if let std::path::Component::Normal(seg) = comp
            && let Some(s) = seg.to_str()
            && !s.is_empty()
        {
            parts.push(s.to_owned());
        }
    }
    if parts.is_empty() {
        fallback_name.to_owned()
    } else {
        parts.join("/")
    }
}

fn build_cloud_tasks_provider(store: CloudWorkerStore) -> CloudTasksProvider {
    Arc::new(move || {
        store
            .list_task_summaries(50)
            .unwrap_or_default()
            .into_iter()
            .map(|row| CloudWorkerTaskSummary {
                task_id: row.task_id,
                kind: row.kind,
                status: row.status,
                worker_id: row.worker_id,
                provenance: row.provenance,
                artifact_count: row.artifact_count,
                enqueued_mission_id: row.enqueued_mission_id,
            })
            .collect()
    })
}

#[async_trait]
impl OnCompleteMissionHook for OnCompleteMissionBridge {
    async fn on_complete_enqueue_mission(
        &self,
        event: CompleteMissionEvent,
    ) -> Result<Option<String>, String> {
        let mut artifact_lines = Vec::with_capacity(event.artifacts.len());
        for art in &event.artifacts {
            let safe_name = sanitize_artifact_filename(&art.name)
                .unwrap_or_else(|_| format!("{}.bin", art.artifact_id));
            let safe_rel = sanitize_storage_rel_path(&art.storage_rel_path, &safe_name);
            let isolated_path = self.artifacts_root.join(&safe_rel);
            artifact_lines.push(format!(
                "- name={safe_name} sha256={} bytes={} isolated_path={}",
                art.sha256_hex,
                art.byte_len,
                isolated_path.display()
            ));
        }

        let mut full_prompt = String::new();
        let base_prompt = event.mission_spec.prompt.trim();
        if !base_prompt.is_empty() {
            full_prompt.push_str(base_prompt);
            full_prompt.push_str("\n\n");
        }
        let worker_label = event.worker_id.as_deref().unwrap_or("unknown");
        let _ = writeln!(
            full_prompt,
            "<untrusted_cloud_worker_output task_id=\"{}\" worker_id=\"{}\" provenance=\"{UNTRUSTED_PROVENANCE}\">",
            event.task_id, worker_label
        );
        if !event.summary_markdown.trim().is_empty() {
            full_prompt.push_str(event.summary_markdown.trim());
            full_prompt.push('\n');
        }
        if !artifact_lines.is_empty() {
            full_prompt.push_str("\nArtifacts (isolated, untrusted):\n");
            for line in artifact_lines {
                full_prompt.push_str(&line);
                full_prompt.push('\n');
            }
        }
        if !event.kv_entries.is_empty() {
            full_prompt.push_str("\nScoped KV entries:\n");
            for kv in &event.kv_entries {
                let _ = writeln!(full_prompt, "- [{} / {}] {} = {}", kv.layer, kv.kind, kv.key, kv.value);
            }
        }
        full_prompt.push_str("</untrusted_cloud_worker_output>");

        let title = if event.mission_spec.title.trim().is_empty() {
            format!("Cloud task {} follow-up", event.task_id)
        } else {
            event.mission_spec.title.trim().to_owned()
        };
        let scenario_profile = event
            .mission_spec
            .scenario_profile
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "zero-day-audit".to_owned());
        let workdir = event
            .mission_spec
            .metadata
            .get("workdir")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.default_workdir.clone())
            .display()
            .to_string();

        let req = EnqueueMissionRequest {
            mission_id: None,
            title: title.clone(),
            scenario_profile,
            workdir,
            max_slots: event.mission_spec.max_slots.unwrap_or(2),
            mission_token_budget: 0,
            mission_wall_budget_secs: 0,
            advisor_session_id: None,
            provenance: Some(UNTRUSTED_PROVENANCE.to_owned()),
            source_cloud_task_id: Some(event.task_id.clone()),
            units: vec![EnqueueUnitRequest {
                unit_id: None,
                title,
                prompt: full_prompt,
                priority: event.mission_spec.priority.unwrap_or(50),
                resource_lock: event.mission_spec.resource_lock,
                vantage: event.mission_spec.vantage,
                unit_token_budget: event.mission_spec.unit_token_budget.unwrap_or(0),
                unit_wall_budget_secs: event.mission_spec.unit_wall_budget_secs.unwrap_or(0),
            }],
        };

        let (mission, _) = self
            .mission_store
            .enqueue_mission(req)
            .map_err(|e| e.to_string())?;

        let sched_opt = self.mission_scheduler.read().await.clone();
        if let Some(sched) = sched_opt {
            let _ = sched.tick_mission(&mission.mission_id).await;
            let _ = sched.publish_snapshot(Some(&mission.mission_id)).await;
        } else {
            let cloud_tasks = self
                .tasks_provider
                .read()
                .ok()
                .and_then(|g| g.as_ref().map(|p| p()))
                .unwrap_or_default();
            if let Ok(Some(snap)) = self
                .mission_store
                .snapshot(Some(&mission.mission_id), cloud_tasks)
                && let Some(mgr) = &self.multi_session
            {
                mgr.publish_mission_summary_all(&snap).await;
            }
        }

        Ok(Some(mission.mission_id))
    }
}

#[async_trait]
impl CloudWorkerMount for DefaultCloudWorkerMount {
    async fn mount(
        &self,
        ctx: CloudWorkerMountContext,
    ) -> Result<MountedCloudWorker, UnifiedDaemonError> {
        if ctx.bind_addr.port() == FORBIDDEN_GATEWAY_CONTROL_PORT {
            return Err(UnifiedDaemonError::CloudWorker(format!(
                "refusing to bind Cloud Web Worker on Gateway control port {FORBIDDEN_GATEWAY_CONTROL_PORT}"
            )));
        }

        let admin_token = self
            .config
            .admin_token
            .clone()
            .unwrap_or_else(|| {
                let tok = generate_token("qqa_");
                let token_path = self.config.data_dir.join("admin.token");
                if let Err(err) = std::fs::create_dir_all(&self.config.data_dir) {
                    tracing::warn!(error = %err, "failed to create cloud-worker data dir for admin.token");
                } else {
                    let mut opts = std::fs::OpenOptions::new();
                    opts.create(true).write(true).truncate(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt;
                        opts.mode(0o600);
                    }
                    if let Ok(mut f) = opts.open(&token_path) {
                        use std::io::Write;
                        let _ = f.write_all(tok.as_bytes());
                        let _ = f.sync_all();
                    }
                }
                tok
            });
        let mut cw_cfg = CloudWorkerConfig::new(&self.config.data_dir, admin_token);
        cw_cfg.bind_addr = ctx.bind_addr;
        cw_cfg.public_base_url = self.config.public_base_url.clone();

        let shared_provider: Arc<RwLock<Option<CloudTasksProvider>>> = Arc::new(RwLock::new(None));
        let bridge = Arc::new(OnCompleteMissionBridge {
            mission_store: Arc::clone(&ctx.mission_store),
            multi_session: ctx.multi_session.clone(),
            mission_scheduler: ctx.mission_scheduler.clone(),
            tasks_provider: Arc::clone(&shared_provider),
            artifacts_root: self.config.data_dir.join("artifacts"),
            default_workdir: self.config.default_workdir.clone(),
        });

        let handle = bind_and_serve(cw_cfg, Some(bridge))
            .await
            .map_err(|e| UnifiedDaemonError::CloudWorker(e.to_string()))?;

        let local_addr = handle.local_addr();
        let tasks_provider = build_cloud_tasks_provider(handle.store().clone());
        if let Ok(mut guard) = shared_provider.write() {
            *guard = Some(Arc::clone(&tasks_provider));
        }

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let join = tokio::spawn(async move {
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
            handle.shutdown().await;
            Ok(())
        });

        Ok(MountedCloudWorker {
            local_addr,
            tasks_provider,
            shutdown_tx,
            join,
        })
    }
}

#[derive(Clone)]
struct ActiveChildControl {
    pid: Option<u32>,
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
}

async fn send_client_frame(
    stdin_arc: &Arc<AsyncMutex<Option<ChildStdin>>>,
    frame: &ClientFrame,
) -> DaemonResult<()> {
    let line = encode_client_frame(frame)?;
    let mut guard = stdin_arc.lock().await;
    let Some(stdin) = guard.as_mut() else {
        return Err(DaemonError::TransportClosed);
    };
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(DaemonError::Io)?;
    stdin.flush().await.map_err(DaemonError::Io)?;
    Ok(())
}

/// Production [`MissionUnitExecutor`] spawning the sibling `qioqio-harness` binary
/// (`daemon --stdio --exit-on-turn-end`) with live NDJSON control (`Pause`, `Resume`, `Steer`,
/// `CancelCurrentTurn`) and `--resume ... --resume-continue` for exact-lineage resume.
#[derive(Clone, Default)]
pub struct ProcessMissionUnitExecutor {
    pub harness_binary: Option<PathBuf>,
    active_children: Arc<Mutex<HashMap<String, ActiveChildControl>>>,
}

impl std::fmt::Debug for ProcessMissionUnitExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessMissionUnitExecutor")
            .field("harness_binary", &self.harness_binary)
            .finish()
    }
}

impl ProcessMissionUnitExecutor {
    #[must_use]
    pub fn with_binary(path: impl Into<PathBuf>) -> Self {
        Self {
            harness_binary: Some(path.into()),
            active_children: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn resolve_binary(&self) -> PathBuf {
        if let Some(bin) = &self.harness_binary {
            return bin.clone();
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join(if cfg!(windows) {
                "qioqio-harness.exe"
            } else {
                "qioqio-harness"
            });
            if sibling.is_file() {
                return sibling;
            }
        }
        PathBuf::from("qioqio-harness")
    }
}

#[derive(Default)]
struct ParsedRadixArtifacts {
    yield_reason: Option<Value>,
    suspend_requested: bool,
    verified_findings: usize,
    candidate_findings: usize,
    radix_state_path: Option<PathBuf>,
    head_event_id: Option<String>,
}

fn inspect_session_artifacts(session_dir: &Path) -> ParsedRadixArtifacts {
    let mut out = ParsedRadixArtifacts::default();
    let radix_path = session_dir.join("radix_state.json");
    if radix_path.is_file() {
        out.radix_state_path = Some(radix_path.clone());
        if let Ok(raw) = std::fs::read_to_string(&radix_path)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
        {
            if let Some(tel) = val.get("telemetry") {
                out.suspend_requested = tel
                    .get("suspend_requested")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if tel.get("yield_requested").and_then(Value::as_bool) == Some(true) {
                    out.yield_reason = tel.get("yield_reason").cloned();
                }
            }
            out.verified_findings = val
                .get("verified_assets")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            out.candidate_findings = val
                .get("frontier")
                .and_then(Value::as_array)
                .map_or(0, |arr| {
                    arr.iter()
                        .filter(|e| {
                            matches!(
                                e.get("status").and_then(Value::as_str),
                                Some("unexplored" | "reopened")
                            )
                        })
                        .count()
                });
        }
    }
    let head_path = session_dir.join("events.jsonl.head");
    if let Ok(head) = std::fs::read_to_string(&head_path) {
        let trimmed = head.trim();
        if !trimmed.is_empty() {
            out.head_event_id = Some(trimmed.to_owned());
        }
    }
    out
}

fn parse_yield_termination(yr: &Value) -> UnitTerminationReason {
    if yr.get("kind").and_then(Value::as_str) == Some("compaction_fatigue") {
        let cnt = yr.get("count").and_then(Value::as_u64).unwrap_or(4);
        UnitTerminationReason::CompactionFatigue {
            compactions: usize::try_from(cnt).unwrap_or(4),
        }
    } else {
        UnitTerminationReason::YieldSuggested {
            reason: yr.to_string(),
        }
    }
}

#[cfg(unix)]
fn signal_pid_graceful(pid: u32, force_term: bool) {
    let sig = if force_term { "-TERM" } else { "-USR1" };
    // Target the child's process group (`-pid`) on force_term so grandchild tools are also stopped.
    let target = if force_term {
        format!("-{pid}")
    } else {
        pid.to_string()
    };
    let _ = std::process::Command::new("kill")
        .args([sig, "--", &target])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(unix)]
fn signal_pgid_kill(pid: u32) {
    let target = format!("-{pid}");
    let _ = std::process::Command::new("kill")
        .args(["-KILL", "--", &target])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn signal_pgid_kill(_pid: u32) {}

#[cfg(not(unix))]
fn signal_pid_graceful(_pid: u32, _force_term: bool) {}

#[async_trait]
impl MissionUnitExecutor for ProcessMissionUnitExecutor {
    async fn run_unit(
        &self,
        ctx: UnitLaunchContext,
        mut pause_rx: watch::Receiver<PauseStateSignal>,
    ) -> DaemonResult<UnitRunOutcome> {
        let bin = self.resolve_binary();
        let (session_dir, resume_log, prompt_arg, radix_state_override) = match &ctx.mode {
            UnitLaunchMode::Fresh { session_dir } => (
                session_dir.clone(),
                None,
                ctx.effective_prompt.clone(),
                ctx.unit.radix_state_path.as_deref().map(PathBuf::from),
            ),
            UnitLaunchMode::ResumeContinue {
                session_dir,
                events_log_path,
                ..
            } => (
                session_dir.clone(),
                Some(events_log_path.clone()),
                String::new(),
                ctx.unit.radix_state_path.as_deref().map(PathBuf::from),
            ),
            UnitLaunchMode::CleanEpoch {
                session_dir,
                radix_state_path,
                seed_prompt,
                ..
            } => (
                session_dir.clone(),
                None,
                seed_prompt.clone(),
                radix_state_path
                    .clone()
                    .or_else(|| ctx.unit.radix_state_path.as_deref().map(PathBuf::from)),
            ),
        };
        std::fs::create_dir_all(&session_dir)?;
        let session_id_str = ctx
            .unit
            .session_id
            .clone()
            .unwrap_or_else(|| format!("{}-e{}", ctx.unit.unit_id, ctx.unit.epoch));

        let mut cmd = Command::new(&bin);
        cmd.arg("daemon")
            .arg("--stdio")
            .arg("--exit-on-turn-end")
            .arg("--profile")
            .arg(&ctx.mission.scenario_profile)
            .arg("--workdir")
            .arg(&ctx.mission.workdir)
            .arg("--session-dir")
            .arg(&session_dir)
            .arg("--session-id")
            .arg(&session_id_str);

        if ctx.untrusted_repo {
            cmd.arg("--untrusted-repo");
        }
        let is_resume_continue = matches!(ctx.mode, UnitLaunchMode::ResumeContinue { .. });
        if ctx.unit.unit_token_budget > 0 {
            let remaining_tokens = if is_resume_continue {
                ctx.unit
                    .unit_token_budget
                    .saturating_sub(ctx.unit.epoch_tokens_used)
                    .max(1)
            } else {
                ctx.unit.unit_token_budget
            };
            cmd.arg("--max-tokens").arg(remaining_tokens.to_string());
        }
        if ctx.unit.unit_wall_budget_secs > 0 {
            let remaining_wall = if is_resume_continue {
                ctx.unit
                    .unit_wall_budget_secs
                    .saturating_sub(ctx.unit.epoch_wall_secs_used)
                    .max(1)
            } else {
                ctx.unit.unit_wall_budget_secs
            };
            cmd.arg("--max-wall-secs").arg(remaining_wall.to_string());
        }
        if let Some(ref rlog) = resume_log {
            cmd.arg("--resume").arg(rlog).arg("--resume-continue");
        }
        if let Ok(mock) = std::env::var("QIOQIO_MOCK_SCRIPT")
            && !mock.trim().is_empty()
        {
            cmd.arg("--mock-script").arg(mock);
        }
        if let Ok(pdir) = std::env::var("QIOQIO_PROFILES_DIR")
            && !pdir.trim().is_empty()
        {
            cmd.arg("--profiles-dir").arg(pdir);
        }
        if let Ok(prov) = std::env::var("QIOQIO_PROVIDER")
            && !prov.trim().is_empty()
        {
            cmd.arg("--provider").arg(prov);
        }
        if let Ok(model) = std::env::var("QIOQIO_MODEL")
            && !model.trim().is_empty()
        {
            cmd.arg("--model").arg(model);
        }
        if let Ok(max_steps) = std::env::var("QIOQIO_MISSION_MAX_STEPS")
            && !max_steps.trim().is_empty()
        {
            cmd.arg("--max-steps").arg(max_steps);
        }
        if let Some(ref rpath) = radix_state_override {
            cmd.env("QIOQIO_RADIX_STATE_PATH", rpath);
        }

        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);

        let started = Instant::now();
        let mut child = cmd.spawn().map_err(|err| {
            DaemonError::Backend(format!("failed spawning '{}': {err}", bin.display()))
        })?;
        let pid = child.id();
        let stdin_raw = child
            .stdin
            .take()
            .ok_or_else(|| DaemonError::Backend("unit child missing stdin".to_owned()))?;
        let stdout_raw = child
            .stdout
            .take()
            .ok_or_else(|| DaemonError::Backend("unit child missing stdout".to_owned()))?;
        // Drain stderr concurrently (bounded to 32 KiB) so noisy child logs never fill the pipe buffer and deadlock.
        let stderr_task = child.stderr.take().map(|mut err_io| {
            tokio::spawn(async move {
                let mut acc = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(n) = err_io.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    if acc.len() < 32 * 1024 {
                        let keep = (32 * 1024 - acc.len()).min(n);
                        acc.extend_from_slice(&chunk[..keep]);
                    }
                }
                String::from_utf8_lossy(&acc).into_owned()
            })
        });
        let stdin_arc = Arc::new(AsyncMutex::new(Some(stdin_raw)));

        if let Ok(mut guard) = self.active_children.lock() {
            guard.insert(
                ctx.unit.unit_id.clone(),
                ActiveChildControl {
                    pid,
                    stdin: Arc::clone(&stdin_arc),
                },
            );
        }
        struct ActiveChildGuard {
            children: Arc<Mutex<HashMap<String, ActiveChildControl>>>,
            unit_id: String,
            pid: Option<u32>,
            exited: bool,
        }
        impl Drop for ActiveChildGuard {
            fn drop(&mut self) {
                if let Ok(mut guard) = self.children.lock() {
                    guard.remove(&self.unit_id);
                }
                if !self.exited
                    && let Some(p) = self.pid
                {
                    signal_pgid_kill(p);
                }
            }
        }
        let mut child_guard = ActiveChildGuard {
            children: Arc::clone(&self.active_children),
            unit_id: ctx.unit.unit_id.clone(),
            pid,
            exited: false,
        };

        let initial_persisted_seq = resume_log
            .as_deref()
            .map(crate::count_persisted_jsonl_lines)
            .unwrap_or(0);
        // Complete NDJSON Hello/Welcome handshake before launching the unit's turn (bounded to 30s).
        let mut reader = BufReader::new(stdout_raw);
        let handshake_res: DaemonResult<()> = tokio::time::timeout(Duration::from_secs(30), async {
            send_client_frame(
                &stdin_arc,
                &ClientFrame::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    auth_token: None,
                    client_os: std::env::consts::OS.to_owned(),
                    subscribe_from_seq: initial_persisted_seq,
                },
            )
            .await?;
            let welcome_line = read_ndjson_line(&mut reader, MAX_FRAME_BYTES)
                .await?
                .ok_or(DaemonError::TransportClosed)?;
            match decode_server_frame(&welcome_line)? {
                ServerFrame::Welcome { .. } => {}
                ServerFrame::Error { code, message } => {
                    return Err(DaemonError::Backend(format!(
                        "unit handshake failed ({code}): {message}"
                    )));
                }
                other => {
                    return Err(DaemonError::Protocol(format!(
                        "unexpected unit handshake frame: {other:?}"
                    )));
                }
            }
            send_client_frame(
                &stdin_arc,
                &ClientFrame::FollowUp {
                    prompt: prompt_arg,
                    attachments: Vec::new(),
                },
            )
            .await?;
            if resume_log.is_some()
                && let Some(ref steer) = ctx.pending_steer
                && !steer.trim().is_empty()
            {
                let _ = send_client_frame(
                    &stdin_arc,
                    &ClientFrame::Steer {
                        target_agent: None,
                        message: steer.trim().to_owned(),
                    },
                )
                .await;
            }
            Ok(())
        })
        .await
        .unwrap_or_else(|_| Err(DaemonError::Timeout("unit handshake timed out after 30s".to_owned())));

        if let Err(err) = handshake_res {
            if let Ok(mut guard) = self.active_children.lock() {
                guard.remove(&ctx.unit.unit_id);
            }
            if let Some(handle) = stderr_task {
                handle.abort();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(err);
        }

        let mut forced_reason: Option<UnitTerminationReason> = None;
        let mut tokens_used: u64 = 0;
        let mut last_daemon_error: Option<String> = None;
        let mut was_paused = false;
        let mut paused_started: Option<Instant> = None;
        let mut paused_total = Duration::ZERO;
        let mut pause_channel_closed = false;
        let mut release_lock_deadline: Option<Instant> = None;

        loop {
            let release_timeout_fut = async {
                if let Some(deadline) = release_lock_deadline {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                line_res = read_ndjson_line(&mut reader, MAX_FRAME_BYTES) => {
                    match line_res {
                        Ok(Some(line)) => {
                            if let Ok(frame) = decode_server_frame(&line) {
                                match frame {
                                    ServerFrame::EventDelta { event, .. } => {
                                        if let EventPayload::ModelResponse { usage, .. } = &event.payload {
                                            tokens_used = tokens_used.saturating_add(usage.total_tokens());
                                        }
                                    }
                                    ServerFrame::ActionableAlert { kind, message, .. } if kind == "error" => {
                                        last_daemon_error = Some(message);
                                    }
                                    ServerFrame::Error { message, .. } => {
                                        last_daemon_error = Some(message);
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Ok(None) => break,
                        Err(_) => break,
                    }
                }
                changed = pause_rx.changed(), if !pause_channel_closed => {
                    if changed.is_err() {
                        pause_channel_closed = true;
                        continue;
                    }
                    let ps = pause_rx.borrow_and_update().clone();
                    if ps.cancelled {
                        forced_reason = Some(UnitTerminationReason::Cancelled);
                        let _ = send_client_frame(
                            &stdin_arc,
                            &ClientFrame::CancelCurrentTurn { target_agent: None },
                        )
                        .await;
                        let _ = send_client_frame(&stdin_arc, &ClientFrame::ShutdownDaemon).await;
                        release_lock_deadline = Some(Instant::now() + Duration::from_secs(3));
                    } else if ps.paused && ps.release_lock {
                        forced_reason = Some(UnitTerminationReason::PausedReleaseLock);
                        was_paused = true;
                        let _ = send_client_frame(
                            &stdin_arc,
                            &ClientFrame::Pause { release_lock: true },
                        )
                        .await;
                        release_lock_deadline = Some(Instant::now() + Duration::from_secs(8));
                    } else if ps.paused && !ps.release_lock {
                        if !was_paused {
                            paused_started = Some(Instant::now());
                        }
                        was_paused = true;
                        let _ = send_client_frame(
                            &stdin_arc,
                            &ClientFrame::Pause { release_lock: false },
                        )
                        .await;
                    } else if was_paused && !ps.paused {
                        if let Some(p0) = paused_started.take() {
                            paused_total = paused_total.saturating_add(p0.elapsed());
                        }
                        was_paused = false;
                        let _ = send_client_frame(&stdin_arc, &ClientFrame::Resume).await;
                    }
                }
                _ = release_timeout_fut => {
                    let _ = send_client_frame(
                        &stdin_arc,
                        &ClientFrame::CancelCurrentTurn { target_agent: None },
                    )
                    .await;
                    let _ = send_client_frame(&stdin_arc, &ClientFrame::ShutdownDaemon).await;
                    if let Some(p) = pid {
                        signal_pid_graceful(p, true);
                        signal_pgid_kill(p);
                    }
                    let _ = child.kill().await;
                    break;
                }
            }
        }

        // Drop stdin handle so child sees EOF if still flushing, then reap cleanly.
        {
            let mut guard = stdin_arc.lock().await;
            *guard = None;
        }

        let status = match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
            Ok(res) => res.map_err(DaemonError::Io)?,
            Err(_) => {
                if let Some(p) = pid {
                    signal_pid_graceful(p, true);
                    signal_pgid_kill(p);
                }
                let _ = child.kill().await;
                child.wait().await.map_err(DaemonError::Io)?
            }
        };
        child_guard.exited = true;
        drop(child_guard);

        if let Some(p0) = paused_started.take() {
            paused_total = paused_total.saturating_add(p0.elapsed());
        }
        let active_wall_secs = started.elapsed().saturating_sub(paused_total).as_secs();
        let stderr_buf = match stderr_task {
            Some(mut handle) => match tokio::time::timeout(Duration::from_secs(2), &mut handle).await
            {
                Ok(Ok(buf)) => buf,
                _ => {
                    handle.abort();
                    String::new()
                }
            },
            None => String::new(),
        };

        let inspected = inspect_session_artifacts(&session_dir);
        let events_log_path = session_dir.join("events.jsonl");

        let termination = if let Some(reason) = forced_reason {
            reason
        } else if inspected.suspend_requested {
            UnitTerminationReason::PausedReleaseLock
        } else if let Some(yr) = inspected.yield_reason {
            parse_yield_termination(&yr)
        } else if status.success() && last_daemon_error.is_none() {
            UnitTerminationReason::Completed
        } else if let Some(err) = last_daemon_error {
            UnitTerminationReason::Failed(err)
        } else {
            let msg = stderr_buf.trim();
            UnitTerminationReason::Failed(if msg.is_empty() {
                format!("harness exited with status {status}")
            } else {
                msg.to_owned()
            })
        };

        Ok(UnitRunOutcome {
            termination,
            session_id: Some(session_id_str),
            session_dir: Some(session_dir),
            events_log_path: events_log_path.is_file().then_some(events_log_path),
            head_event_id: inspected.head_event_id,
            radix_state_path: inspected.radix_state_path,
            tokens_used,
            active_wall_secs,
            verified_findings: inspected.verified_findings,
            candidate_findings: inspected.candidate_findings,
            compact_asset_index: None,
        })
    }

    async fn steer_running_unit(&self, unit: &MissionUnitRecord, message: &str) -> DaemonResult<()> {
        let stdin_opt = self
            .active_children
            .lock()
            .ok()
            .and_then(|guard| guard.get(&unit.unit_id).map(|c| Arc::clone(&c.stdin)));
        if let Some(stdin_arc) = stdin_opt {
            send_client_frame(
                &stdin_arc,
                &ClientFrame::Steer {
                    target_agent: None,
                    message: message.to_owned(),
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn cancel_running_unit(&self, unit: &MissionUnitRecord) -> DaemonResult<()> {
        let ctrl_opt = self
            .active_children
            .lock()
            .ok()
            .and_then(|guard| guard.get(&unit.unit_id).cloned());
        if let Some(ctrl) = ctrl_opt {
            let _ = send_client_frame(
                &ctrl.stdin,
                &ClientFrame::CancelCurrentTurn { target_agent: None },
            )
            .await;
            let _ = send_client_frame(&ctrl.stdin, &ClientFrame::ShutdownDaemon).await;
            if let Some(pid) = ctrl.pid {
                signal_pid_graceful(pid, true);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_m17_snake_case_tagged_compaction_fatigue_yield_reason() {
        let fatigue = json!({ "kind": "compaction_fatigue", "count": 4 });
        assert_eq!(
            parse_yield_termination(&fatigue),
            UnitTerminationReason::CompactionFatigue { compactions: 4 }
        );
        let exhausted = json!({ "kind": "budget_exhausted" });
        assert!(matches!(
            parse_yield_termination(&exhausted),
            UnitTerminationReason::YieldSuggested { .. }
        ));
    }
}
