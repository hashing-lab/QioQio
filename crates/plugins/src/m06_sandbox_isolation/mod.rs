mod config;
mod denylist;
mod hitl;
mod plugin;

#[cfg(test)]
mod tests;

pub use config::{
    PLUGIN_ID, SandboxFallbackPolicy, SandboxIsolationConfig, SandboxRuntimeState, SandboxStatus,
    home_dir,
};
pub use plugin::SandboxIsolationPlugin;

// Re-exported for the CLI wiring and hot-switch UX.
pub use qioqio_sandbox::SandboxMode;
