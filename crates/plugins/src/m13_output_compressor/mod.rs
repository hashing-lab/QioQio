pub mod dehydrator;
pub mod fingerprint;
pub mod html_frontier;
pub mod rtk_bridge;
pub mod spill_valve;
pub mod types;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, ChatMessage, CoreResult, Durability, HarnessPlugin,
    HookDecision, ModelHookContext, PluginContext, PluginMetadata, ToolCallNext, ToolCallSpec,
    ToolContext, ToolOutput,
};
use qioqio_tools::MuxSessionManager;
use serde_json::{Value, json};

use crate::m14_frontier_ledger::governance::{
    AssetLeaseRecord, AssetStatus, ISOMORPHIC_DAMPING_THRESHOLD, asset_lease_storage_key,
    observe_prefix_response, register_asset_lease,
};
use crate::state_bridge::{SpillRecord, SpillRegistry};
use crate::storage_quota::{enforce_local_storage_quota, enforce_spills_dir_quota};

pub use dehydrator::{dehydrate_command_output, detect_command_kind};
pub use fingerprint::FingerprintTracker;
pub use html_frontier::{
    DiscoveredSurface, HttpHtmlDehydration, LOW_TRUST_DECOY_TAG, SurfaceSourceKind,
    dehydrate_http_html, looks_like_http_or_html, upsert_discovered_surfaces,
};
pub use rtk_bridge::HostRtkBridge;
pub use spill_valve::{
    DEFAULT_MAX_LINE_BYTES, DEFAULT_PASSTHROUGH_MAX_BYTES, VALVE_HEAD_LINES, VALVE_TAIL_LINES,
    contains_binary_garbage, detect_structural_hint, detect_structural_hint_with_limit,
    needs_physical_spill, render_lossless_head_tail, render_lossless_head_tail_with_lines,
};
pub use types::{
    CommandKind, OutputCompressorConfig, PLUGIN_ID, RtkBridge, RtkRewriteRequest, SlotClockConfig,
};

async fn write_spill_with_fallback(
    primary_dir: &std::path::Path,
    filename: &str,
    bytes: &[u8],
    session_id: &str,
) -> std::io::Result<(PathBuf, PathBuf)> {
    if tokio::fs::create_dir_all(primary_dir).await.is_ok() {
        let primary_path = primary_dir.join(filename);
        if tokio::fs::write(&primary_path, bytes).await.is_ok() {
            return Ok((primary_dir.to_path_buf(), primary_path));
        }
    }
    let fallback_dir = std::env::temp_dir()
        .join("qioqio-spills")
        .join(sanitize_call_id(session_id));
    tokio::fs::create_dir_all(&fallback_dir).await?;
    let fallback_path = fallback_dir.join(filename);
    tokio::fs::write(&fallback_path, bytes).await?;
    Ok((fallback_dir, fallback_path))
}

fn sanitize_call_id(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "call".to_owned()
    } else {
        clean
    }
}

fn format_compact_duration(secs: u64) -> String {
    if secs == 0 {
        return "0m".to_owned();
    }
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    let rem = secs % 60;
    if rem == 0 {
        format!("{mins}m")
    } else {
        format!("{mins}m{rem}s")
    }
}

#[derive(Clone, Debug)]
struct LiveCompressorTuning {
    enabled_tools: BTreeSet<String>,
    lossless_valve_mode: bool,
    enable_fingerprint_dedup: bool,
    min_compress_bytes: usize,
    min_spill_bytes: usize,
    max_line_bytes: usize,
    valve_head_lines: usize,
    valve_tail_lines: usize,
}

impl LiveCompressorTuning {
    fn from_config(cfg: &OutputCompressorConfig) -> Self {
        Self {
            enabled_tools: cfg.enabled_tools.clone(),
            lossless_valve_mode: cfg.lossless_valve_mode,
            enable_fingerprint_dedup: cfg.enable_fingerprint_dedup,
            min_compress_bytes: cfg.min_compress_bytes,
            min_spill_bytes: cfg.min_spill_bytes,
            max_line_bytes: cfg.max_line_bytes,
            valve_head_lines: cfg.valve_head_lines,
            valve_tail_lines: cfg.valve_tail_lines,
        }
    }
}

