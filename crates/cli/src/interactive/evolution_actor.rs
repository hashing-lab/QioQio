//! Controller-side glue for the v0.7.0 evolution loop: `/distill` Patch mode with the
//! session-boundary index freeze, `/curate` execution, `/goal` updates, turn-end skill
//! telemetry, and the zero-token curator hint.

use anyhow::{Result, anyhow, bail};
use qioqio_core::{AgentId, EventEnvelope, EventPayload, ExecutorKind, HookStage};
use qioqio_plugins::m05_context_hygiene::{
    STICKY_GOAL_AUDIT_DECISION, STICKY_GOAL_MAX_CHARS, current_sticky_goal, normalize_goal_text,
    sticky_goal_line,
};
use qioqio_plugins::m05_context_hygiene::PLUGIN_ID as M05_PLUGIN_ID;

use crate::i18n::{TextKey, tr};
use crate::interactive::controller::{ActorState, ControllerEvent};
use crate::interactive::curate::{
    CurateRequest, CurateOutcome, CuratorInput, CuratorPlan, apply_curator_plan,
    build_curator_plan,
};
use crate::interactive::distill::{
    PendingDistillSkill, build_distilled_skill_md, default_skill_name,
    extract_latest_verified_recovery, maybe_polish_skill_md_with_llm, resolve_distill_target_path,
    validate_skill_name, write_distilled_skill,
};
use crate::interactive::distill_patch::{
    DistillPlan, PendingSkillPatch, UntrustedSanitizer, build_patched_skill_md, plan_distill_mode,
    unified_diff, validate_distilled_output,
};
use crate::interactive::skill_telemetry::{
    CurateGate, SkillStatsBook, TurnTelemetry, evaluate_curate_gate, now_epoch_ms,
};
use crate::interactive::slash::{SlashOutcome, parse_curate_request};
use crate::wiring::is_offline_env;

/// Write permission for a `SKILL.md` patch: atomic temp-file + rename with symlink guards.
fn write_skill_md_atomic(path: &std::path::Path, markdown: &str) -> Result<std::path::PathBuf> {
    let canon_dir = std::fs::canonicalize(path.parent().unwrap_or(path))?;
    let target = canon_dir.join("SKILL.md");
    if target.exists() && std::fs::symlink_metadata(&target)?.file_type().is_symlink() {
        bail!("refusing to overwrite symlink '{}'", target.display());
    }
    let tmp = canon_dir.join("SKILL.md.tmp");
    std::fs::write(&tmp, markdown.as_bytes())?;
    std::fs::rename(&tmp, &target)?;
    Ok(target)
}

impl ActorState {
    fn builtin_skills_dir(&self) -> Option<std::path::PathBuf> {
        crate::wiring::profile::resolve_builtin_skills_dir()
    }

    /// Flags the harness `skills/` directory as read-only inside M02 so builtin skills are
    /// reported `is_builtin` (curator-exempt, never patched). Call after every plugin assembly.
    pub(super) fn wire_m02_evolution(&self) {
        if let Some(m02) = &self.progressive_skills {
            m02.set_builtin_skill_roots(self.builtin_skills_dir().into_iter().collect());
        }
    }

    fn stats_path(&self) -> std::path::PathBuf {
        SkillStatsBook::stats_path(&self.qioqio_home)
    }

    /// Telemetry and hints persist only when `$QIOQIO_HOME` was given explicitly (every real
    /// `chat` run), so unit tests with a defaulted home never touch the user's ledger.
    fn telemetry_enabled(&self) -> bool {
        self.qioqio_home_explicit
    }

    async fn active_lineage(&self) -> Result<Vec<EventEnvelope>> {
        match self.base_ctx.event_log.head().await? {
            Some(hid) => Ok(self.base_ctx.event_log.lineage(&hid).await?),
            None => Ok(Vec::new()),
        }
    }

    /// True once the session already carries multi-turn model context (turns or events).
    async fn session_has_active_context(&self) -> Result<bool> {
        if self.turn_index > 0 {
            return Ok(true);
        }
        Ok(self.base_ctx.event_log.head().await?.is_some())
    }

