use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, StatefulInteractiveElement as _, Styled as _, Window, div, px, rgba,
};

use crate::domain::{PresetId, RightDockTab};
use crate::i18n::{LanguagePreference, UiText, t};
use crate::infra::config::DesktopConfig;
use crate::state::AppState;
use crate::theme::{T3Palette, apply_t3_theme};

/// Mac T3 Code-inspired Command Palette & Project Sources modal (Image 2):
/// borderless `← Search...`, rich icon + title + subtitle rows (incl. native
/// `Local folder` directory picker), and bottom `kbd` navigation footer.
pub fn render_command_palette(
    app_state: &Entity<AppState>,
    palette_input: &Entity<InputState>,
    palette: &T3Palette,
    _window: &mut Window,
    cx: &App,
) -> impl IntoElement {
    let store = &app_state.read(cx).store;
    let query = store.command_palette_query.trim().to_ascii_lowercase();
    let threads = store.threads.clone();

    let st_close_bg = app_state.clone();
    let st_back = app_state.clone();
    let st_new_proj = app_state.clone();
    let st_local_dir = app_state.clone();
    let st_git_url = app_state.clone();
    let st_welcome = app_state.clone();
    let st_env = app_state.clone();
    let st_diff = app_state.clone();
    let st_tree = app_state.clone();
    let st_compare = app_state.clone();
    let st_term = app_state.clone();
    let st_dev = app_state.clone();
    let st_lang_zh = app_state.clone();
    let st_lang_en = app_state.clone();
    let locale = store.active_locale();
    let st_theme = app_state.clone();

    div()
        .id("cmd-palette-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000072))
        .flex()
        .items_start()
        .justify_center()
        .pt(px(88.0))
        .on_click(move |_, _, cx| {
            st_close_bg.update(cx, |s, cx| {
                s.store.command_palette_open = false;
                cx.notify();
            });
        })
        .child(crate::ui::motion::animate_modal_card(
            v_flex()
                .id("cmd-palette-card")
                .w(px(560.0))
                .max_h(px(560.0))
                .rounded_2xl()
                .bg(palette.bg_surface_elevated)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .on_click(|_, _, _| {})
                // Borderless `← Search...` header (Image 2)
                .child(
                    h_flex()
                        .px_4()
                        .py_3()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(palette.border_subtle)
                        .child(
                            div()
                                .id("cmd-pal-back")
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    st_back.update(cx, |s, cx| {
                                        s.store.command_palette_open = false;
                                        cx.notify();
                                    });
                                })
                                .child(
                                    Icon::new(LucideIcon::ArrowLeft)
                                        .size(palette.icon(14.0))
                                        .text_color(palette.text_muted),
                                )
                                .test_support(),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(palette_input).small().appearance(false)),
                        ),
                )
                // Scrollable Body
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .p_2p5()
                        .gap_3()
                        .overflow_y_scrollbar()
                        .id("cmd-pal-scroll")
                        // Project Sources (Image 2)
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .px_2p5()
                                        .py_1()
                                        .text_size(palette.fs(11.0))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .child("Sources"),
                                )
                                .child(rich_row(
                                    "src-new",
                                    LucideIcon::FolderPlus,
                                    "New Git project",
                                    "Type a project name above and click to run `git init` in ~/qioqio-projects/",
                                    palette,
                                    move |cx| {
                                        st_new_proj.update(cx, |s, cx| {
                                            let name = s.store.command_palette_query.clone();
                                            s.store.create_new_git_project(&name);
                                            s.store.command_palette_open = false;
                                            s.refresh_live_git_diff(cx);
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "src-local",
                                    LucideIcon::Folder,
                                    "Local folder",
                                    "Browse a folder on disk",
                                    palette,
                                    move |cx| {
                                        let rx = cx.prompt_for_paths(PathPromptOptions {
                                            files: false,
                                            directories: true,
                                            multiple: false,
                                            prompt: Some("Select project folder".into()),
                                        });
                                        let weak = st_local_dir.downgrade();
                                        st_local_dir.update(cx, |s, cx| {
                                            s.store.command_palette_open = false;
                                            cx.notify();
                                        });
                                        cx.spawn(async move |cx| {
                                            if let Ok(Ok(Some(paths))) = rx.await
                                                && let Some(dir) = paths.first()
                                            {
                                                let dir = dir.clone();
                                                let _ = weak.update(cx, |s, cx| {
                                                    s.store.add_project_from_path(&dir);
                                                    s.refresh_live_git_diff(cx);
                                                    cx.notify();
                                                });
                                            }
                                        })
                                        .detach();
                                    },
                                ))
                                .child(rich_row(
                                    "src-git-url",
                                    LucideIcon::Link,
                                    "Clone Git URL / GitHub Repo",
                                    "Type https://..., git@..., or owner/repo above and click to clone",
                                    palette,
                                    move |cx| {
                                        st_git_url.update(cx, |s, cx| {
                                            let raw = s.store.command_palette_query.clone();
                                            s.store.command_palette_open = false;
                                            s.clone_git_repo_live(raw, cx);
                                            cx.notify();
                                        });
                                    },
                                )),
                        )
                        // Quick Actions
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .px_2p5()
                                        .py_1()
                                        .text_size(palette.fs(11.0))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .child("Actions"),
                                )
                                .child(rich_row(
                                    "act-env-check",
                                    LucideIcon::Activity,
                                    "Environment Self-Check & Repair",
                                    "Audit runtime binaries, API keys, ACP agents & CLI tools with one-click fix",
                                    palette,
                                    move |cx| {
                                        st_env.update(cx, |s, cx| {
                                            s.store.primary_mode = crate::state::PrimaryMode::Settings;
                                            s.store.settings_tab = crate::state::SettingsTab::Environment;
                                            s.store.command_palette_open = false;
                                            s.refresh_env_self_check(cx);
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-welcome",
                                    LucideIcon::Sparkles,
                                    "Open Welcome & Agent Setup",
                                    "Configure Claude, Codex, ACP Registry & project import",
                                    palette,
                                    move |cx| {
                                        st_welcome.update(cx, |s, cx| {
                                            s.store.onboarding_open = true;
                                            s.store.command_palette_open = false;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-diff",
                                    LucideIcon::Diff,
                                    "Toggle Diff Review Panel",
                                    "Inspect Tree-sitter highlighted unified/split hunks",
                                    palette,
                                    move |cx| {
                                        st_diff.update(cx, |s, cx| {
                                            s.store.toggle_right_dock(RightDockTab::Diff);
                                            if s.store.right_dock_open
                                                && s.store.right_dock_tab == RightDockTab::Diff
                                            {
                                                s.refresh_live_git_diff(cx);
                                            }
                                            s.store.command_palette_open = false;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-tree",
                                    LucideIcon::GitBranch,
                                    "Toggle Event Tree & Blackboard",
                                    "Inspect thread events.jsonl with Rewind and shared BlackboardStore entries",
                                    palette,
                                    move |cx| {
                                        st_tree.update(cx, |s, cx| {
                                            s.store.toggle_right_dock(RightDockTab::SessionTree);
                                            s.store.command_palette_open = false;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-compare",
                                    LucideIcon::GitPullRequest,
                                    "Compare 2 Agents in Parallel Worktrees",
                                    "Type a task prompt above and click to dispatch 2 isolated worktree threads",
                                    palette,
                                    move |cx| {
                                        st_compare.update(cx, |s, cx| {
                                            let prompt = s.store.command_palette_query.clone();
                                            s.store.command_palette_open = false;
                                            s.spawn_parallel_worktree_compare(prompt, cx);
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-term",
                                    LucideIcon::Terminal,
                                    "Toggle Terminal Drawer",
                                    "Open integrated Alacritty VT100 terminal",
                                    palette,
                                    move |cx| {
                                        st_term.update(cx, |s, cx| {
                                            s.store.terminal_open = !s.store.terminal_open;
                                            s.store.command_palette_open = false;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-dev",
                                    LucideIcon::Bug,
                                    "Toggle Developer Panel",
                                    "Inspect SQLite/TOML/Tracing, Gateway endpoints & live qioqiod",
                                    palette,
                                    move |cx| {
                                        st_dev.update(cx, |s, cx| {
                                            s.store.toggle_right_dock(RightDockTab::DevPanel);
                                            s.store.command_palette_open = false;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-lang-zh",
                                    LucideIcon::Globe,
                                    t(locale, UiText::PaletteSwitchLangZh),
                                    "实时切换界面至简体中文（自动写入 desktop.toml）",
                                    palette,
                                    move |cx| {
                                        st_lang_zh.update(cx, |s, cx| {
                                            s.store.set_language(LanguagePreference::ZhCn);
                                            s.store.command_palette_open = false;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-lang-en",
                                    LucideIcon::Globe,
                                    t(locale, UiText::PaletteSwitchLangEn),
                                    "Switch interface immediately to English (saved to desktop.toml)",
                                    palette,
                                    move |cx| {
                                        st_lang_en.update(cx, |s, cx| {
                                            s.store.set_language(LanguagePreference::EnUs);
                                            s.store.command_palette_open = false;
                                            cx.notify();
                                        });
                                    },
                                ))
                                .child(rich_row(
                                    "act-theme",
                                    LucideIcon::Sun,
                                    "Switch Light / Dark Theme",
                                    "Toggle between T3 Code light zinc & true-black obsidian",
                                    palette,
                                    move |cx| {
                                        let next = st_theme.update(cx, |s, cx| {
                                            s.store.toggle_theme();
                                            s.store.command_palette_open = false;
                                            let m = s.store.config.theme_mode;
                                            cx.notify();
                                            m
                                        });
                                        apply_t3_theme(next, cx);
                                    },
                                )),
                        )
                        // Matching Threads & Presets
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .px_2p5()
                                        .py_1()
                                        .text_size(palette.fs(11.0))
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .text_color(palette.text_muted)
                                        .child(if DesktopConfig::dev_mock_enabled() {
                                            "Threads & Dev Presets"
                                        } else {
                                            "Threads"
                                        }),
                                )
                                .children(
                                    threads
                                        .into_iter()
                                        .filter(|t| {
                                            query.is_empty()
                                                || t.title.to_ascii_lowercase().contains(&query)
                                        })
                                        .take(4)
                                        .map(|t| {
                                            let tid = t.id.clone();
                                            let st = app_state.clone();
                                            rich_row(
                                                &format!("cp-th-{}", t.id),
                                                LucideIcon::MessageSquare,
                                                &t.title,
                                                &format!(
                                                    "{} · {}",
                                                    t.status.label(),
                                                    t.workspace_strategy.short_badge()
                                                ),
                                                palette,
                                                move |cx| {
                                                    let id = tid.clone();
                                                    st.update(cx, |s, cx| {
                                                        s.store.select_thread(&id);
                                                        s.store.command_palette_open = false;
                                                        cx.notify();
                                                    });
                                                },
                                            )
                                        }),
                                )
                                .when(DesktopConfig::dev_mock_enabled(), |col| {
                                    col.children(
                                        PresetId::ALL
                                            .into_iter()
                                            .filter(|p| {
                                                query.is_empty()
                                                    || p.title().to_ascii_lowercase().contains(&query)
                                            })
                                            .take(5)
                                            .map(|preset| {
                                                let st = app_state.clone();
                                                rich_row(
                                                    &format!("cp-pre-{preset:?}"),
                                                    LucideIcon::SlidersHorizontal,
                                                    preset.title(),
                                                    preset.description(),
                                                    palette,
                                                    move |cx| {
                                                        st.update(cx, |s, cx| {
                                                            s.store.apply_preset(preset);
                                                            s.store.command_palette_open = false;
                                                            cx.notify();
                                                        });
                                                    },
                                                )
                                            }),
                                    )
                                }),
                        ),
                )
                // Signature T3 Code bottom keyboard hints footer (Image 2)
                .child(
                    h_flex()
                        .px_4()
                        .py_2p5()
                        .gap_3()
                        .items_center()
                        .border_t_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_surface)
                        .child(kbd_hint("↑↓", "Navigate", palette))
                        .child(kbd_hint("Enter", "Select", palette))
                        .child(kbd_hint("Esc", "Close", palette)),
                )
                .test_support(),
            "anim-cmd-palette-card",
        ))
}

fn rich_row<F: Fn(&mut App) + 'static>(
    id: &str,
    icon: LucideIcon,
    title: &str,
    subtitle: &str,
    palette: &T3Palette,
    on_select: F,
) -> impl IntoElement + use<F> {
    h_flex()
        .id(ElementId::Name(id.to_string().into()))
        .cursor_pointer()
        .px_2p5()
        .py_2()
        .rounded_lg()
        .items_center()
        .gap_3()
        .hover(|s| s.bg(palette.bg_row_hover))
        .on_click(move |_, _, cx| on_select(cx))
        .child(
            div()
                .flex_shrink_0()
                .child(Icon::new(icon).size(palette.icon(16.0)).text_color(palette.text_muted)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(palette.fs(13.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .truncate()
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_size(palette.fs(11.5))
                        .text_color(palette.text_muted)
                        .truncate()
                        .child(subtitle.to_string()),
                ),
        )
}

fn kbd_hint(key: &str, label: &str, palette: &T3Palette) -> gpui_kit::Div {
    h_flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .px_1p5()
                .py(px(1.0))
                .rounded_sm()
                .bg(palette.bg_surface_elevated)
                .border_1()
                .border_color(palette.border)
                .text_size(palette.fs(10.0))
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(palette.text_secondary)
                .child(key.to_string()),
        )
        .child(
            div()
                .text_size(palette.fs(11.0))
                .text_color(palette.text_muted)
                .child(label.to_string()),
        )
}