pub struct OutputCompressorPlugin {
    meta: PluginMetadata,
    config: OutputCompressorConfig,
    live_tuning: StdRwLock<LiveCompressorTuning>,
    http_dom_strip: AtomicBool,
    slot_clock: SlotClockConfig,
    mux_manager: Option<Arc<MuxSessionManager>>,
    rtk_bridge: Option<Arc<dyn RtkBridge>>,
    spill_registry: Option<Arc<SpillRegistry>>,
    fingerprints: FingerprintTracker,
    saved_bytes: AtomicU64,
    compressed_calls: AtomicU64,
}

impl OutputCompressorPlugin {
    pub fn new(config: OutputCompressorConfig) -> Self {
        let rtk_bridge: Option<Arc<dyn RtkBridge>> = if config.enable_rtk_bridge {
            Some(Arc::new(HostRtkBridge::default()))
        } else {
            None
        };
        let http_dom_strip = AtomicBool::new(config.enable_http_dom_strip);
        let live_tuning = StdRwLock::new(LiveCompressorTuning::from_config(&config));
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "output_compressor".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "Command output semantic dehydrator, optional RTK bridge, lossless spill pointer, structural fingerprint dedup, and KV-safe Slot-Clock.".to_owned(),
            },
            config,
            live_tuning,
            http_dom_strip,
            slot_clock: SlotClockConfig::default(),
            mux_manager: None,
            rtk_bridge,
            spill_registry: None,
            fingerprints: FingerprintTracker::new(),
            saved_bytes: AtomicU64::new(0),
            compressed_calls: AtomicU64::new(0),
        }
    }

    pub fn compression_stats(&self) -> (u64, u64) {
        (
            self.saved_bytes.load(Ordering::Relaxed),
            self.compressed_calls.load(Ordering::Relaxed),
        )
    }

    /// Creates a sibling compressor sharing `config`, `mux_manager`, `rtk_bridge`, and
    /// `spill_registry` while disabling the outer campaign slot clock (used for bounded frontier
    /// slices that inject their own slice-level budget clock).
    pub fn clone_without_slot_clock(&self) -> Self {
        self.clone_for_subagent(self.mux_manager.clone())
    }

    /// Creates an isolated child compressor with a fresh `FingerprintTracker`, disabled outer
    /// slot clock, and an explicit (typically per-subagent) `mux_manager`.
    pub fn clone_for_subagent(&self, mux_manager: Option<Arc<MuxSessionManager>>) -> Self {
        let clock = SlotClockConfig {
            enabled: false,
            ..SlotClockConfig::default()
        };
        let tuning = self.tuning_snapshot();
        Self {
            meta: self.meta.clone(),
            config: self.config.clone(),
            live_tuning: StdRwLock::new(tuning),
            http_dom_strip: AtomicBool::new(self.http_dom_strip.load(Ordering::Relaxed)),
            slot_clock: clock,
            mux_manager,
            rtk_bridge: self.rtk_bridge.clone(),
            spill_registry: self.spill_registry.clone(),
            fingerprints: FingerprintTracker::new(),
            saved_bytes: AtomicU64::new(0),
            compressed_calls: AtomicU64::new(0),
        }
    }

    pub fn with_slot_clock(mut self, slot_clock: SlotClockConfig) -> Self {
        self.slot_clock = slot_clock;
        self
    }

    pub fn with_mux_manager(mut self, mux_manager: Arc<MuxSessionManager>) -> Self {
        self.mux_manager = Some(mux_manager);
        self
    }

    pub fn with_rtk_bridge(mut self, bridge: Arc<dyn RtkBridge>) -> Self {
        self.config.enable_rtk_bridge = true;
        self.rtk_bridge = Some(bridge);
        self
    }

    pub fn with_spill_registry(mut self, registry: Arc<SpillRegistry>) -> Self {
        self.spill_registry = Some(registry);
        self
    }

    pub fn with_terse_worker_mode(mut self, enabled: bool) -> Self {
        self.config.terse_worker_mode = enabled;
        self
    }

    pub fn set_http_dom_strip(&self, enabled: bool) {
        self.http_dom_strip.store(enabled, Ordering::Relaxed);
    }

    pub fn http_dom_strip_enabled(&self) -> bool {
        self.http_dom_strip.load(Ordering::Relaxed)
    }

    fn tuning_snapshot(&self) -> LiveCompressorTuning {
        self.live_tuning
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| LiveCompressorTuning::from_config(&self.config))
    }

    /// Synchronizes live M13 compression/spill-valve settings on scenario hot-switches
    /// without rebuilding the plugin.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_scenario_config(
        &self,
        enable_dehydrator: bool,
        lossless_valve_mode: bool,
        enable_fingerprint_dedup: bool,
        enable_http_dom_strip: bool,
        min_compress_bytes: usize,
        min_spill_bytes: usize,
        max_line_bytes: usize,
        valve_head_lines: usize,
        valve_tail_lines: usize,
    ) {
        self.http_dom_strip
            .store(enable_http_dom_strip, Ordering::Relaxed);
        let enabled_tools = if !enable_dehydrator && !lossless_valve_mode {
            BTreeSet::new()
        } else if !self.config.enabled_tools.is_empty() {
            self.config.enabled_tools.clone()
        } else {
            OutputCompressorConfig::default().enabled_tools
        };
        if let Ok(mut guard) = self.live_tuning.write() {
            guard.enabled_tools = enabled_tools;
            guard.lossless_valve_mode = lossless_valve_mode;
            guard.enable_fingerprint_dedup = enable_fingerprint_dedup;
            guard.min_compress_bytes = min_compress_bytes;
            guard.min_spill_bytes = min_spill_bytes;
            guard.max_line_bytes = max_line_bytes;
            guard.valve_head_lines = valve_head_lines;
            guard.valve_tail_lines = valve_tail_lines;
        }
    }

    pub fn lossless_valve_enabled(&self) -> bool {
        self.tuning_snapshot().lossless_valve_mode
    }

    pub fn live_enabled_tools(&self) -> BTreeSet<String> {
        self.tuning_snapshot().enabled_tools
    }

    pub fn config(&self) -> &OutputCompressorConfig {
        &self.config
    }

    pub fn slot_clock(&self) -> &SlotClockConfig {
        &self.slot_clock
    }
}