    /// Writes a distilled/patched skill, records the mutation in telemetry, and refreshes the
    /// M02 index unless the session-boundary freeze applies. Returns `(written_path, deferred)`.
    async fn persist_distilled_skill(
        &mut self,
        skill_name: &str,
        write: impl FnOnce() -> Result<std::path::PathBuf>,
    ) -> Result<(std::path::PathBuf, bool)> {
        let written = write()?;
        let deferred = self.profile.evolution.apply_only_between_sessions
            && self.session_has_active_context().await?;
        if let Some(m02) = &self.progressive_skills {
            if deferred {
                // Session-boundary freeze: `before_agent` re-scans every turn, so the index
                // must be pinned here; the next `/new` (fresh plugin instance) picks it up.
                m02.freeze_index().await;
            } else {
                let active_work_dir = self
                    .persistent_sandbox
                    .current_handle(&self.session_id)
                    .await
                    .map(|h| h.work_dir)
                    .unwrap_or_else(|| self.workdir.clone());
                m02.refresh_index(&self.base_ctx.workspace_root, &active_work_dir)
                    .await;
            }
        }
        if self.telemetry_enabled() {
            let path = self.stats_path();
            if let Ok(mut book) = SkillStatsBook::load_or_default(&path) {
                book.record_mutation(skill_name, now_epoch_ms());
                if let Err(err) = book.save_atomic(&path) {
                    tracing::warn!(error = %err, "failed to update skill_stats.json");
                }
            }
        }
        Ok((written, deferred))
    }

    /// `/distill [skill-name]`: chooses Patch mode when the verified recovery activated a
    /// patchable custom skill and still needed `min_failed_attempts_for_distill` retries.
    pub(super) async fn prepare_distill_slash(&mut self, raw_name: Option<&str>) -> Result<SlashOutcome> {
        let explicit_name = match raw_name {
            Some(raw) => Some(validate_skill_name(raw).map_err(|_| {
                anyhow!(
                    "{}",
                    tr(self.locale, TextKey::DistillInvalidNameErr).replace("{name}", raw.trim())
                )
            })?),
            None => None,
        };
        let lineage = self.active_lineage().await?;
        let Some(trace) = extract_latest_verified_recovery(&lineage, self.last_turn_verified) else {
            bail!("{}", tr(self.locale, TextKey::DistillNoRecoveryErr));
        };
        let untrusted = self.untrusted_repo;
        let plan = plan_distill_mode(&trace, &self.profile.evolution, &self.workdir, self.builtin_skills_dir().as_deref());
        // An explicit `/distill <other-name>` always means "create a new skill"; naming the
        // activated skill itself (or omitting the name) keeps the Patch.
        let patch_applies = explicit_name.is_none()
            || matches!(&plan, DistillPlan::Patch { skill_name, .. } if Some(skill_name.as_str()) == explicit_name.as_deref());
        if patch_applies
            && let DistillPlan::Patch {
                skill_name,
                skill_md_path,
                original,
            } = &plan
        {
            let (patched, _merged_lines) = build_patched_skill_md(original, &trace, &self.secret_redactor)?;
            let (patched, sanitized_count) = if untrusted {
                UntrustedSanitizer::new().sanitize(&patched)
            } else {
                (patched, 0)
            };
            validate_distilled_output(&patched, skill_name, untrusted)?;
            let diff_preview = unified_diff(original, &patched, &skill_md_path.display().to_string(), 3);
            return Ok(SlashOutcome::ConfirmSkillPatch(PendingSkillPatch {
                skill_name: skill_name.clone(),
                target_path: skill_md_path.clone(),
                original_markdown: original.clone(),
                patched_markdown: patched,
                diff_preview,
                sanitized_count,
            }));
        }
        let skill_name = explicit_name.unwrap_or_else(|| default_skill_name(&trace));
        let (target_path, already_exists) = resolve_distill_target_path(&self.workdir, &skill_name)?;
        let draft = build_distilled_skill_md(&skill_name, &trace, &self.secret_redactor)?;
        let draft = if untrusted {
            UntrustedSanitizer::new().sanitize(&draft).0
        } else {
            draft
        };
        let markdown = if !is_offline_env()
            && self.mock_script.is_none()
            && let Some((llm, _)) = self.role_llms.get(&self.effective_default_role)
        {
            maybe_polish_skill_md_with_llm(llm, &self.default_model, &skill_name, &draft, &self.secret_redactor)
                .await
        } else {
            draft
        };
        let (markdown, sanitized_count) = if untrusted {
            UntrustedSanitizer::new().sanitize(&markdown)
        } else {
            (markdown, 0)
        };
        validate_distilled_output(&markdown, &skill_name, untrusted)?;
        if sanitized_count > 0 {
            self.emit(ControllerEvent::SystemNotice(
                tr(self.locale, TextKey::DistillUntrustedSanitizedFmt)
                    .replace("{count}", &sanitized_count.to_string()),
            ));
        }
        Ok(SlashOutcome::ConfirmDistill(PendingDistillSkill {
            skill_name,
            target_path,
            already_exists,
            markdown,
        }))
    }

