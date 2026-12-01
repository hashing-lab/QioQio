use std::io::{self, Write};

use crate::i18n::{Locale, TextKey, tr};
use crate::interactive::controller::{InteractiveSessionController, TranscriptKind};
use crate::interactive::curate_ui::{
    format_curate_preview_plain, format_skill_patch_preview_plain,
};
use crate::interactive::distill::format_distill_preview_plain;
use crate::interactive::memory_history::format_history_hits_plain;
use crate::interactive::plain_io::{PlainInputDriver, truncate_single_line};
use crate::interactive::rewind::{RewindMode, format_rewind_timeline_plain};
use crate::interactive::session_ops::format_session_picker_plain;
use crate::interactive::settings::format_nl_diff_text;
use crate::interactive::slash::{SlashCommand, SlashOutcome, execute_slash_command};

pub(super) async fn handle_interactive_login_plain(
    args: &[String],
    driver: &PlainInputDriver,
    controller: &InteractiveSessionController,
    locale: Locale,
) {
    let provider = if args.is_empty() {
        let _ = io::stdout().flush();
        match driver.request_line(tr(locale, TextKey::LoginPromptProvider)).await {
            Ok(Ok(line)) => line.trim().to_ascii_lowercase(),
            _ => return,
        }
    } else {
        args[0].trim().to_ascii_lowercase()
    };

    if provider.is_empty() {
        return;
    }
    if provider == "rescan" || provider == "ollama" {
        handle_plain_slash(SlashCommand::Login(vec![provider]), controller, driver, locale).await;
        return;
    }

    if provider == "custom" {
        let base_url = match driver.request_line(tr(locale, TextKey::LoginPromptBaseUrl)).await {
            Ok(Ok(line)) => line.trim().to_owned(),
            _ => return,
        };
        let api_key = match driver.request_line(tr(locale, TextKey::LoginPromptApiKey)).await {
            Ok(Ok(line)) => line.trim().to_owned(),
            _ => return,
        };
        handle_plain_slash(
            SlashCommand::Login(vec!["custom".to_owned(), base_url, api_key]),
            controller,
            driver,
            locale,
        )
        .await;
    } else {
        let api_key = match driver.request_line(tr(locale, TextKey::LoginPromptApiKey)).await {
            Ok(Ok(line)) => line.trim().to_owned(),
            _ => return,
        };
        handle_plain_slash(
            SlashCommand::Login(vec![provider, api_key]),
            controller,
            driver,
            locale,
        )
        .await;
    }
}

fn is_cancel_reply(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "cancel" | "q" | "quit" | "exit" | "取消"
    )
}

