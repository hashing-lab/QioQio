use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::storage_quota::StorageQuotaConfig;

pub const PLUGIN_ID: &str = "m13_output_compressor";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    Git,
    Cargo,
    PytestJest,
    Forge,
    Heimdall,
    LsTree,
    Docker,
    Generic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtkRewriteRequest {
    pub command: String,
    pub raw_output: String,
    pub exit_code: Option<i32>,
}

#[async_trait]
pub trait RtkBridge: Send + Sync {
    async fn compress(&self, req: &RtkRewriteRequest) -> Option<String>;
}

#[derive(Clone)]
pub struct SlotClockConfig {
    pub enabled: bool,
    pub total_budget_secs: Option<u64>,
    pub salvage_threshold_pct: u8,
    pub elapsed_secs_fn: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
}

impl fmt::Debug for SlotClockConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotClockConfig")
            .field("enabled", &self.enabled)
            .field("total_budget_secs", &self.total_budget_secs)
            .field("salvage_threshold_pct", &self.salvage_threshold_pct)
            .field("has_elapsed_override", &self.elapsed_secs_fn.is_some())
            .finish()
    }
}

impl Default for SlotClockConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            total_budget_secs: None,
            salvage_threshold_pct: 20,
            elapsed_secs_fn: None,
        }
    }
}

impl SlotClockConfig {
    pub fn with_total_budget_secs(mut self, secs: u64) -> Self {
        self.total_budget_secs = Some(secs);
        self
    }

    pub fn with_salvage_threshold_pct(mut self, pct: u8) -> Self {
        self.salvage_threshold_pct = pct.min(100);
        self
    }

    pub fn with_elapsed_fn(mut self, f: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        self.elapsed_secs_fn = Some(f);
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutputCompressorConfig {
    pub enabled_tools: BTreeSet<String>,
    pub min_compress_bytes: usize,
    pub min_spill_bytes: usize,
    #[serde(default = "default_max_line_bytes")]
    pub max_line_bytes: usize,
    #[serde(default = "default_valve_head_lines")]
    pub valve_head_lines: usize,
    #[serde(default = "default_valve_tail_lines")]
    pub valve_tail_lines: usize,
    #[serde(default)]
    pub lossless_valve_mode: bool,
    pub spill_dir_rel: String,
    pub enable_rtk_bridge: bool,
    pub enable_fingerprint_dedup: bool,
    pub terse_worker_mode: bool,
    #[serde(default)]
    pub enable_http_dom_strip: bool,
    #[serde(default)]
    pub storage_quota: StorageQuotaConfig,
}

fn default_max_line_bytes() -> usize {
    4_000
}

fn default_valve_head_lines() -> usize {
    super::spill_valve::VALVE_HEAD_LINES
}

fn default_valve_tail_lines() -> usize {
    super::spill_valve::VALVE_TAIL_LINES
}

impl Default for OutputCompressorConfig {
    fn default() -> Self {
        Self {
            enabled_tools: ["bash_pty", "mux_session"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            min_compress_bytes: 128,
            min_spill_bytes: 4096,
            max_line_bytes: default_max_line_bytes(),
            valve_head_lines: default_valve_head_lines(),
            valve_tail_lines: default_valve_tail_lines(),
            lossless_valve_mode: false,
            spill_dir_rel: ".qioqio/spills".to_owned(),
            enable_rtk_bridge: false,
            enable_fingerprint_dedup: true,
            terse_worker_mode: false,
            enable_http_dom_strip: false,
            storage_quota: StorageQuotaConfig::default(),
        }
    }
}

impl OutputCompressorConfig {
    /// Lossless physical spill valve ("dumb-pipe") preset:
    /// - Printable non-minified output `<= 16KB` with no line `> 4,000B` passes through byte-identical.
    /// - Oversized/minified/binary output spills raw bytes losslessly with Head(80)/Tail(40) + `[Spill: ...]`.
    /// - Never silently mutates HTML/JS or blind-scrapes arbitrary stdout into `FrontierMatrix`.
    pub fn lossless_valve() -> Self {
        Self {
            min_spill_bytes: 16_384,
            max_line_bytes: 4_000,
            lossless_valve_mode: true,
            enable_http_dom_strip: false,
            enable_rtk_bridge: false,
            enable_fingerprint_dedup: false,
            ..Self::default()
        }
    }

    pub fn with_lossless_valve_mode(mut self, enabled: bool) -> Self {
        self.lossless_valve_mode = enabled;
        self
    }

    pub fn with_max_line_bytes(mut self, bytes: usize) -> Self {
        self.max_line_bytes = bytes;
        self
    }
    pub fn with_terse_worker_mode(mut self, enabled: bool) -> Self {
        self.terse_worker_mode = enabled;
        self
    }

    pub fn with_http_dom_strip(mut self, enabled: bool) -> Self {
        self.enable_http_dom_strip = enabled;
        self
    }

    pub fn with_rtk_bridge_enabled(mut self, enabled: bool) -> Self {
        self.enable_rtk_bridge = enabled;
        self
    }

    pub fn with_min_spill_bytes(mut self, bytes: usize) -> Self {
        self.min_spill_bytes = bytes;
        self
    }

    pub fn with_min_compress_bytes(mut self, bytes: usize) -> Self {
        self.min_compress_bytes = bytes;
        self
    }

    pub fn with_storage_quota(mut self, quota: StorageQuotaConfig) -> Self {
        self.storage_quota = quota;
        self
    }
}