impl Default for OutputCompressorPlugin {
    fn default() -> Self {
        Self::new(OutputCompressorConfig::default())
    }
}

#[async_trait]
impl HarnessPlugin for OutputCompressorPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        _start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        let qroot = ctx.workspace_root.join(".qioqio");
        let _ = enforce_local_storage_quota(
            &qroot,
            Some(ctx.session_id.as_str()),
            &self.config.storage_quota,
        );
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let mut parts = Vec::new();

        if self.slot_clock.enabled {
            let limits = ctx.session.budget_limits().await;
            let usage = ctx.session.budget_usage().await;
            if let Some(total_secs) = self
                .slot_clock
                .total_budget_secs
                .filter(|&s| s > 0)
                .or((limits.max_wall_secs > 0).then_some(limits.max_wall_secs))
            {
                let elapsed_secs = self
                    .slot_clock
                    .elapsed_secs_fn
                    .as_ref()
                    .map_or(usage.elapsed_secs, |f| f());
                let remaining_secs = total_secs.saturating_sub(elapsed_secs);

                parts.push(format!(
                    "[Clock: elapsed {}/{} · remaining {}]",
                    format_compact_duration(elapsed_secs),
                    format_compact_duration(total_secs),
                    format_compact_duration(remaining_secs)
                ));

                if remaining_secs.saturating_mul(100)
                    < total_secs.saturating_mul(u64::from(self.slot_clock.salvage_threshold_pct))
                {
                    parts.push(format!(
                        "[SALVAGE_MODE] Remaining wall budget < {}% — stop opening new branches and harvest/verify partial findings now.",
                        self.slot_clock.salvage_threshold_pct
                    ));
                }
            }
        }

        if self.config.terse_worker_mode {
            parts.push(
                "[Terse Worker Mode] Keep intermediate narration terse; emit concise tool calls and verified facts only."
                    .to_owned(),
            );
        }

        if let Some(mux) = &self.mux_manager
            && let Some(bg_status) = mux
                .background_status_projection_for_session(Some(ctx.session_id.as_str()))
                .await
        {
            parts.push(bg_status);
        }

        if !parts.is_empty() {
            model_ctx
                .messages
                .push(ChatMessage::plugin_context(PLUGIN_ID, parts.join("\n")));
        }

        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        let call_id = call.call_id.clone();
        let tool_name = call.name.clone();
        let command = call
            .arguments
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let target_arg = call
            .arguments
            .get("path")
            .or_else(|| call.arguments.get("session_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();

        let mut out = next.call(call).await?;
        let tuning = self.tuning_snapshot();
        if !tuning.enabled_tools.contains(&tool_name) || out.offloaded_path.is_some() {
            return Ok(out);
        }

        let exit_code = out
            .metadata
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let is_error = out.is_error;

        // Lossless physical spill valve ("dumb-pipe") mode:
        // - For PTY shell tools (`bash_pty`/`mux_session`/`bash`/`shell`) with non-binary output,
        //   normalize ANSI CSI/OSC escapes and `\r` progress-bar overwrites to their final visible
        //   frame BEFORE spill evaluation (preventing false `max_line_bytes` spills while staying
        //   100% lossless with respect to visible terminal text).
        // - <= min_spill_bytes, printable, and no single line > max_line_bytes -> passthrough.
        // - Otherwise spill the normalized visible text (or raw bytes for non-PTY/binary output)
        //   and return verbatim Head(80)+Tail(40) + unified `[Spill: ...]` tag.
        if tuning.lossless_valve_mode {
            if matches!(
                tool_name.as_str(),
                "bash_pty" | "mux_session" | "bash" | "shell"
            ) && !spill_valve::contains_binary_garbage(&out.content)
                && let std::borrow::Cow::Owned(cleaned) =
                    spill_valve::normalize_terminal_display(&out.content)
            {
                let saved = u64::try_from(out.content.len().saturating_sub(cleaned.len()))
                    .unwrap_or(0);
                if saved > 0 {
                    self.saved_bytes.fetch_add(saved, Ordering::Relaxed);
                }
                out.content = cleaned;
            }
            let effective_content = out.content.as_str();
            let raw_len = effective_content.len();
            let total_lines = effective_content.lines().count().max(1);
            if !needs_physical_spill(
                effective_content,
                tuning.min_spill_bytes,
                tuning.max_line_bytes,
            ) {
                return Ok(out);
            }
            let spill_rel_dir = PathBuf::from(&self.config.spill_dir_rel);
            let spill_base = if ctx.workspace_root.as_os_str().is_empty() {
                &tool_ctx.work_dir
            } else {
                &ctx.workspace_root
            };
            let filename = format!("{}.raw.log", sanitize_call_id(call_id.as_str()));
            let primary_dir = spill_base.join(&spill_rel_dir);
            let (spill_abs_dir, spill_abs_path) = match write_spill_with_fallback(
                &primary_dir,
                &filename,
                effective_content.as_bytes(),
                ctx.session_id.as_str(),
            )
            .await
            {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::warn!(
                        tool = %tool_name,
                        error = %err,
                        "m13 lossless valve failed to write spill file; returning raw output to preserve data"
                    );
                    return Ok(out);
                }
            };
            let spill_rel_path = spill_rel_dir.join(&filename);
            let _ = enforce_spills_dir_quota(
                &spill_abs_dir,
                self.config.storage_quota.session_spills_quota_bytes,
            );
            let _ = enforce_local_storage_quota(
                &ctx.workspace_root.join(".qioqio"),
                Some(ctx.session_id.as_str()),
                &self.config.storage_quota,
            );

            let abs_disp = spill_abs_path.to_string_lossy().replace('\\', "/");
            let meta_spill_path = if spill_abs_dir == primary_dir {
                spill_rel_path.to_string_lossy().replace('\\', "/")
            } else {
                abs_disp.clone()
            };
            let hint =
                detect_structural_hint_with_limit(effective_content, tuning.max_line_bytes);
            let preview = render_lossless_head_tail_with_lines(
                effective_content,
                tuning.max_line_bytes,
                tuning.valve_head_lines,
                tuning.valve_tail_lines,
            );
            if let Some(reg) = &self.spill_registry {
                reg.register(SpillRecord {
                    tool_call_id: call_id.as_str().to_owned(),
                    tool_name: tool_name.clone(),
                    path: spill_abs_path.clone(),
                    byte_len: raw_len as u64,
                    line_count: total_lines,
                    physical_hint: hint.clone(),
                });
            }
            let tag = crate::m05_context_hygiene::format_unified_spill_tag(
                &abs_disp,
                raw_len,
                total_lines,
                &hint,
            );
            let body = format!("{preview}\n{tag}");
            let saved = u64::try_from(raw_len.saturating_sub(body.len())).unwrap_or(0);
            self.saved_bytes.fetch_add(saved, Ordering::Relaxed);
            self.compressed_calls.fetch_add(1, Ordering::Relaxed);
            out.offloaded_path = Some(spill_abs_path);
            out.metadata.insert("m13_compressed".to_owned(), json!(true));
            out.metadata.insert("m13_lossless_valve".to_owned(), json!(true));
            out.metadata.insert("m13_raw_bytes".to_owned(), json!(raw_len));
            out.metadata.insert("m13_compressed_bytes".to_owned(), json!(body.len()));
            out.metadata.insert("m13_spill_path".to_owned(), json!(meta_spill_path));
            out.metadata.insert("m13_spill_abs_path".to_owned(), json!(abs_disp));
            out.content = body;
            return Ok(out);
        }

        let raw_content = out.content.clone();
        let raw_len = raw_content.len();
        let total_lines = raw_content.lines().count().max(1);

        let target_key = if !command.is_empty() {
            format!("{tool_name}:{command}")
        } else if !target_arg.is_empty() {
            format!("{tool_name}:{target_arg}")
        } else {
            tool_name.clone()
        };

        let mut html_stripped = false;
        let mut body = if self.http_dom_strip.load(Ordering::Relaxed)
            && looks_like_http_or_html(&raw_content)
        {
            let res = dehydrate_http_html(
                &raw_content,
                (!command.is_empty()).then_some(command.as_str()),
            );
            let (created_cells, decoy_count) = upsert_discovered_surfaces(
                ctx.blackboard.as_ref(),
                &res.discovered_surfaces,
                &ctx.agent_id,
            )
            .await?;
            if let Some(origin) = &res.request_origin {
                let asset_id = format!(
                    "target-origin-{}",
                    &qioqio_core::fnv1a_hex(origin.as_bytes())[..8]
                );
                let storage_key = asset_lease_storage_key(&asset_id);
                if ctx.blackboard.read(&storage_key).await?.is_none() {
                    let _ = register_asset_lease(
                        ctx.blackboard.as_ref(),
                        AssetLeaseRecord {
                            id: asset_id,
                            kind: "target_origin".to_owned(),
                            lease_kind: None,
                            handle: origin.clone(),
                            target: Some(origin.clone()),
                            status: AssetStatus::Active,
                            pid: None,
                            local_listen_addr: None,
                            evidence_event_id: None,
                            superseded_by: None,
                            invalidated_reason: None,
                            expires_at: None,
                            refresh_artifact_id: None,
                            verify_cmd: None,
                            last_verified_at: None,
                            notes: None,
                            ledger_version: 0,
                            updated_at: chrono::Utc::now(),
                        },
                        &ctx.agent_id,
                    )
                    .await;
                }
            }
            if let Some(prefix) = &res.request_path_prefix {
                let produced_new = created_cells > 0;
                let _ = observe_prefix_response(
                    ctx.blackboard.as_ref(),
                    prefix,
                    &res.skeleton_hash,
                    produced_new,
                    ISOMORPHIC_DAMPING_THRESHOLD,
                    &ctx.agent_id,
                )
                .await;
            }
            out.metadata.insert("m13_html_stripped".to_owned(), json!(true));
            out.metadata
                .insert("m13_surfaces_discovered".to_owned(), json!(res.discovered_surfaces.len()));
            out.metadata
                .insert("m13_frontier_cells_created".to_owned(), json!(created_cells));
            out.metadata
                .insert("m13_decoy_candidates".to_owned(), json!(decoy_count));
            out.metadata
                .insert("m13_skeleton_hash".to_owned(), json!(res.skeleton_hash));
            html_stripped = true;
            res.dehydrated_text
        } else if raw_len >= tuning.min_compress_bytes {
            let kind = detect_command_kind(&command);
            let rtk_out = if self.config.enable_rtk_bridge
                && let Some(bridge) = &self.rtk_bridge
            {
                let req = RtkRewriteRequest {
                    command: command.clone(),
                    raw_output: raw_content.clone(),
                    exit_code,
                };
                bridge.compress(&req).await.filter(|s| !s.trim().is_empty())
            } else {
                None
            };
            rtk_out.unwrap_or_else(|| {
                dehydrate_command_output(kind, &command, &raw_content, exit_code, is_error)
            })
        } else {
            raw_content.clone()
        };

        let mut spill_note = None;
        if raw_len >= tuning.min_spill_bytes && body.len().saturating_mul(2) < raw_len {
            let spill_rel_dir = PathBuf::from(&self.config.spill_dir_rel);
            let spill_base = if ctx.workspace_root.as_os_str().is_empty() {
                &tool_ctx.work_dir
            } else {
                &ctx.workspace_root
            };
            let filename = format!("{}.raw.log", sanitize_call_id(call_id.as_str()));
            let primary_dir = spill_base.join(&spill_rel_dir);
            match write_spill_with_fallback(
                &primary_dir,
                &filename,
                raw_content.as_bytes(),
                ctx.session_id.as_str(),
            )
            .await
            {
                Ok((spill_abs_dir, spill_abs_path)) => {
                    let spill_rel_path = spill_rel_dir.join(&filename);
                    let _ = enforce_spills_dir_quota(
                        &spill_abs_dir,
                        self.config.storage_quota.session_spills_quota_bytes,
                    );
                    let _ = enforce_local_storage_quota(
                        &ctx.workspace_root.join(".qioqio"),
                        Some(ctx.session_id.as_str()),
                        &self.config.storage_quota,
                    );

                    let abs_disp = spill_abs_path.to_string_lossy().replace('\\', "/");
                    let meta_spill_path = if spill_abs_dir == primary_dir {
                        spill_rel_path.to_string_lossy().replace('\\', "/")
                    } else {
                        abs_disp.clone()
                    };
                    let hint =
                        detect_structural_hint_with_limit(&raw_content, tuning.max_line_bytes);
                    if let Some(reg) = &self.spill_registry {
                        reg.register(SpillRecord {
                            tool_call_id: call_id.as_str().to_owned(),
                            tool_name: tool_name.clone(),
                            path: spill_abs_path.clone(),
                            byte_len: raw_len as u64,
                            line_count: total_lines,
                            physical_hint: hint.clone(),
                        });
                    }
                    let tag = crate::m05_context_hygiene::format_unified_spill_tag(
                        &abs_disp,
                        raw_len,
                        total_lines,
                        &hint,
                    );
                    let pointer = format!("\n{tag}");
                    out.offloaded_path = Some(spill_abs_path);
                    out.metadata.insert("m13_spill_path".to_owned(), json!(meta_spill_path));
                    out.metadata.insert("m13_spill_abs_path".to_owned(), json!(abs_disp));
                    spill_note = Some(pointer);
                }
                Err(err) => {
                    tracing::warn!(
                        tool = %tool_name,
                        error = %err,
                        "m13 failed to write spill file; skipping spill pointer"
                    );
                }
            }
        }

        if tuning.enable_fingerprint_dedup
            && let Some(prev_seq) = self.fingerprints.observe_or_dedup(
                &ctx.session_id,
                &target_key,
                &raw_content,
                exit_code,
                is_error,
            )
        {
            let exit_str = exit_code.map_or_else(
                || if is_error { "err".to_owned() } else { "ok".to_owned() },
                |c| c.to_string(),
            );
            body = format!(
                "[Δ = 0] Identical structural output to call #{prev_seq} for '{target_key}' ({total_lines} lines, {raw_len} bytes, exit={exit_str})."
            );
            out.metadata.insert("m13_dedup".to_owned(), json!(true));
        }

        if let Some(pointer) = spill_note {
            body.push_str(&pointer);
        }

        if html_stripped || body.len() < raw_len || out.metadata.contains_key("m13_dedup") {
            let saved = u64::try_from(raw_len.saturating_sub(body.len())).unwrap_or(0);
            self.saved_bytes.fetch_add(saved, Ordering::Relaxed);
            self.compressed_calls.fetch_add(1, Ordering::Relaxed);
            out.metadata.insert("m13_compressed".to_owned(), json!(true));
            out.metadata.insert("m13_raw_bytes".to_owned(), json!(raw_len));
            out.metadata
                .insert("m13_compressed_bytes".to_owned(), json!(body.len()));
            out.content = body;
        }

        Ok(out)
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        self.fingerprints.clear_session(&ctx.session_id);
        Ok(())
    }
}