pub(super) async fn handle_plain_slash(
    cmd: SlashCommand,
    controller: &InteractiveSessionController,
    driver: &PlainInputDriver,
    locale: Locale,
) {
    let is_resume_or_rewind = matches!(cmd, SlashCommand::Resume(_) | SlashCommand::Rewind { .. });
    match execute_slash_command(cmd, controller).await {
        Ok(SlashOutcome::Output(text)) => println!("{text}"),
        Ok(SlashOutcome::ContextInspector(data)) => {
            println!("{}", crate::ui_core::format_context_inspector_plain(&data));
        }
        Ok(SlashOutcome::DiffReport(report)) => {
            println!("{}", crate::interactive::git_diff::format_diff_report_plain(&report));
        }
        Ok(SlashOutcome::SubmitPrompt { banner, prompt }) => {
            println!("{banner}");
            let _ = io::stdout().flush();
            if let Err(err) = controller.submit_input(prompt).await {
                println!("[error] {err}");
            }
        }
        Ok(SlashOutcome::Osc52Copy { seq, notice }) => {
            print!("{seq}");
            let _ = io::stdout().flush();
            println!("{notice}");
        }
        Ok(SlashOutcome::ConfirmNlDiff(diff)) => {
            println!("{}", format_nl_diff_text(&diff, locale));
            let _ = io::stdout().flush();
            let confirmed = match driver.request_line(tr(locale, TextKey::NlDiffConfirmPrompt)).await {
                Ok(Ok(ans)) => matches!(
                    ans.trim().to_ascii_lowercase().as_str(),
                    "y" | "yes" | "confirm" | "是" | "确认"
                ),
                _ => false,
            };
            if confirmed {
                match execute_slash_command(SlashCommand::ApplySettingsDiff(diff), controller).await {
                    Ok(SlashOutcome::Output(out)) => println!("{out}"),
                    Err(err) => println!("[error] {err}"),
                    _ => {}
                }
            } else {
                println!("{}", tr(locale, TextKey::NlDiffCancelled));
            }
        }
        Ok(SlashOutcome::ConfirmDistill(pending)) => {
            println!("{}", format_distill_preview_plain(&pending, locale));
            let _ = io::stdout().flush();
            let confirmed = match driver.request_line(tr(locale, TextKey::DistillConfirmPrompt)).await {
                Ok(Ok(ans)) => matches!(
                    ans.trim().to_ascii_lowercase().as_str(),
                    "y" | "yes" | "confirm" | "是" | "确认"
                ),
                _ => false,
            };
            if confirmed {
                match execute_slash_command(SlashCommand::ConfirmDistill(pending), controller).await {
                    Ok(SlashOutcome::Output(out)) => println!("{out}"),
                    Err(err) => println!("[error] {err}"),
                    _ => {}
                }
            } else {
                println!("{}", tr(locale, TextKey::DistillCancelled));
            }
        }
        Ok(SlashOutcome::ConfirmCurate(plan)) => {
            println!("{}", format_curate_preview_plain(&plan, locale));
            let _ = io::stdout().flush();
            let confirmed = matches!(
                driver.request_line(tr(locale, TextKey::CurateConfirmPrompt)).await,
                Ok(Ok(ans)) if matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "confirm" | "是" | "确认")
            );
            if confirmed {
                match execute_slash_command(SlashCommand::ConfirmCurate(plan), controller).await {
                    Ok(SlashOutcome::Output(out)) => println!("{out}"),
                    Err(err) => println!("[error] {err}"),
                    _ => {}
                }
            } else {
                println!("{}", tr(locale, TextKey::CurateCancelled));
            }
        }
        Ok(SlashOutcome::ConfirmSkillPatch(pending)) => {
            println!("{}", format_skill_patch_preview_plain(&pending, locale));
            let _ = io::stdout().flush();
            let confirmed = matches!(
                driver.request_line(tr(locale, TextKey::DistillPatchConfirmPrompt)).await,
                Ok(Ok(ans)) if matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "confirm" | "是" | "确认")
            );
            if confirmed {
                match execute_slash_command(SlashCommand::ConfirmSkillPatch(pending), controller).await {
                    Ok(SlashOutcome::Output(out)) => println!("{out}"),
                    Err(err) => println!("[error] {err}"),
                    _ => {}
                }
            } else {
                println!("{}", tr(locale, TextKey::DistillCancelled));
            }
        }
        Ok(SlashOutcome::OpenRewind {
            nodes,
            preselected_target,
        }) => {
            println!("{}", format_rewind_timeline_plain(&nodes, locale));
            let _ = io::stdout().flush();
            let chosen_target = match preselected_target {
                Some(t) => t,
                None => match driver.request_line(tr(locale, TextKey::RewindSelectTurnPrompt)).await {
                    Ok(Ok(ans)) if !is_cancel_reply(&ans) => ans.trim().to_owned(),
                    _ => {
                        println!("{}", tr(locale, TextKey::RewindCancelled));
                        let _ = io::stdout().flush();
                        return;
                    }
                },
            };
            let chosen_mode = match driver.request_line(tr(locale, TextKey::RewindSelectModePrompt)).await {
                Ok(Ok(ans)) if !is_cancel_reply(&ans) => match RewindMode::parse(&ans) {
                    Some(m) => m,
                    None => {
                        println!("[error] {}", tr(locale, TextKey::RewindInvalidModeErr));
                        let _ = io::stdout().flush();
                        return;
                    }
                },
                _ => {
                    println!("{}", tr(locale, TextKey::RewindCancelled));
                    let _ = io::stdout().flush();
                    return;
                }
            };
            Box::pin(handle_plain_slash(
                SlashCommand::Rewind {
                    target: Some(chosen_target),
                    mode: Some(chosen_mode),
                    force: false,
                },
                controller,
                driver,
                locale,
            ))
            .await;
            return;
        }
        Ok(SlashOutcome::OpenSessionPicker(sessions)) => {
            println!("{}", format_session_picker_plain(&sessions, locale));
            let _ = io::stdout().flush();
            let chosen = match driver.request_line(tr(locale, TextKey::ResumeSelectPrompt)).await {
                Ok(Ok(ans)) if !is_cancel_reply(&ans) => ans.trim().to_owned(),
                _ => {
                    println!("{}", tr(locale, TextKey::ResumeCancelled));
                    let _ = io::stdout().flush();
                    return;
                }
            };
            let target = if let Ok(idx) = chosen.parse::<usize>()
                && idx >= 1
                && idx <= sessions.len()
            {
                sessions[idx - 1].dir.display().to_string()
            } else {
                chosen
            };
            Box::pin(handle_plain_slash(
                SlashCommand::Resume(Some(target)),
                controller,
                driver,
                locale,
            ))
            .await;
            return;
        }
        Ok(SlashOutcome::OpenHistorySearch { query, hits }) => {
            println!("{}", format_history_hits_plain(&hits, query.as_deref(), locale));
            let _ = io::stdout().flush();
            let chosen = match driver.request_line(tr(locale, TextKey::HistoryPlainPrompt)).await {
                Ok(Ok(ans)) if !is_cancel_reply(&ans) => ans.trim().to_owned(),
                _ => {
                    println!("{}", tr(locale, TextKey::HistoryPlainCancelled));
                    let _ = io::stdout().flush();
                    return;
                }
            };
            let target = if let Ok(idx) = chosen.parse::<usize>()
                && idx >= 1
                && idx <= hits.len()
            {
                hits[idx - 1].session_dir.display().to_string()
            } else {
                chosen
            };
            Box::pin(handle_plain_slash(
                SlashCommand::Resume(Some(target)),
                controller,
                driver,
                locale,
            ))
            .await;
            return;
        }
        Ok(SlashOutcome::ClearView) => {
            driver.clear_screen();
            println!("{}", tr(locale, TextKey::ViewCleared));
        }
        Ok(SlashOutcome::ToggleMouse) => {
            println!("{}", tr(locale, TextKey::MouseTuiOnly));
        }
        Ok(SlashOutcome::OpenSetup) => {}
        Ok(SlashOutcome::HistorySynced { notice, entries, .. }) => {
            println!("{notice} ({} transcript entry/entries).", entries.len());
            if is_resume_or_rewind && !entries.is_empty() {
                for entry in entries.iter().rev().take(6).collect::<Vec<_>>().into_iter().rev() {
                    let label = match entry.kind {
                        TranscriptKind::User => "user",
                        TranscriptKind::Assistant { .. } => "assistant",
                        TranscriptKind::Steering { .. } => "steering",
                        _ => continue,
                    };
                    println!("  [{label}] {}", truncate_single_line(&entry.content, 160));
                }
            }
        }
        Ok(SlashOutcome::Exit) => {}
        Err(err) => println!("[error] {err}"),
    }
    let _ = io::stdout().flush();
}
