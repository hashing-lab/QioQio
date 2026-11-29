use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_profiles::{ProfileConfig, QioqioHome};
use rustyline::error::ReadlineError;

use crate::auth::scanner::{ScannerEnv, scan_host_credentials};
use crate::auth::store::{set_toml_subtable_value, update_user_config, upsert_provider_entry};
use crate::auth::{
    DEFAULT_OLLAMA_BASE_URL, ScanReport, ScannedCredential, StoredProviderEntry,
    canonical_provider_name, mask_secret, validate_base_url,
};
use crate::commands::{ChatUiMode, SetupArgs};
use crate::i18n::{Locale, TextKey, detect_locale, tr};
use crate::interactive::controller::InteractiveSessionController;
use crate::interactive::doctor::{
    DefaultToolProbeRunner, ToolProbeRunner, format_doctor_text_with_probe,
};
use crate::interactive::onboarding_options::{SetupOption, filter_options};
use crate::interactive::plain::PlainInputDriver;
use crate::interactive::slash::{SlashCommand, execute_slash_command};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStep {
    Step1Language,
    Step2Credentials,
    Step2PickAction(usize),
    Step2ManualProvider,
    Step2ManualBaseUrl,
    Step2ManualKey,
    Step3Model,
    Step4Scenario,
    Completed,
}

#[derive(Clone, Debug)]
enum ChosenCredentialPlan {
    None,
    Import { cred: ScannedCredential },
    ExternalRef { cred: ScannedCredential, ref_spec: String },
    Ollama { base_url: String },
    Manual { provider: String, base_url: Option<String>, api_key: String },
}

#[derive(Clone, Debug)]
pub struct SetupApplyResult {
    pub locale: Locale,
    pub added_secrets: Vec<String>,
    pub summary_lines: Vec<String>,
    pub chosen_provider: Option<String>,
    pub chosen_model: Option<String>,
    pub chosen_scenario: Option<String>,
}

/// Shared 5-step onboarding state machine backing plain stdin, `/setup`, and TUI overlay.
#[derive(Clone, Debug)]
pub struct OnboardingSession {
    pub qioqio_home: PathBuf,
    pub locale: Locale,
    pub step: SetupStep,
    pub report: ScanReport,
    pub input_buf: String,
    pub selected_idx: usize,
    pub nav_touched: bool,
    cred_plan: ChosenCredentialPlan,
    manual_provider: String,
    manual_base_url: Option<String>,
    chosen_model: Option<String>,
    chosen_scenario: String,
    pub error_message: Option<String>,
    pub output_lines: Vec<String>,
}

impl OnboardingSession {
    pub fn new(locale: Locale, qioqio_home: PathBuf, env: &ScannerEnv) -> Self {
        let report = scan_host_credentials(env);
        Self {
            qioqio_home,
            locale,
            step: SetupStep::Step1Language,
            report,
            input_buf: String::new(),
            selected_idx: 0,
            nav_touched: false,
            cred_plan: ChosenCredentialPlan::None,
            manual_provider: String::new(),
            manual_base_url: None,
            chosen_model: None,
            chosen_scenario: "software-dev".to_owned(),
            error_message: None,
            output_lines: Vec::new(),
        }
    }

    pub fn active_setup_provider(&self) -> Option<&str> {
        match &self.cred_plan {
            ChosenCredentialPlan::Import { cred } | ChosenCredentialPlan::ExternalRef { cred, .. } => {
                Some(cred.provider.as_str())
            }
            ChosenCredentialPlan::Ollama { .. } => Some("ollama"),
            ChosenCredentialPlan::Manual { provider, .. } => Some(provider.as_str()),
            ChosenCredentialPlan::None => self.report.credentials.first().map(|c| c.provider.as_str()),
        }
    }

