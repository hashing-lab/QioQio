use super::*;

/// Formats the interactive `/help` command reference in English.
pub fn format_help_text() -> String {
    format_help_text_for(Locale::EnUs)
}

/// Formats the interactive `/help` command reference in `locale`, preserving 100% English `/` literals.
pub fn format_help_text_for(locale: Locale) -> String {
    let mut out = format!("{}\n", tr(locale, TextKey::HelpHeader));
    for spec in SLASH_COMMANDS {
        let desc = tr(locale, spec.desc_key);
        let _ = writeln!(out, "  {:<28} {}", spec.usage, desc);
    }
    out.trim_end().to_owned()
}

/// Formats `/stats` over the active branch lineage using `wiring::compute_replay_stats` and
/// `wiring::format_replay_stats_text`.
pub async fn format_stats_text(event_log: &dyn EventLog) -> Result<String> {
    let head = event_log.head().await?;
    let head_str = head.as_ref().map(|h| h.as_str().to_owned());
    let events = match &head {
        Some(hid) => event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    let stats = compute_replay_stats(&events);
    let payload = json!({
        "head": head_str,
        "count": events.len(),
        "stats": stats,
    });
    Ok(format_replay_stats_text(&payload))
}

/// Formats `/bb` listing blackboard entries and active intent locks.
pub async fn format_bb_list_text(store: &dyn BlackboardStore) -> Result<String> {
    let entries = store
        .list(BlackboardQuery {
            layer: None,
            kind: None,
            prefix: None,
            top_k: 64,
        })
        .await?;
    let intents = store.list_intents().await?;

    let mut out = String::new();
    let _ = writeln!(out, "Blackboard entries ({}):", entries.len());
    if entries.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for entry in &entries {
            let val_preview = serde_json::to_string(&entry.value)
                .unwrap_or_else(|_| entry.value.to_string());
            let truncated: String = val_preview.chars().take(80).collect();
            let suffix = if val_preview.chars().count() > 80 {
                "..."
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "  - {} [layer={:?}, kind={:?}, v={}, author={}] = {}{}",
                entry.key, entry.layer, entry.kind, entry.version, entry.author, truncated, suffix
            );
        }
    }

    let _ = writeln!(out, "Active intent locks ({}):", intents.len());
    if intents.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for claim in &intents {
            let note = claim
                .note
                .as_deref()
                .map(|n| format!(", note=\"{n}\""))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  - {} [owner={}, lease={}s, acquired={}{}]",
                claim.key,
                claim.owner,
                claim.lease_secs,
                claim.acquired_at.to_rfc3339(),
                note
            );
        }
    }

    Ok(out.trim_end().to_owned())
}

/// Formats `/bb read <key>` including entry metadata, JSON value, and any active intent lock.
pub async fn format_bb_read_text(store: &dyn BlackboardStore, key: &str) -> Result<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        bail!("blackboard key must not be empty");
    }

    let entry_opt = store.read(trimmed).await?;
    let intents = store.list_intents().await?;
    let lock = intents.into_iter().find(|c| c.key == trimmed);

    if entry_opt.is_none() && lock.is_none() {
        return Ok(format!("Blackboard key '{trimmed}' not found."));
    }

    let mut out = format!("Blackboard key '{trimmed}':\n");
    if let Some(entry) = entry_opt {
        let pretty = serde_json::to_string_pretty(&entry.value)
            .unwrap_or_else(|_| entry.value.to_string());
        let _ = writeln!(
            out,
            "  layer={:?}, kind={:?}, version={}, author={}, updated={}",
            entry.layer,
            entry.kind,
            entry.version,
            entry.author,
            entry.updated_at.to_rfc3339()
        );
        let _ = writeln!(out, "  value:\n{pretty}");
    } else {
        let _ = writeln!(out, "  entry: (none)");
    }

    if let Some(claim) = lock {
        let note = claim
            .note
            .as_deref()
            .map(|n| format!(", note=\"{n}\""))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  intent_lock: owner={}, lease={}s, acquired={}{}",
            claim.owner,
            claim.lease_secs,
            claim.acquired_at.to_rfc3339(),
            note
        );
    }

    Ok(out.trim_end().to_owned())
}

