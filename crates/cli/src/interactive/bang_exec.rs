use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use qioqio_core::{ExecRequest, SandboxHandle, SandboxKind, SandboxProvider, SessionId};
use qioqio_profiles::ProfileConfig;
use qioqio_sandbox::LocalProcessProvider;

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::history::{PersistentSandboxPlugin, ProxyObserverTx};
use crate::policy::SecretRedactor;
use crate::wiring::{SandboxProxySource, build_external_sandbox_spec, build_local_sandbox_config};

/// Parsed shell escape command (`!<cmd>` or `!!<cmd>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BangCommand {
    /// `!<cmd>` — run in sandbox, show locally, inject output into next turn's context.
    InjectContext(String),
    /// `!!<cmd>` — run in sandbox, show locally only (0 events.jsonl, 0 context, 0 tokens).
    LocalOnly(String),
}

/// Parses a `!<cmd>` or `!!<cmd>` composer line.
pub fn parse_bang_command(raw: &str) -> Option<std::result::Result<BangCommand, ()>> {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix("!!") {
        let cmd = rest.trim();
        if cmd.is_empty() {
            Some(Err(()))
        } else {
            Some(Ok(BangCommand::LocalOnly(cmd.to_owned())))
        }
    } else if let Some(rest) = trimmed.strip_prefix('!') {
        let cmd = rest.trim();
        if cmd.is_empty() {
            Some(Err(()))
        } else {
            Some(Ok(BangCommand::InjectContext(cmd.to_owned())))
        }
    } else {
        None
    }
}

/// Result of running a bang command inside the restricted sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BangExecResult {
    pub display_text: String,
    pub context_entry: String,
}

/// Executes `cmd` inside the active `SandboxProvider` (never bypassing `os_sandbox.rs` `$HOME` block)
/// and redacts outputs via `SecretRedactor`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_bang_in_sandbox(
    cmd: &str,
    inject_context: bool,
    locale: Locale,
    profile: &ProfileConfig,
    workdir: &Path,
    session_id: &SessionId,
    persistent_sandbox: &PersistentSandboxPlugin,
    bound_provider: Option<&Arc<dyn SandboxProvider>>,
    proxy_observer: Option<(&SandboxProxySource, &ProxyObserverTx)>,
    env: &BTreeMap<String, String>,
    redactor: &SecretRedactor,
) -> Result<BangExecResult> {
    let existing_handle: Option<SandboxHandle> = persistent_sandbox.current_handle(session_id).await;
    let mut temp_local: Option<Arc<LocalProcessProvider>> = None;
    let provider: Arc<dyn SandboxProvider> = match bound_provider {
        Some(p) => Arc::clone(p),
        None => {
            let local = Arc::new(LocalProcessProvider::new().with_sandbox_config(build_local_sandbox_config(profile)));
            temp_local = Some(Arc::clone(&local));
            local
        }
    };

    let (handle, should_teardown) = if let Some(h) = existing_handle {
        (h, false)
    } else {
        let mut spec = build_external_sandbox_spec(profile, workdir);
        if spec.kind == SandboxKind::GitWorktree && bound_provider.is_none() {
            spec.kind = SandboxKind::Local;
        }
        spec.env = env.clone();
        let h = provider.provision(&spec).await?;
        if let Some((src, tx)) = proxy_observer {
            let proxy_opt = src
                .proxy_for_handle(&h.id)
                .or_else(|| temp_local.as_ref().and_then(|lp| lp.proxy_for_handle(&h.id)));
            if let Some(proxy) = proxy_opt {
                let _ = tx.send((Arc::clone(&proxy), proxy.subscribe_blocked()));
            }
        }
        (h, true)
    };

    let mut req = ExecRequest::new("sh", vec!["-c".to_owned(), cmd.to_owned()]);
    req.cwd = Some(handle.work_dir.clone());
    req.timeout_ms = Some(30_000);
    req.max_output_bytes = Some(65_536);

    let exec_res = provider.exec(&handle, req).await;
    if should_teardown {
        let _ = provider.teardown(&handle).await;
    }
    let output = exec_res?;

    let stdout_clean = redactor.redact_str(&output.stdout);
    let stderr_clean = redactor.redact_str(&output.stderr);
    let mut combined = String::new();
    if !stdout_clean.trim().is_empty() {
        combined.push_str(stdout_clean.trim_end());
    }
    if !stderr_clean.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str("[stderr] ");
        combined.push_str(stderr_clean.trim_end());
    }
    if combined.is_empty() {
        combined.push_str("(no output)");
    }

    let note = if inject_context {
        tr(locale, TextKey::BangContextInjected)
    } else {
        tr(locale, TextKey::BangLocalOnlyNote)
    };
    let display_text = format!(
        "$ {cmd} [exit={}] {note}\n{combined}",
        output.exit_code
    );
    let context_entry = format!(
        "[Shell Output ($ {cmd}, exit {})]\n{combined}",
        output.exit_code
    );

    Ok(BangExecResult {
        display_text,
        context_entry,
    })
}
