use super::*;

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