    /// Confirms a `/distill` Patch: the on-disk file must still match the previewed original.
    pub(super) async fn confirm_skill_patch_slash(&mut self, pending: PendingSkillPatch) -> Result<SlashOutcome> {
        let on_disk = std::fs::read_to_string(&pending.target_path).unwrap_or_default();
        if on_disk != pending.original_markdown {
            bail!("{}", tr(self.locale, TextKey::DistillPatchChangedErr));
        }
        validate_distilled_output(&pending.patched_markdown, &pending.skill_name, self.untrusted_repo)?;
        let added = pending
            .patched_markdown
            .lines()
            .count()
            .saturating_sub(pending.original_markdown.lines().count());
        let name = pending.skill_name.clone();
        let target = pending.target_path.clone();
        let markdown = pending.patched_markdown.clone();
        let (written, deferred) = self
            .persist_distilled_skill(&name, || write_skill_md_atomic(&target, &markdown))
            .await?;
        let mut msg = tr(self.locale, TextKey::DistillPatchedFmt)
            .replace("{name}", &name)
            .replace("{path}", &written.display().to_string())
            .replace("{added}", &added.to_string());
        if pending.sanitized_count > 0 {
            msg.push_str(
                &tr(self.locale, TextKey::DistillUntrustedSanitizedFmt)
                    .replace("{count}", &pending.sanitized_count.to_string()),
            );
        }
        if deferred {
            msg.push_str(tr(self.locale, TextKey::DistillIndexDeferredNote));
        }
        Ok(SlashOutcome::Output(msg))
    }

    /// Confirms a `/distill` Create (existing flow) with telemetry + session-boundary freeze.
    pub(super) async fn confirm_distill_create_slash(&mut self, pending: &PendingDistillSkill) -> Result<SlashOutcome> {
        let pending = pending.clone();
        let name = pending.skill_name.clone();
        let workdir = self.workdir.clone();
        let (written, deferred) = self
            .persist_distilled_skill(&name, || write_distilled_skill(&workdir, &pending))
            .await?;
        let mut msg = tr(self.locale, TextKey::DistillWrittenFmt)
            .replace("{name}", &name)
            .replace("{path}", &written.display().to_string());
        if deferred {
            msg.push_str(tr(self.locale, TextKey::DistillIndexDeferredNote));
        }
        Ok(SlashOutcome::Output(msg))
    }