    pub fn active_cred_models(&self) -> Option<(Vec<String>, &'static str)> {
        let cred = match &self.cred_plan {
            ChosenCredentialPlan::Import { cred } | ChosenCredentialPlan::ExternalRef { cred, .. } => {
                Some(cred)
            }
            ChosenCredentialPlan::None => self.report.credentials.first(),
            _ => None,
        }?;
        let mut mlist = cred.models.clone();
        if let Some(h) = &cred.model_hint
            && !mlist.contains(h)
        {
            mlist.insert(0, h.clone());
        }
        (!mlist.is_empty()).then_some((mlist, cred.source.display_label()))
    }

    pub fn filtered_options(&self) -> Vec<SetupOption> {
        filter_options(self)
    }

    pub fn supports_list_selection(&self) -> bool {
        !matches!(
            self.step,
            SetupStep::Step2ManualBaseUrl | SetupStep::Step2ManualKey | SetupStep::Completed
        )
    }

    fn reset_step_nav(&mut self) {
        self.selected_idx = 0;
        self.nav_touched = false;
    }

    pub fn current_prompt_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        match self.step {
            SetupStep::Step1Language => {
                lines.push(tr(self.locale, TextKey::SetupBanner).to_owned());
                lines.push(tr(self.locale, TextKey::SetupStep1Lang).to_owned());
            }
            SetupStep::Step2Credentials => {
                lines.push(tr(self.locale, TextKey::SetupStep2Creds).to_owned());
                if self.report.credentials.is_empty() {
                    lines.push(format!("  {}", tr(self.locale, TextKey::SetupStep2NoCreds)));
                } else {
                    for (idx, cred) in self.report.credentials.iter().enumerate() {
                        let highlight = if idx == 0 { ">" } else { " " };
                        lines.push(format!(
                            " {highlight} [{}] {} [{}] · {}",
                            idx + 1,
                            cred.provider,
                            cred.masked(),
                            cred.source.display_label()
                        ));
                    }
                }
                lines.push(tr(self.locale, TextKey::SetupStep2Prompt).to_owned());
            }
            SetupStep::Step2PickAction(idx) => {
                if let Some(c) = self.report.credentials.get(idx) {
                    lines.push(format!(
                        "Selected #{}: {} [{}] · {}",
                        idx + 1,
                        c.provider,
                        c.masked(),
                        c.source.display_label()
                    ));
                }
                lines.push(tr(self.locale, TextKey::SetupStep2ActionPrompt).to_owned());
            }
            SetupStep::Step2ManualProvider => {
                lines.push(tr(self.locale, TextKey::SetupStep2ProviderPrompt).to_owned());
            }
            SetupStep::Step2ManualBaseUrl => {
                lines.push(tr(self.locale, TextKey::SetupStep2BaseUrlPrompt).to_owned());
            }
            SetupStep::Step2ManualKey => {
                lines.push(tr(self.locale, TextKey::SetupStep2ApiKeyPrompt).to_owned());
            }
            SetupStep::Step3Model => {
                let suggested = self.suggested_model();
                let acp_hint = self
                    .report
                    .acp_adapters
                    .iter()
                    .find(|a| a.subscription_detected && (a.found_path.is_some() || a.via_npx))
                    .map(|a| format!(" | ACP suggestion: {}", a.binary))
                    .unwrap_or_default();
                lines.push(format!(
                    "{} (default: {suggested}{acp_hint})",
                    tr(self.locale, TextKey::SetupStep3Model)
                ));
            }
            SetupStep::Step4Scenario => {
                lines.push(tr(self.locale, TextKey::SetupStep4Scenario).to_owned());
            }
            SetupStep::Completed => {
                lines.push(tr(self.locale, TextKey::SetupCompleted).to_owned());
            }
        }
        lines
    }

    fn suggested_model(&self) -> &str {
        match &self.cred_plan {
            ChosenCredentialPlan::Import { cred } | ChosenCredentialPlan::ExternalRef { cred, .. } => {
                if let Some(m) = &cred.model_hint {
                    return m.as_str();
                }
                default_model_for_provider(&cred.provider)
            }
            ChosenCredentialPlan::Ollama { .. } => "llama3.2",
            ChosenCredentialPlan::Manual { provider, .. } => default_model_for_provider(provider),
            ChosenCredentialPlan::None => "claude-sonnet-4-5",
        }
    }

    /// Processes a single line of user input; returns `Some(SetupApplyResult)` when Step 5 completes.
    pub fn submit_line(&mut self, raw_line: &str) -> Result<Option<SetupApplyResult>> {
        self.error_message = None;
        self.output_lines.clear();
        let trimmed = raw_line.trim();
        let lower = trimmed.to_ascii_lowercase();

        match self.step {
            SetupStep::Step1Language => {
                if !trimmed.is_empty() {
                    if matches!(lower.as_str(), "2" | "zh" | "zh-cn" | "zh_cn" | "中文") {
                        self.locale = Locale::ZhCn;
                    } else if matches!(lower.as_str(), "1" | "en" | "en-us" | "en_us") {
                        self.locale = Locale::EnUs;
                    } else if let Some(parsed) = Locale::parse(trimmed) {
                        self.locale = parsed;
                    }
                }
                self.output_lines
                    .push(format!("{} {}", tr(self.locale, TextKey::LangSwitchedPrefix), self.locale.code()));
                self.step = SetupStep::Step2Credentials;
            }
            SetupStep::Step2Credentials => {
                if trimmed.is_empty() {
                    if let Some(first) = self.report.credentials.first().cloned() {
                        if let Some(ext) = first.external_ref_spec() {
                            self.output_lines.push(format!(
                                "Reusing #1 via external_ref: {} [{}]",
                                first.provider,
                                first.masked()
                            ));
                            self.cred_plan = ChosenCredentialPlan::ExternalRef {
                                cred: first,
                                ref_spec: ext,
                            };
                        } else {
                            self.output_lines.push(format!(
                                "Reusing #1: {} [{}]",
                                first.provider,
                                first.masked()
                            ));
                            self.cred_plan = ChosenCredentialPlan::Import { cred: first };
                        }
                    }
                    self.step = SetupStep::Step3Model;
                } else if lower == "skip" {
                    self.cred_plan = ChosenCredentialPlan::None;
                    self.step = SetupStep::Step3Model;
                } else if lower == "ollama" {
                    self.cred_plan = ChosenCredentialPlan::Ollama {
                        base_url: DEFAULT_OLLAMA_BASE_URL.to_owned(),
                    };
                    self.output_lines
                        .push(format!("Ollama configured: {DEFAULT_OLLAMA_BASE_URL}"));
                    self.step = SetupStep::Step3Model;
                } else if lower == "manual" {
                    self.step = SetupStep::Step2ManualProvider;
                } else if lower == "import" {
                    if let Some(first) = self.report.credentials.first().cloned() {
                        self.output_lines.push(format!(
                            "Selected #1 for import: {} [{}]",
                            first.provider,
                            first.masked()
                        ));
                        self.cred_plan = ChosenCredentialPlan::Import { cred: first };
                    }
                    self.step = SetupStep::Step3Model;
                } else if matches!(lower.as_str(), "external_ref" | "ref") {
                    if let Some(first) = self.report.credentials.first().cloned() {
                        let ref_spec = first
                            .external_ref_spec()
                            .unwrap_or_else(|| first.source.agent_prefix().to_owned());
                        self.output_lines.push(format!(
                            "Selected #1 external_ref: {} [{}]",
                            first.provider,
                            first.masked()
                        ));
                        self.cred_plan = ChosenCredentialPlan::ExternalRef {
                            cred: first,
                            ref_spec,
                        };
                    }
                    self.step = SetupStep::Step3Model;
                } else if let Ok(num) = trimmed.parse::<usize>()
                    && num >= 1
                    && num <= self.report.credentials.len()
                {
                    self.step = SetupStep::Step2PickAction(num - 1);
                } else {
                    self.step = SetupStep::Step3Model;
                }
            }
            SetupStep::Step2PickAction(idx) => {
                let Some(cred) = self.report.credentials.get(idx).cloned() else {
                    self.step = SetupStep::Step3Model;
                    return Ok(None);
                };
                if lower == "import" {
                    self.output_lines.push(format!(
                        "Importing #{} ({} [{}])",
                        idx + 1,
                        cred.provider,
                        cred.masked()
                    ));
                    self.cred_plan = ChosenCredentialPlan::Import { cred };
                } else if lower == "skip" {
                    self.cred_plan = ChosenCredentialPlan::None;
                } else {
                    let ref_spec = cred
                        .external_ref_spec()
                        .unwrap_or_else(|| cred.source.agent_prefix().to_owned());
                    self.output_lines.push(format!(
                        "Linking #{} via external_ref ({} [{}])",
                        idx + 1,
                        cred.provider,
                        cred.masked()
                    ));
                    self.cred_plan = ChosenCredentialPlan::ExternalRef { cred, ref_spec };
                }
                self.step = SetupStep::Step3Model;
            }
            SetupStep::Step2ManualProvider => {
                let prov = if trimmed.is_empty() {
                    "openai".to_owned()
                } else {
                    canonical_provider_name(trimmed)
                };
                self.manual_provider = prov.clone();
                if prov == "ollama" {
                    self.cred_plan = ChosenCredentialPlan::Ollama {
                        base_url: DEFAULT_OLLAMA_BASE_URL.to_owned(),
                    };
                    self.step = SetupStep::Step3Model;
                } else if prov == "custom" {
                    self.step = SetupStep::Step2ManualBaseUrl;
                } else {
                    self.manual_base_url = None;
                    self.step = SetupStep::Step2ManualKey;
                }
            }
            SetupStep::Step2ManualBaseUrl => {
                match validate_base_url(trimmed) {
                    Ok(url) => {
                        self.manual_base_url = Some(url);
                        self.step = SetupStep::Step2ManualKey;
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        self.error_message = Some(msg.clone());
                        self.output_lines.push(msg);
                    }
                }
            }
            SetupStep::Step2ManualKey => {
                if trimmed.is_empty() {
                    let msg = tr(self.locale, TextKey::SetupEmptyKeyRejected).to_owned();
                    self.error_message = Some(msg.clone());
                    self.output_lines.push(msg);
                } else {
                    let key = trimmed.to_owned();
                    self.output_lines.push(format!(
                        "Configured {} [{}]",
                        self.manual_provider,
                        mask_secret(&key)
                    ));
                    self.cred_plan = ChosenCredentialPlan::Manual {
                        provider: self.manual_provider.clone(),
                        base_url: self.manual_base_url.clone(),
                        api_key: key,
                    };
                    self.step = SetupStep::Step3Model;
                }
            }
            SetupStep::Step3Model => {
                if !trimmed.is_empty() {
                    self.chosen_model = Some(trimmed.to_owned());
                }
                self.step = SetupStep::Step4Scenario;
            }
            SetupStep::Step4Scenario => {
                if !trimmed.is_empty() {
                    self.chosen_scenario = trimmed.to_owned();
                }
                return self.finish_and_persist().map(Some);
            }
            SetupStep::Completed => {}
        }
        self.reset_step_nav();
        Ok(None)
    }

    pub fn can_finish_on_eof(&self) -> bool {
        matches!(self.step, SetupStep::Step4Scenario)
    }

    pub fn finish_and_persist(&mut self) -> Result<SetupApplyResult> {
        self.finish_and_persist_with_env_and_probe(&ScannerEnv::from_env(), &DefaultToolProbeRunner)
    }

    pub fn finish_and_persist_with_env_and_probe(
        &mut self,
        env: &ScannerEnv,
        probe: &dyn ToolProbeRunner,
    ) -> Result<SetupApplyResult> {
        self.step = SetupStep::Completed;
        let mut added_secrets = Vec::new();
        let mut chosen_provider: Option<String> = None;
        let mut ollama_url: Option<String> = None;

        match &self.cred_plan {
            ChosenCredentialPlan::None => {}
            ChosenCredentialPlan::Import { cred } => {
                chosen_provider = Some(cred.provider.clone());
                if let Some(sec) = &cred.secret {
                    added_secrets.push(sec.clone());
                }
                let chosen_or_hint_model = self.chosen_model.clone().or_else(|| cred.model_hint.clone());
                upsert_provider_entry(
                    &self.qioqio_home,
                    &cred.provider,
                    StoredProviderEntry {
                        api_key: cred.secret.clone(),
                        base_url: cred.base_url.clone(),
                        adapter_kind: cred.adapter_kind.clone(),
                        source: Some("imported".to_owned()),
                        external_ref: None,
                        model: chosen_or_hint_model,
                    },
                )?;
            }
            ChosenCredentialPlan::ExternalRef { cred, ref_spec } => {
                chosen_provider = Some(cred.provider.clone());
                if let Some(sec) = &cred.secret {
                    added_secrets.push(sec.clone());
                }
                let chosen_or_hint_model = self.chosen_model.clone().or_else(|| cred.model_hint.clone());
                upsert_provider_entry(
                    &self.qioqio_home,
                    &cred.provider,
                    StoredProviderEntry {
                        api_key: None,
                        base_url: cred.base_url.clone(),
                        adapter_kind: cred.adapter_kind.clone(),
                        source: Some("external_ref".to_owned()),
                        external_ref: Some(ref_spec.clone()),
                        model: chosen_or_hint_model,
                    },
                )?;
            }
            ChosenCredentialPlan::Ollama { base_url } => {
                chosen_provider = Some("ollama".to_owned());
                ollama_url = Some(base_url.clone());
                upsert_provider_entry(
                    &self.qioqio_home,
                    "ollama",
                    StoredProviderEntry {
                        api_key: Some("ollama".to_owned()),
                        base_url: Some(base_url.clone()),
                        adapter_kind: Some("ollama".to_owned()),
                        source: Some("ollama".to_owned()),
                        external_ref: None,
                        model: self.chosen_model.clone(),
                    },
                )?;
            }
            ChosenCredentialPlan::Manual {
                provider,
                base_url,
                api_key,
            } => {
                chosen_provider = Some(provider.clone());
                added_secrets.push(api_key.clone());
                upsert_provider_entry(
                    &self.qioqio_home,
                    provider,
                    StoredProviderEntry {
                        api_key: Some(api_key.clone()),
                        base_url: base_url.clone(),
                        adapter_kind: (provider == "custom").then(|| "openai".to_owned()),
                        source: Some("manual".to_owned()),
                        external_ref: None,
                        model: self.chosen_model.clone(),
                    },
                )?;
            }
        }

        let lang_code = self.locale.code().to_owned();
        let effective_model = self
            .chosen_model
            .clone()
            .or_else(|| chosen_provider.as_ref().map(|_| self.suggested_model().to_owned()));
        let scenario_id = self.chosen_scenario.clone();
        update_user_config(&self.qioqio_home, |tbl| {
            set_toml_subtable_value(tbl, "ui", "language", toml::Value::String(lang_code));
            if let Some(prov) = &chosen_provider {
                set_toml_subtable_value(tbl, "model", "provider", toml::Value::String(prov.clone()));
            }
            if let Some(m) = &effective_model {
                set_toml_subtable_value(
                    tbl,
                    "model",
                    "default_model",
                    toml::Value::String(m.clone()),
                );
            }
            if let Some(url) = &ollama_url {
                set_toml_subtable_value(
                    tbl,
                    "auth",
                    "ollama_base_url",
                    toml::Value::String(url.clone()),
                );
            }
            set_toml_subtable_value(
                tbl,
                "scenario",
                "id",
                toml::Value::String(scenario_id.clone()),
            );
        })?;

        let mut summary_lines = vec![
            tr(self.locale, TextKey::SetupStep5Summary).to_owned(),
            tr(self.locale, TextKey::SetupCompleted).to_owned(),
        ];
        let mut doc_profile = ProfileConfig::default();
        if let Some(p) = &chosen_provider {
            doc_profile.model.provider = p.clone();
        }
        let doctor = format_doctor_text_with_probe(
            self.locale,
            &doc_profile,
            &self.qioqio_home,
            env,
            probe,
        );
        summary_lines.push(doctor);

        Ok(SetupApplyResult {
            locale: self.locale,
            added_secrets,
            summary_lines,
            chosen_provider,
            chosen_model: effective_model,
            chosen_scenario: (!scenario_id.trim().is_empty()).then_some(scenario_id),
        })
    }

    pub fn handle_tui_key(&mut self, key: KeyEvent) -> Result<TuiSetupEvent> {
        let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return Ok(TuiSetupEvent::Dismissed),
            KeyCode::Char('d') | KeyCode::Char('D') if is_ctrl => {
                return Ok(TuiSetupEvent::Dismissed);
            }
            KeyCode::Up => {
                let opts = self.filtered_options();
                if !opts.is_empty() {
                    if self.selected_idx == 0 {
                        self.selected_idx = opts.len().saturating_sub(1);
                    } else {
                        self.selected_idx -= 1;
                    }
                    self.nav_touched = true;
                }
            }
            KeyCode::Down => {
                let opts = self.filtered_options();
                if !opts.is_empty() {
                    self.selected_idx = (self.selected_idx + 1) % opts.len();
                    self.nav_touched = true;
                }
            }
            KeyCode::Enter => {
                let typed = std::mem::take(&mut self.input_buf);
                let line = if self.supports_list_selection() {
                    let opts = filter_options_with_query(self, &typed);
                    if typed.trim().is_empty() && !self.nav_touched && self.step == SetupStep::Step2Credentials {
                        String::new()
                    } else if let Some(chosen) = opts.get(self.selected_idx).or_else(|| opts.first()) {
                        chosen.token.clone()
                    } else {
                        typed
                    }
                } else {
                    typed
                };
                if let Some(res) = self.submit_line(&line)? {
                    return Ok(TuiSetupEvent::Completed(res));
                }
            }
            KeyCode::Backspace => {
                self.input_buf.pop();
                let opts = self.filtered_options();
                if opts.is_empty() {
                    self.selected_idx = 0;
                } else {
                    self.selected_idx = self.selected_idx.min(opts.len() - 1);
                }
            }
            KeyCode::Char(ch) if !is_ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.input_buf.push(ch);
                self.selected_idx = 0;
            }
            _ => {}
        }
        Ok(TuiSetupEvent::Continue)
    }
}

