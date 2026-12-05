//! QioQio v0.8 unified daemon composition root (`qioqiod`).
//!
//! Co-hosts the Harness multi-session host ([`qioqio_daemon::MultiSessionManager`]) and
//! the Gateway control/data-plane runtime ([`qioqio_gateway_daemon`]) inside a single
//! product service while keeping both subsystems independently activatable:
//!
//! - [`SubsystemMode::HarnessOnly`]: runs the Harness multi-session host without starting
//!   Gateway listeners or touching OS network configuration.
//! - [`SubsystemMode::GatewayOnly`]: runs the Gateway Control API / proxy runtime without
//!   initializing any Harness agent loop.
//! - [`SubsystemMode::Unified`]: co-hosts both subsystems in one process with coordinated
//!   graceful shutdown.

use std::sync::Arc;

use qioqio_daemon::MultiSessionManager;
use qioqio_gateway_daemon::{
    DaemonError as GatewayDaemonError, DaemonRuntime, ResolvedPorts, ServeOptions,
    start_runtime as start_gateway_runtime,
};
use thiserror::Error;
use tokio::task::JoinHandle;

/// Which subsystems [`UnifiedDaemonRuntime`] activates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubsystemMode {
    /// Co-host both Harness multi-session manager and Gateway runtime.
    #[default]
    Unified,
    /// Harness multi-session manager only (no Gateway listeners or network takeover).
    HarnessOnly,
    /// Gateway Control API and proxy runtime only (no Harness agent runtime).
    GatewayOnly,
}

impl SubsystemMode {
    #[must_use]
    pub const fn runs_harness(self) -> bool {
        matches!(self, Self::Unified | Self::HarnessOnly)
    }

    #[must_use]
    pub const fn runs_gateway(self) -> bool {
        matches!(self, Self::Unified | Self::GatewayOnly)
    }
}

/// Startup options for [`UnifiedDaemonRuntime`].
#[derive(Clone, Default)]
pub struct UnifiedDaemonOptions {
    pub mode: SubsystemMode,
    pub gateway: ServeOptions,
}

/// Errors returned by [`UnifiedDaemonRuntime`] lifecycle operations.
#[derive(Debug, Error)]
pub enum UnifiedDaemonError {
    #[error("gateway subsystem error: {0}")]
    Gateway(#[from] GatewayDaemonError),

    #[error("gateway supervisor task panicked: {0}")]
    GatewayTaskJoin(String),
}

struct RunningGateway {
    runtime: Arc<DaemonRuntime>,
    ports: ResolvedPorts,
    join: JoinHandle<qioqio_gateway_daemon::Result<i32>>,
}

/// Running handle for the unified `qioqiod` service.
pub struct UnifiedDaemonRuntime {
    mode: SubsystemMode,
    harness: Option<Arc<MultiSessionManager>>,
    gateway: Option<RunningGateway>,
}

impl UnifiedDaemonRuntime {
    /// Starts the requested QioQio subsystems and returns once bound.
    pub async fn start(options: UnifiedDaemonOptions) -> Result<Self, UnifiedDaemonError> {
        let harness = options
            .mode
            .runs_harness()
            .then(|| Arc::new(MultiSessionManager::new()));

        let gateway = if options.mode.runs_gateway() {
            qioqio_gateway::tls::ensure_crypto_provider();
            let started = start_gateway_runtime(options.gateway).await?;
            let runtime = Arc::clone(&started.runtime);
            let ports = started.ports;
            let join = tokio::spawn(async move { started.run_until_shutdown().await });
            Some(RunningGateway {
                runtime,
                ports,
                join,
            })
        } else {
            None
        };

        Ok(Self {
            mode: options.mode,
            harness,
            gateway,
        })
    }

    #[must_use]
    pub const fn mode(&self) -> SubsystemMode {
        self.mode
    }

    #[must_use]
    pub fn harness(&self) -> Option<&Arc<MultiSessionManager>> {
        self.harness.as_ref()
    }

    #[must_use]
    pub fn gateway_ports(&self) -> Option<ResolvedPorts> {
        self.gateway.as_ref().map(|g| g.ports)
    }

    #[must_use]
    pub fn gateway_runtime(&self) -> Option<&Arc<DaemonRuntime>> {
        self.gateway.as_ref().map(|g| &g.runtime)
    }

    /// Requests asynchronous graceful shutdown of active subsystems.
    pub fn request_shutdown(&self) {
        if let Some(gw) = &self.gateway {
            gw.runtime.request_shutdown();
        }
    }

    /// Gracefully shuts down all active subsystems and returns the gateway exit code (`0` if not active).
    pub async fn shutdown(mut self) -> Result<i32, UnifiedDaemonError> {
        if let Some(harness) = self.harness.take() {
            harness.shutdown_all().await;
        }
        if let Some(gw) = self.gateway.take() {
            gw.runtime.request_shutdown();
            let code = gw
                .join
                .await
                .map_err(|e| UnifiedDaemonError::GatewayTaskJoin(e.to_string()))??;
            return Ok(code);
        }
        Ok(0)
    }
}