    /// `/curate [--dry-run | --force]`.
    pub(super) async fn run_curate_slash(&mut self, arg: Option<&str>, has_active_turn: bool) -> Result<SlashOutcome> {
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::CurateActiveTurnRejected));
        }
        let request = parse_curate_request(arg, self.locale).map_err(|e| anyhow!("{e}"))?;
        let mut book = SkillStatsBook::load_or_default(&self.stats_path())?;
        let now_ms = now_epoch_ms();
        let builtin_dir = self.builtin_skills_dir();
        let input = CuratorInput {
            workdir: &self.workdir,
            stats: &book,
            cfg: &self.profile.evolution,
            builtin_dir: builtin_dir.as_deref(),
            now_ms,
        };
        let plan = build_curator_plan(&input)?;
        if plan.keeps.is_empty() && plan.archives.is_empty() && plan.merges.is_empty() {
            return Ok(SlashOutcome::Output(tr(self.locale, TextKey::CurateSkillsMissing).to_owned()));
        }
        match request {
            CurateRequest::DryRun => {
                self.emit(ControllerEvent::CurateHint(None));
                let summary = tr(self.locale, TextKey::CurateDryRunDoneFmt)
                    .replace("{merged}", &plan.merges.len().to_string())
                    .replace("{archived}", &plan.archives.len().to_string());
                Ok(SlashOutcome::Output(format!("{summary}\n\n{}", plan.report_md.trim_end())))
            }
            CurateRequest::Force => {
                let outcome = apply_curator_plan(&self.workdir, &plan, &mut book, now_ms)?;
                self.finish_curate(book)?;
                Ok(SlashOutcome::Output(self.format_curate_done(&outcome)))
            }
            CurateRequest::Preview if plan.has_actions() => Ok(SlashOutcome::ConfirmCurate(plan)),
            CurateRequest::Preview => {
                let outcome = apply_curator_plan(&self.workdir, &plan, &mut book, now_ms)?;
                self.finish_curate(book)?;
                Ok(SlashOutcome::Output(format!(
                    "{}\n{}",
                    tr(self.locale, TextKey::CurateNothing),
                    self.format_curate_done(&outcome)
                )))
            }
        }
    }

    pub(super) async fn confirm_curate_slash(&mut self, plan: CuratorPlan, has_active_turn: bool) -> Result<SlashOutcome> {
        if has_active_turn {
            bail!("{}", tr(self.locale, TextKey::CurateActiveTurnRejected));
        }
        let mut book = SkillStatsBook::load_or_default(&self.stats_path())?;
        let outcome = apply_curator_plan(&self.workdir, &plan, &mut book, now_epoch_ms())?;
        self.finish_curate(book)?;
        Ok(SlashOutcome::Output(self.format_curate_done(&outcome)))
    }

    fn finish_curate(&mut self, book: SkillStatsBook) -> Result<()> {
        book.save_atomic(&self.stats_path())?;
        self.emit(ControllerEvent::CurateHint(None));
        Ok(())
    }

    fn format_curate_done(&self, outcome: &CurateOutcome) -> String {
        let mut msg = tr(self.locale, TextKey::CurateDoneFmt)
            .replace("{merged}", &outcome.merged.len().to_string())
            .replace("{archived}", &outcome.archived.len().to_string())
            .replace("{path}", &outcome.report_path.display().to_string());
        if !outcome.skipped_changed.is_empty() {
            msg.push('\n');
            msg.push_str(
                &tr(self.locale, TextKey::CurateSkippedChangedFmt)
                    .replace("{names}", &outcome.skipped_changed.join(", ")),
            );
        }
        msg
    }

    /// `/goal` (show) or `/goal <text>` (pin + audit event consumed by M05 `pre_compact`).
    pub(super) async fn run_goal_slash(&mut self, text: Option<&str>) -> Result<SlashOutcome> {
        let Some(raw) = text else {
            let pinned = self.base_ctx.session.pinned_constraints().await;
            let lineage = self.active_lineage().await?;
            let msg = match current_sticky_goal(&pinned, &lineage) {
                Some(goal) => tr(self.locale, TextKey::GoalCurrentFmt).replace("{goal}", &goal),
                None => tr(self.locale, TextKey::GoalNone).to_owned(),
            };
            return Ok(SlashOutcome::Output(msg));
        };
        let goal = normalize_goal_text(raw);
        if goal.is_empty() {
            bail!("{}", tr(self.locale, TextKey::GoalEmptyErr));
        }
        if raw.chars().count() > STICKY_GOAL_MAX_CHARS {
            bail!(
                "{}",
                tr(self.locale, TextKey::GoalTooLongErrFmt)
                    .replace("{max}", &STICKY_GOAL_MAX_CHARS.to_string())
            );
        }
        self.base_ctx
            .session
            .pin_constraint(sticky_goal_line(&goal))
            .await?;
        self.base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("user"),
                ExecutorKind::Native,
                EventPayload::HookDecision {
                    stage: HookStage::PreCompact,
                    plugin_id: M05_PLUGIN_ID.to_owned(),
                    decision: STICKY_GOAL_AUDIT_DECISION.to_owned(),
                    reason: Some(goal.clone()),
                },
            ))
            .await?;
        Ok(SlashOutcome::Output(
            tr(self.locale, TextKey::GoalUpdatedFmt).replace("{goal}", &goal),
        ))
    }

    /// Folds the session's skill activations into `skill_stats.json` at turn end.
    pub(super) async fn record_turn_skill_telemetry(&mut self, verified: Option<bool>, steps: usize) {
        if !self.telemetry_enabled() {
            if let Some(m02) = &self.progressive_skills {
                m02.activations().take_session_activations(&self.session_id);
            }
            return;
        }
        let Some(m02) = &self.progressive_skills else {
            return;
        };
        let activations = m02.activations().take_session_activations(&self.session_id);
        if activations.is_empty() {
            return;
        }
        let path = self.stats_path();
        let Ok(mut book) = SkillStatsBook::load_or_default(&path) else {
            return;
        };
        book.record_turn(&TurnTelemetry {
            activations,
            verified: verified.unwrap_or(false),
            steps,
            now_ms: now_epoch_ms(),
        });
        if let Err(err) = book.save_atomic(&path) {
            tracing::warn!(error = %err, "failed to update skill_stats.json");
        }
    }

    /// Idle check for the curator. The dirty-bit gate short-circuits in microseconds with no
    /// model call; `daemon_idle` additionally runs a non-destructive dry-run automatically.
    pub(super) async fn maybe_emit_curate_hint(&mut self) {
        if !self.telemetry_enabled() {
            return;
        }
        let cfg = self.profile.evolution;
        if cfg.auto_curate_mode == qioqio_profiles::schema::CurateMode::Off {
            return;
        }
        let Ok(book) = SkillStatsBook::load_or_default(&self.stats_path()) else {
            return;
        };
        let CurateGate::Due(triggers) = evaluate_curate_gate(&book, &cfg, now_epoch_ms()) else {
            return;
        };
        let rendered = triggers
            .iter()
            .take(3)
            .map(|(name, mutations, sessions)| format!("{name} (+{mutations} mutations / {sessions} sessions)"))
            .collect::<Vec<_>>()
            .join(", ");
        let hint = tr(self.locale, TextKey::CurateHintFmt).replace("{triggers}", &rendered);
        if cfg.auto_curate_mode == qioqio_profiles::schema::CurateMode::DaemonIdle
            && let Ok(report) = self.run_curate_auto_apply().await
        {
            self.emit(ControllerEvent::SystemNotice(report));
        }
        self.emit(ControllerEvent::CurateHint(Some(hint)));
    }

    /// `daemon_idle` closed loop: the gate already ran (dirty-bit short-circuit,
    /// dual threshold, 72h cooldown, 5-use probation) so the idle checkpoint
    /// applies the curator plan automatically. Archiving is reversible by
    /// construction (verbatim moves into `.agents/skills/.archive/<stamp>/`)
    /// and builtin / `pinned: true` skills stay locked read-only.
    pub(super) async fn run_curate_auto_apply(&mut self) -> Result<String> {
        let mut book = SkillStatsBook::load_or_default(&self.stats_path())?;
        let now_ms = now_epoch_ms();
        let builtin_dir = self.builtin_skills_dir();
        let input = CuratorInput {
            workdir: &self.workdir,
            stats: &book,
            cfg: &self.profile.evolution,
            builtin_dir: builtin_dir.as_deref(),
            now_ms,
        };
        let plan = build_curator_plan(&input)?;
        if plan.keeps.is_empty() && plan.archives.is_empty() && plan.merges.is_empty() {
            return Ok(tr(self.locale, TextKey::CurateSkillsMissing).to_owned());
        }
        let outcome = apply_curator_plan(&self.workdir, &plan, &mut book, now_ms)?;
        let done = self.format_curate_done(&outcome);
        self.finish_curate(book)?;
        Ok(done)
    }
}