fn filter_options_with_query(session: &OnboardingSession, query: &str) -> Vec<SetupOption> {
    let mut clone = session.clone();
    clone.input_buf = query.to_owned();
    filter_options(&clone)
}

pub enum TuiSetupEvent {
    Continue,
    Dismissed,
    Completed(SetupApplyResult),
}

pub(crate) fn default_model_for_provider(provider: &str) -> &'static str {
    match canonical_provider_name(provider).as_str() {
        "anthropic" => "claude-sonnet-4-5",
        "openai" | "codex" => "gpt-5-codex",
        "deepseek" => "deepseek-chat",
        "gemini" => "gemini-2.5-pro",
        "openrouter" => "anthropic/claude-sonnet-4.5",
        "ollama" => "llama3.2",
        _ => "gpt-4o",
    }
}

/// Entrypoint for `qioqio-harness setup [--ui auto|tui|plain]`.
pub async fn run_setup_cli(args: SetupArgs) -> Result<()> {
    let qioqio_home = QioqioHome::resolve(None);
    let scan_env = ScannerEnv::from_env();
    let initial_locale = detect_locale(None);
    let use_tui = matches!(args.ui, ChatUiMode::Tui)
        || (matches!(args.ui, ChatUiMode::Auto)
            && io::stdin().is_terminal()
            && io::stdout().is_terminal());

    if use_tui && (!io::stdin().is_terminal() || !io::stdout().is_terminal()) {
        anyhow::bail!("setup --ui tui requires interactive stdin and stdout TTYs");
    }

    let _ = run_setup_plain_stdin(&qioqio_home, initial_locale, &scan_env)?;
    Ok(())
}

