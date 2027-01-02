//! Shell construction, state observation and registrations shared by the workspace.

use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::{AppContext as _, Context, Entity, ScrollHandle, Window};

use crate::i18n::{UiText, t, tr};
use crate::state::{AppState, SummaryQuickAddTarget};

use super::DesktopShell;
use super::input_handlers::{PickerInputs, subscribe_composer, subscribe_pickers};

impl DesktopShell {
    pub fn new(app_state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let terminal_focus = cx.focus_handle();
        let font_stepper_focus = cx.focus_handle();
        let code_font_stepper_focus = cx.focus_handle();

        let initial_locale = app_state.read(cx).store.active_locale();
        let settings_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search settings...",
                "搜索设置…",
            ))
        });
        let composer_thread_id = app_state.read(cx).store.active_thread_id.clone();
        let composer_input = cx.new(|cx| {
            let mut input =
                TextareaState::new(window, cx)
                    .submit_on_enter(true)
                    .auto_grow(2, 7)
                    .placeholder(crate::i18n::t(
                        initial_locale,
                        crate::i18n::UiText::ComposerPlaceholder,
                    ));
            let draft = app_state
                .read(cx)
                .store
                .composer_draft_content(composer_thread_id.as_deref())
                .cloned();
            if let Some(draft) = draft {
                input.set_value(draft, window, cx);
            }
            input
        });
        let speech_recognizer = app_state.read(cx).store.speech_recognizer.clone();
        let speech_state = cx.new(|cx| {
            gpui_kit::component::speech::SpeechState::new(cx)
                .recognizer(speech_recognizer)
                .system_fallback(false)
                .stop_timeout(std::time::Duration::from_secs(12))
        });
        let palette_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search QioQio",
                "搜索 QioQio",
            ))
        });
        let commit_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "feat(desktop): add QioQio GPUI workspace",
                "提交说明（例如：feat(desktop): 完善功能）",
            ))
        });
        let provider_name_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr(initial_locale, "Provider name", "供应商名称")));
        let provider_url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/v1"));
        let add_provider_key_input = cx.new(|cx| {
            InputState::new(window, cx).masked(true).placeholder(tr(
                initial_locale,
                "Enter a key for this endpoint",
                "输入此地址对应的密钥",
            ))
        });
        let provider_test_model_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Model ID (optional for testing)",
                "模型 ID（仅测试时可留空）",
            ))
        });
        let mut new_limit = || cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(initial_locale, "Auto", "自动"))
        });
        let provider_limits = crate::ui::provider_modal::LimitInputs {
            context: new_limit(),
            output: new_limit(),
        };
        let provider_key_input = cx.new(|cx| {
            InputState::new(window, cx).masked(true).placeholder(tr(
                initial_locale,
                "Paste API key (stored in OS Keychain)",
                "粘贴 API Key（安全存入本机密钥链）",
            ))
        });
        let provider_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t(initial_locale, UiText::ProvidersSearchPlaceholder))
        });
        let oauth_code_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Paste callback URL (http://localhost:1455/...) or code#state",
                "粘贴回调链接 (http://localhost:1455/...) 或授权码 code#state",
            ))
        });
        let dry_run_model_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("api.anthropic.com"));
        let remote_ws_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "ssh://user@host/path or wss://host/ws",
                "ssh://user@host/path 或 wss://host/ws",
            ))
        });
        let remote_ws_token_input = cx.new(|cx| {
            InputState::new(window, cx).masked(true).placeholder(tr(
                initial_locale,
                "Session token (memory-only)",
                "会话令牌（仅保留在内存中）",
            ))
        });
        let saved_relay_url = app_state
            .read(cx)
            .store
            .config
            .remote_hub
            .effective_relay_url();
        let remote_relay_url_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder(crate::infra::config::DEFAULT_PUBLIC_REMOTE_URL);
            st.set_value(saved_relay_url, window, cx);
            st
        });
        let blackboard_note_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "e.g. auth/strategy or fact/api_schema",
                "例如 auth/strategy 或 fact/api_schema",
            ))
        });
        let blackboard_value_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Plain text or JSON payload...",
                "输入纯文本或 JSON 载荷…",
            ))
        });
        let blackboard_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Filter keys, values, or authors...",
                "搜索键名、内容或写入者…",
            ))
        });
        let initial_wr = app_state.read(cx).store.config.web_research.clone();
        let research_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Filter sources by title, host, or [n]...",
                "按标题、域名或 [n] 筛选来源…",
            ))
        });
        let research_deepseek_url_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("https://api.deepseek.com/v1");
            if let Some(ref val) = initial_wr.deepseek_search_base_url {
                input.set_value(val.clone(), window, cx);
            }
            input
        });
        let research_searxng_url_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("http://127.0.0.1:8888");
            if let Some(ref val) = initial_wr.searxng_url {
                input.set_value(val.clone(), window, cx);
            }
            input
        });
        let research_custom_url_input = cx.new(|cx| {
            let mut input =
                InputState::new(window, cx).placeholder("https://search.internal/api/query");
            if let Some(ref val) = initial_wr.custom_search_url {
                input.set_value(val.clone(), window, cx);
            }
            input
        });
        let research_blocked_domains_input = cx.new(|cx| {
            let mut input =
                InputState::new(window, cx).placeholder("mail.example.com, internal.corp");
            if !initial_wr.blocked_domains.is_empty() {
                input.set_value(initial_wr.blocked_domains.join(", "), window, cx);
            }
            input
        });
        let initial_web_url = app_state
            .read(cx)
            .store
            .active_web_tab()
            .map(|t| (t.id.clone(), t.url.clone()));
        let web_address_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("https://...");
            if let Some((_, ref url)) = initial_web_url
                && !url.is_empty()
            {
                input.set_value(url.clone(), window, cx);
            }
            input
        });
        let initial_browser_path = app_state
            .read(cx)
            .store
            .config
            .web_viewer
            .custom_browser_path
            .clone();
        let web_custom_browser_path_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "/usr/bin/google-chrome-stable",
                "/usr/bin/google-chrome-stable",
            ));
            if let Some(path) = initial_browser_path {
                input.set_value(path, window, cx);
            }
            input
        });
        let web_profile_dir = app_state.read(cx).store.web_profile_dir();
        let wk_webview_host =
            crate::infra::web_viewer_macos::WkWebViewHost::new(web_profile_dir);
        let web_viewport_focus = cx.focus_handle();
        let web_viewport_bounds = std::rc::Rc::new(std::cell::RefCell::new(None));
        let web_clear_flag = std::rc::Rc::new(std::cell::Cell::new(false));
        let model_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search models...",
                "搜索模型…",
            ))
        });
        let ui_font_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search fonts...",
                "搜索字体…",
            ))
        });
        let modules_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Filter M01–M18...",
                "搜索模块 M01–M18…",
            ))
        });
        let skills_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search skills...",
                "搜索 Skill…",
            ))
        });
        let mcp_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search MCP servers...",
                "搜索 MCP 服务器…",
            ))
        });
        let file_tree_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t(initial_locale, UiText::FileTreeSearchPlaceholder))
        });
        let diff_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t(initial_locale, UiText::DiffFilterPlaceholder))
        });
        let diff_review_note_input = cx.new(|cx| InputState::new(window, cx));
        let trace_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search call trace content...",
                "搜索调用轨迹内容...",
            ))
        });
        let thread_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search in conversation...",
                "在当前对话中搜索…",
            ))
        });
        let fact_cloud_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search symbols, claims, surfaces, untested gaps...",
                "搜索符号、声明、Surface 路径或未覆盖缺口…",
            ))
        });
        let fact_cloud_version_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Target version (drift check)",
                "目标版本（触发漂移预警）",
            ))
        });
        let assets_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search titles, tags or attr:key=value",
                "搜索标题、标签或 attr:key=value",
            ))
        });
        let summary_quick_add_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Add item and press Enter...",
                "输入内容并回车添加…",
            ))
        });
        let schedule_nl_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Check the build every weekday at 9 am",
                "例如，每个工作日早上 9 点检查构建状态",
            ))
        });
        let schedule_title_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "e.g. Nightly test sweep",
                "例如：每日测试巡检",
            ))
        });
        let schedule_trigger_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "e.g. 30m or 0 9 * * 1-5",
                "例如：30m 或 0 9 * * 1-5",
            ))
        });
        let schedule_prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(3, 7).placeholder(tr(
                initial_locale,
                "What should the agent do each time?",
                "每次运行时，Agent 需要做什么？",
            ))
        });
        let schedule_max_runs_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Unlimited",
                "不限次数",
            ))
        });
        let project_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search projects...",
                "搜索项目",
            ))
        });
        let branch_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "Search branches or Worktrees...",
                "搜索分支或 Worktree…",
            ))
        });
        let new_branch_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                initial_locale,
                "e.g. feat/new-branch",
                "例如：feat/new-branch",
            ))
        });

        let mut subs = Vec::new();

        subs.push(cx.observe_in(&app_state, window, |this, app, window, cx| {
            let store = &app.read(cx).store;
            if store.active_child() != this.child_page.as_ref().map(|page| &page.key) {
                let leaving_focused_child = this
                    .child_page
                    .take()
                    .is_some_and(|page| page.is_focused(window, cx));
                if let Some(key) = store.active_child().cloned() {
                    this.child_page = Some(super::child_page::ChildPage::new(key, &app, window, cx));
                } else if leaving_focused_child
                    && !store.right_dock_open
                    && store.primary_mode == crate::state::PrimaryMode::Workspace
                {
                    this.composer_input.update(cx, |input, cx| input.focus(window, cx));
                }
            } else if let Some(page) = &mut this.child_page {
                page.sync(&app, window, cx);
            }
            let store = &app.read(cx).store;
            if store.active_thread_id != this.composer_thread_id {
                this.composer_thread_id = store.active_thread_id.clone();
                let draft = store
                    .composer_draft_content(this.composer_thread_id.as_deref())
                    .cloned().unwrap_or_else(|| gpui_kit::base::input::InputContent::new(""));
                // set_value also clears undo history so Ctrl+Z in the new session cannot expose a
                // previous session's draft, even when the current text happens to be blank.
                this.composer_input
                    .update(cx, |input, cx| input.set_value(draft, window, cx));
                // The Files search belongs to the same session as the dock's file list.
                this.file_tree_search_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            cx.notify();
        }));

        // Bind a freshly entered key to the displayed origin, never to a brand preset.
        for input in [
            &provider_url_input,
            &add_provider_key_input,
            &provider_test_model_input,
            &provider_limits.context,
            &provider_limits.output,
            &provider_name_input,
        ] {
            subs.push(cx.subscribe_in(
                input,
                window,
                |this, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        if input == &this.provider_test_model_input {
                            let model = input.read(cx).value();
                            let store = &this.app_state.read(cx).store;
                            if let Some(id) = &store.editing_provider_id
                                && let Some(provider) = store.live_providers.iter().find(|p| &p.id == id)
                                && !provider.model_limits.is_empty()
                            {
                                let saved = provider.model_limits.get(model.trim()).copied().unwrap_or_default();
                                this.provider_limits.load(saved, window, cx);
                            }
                        }
                        let url = this.provider_url_input.read(cx).value();
                        let origin = crate::ui::provider_modal::origin(url.as_ref());
                        let url_changed = input == &this.provider_url_input;
                        let key_changed = input == &this.add_provider_key_input;
                        let clear_key = this.app_state.update(cx, |s, cx| {
                            let store = &mut s.store;
                            store.invalidate_provider_probe();
                            let clear = url_changed && (origin.is_none() || store.provider_key_origin != origin);
                            if clear {
                                store.provider_key_origin = None;
                            } else if key_changed {
                                store.provider_key_origin = origin;
                            }
                            cx.notify();
                            clear
                        });
                        if clear_key && !this.add_provider_key_input.read(cx).value().is_empty() {
                            this.add_provider_key_input.update(cx, |i, cx| i.set_value("", window, cx));
                        }
                    }
                    cx.notify();
                },
            ));
        }

        let st_set_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &settings_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_set_search.update(cx, |s, cx| {
                        s.store.settings_search_query = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_remote_ws = app_state.clone();
        subs.push(cx.subscribe_in(
            &remote_ws_url_input,
            window,
            move |_, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    st_remote_ws.update(cx, |_, cx| cx.notify());
                }
            },
        ));

        let st_mod_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &modules_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_mod_search.update(cx, |s, cx| {
                        s.store.modules_search_query = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_skills_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &skills_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_skills_search.update(cx, |s, cx| {
                        s.store.skills_search_query = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_mcp_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &mcp_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_mcp_search.update(cx, |s, cx| {
                        s.store.mcp_search_query = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_ft_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &file_tree_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_ft_search.update(cx, |s, cx| {
                        s.store.file_tree_search = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_bb_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &blackboard_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_bb_search.update(cx, |s, cx| {
                        s.store.blackboard_ui.search_query = val;
                        cx.notify();
                    });
                }
            },
        ));

        let st_diff_filter = app_state.clone();
        subs.push(cx.subscribe_in(
            &diff_filter_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let val = input.read(cx).value().to_string();
                    st_diff_filter.update(cx, |s, cx| {
                        s.store.diff_filter = val;
                        cx.notify();
                    });
                }
            },
        ));

        let composer_popup_scroll = subscribe_composer(
            &app_state,
            &composer_input,
            &focus_handle,
            &mut subs,
            window,
            cx,
        );

        let st_pal = app_state.clone();
        let palette_scroll = ScrollHandle::new();
        let palette_scroll_on_query = palette_scroll.clone();
        subs.push(cx.subscribe_in(
            &palette_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    palette_scroll_on_query.set_offset(Default::default());
                    st_pal.update(cx, |s, cx| {
                        s.store.command_palette_query = q;
                        s.store.command_palette_selected = 0;
                        cx.notify();
                    });
                }
            },
        ));

        subscribe_pickers(
            &app_state,
            PickerInputs {
                model_search: &model_search_input,
                branch_search: &branch_search_input,
                new_branch: &new_branch_input,
                font_search: &ui_font_search_input,
            },
            &mut subs,
            window,
            cx,
        );

        let st_proj_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &project_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_proj_search.update(cx, |s, cx| {
                        s.store.project_switcher_query = q;
                        cx.notify();
                    });
                }
            },
        ));

        let st_prov_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &provider_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_prov_search.update(cx, |s, cx| {
                        s.store.provider_search_query = q;
                        cx.notify();
                    });
                }
            },
        ));

        let st_trace_search = app_state.clone();
        let st_research_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &research_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_research_search.update(cx, |s, cx| {
                        s.store.research_ui.search_query = q;
                        cx.notify();
                    });
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &trace_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let q = input.read(cx).value().to_string();
                    st_trace_search.update(cx, |s, cx| {
                        s.store.set_call_trace_search_query(q);
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { secondary, shift } => {
                    let delta = if *shift || *secondary { -1 } else { 1 };
                    st_trace_search.update(cx, |s, cx| {
                        s.store.step_call_trace_search_hit(delta);
                        cx.notify();
                    });
                }
                _ => {}
            },
        ));
        let st_thread_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &thread_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let q = input.read(cx).value().to_string();
                    st_thread_search.update(cx, |s, cx| {
                        s.store.set_thread_search_query(q);
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { secondary, shift } => {
                    let delta = if *shift || *secondary { -1 } else { 1 };
                    st_thread_search.update(cx, |s, cx| {
                        s.store.step_thread_search(delta);
                        cx.notify();
                    });
                }
                _ => {}
            },
        ));

        let st_fc_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &fact_cloud_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_fc_search.update(cx, |s, cx| {
                        s.store.fact_cloud.search_query = q;
                        cx.notify();
                    });
                }
            },
        ));
        let st_fc_ver = app_state.clone();
        subs.push(cx.subscribe_in(
            &fact_cloud_version_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let v = input.read(cx).value().to_string();
                    st_fc_ver.update(cx, |s, cx| {
                        s.store.fact_cloud.target_version = v;
                        cx.notify();
                    });
                }
            },
        ));
        let st_assets_search = app_state.clone();
        subs.push(cx.subscribe_in(
            &assets_search_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    st_assets_search.update(cx, |s, cx| {
                        s.store.set_assets_search_query(q);
                        cx.notify();
                    });
                }
            },
        ));

        subs.push(cx.subscribe_in(
            &web_address_input,
            window,
            move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let val = input.read(cx).value().to_string();
                    this.app_state.update(cx, |s, _| {
                        if let Some(id) = s.store.active_web_tab_id_for_active_thread()
                            && let Some(tab) = s.store.web_tabs.get_mut(&id)
                        {
                            tab.address_bar_draft = val;
                        }
                    });
                }
                InputEvent::PressEnter { .. } => {
                    let raw = input.read(cx).value().to_string();
                    let active_id = this
                        .app_state
                        .read(cx)
                        .store
                        .active_web_tab_id_for_active_thread();
                    if let Some(tab_id) = active_id {
                        this.web_navigate_active(&tab_id, &raw, window, cx);
                    } else if !raw.trim().is_empty() {
                        let res = this.app_state.update(cx, |s, cx| {
                            let res = s
                                .store
                                .open_web_url(&raw, crate::domain::OpenWebTabMode::AlwaysNew);
                            cx.notify();
                            res
                        });
                        if let Ok(tab_id) = res {
                            this.web_navigate_active(&tab_id, &raw, window, cx);
                        }
                    }
                }
                _ => {}
            },
        ));

        let st_sched_nl = app_state.clone();
        subs.push(cx.subscribe_in(
            &schedule_nl_input,
            window,
            move |_, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let text = input.read(cx).value().to_string();
                    if !text.trim().is_empty() {
                        st_sched_nl.update(cx, |s, cx| {
                            if !s.store.schedule_draft.nl_in_flight {
                                s.parse_schedule_nl_draft_live(text, cx);
                            }
                        });
                    }
                }
            },
        ));

        let st_sum_add = app_state.clone();
        subs.push(cx.subscribe_in(
            &summary_quick_add_input,
            window,
            move |_, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let text = input.read(cx).value().to_string();
                    if !text.trim().is_empty() {
                        let mut cleared = false;
                        st_sum_add.update(cx, |s, cx| {
                            let ok = match s.store.summary_expand.quick_add_target {
                                Some(SummaryQuickAddTarget::Task) => {
                                    s.store.add_user_task(&text);
                                    true
                                }
                                Some(SummaryQuickAddTarget::Milestone) => {
                                    s.store.add_milestone(&text);
                                    true
                                }
                                Some(SummaryQuickAddTarget::LiveView) => {
                                    s.add_user_live_view_and_probe(&text, cx)
                                }
                                None => false,
                            };
                            if ok {
                                s.store.summary_expand.quick_add_target = None;
                                cleared = true;
                            }
                            cx.notify();
                        });
                        if cleared {
                            input.update(cx, |i, cx| i.set_value("", window, cx));
                        }
                    }
                }
            },
        ));

        let st_sched_err = app_state.clone();
        for field in [&schedule_title_input, &schedule_trigger_input, &schedule_max_runs_input] {
            let st = st_sched_err.clone();
            subs.push(cx.subscribe_in(
                field,
                window,
                move |_, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        st.update(cx, |s, cx| {
                            if s.store.schedule_draft.error.take().is_some() {
                                cx.notify();
                            }
                        });
                        cx.notify();
                    }
                },
            ));
        }
        {
            let st = st_sched_err.clone();
            subs.push(cx.subscribe_in(
                &schedule_prompt_input,
                window,
                move |_, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        st.update(cx, |s, cx| {
                            if s.store.schedule_draft.error.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                },
            ));
        }

        let enable_schedule_ticker = !app_state.read(cx).store.config.use_in_memory_db;
        if enable_schedule_ticker {
            let weak_sched = app_state.downgrade();
            cx.spawn(async move |_, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(5))
                        .await;
                    let ok = weak_sched.update(cx, |s, cx| {
                        s.tick_schedules_live(cx);
                        s.refresh_mission_snapshot_from_ipc(cx);
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        app_state.update(cx, |s, cx| {
            s.refresh_live_git_diff(cx);
            s.refresh_env_self_check(cx);
            s.refresh_schedules_from_daemon(cx);
            s.refresh_mission_snapshot_from_ipc(cx);
            if s.store.terminal_open {
                s.ensure_active_terminal_pty(cx);
            }
        });

        let st_speech = app_state.clone();
        let inp_speech = composer_input.clone();
        subs.push(cx.subscribe_in(
            &speech_state,
            window,
            move |_this, _speech, event: &gpui_kit::component::speech::SpeechEvent, window, cx| {
                use gpui_kit::base::input::{InputContent, Position};
                use gpui_kit::component::speech::SpeechEvent;

                fn append_preserving_tokens(base: &InputContent, suffix: &str) -> InputContent {
                    if suffix.is_empty() {
                        return base.clone();
                    }
                    let combined = format!("{}{suffix}", base.text());
                    let mut out = InputContent::new(combined);
                    for span in base.tokens() {
                        if let Ok(updated) =
                            out.clone().with_token(span.range(), span.token().clone())
                        {
                            out = updated;
                        }
                    }
                    out
                }

                fn set_content_at_end(
                    inp: &mut TextareaState,
                    content: InputContent,
                    window: &mut Window,
                    cx: &mut gpui_kit::Context<TextareaState>,
                ) {
                    let text = content.text();
                    let last_line = text.bytes().filter(|&b| b == b'\n').count() as u32;
                    let last_col = text
                        .rsplit('\n')
                        .next()
                        .unwrap_or("")
                        .encode_utf16()
                        .count() as u32;
                    inp.set_value(content, window, cx);
                    inp.set_cursor_position(Position::new(last_line, last_col), window, cx);
                }

                match event {
                    SpeechEvent::Started => {
                        let pre_draft = inp_speech.read(cx).content();
                        st_speech.update(cx, |s, cx| {
                            s.store.speech_recording_started_at = Some(std::time::Instant::now());
                            s.store.speech_partial_preview.clear();
                            s.store.speech_pre_record_draft = Some(pre_draft);
                            s.store.speech_popover_open = false;
                            s.store.context_popover_open = false;
                            s.store.dismiss_composer_popup();
                            cx.notify();
                        });
                    }
                    SpeechEvent::Partial(text) => {
                        let cleaned = crate::infra::speech::clean_transcript_text(text.as_ref());
                        let base = st_speech
                            .read(cx)
                            .store
                            .speech_pre_record_draft
                            .clone()
                            .unwrap_or_else(|| inp_speech.read(cx).content());
                        let piece =
                            crate::infra::speech::join_composer_transcript(base.text(), &cleaned);
                        let live_content = append_preserving_tokens(&base, &piece);
                        inp_speech.update(cx, |inp, cx| {
                            set_content_at_end(inp, live_content, window, cx);
                        });
                        st_speech.update(cx, |s, cx| {
                            s.store.speech_partial_preview = cleaned;
                            cx.notify();
                        });
                    }
                    SpeechEvent::Final(text) => {
                        let base = st_speech.update(cx, |s, cx| {
                            s.store.speech_recording_started_at = None;
                            s.store.speech_partial_preview.clear();
                            let prev = s.store.speech_pre_record_draft.take();
                            cx.notify();
                            prev
                        });
                        let base = base.unwrap_or_else(|| inp_speech.read(cx).content());
                        let piece = crate::infra::speech::join_composer_transcript(
                            base.text(),
                            text.as_ref(),
                        );
                        let final_content = append_preserving_tokens(&base, &piece);
                        inp_speech.update(cx, |inp, cx| {
                            set_content_at_end(inp, final_content.clone(), window, cx);
                            inp.focus(window, cx);
                        });
                        st_speech.update(cx, |s, cx| {
                            let tid = s.store.active_thread_id.clone();
                            s.store.set_composer_draft_content(tid, final_content);
                            cx.notify();
                        });
                    }
                    SpeechEvent::Cancelled => {
                        let restored = st_speech.update(cx, |s, cx| {
                            s.store.speech_recording_started_at = None;
                            s.store.speech_partial_preview.clear();
                            let prev = s.store.speech_pre_record_draft.take();
                            cx.notify();
                            prev
                        });
                        if let Some(prev) = restored {
                            inp_speech.update(cx, |inp, cx| {
                                set_content_at_end(inp, prev.clone(), window, cx);
                                inp.focus(window, cx);
                            });
                            st_speech.update(cx, |s, cx| {
                                let tid = s.store.active_thread_id.clone();
                                s.store.set_composer_draft_content(tid, prev);
                                cx.notify();
                            });
                        }
                    }
                    SpeechEvent::Error(err) => {
                        let restored = st_speech.update(cx, |s, cx| {
                            s.store.speech_recording_started_at = None;
                            s.store.speech_partial_preview.clear();
                            let prev = s.store.speech_pre_record_draft.take();
                            let locale = s.store.active_locale();
                            let (title, detail) =
                                crate::infra::speech::describe_speech_error(err, locale);
                            s.store.push_toast(crate::domain::ToastLevel::Error, title, detail);
                            cx.notify();
                            prev
                        });
                        if let Some(prev) = restored {
                            inp_speech.update(cx, |inp, cx| {
                                set_content_at_end(inp, prev, window, cx);
                            });
                        }
                    }
                }
            },
        ));

        focus_handle.focus(window, cx);

        Self {
            app_state,
            focus_handle,
            right_dock_toggle_focus: cx.focus_handle(),
            right_dock_add_focus: cx.focus_handle(),
            terminal_focus,
            font_stepper_focus,
            code_font_stepper_focus,
            timeline_scroll: ScrollHandle::new(),
            sidebar_scroll: Default::default(),
            right_tabs_scroll: ScrollHandle::new(),
            page_motion: Default::default(),
            last_dock_selection: None,
            terminal_tabs_scroll: ScrollHandle::new(),
            last_terminal_tab: None,
            terminal_scroll: ScrollHandle::new(),
            trace_stream_scroll: ScrollHandle::new(),
            composer_popup_scroll,
            settings_search_input,
            composer_input,
            speech_state,
            child_page: None,
            composer_thread_id,
            session_rings: Default::default(),
            welcome_rings: None,
            last_ring_turn: None,
            palette_input,
            palette_focus_scope: cx.focus_handle().tab_stop(false),
            palette_scroll,
            commit_input,
            provider_name_input,
            provider_url_input,
            add_provider_key_input,
            provider_test_model_input,
            provider_limits,
            provider_key_input,
            provider_search_input,
            oauth_code_input,
            dry_run_model_input,
            remote_ws_url_input,
            remote_ws_token_input,
            remote_relay_url_input,
            blackboard_note_input,
            blackboard_value_input,
            blackboard_search_input,
            research_sources_scroll: ScrollHandle::new(),
            research_sources_thread: None,
            research_search_input,
            research_deepseek_url_input,
            research_searxng_url_input,
            research_custom_url_input,
            research_blocked_domains_input,
            web_address_input,
            web_custom_browser_path_input,
            web_viewport_focus,
            web_viewport_bounds,
            wk_webview_host,
            web_snapshot_cache: std::collections::HashMap::new(),
            web_last_synced_url: initial_web_url,
            web_wk_navigated_urls: std::collections::HashMap::new(),
            web_pump_active: false,
            web_clear_flag,
            model_search_input,
            project_search_input,
            branch_search_input,
            new_branch_input,
            ui_font_search_input,
            modules_search_input,
            skills_search_input,
            mcp_search_input,
            file_tree_search_input,
            diff_filter_input,
            diff_review_note_input,
            trace_search_input,
            thread_search_input,
            fact_cloud_search_input,
            fact_cloud_version_input,
            assets_search_input,
            summary_quick_add_input,
            schedule_nl_input,
            schedule_title_input,
            schedule_trigger_input,
            schedule_prompt_input,
            schedule_max_runs_input,
            last_applied_theme: None,
            last_applied_font_size: None,
            last_applied_code_font: None,
            last_applied_ui_typography: None,
            cached_optical_text_metrics: crate::theme::OpticalTextMetrics::default(),
            last_applied_locale: Some(initial_locale),
            last_command_palette_open: false,
            quick_search_composer_origin: None,
            last_thread_search_open: false,
            thread_search_composer_origin: None,
            last_thread_search_scroll_seq: 0,
            last_thread_search_input_sync_seq: 0,
            last_model_picker_open: false,
            last_project_switcher_open: false,
            last_branch_switcher_open: false,
            last_branch_create_mode: false,
            last_composer_ghost_active: false,
            last_terminal_open: false,
            panel_motion: Default::default(),
            last_terminal_output_seq: 0,
            last_terminal_scroll_y: 0.0,
            last_terminal_max_y: 0.0,
            terminal_smooth_scroll: None,
            terminal_scroll_follow_pending: false,
            last_timeline_thread_id: None,
            last_timeline_content_sig: (0, 0, 0, 0, false),
            last_timeline_scroll_y: 0.0,
            last_timeline_max_y: 0.0,
            timeline_auto_follow: true,
            timeline_smooth_scroll: None,
            timeline_scroll_follow_pending: false,
            research_smooth_scroll: None,
            last_research_scroll_y: 0.0,
            last_terminal_grid_size: None,
            last_ui_font_picker_target: None,
            last_summary_quick_add: None,
            scheduled_toast_ids: std::collections::HashSet::new(),
            _subscriptions: subs,
        }
    }
}