/// Executes non-mutating slash commands directly against `event_log` and `blackboard`,
/// returning `None` for controller-handled commands.
pub(crate) async fn execute_readonly_slash(
    cmd: &SlashCommand,
    locale: Locale,
    event_log: &dyn EventLog,
    blackboard: &dyn BlackboardStore,
) -> Option<Result<SlashOutcome>> {
    match cmd {
        SlashCommand::Help => Some(Ok(SlashOutcome::Output(format_help_text_for(locale)))),
        SlashCommand::Stats => Some(format_stats_text(event_log).await.map(SlashOutcome::Output)),
        SlashCommand::Cost => Some(
            crate::interactive::cost::format_cost_text(event_log)
                .await
                .map(SlashOutcome::Output),
        ),
        SlashCommand::Tree => Some(
            async {
                let events = event_log.all_events().await?;
                let head = event_log.head().await?;
                Ok(SlashOutcome::Output(format_event_tree(&events, head.as_ref())))
            }
            .await,
        ),
        SlashCommand::BbList => Some(format_bb_list_text(blackboard).await.map(SlashOutcome::Output)),
        SlashCommand::BbRead(key) => {
            Some(format_bb_read_text(blackboard, key).await.map(SlashOutcome::Output))
        }
        SlashCommand::Setup => Some(Ok(SlashOutcome::OpenSetup)),
        SlashCommand::Clear => Some(Ok(SlashOutcome::ClearView)),
        SlashCommand::MouseToggle => Some(Ok(SlashOutcome::ToggleMouse)),
        SlashCommand::Vim(_) => Some(Ok(SlashOutcome::Output(
            "Vim composer mode is available in interactive TUI (`--ui tui`).".to_owned(),
        ))),
        SlashCommand::Theme(arg) => {
            let msg = match arg.as_deref() {
                None => format!(
                    "Active theme: {} (options: dark | light | high-contrast).",
                    crate::ui_iocraft::theme::active_theme().as_str()
                ),
                Some(raw) => match crate::ui_iocraft::theme::UiThemeKind::parse(raw) {
                    Some(kind) => {
                        crate::ui_iocraft::theme::set_active_theme(kind);
                        format!("Theme switched to '{}'.", kind.as_str())
                    }
                    None => format!("Unknown theme '{raw}'; expected dark | light | high-contrast."),
                },
            };
            Some(Ok(SlashOutcome::Output(msg)))
        }
        SlashCommand::Quit => Some(Ok(SlashOutcome::Exit)),
        SlashCommand::TreeRollback(_)
        | SlashCommand::Compact(_)
        | SlashCommand::Lang(_)
        | SlashCommand::Login(_)
        | SlashCommand::Logout(_)
        | SlashCommand::Provider
        | SlashCommand::ProviderSwitch(_)
        | SlashCommand::Model(_)
        | SlashCommand::Effort(_)
        | SlashCommand::Settings(_)
        | SlashCommand::Plugins(_)
        | SlashCommand::Sandbox(_)
        | SlashCommand::ApplySettingsDiff(_)
        | SlashCommand::Status
        | SlashCommand::Doctor
        | SlashCommand::Hud(_)
        | SlashCommand::Rewind { .. }
        | SlashCommand::New
        | SlashCommand::Resume(_)
        | SlashCommand::Copy
                | SlashCommand::Distill(_)
                | SlashCommand::ConfirmDistill(_)
                | SlashCommand::Curate(_)
                | SlashCommand::ConfirmCurate(_)
                | SlashCommand::Goal(_)
                | SlashCommand::ConfirmSkillPatch(_)
                | SlashCommand::BbWrite { .. }
        | SlashCommand::ApplySetup { .. }
        | SlashCommand::History(_)
        | SlashCommand::Seed(_)
        | SlashCommand::Plan(_)
        | SlashCommand::Approve
        | SlashCommand::Mode(_)
        | SlashCommand::Scenario(_)
        | SlashCommand::Undo
        | SlashCommand::Focus(_)
        | SlashCommand::Kill(_)
        | SlashCommand::Spawn(_)
        | SlashCommand::Team(_)
        | SlashCommand::Retest(_)
        | SlashCommand::Graph
        | SlashCommand::Context
        | SlashCommand::Diff(_)
        | SlashCommand::Review(_)
        | SlashCommand::Fork(_)
        | SlashCommand::Rename(_)
        | SlashCommand::Init { .. }
        | SlashCommand::Export(_)
        | SlashCommand::Ps
        | SlashCommand::Mcp
        | SlashCommand::Permissions(_)
        | SlashCommand::Memory(_)
        | SlashCommand::AddDir(_)
        | SlashCommand::Todos(_)
        | SlashCommand::Schedule(_)
        | SlashCommand::Skills(_)
        | SlashCommand::Hooks
        | SlashCommand::SecurityReview(_)
        | SlashCommand::Detach => None,
    }
}

/// Executes a parsed `SlashCommand` against a live `InteractiveSessionController`.
pub async fn execute_slash_command(
    cmd: SlashCommand,
    controller: &InteractiveSessionController,
) -> Result<SlashOutcome> {
    if let Some(res) = execute_readonly_slash(
        &cmd,
        controller.locale(),
        controller.event_log().as_ref(),
        controller.blackboard().as_ref(),
    )
    .await
    {
        return res;
    }
    controller.execute_slash(cmd).await
}