/// Runs the 5-step wizard directly over standard input (piped or interactive).
pub fn run_setup_plain_stdin(
    qioqio_home: &Path,
    initial_locale: Locale,
    env: &ScannerEnv,
) -> Result<Option<SetupApplyResult>> {
    let mut session = OnboardingSession::new(initial_locale, qioqio_home.to_path_buf(), env);
    let stdin = io::stdin();
    let mut locked = stdin.lock();

    loop {
        for line in session.current_prompt_lines() {
            println!("{line}");
        }
        print!("> ");
        let _ = io::stdout().flush();

        let mut buf = String::new();
        match locked.read_line(&mut buf) {
            Ok(0) => {
                if session.can_finish_on_eof() {
                    let res = session.finish_and_persist()?;
                    for l in &res.summary_lines {
                        println!("{l}");
                    }
                    return Ok(Some(res));
                }
                println!("{}", tr(session.locale, TextKey::SetupCancelled));
                return Ok(None);
            }
            Ok(_) => {
                let trimmed = buf.trim_end_matches(['\r', '\n']);
                let done = session.submit_line(trimmed)?;
                for l in &session.output_lines {
                    println!("{l}");
                }
                if let Some(res) = done {
                    for l in &res.summary_lines {
                        println!("{l}");
                    }
                    return Ok(Some(res));
                }
            }
            Err(err) => return Err(err.into()),
        }
    }
}

/// Runs `/setup` inside an active `--ui plain` REPL sharing its `PlainInputDriver`.
pub async fn run_setup_in_plain(
    driver: &PlainInputDriver,
    controller: &InteractiveSessionController,
    active_locale: &mut Locale,
) -> Result<()> {
    let qioqio_home = controller.qioqio_home().to_path_buf();
    let env = ScannerEnv::from_env();
    let mut session = OnboardingSession::new(*active_locale, qioqio_home, &env);

    loop {
        for line in session.current_prompt_lines() {
            println!("{line}");
        }
        let _ = io::stdout().flush();
        let line_res = driver.request_line("setup> ").await.unwrap_or(Err(ReadlineError::Eof));
        match line_res {
            Ok(line) => {
                let done = session.submit_line(&line)?;
                for l in &session.output_lines {
                    println!("{l}");
                }
                *active_locale = session.locale;
                if let Some(res) = done {
                    for l in &res.summary_lines {
                        println!("{l}");
                    }
                    let _ = execute_slash_command(
                        SlashCommand::ApplySetup {
                            locale: res.locale,
                            secrets: res.added_secrets.clone(),
                            chosen_provider: res.chosen_provider.clone(),
                            chosen_model: res.chosen_model.clone(),
                            chosen_scenario: res.chosen_scenario.clone(),
                        },
                        controller,
                    )
                    .await;
                    return Ok(());
                }
            }
            Err(ReadlineError::Eof | ReadlineError::Interrupted) => {
                if session.can_finish_on_eof() {
                    let res = session.finish_and_persist()?;
                    for l in &res.summary_lines {
                        println!("{l}");
                    }
                    *active_locale = res.locale;
                    let _ = execute_slash_command(
                        SlashCommand::ApplySetup {
                            locale: res.locale,
                            secrets: res.added_secrets.clone(),
                            chosen_provider: res.chosen_provider.clone(),
                            chosen_model: res.chosen_model.clone(),
                            chosen_scenario: res.chosen_scenario.clone(),
                        },
                        controller,
                    )
                    .await;
                    return Ok(());
                }
                println!("{}", tr(session.locale, TextKey::SetupCancelled));
                return Ok(());
            }
            Err(err) => return Err(err.into()),
        }
    }
}
