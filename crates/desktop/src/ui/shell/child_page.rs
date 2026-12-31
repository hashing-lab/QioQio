//! A delegated conversation owns a separate composer, focus and scroll position.
//! It never calls the main composer's submit, slash or attachment paths.
use std::time::Duration;

use super::child_page_events::{format_event_counts, render_child_event, render_demo_transcript};
use super::*;
use crate::domain::ToolStatus;
use crate::state::app_state::child_threads::{ChildEvent, ChildKey, ChildStatus, ChildThread};
use crate::state::app_state::child_transcript::{ExternalChildStatus, is_async_launch_receipt};
use gpui_kit::AppContext as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::input::{InputEvent, Textarea};

pub(super) struct ChildPage {
    pub(super) key: ChildKey,
    input: Entity<TextareaState>,
    scroll: ScrollHandle,
    _subscription: Subscription,
    _poll_task: Option<gpui_kit::Task<()>>,
    event_count: usize,
    last_locale: Locale,
}

impl ChildPage {
    pub(super) fn new(
        key: ChildKey,
        app: &Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<DesktopShell>,
    ) -> Self {
        let store = &app.read(cx).store;
        let locale = store.active_locale();
        let (draft, initial_count, accepts_input) = store
            .children
            .get(&key)
            .map(|c| (c.draft.clone(), c.display_events().len(), c.accepts_input()))
            .unwrap_or_default();
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .submit_on_enter(true)
                .auto_grow(1, 6)
                .placeholder(tr(locale, "Message this subagent", "给这个子代理发消息"));
            input.set_value(draft, window, cx);
            input
        });
        let state = app.clone();
        let owner = key.clone();
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |_, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let value = input.read(cx).value().to_string();
                    state.update(cx, |s, cx| {
                        s.store.edit_child(&owner, value);
                        cx.notify();
                    });
                }
                InputEvent::PressEnter { shift: false, .. } => submit(&state, &owner, cx),
                _ => {}
            },
        );
        let mut page = Self {
            key,
            input,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
            _poll_task: None,
            event_count: initial_count,
            last_locale: locale,
        };
        page.sync(app, window, cx);
        if accepts_input {
            page.input.update(cx, |input, cx| input.focus(window, cx));
        }
        page
    }

    pub(super) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.read(cx).focus_handle(cx).is_focused(window)
    }

    pub(super) fn sync_locale(
        &mut self,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<DesktopShell>,
    ) {
        if self.last_locale != locale {
            self.last_locale = locale;
            self.input.update(cx, |input, cx| {
                input.set_placeholder(
                    tr(locale, "Message this subagent", "给这个子代理发消息"),
                    window,
                    cx,
                );
            });
        }
    }

    pub(super) fn sync(
        &mut self,
        app: &Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<DesktopShell>,
    ) {
        let locale = app.read(cx).store.active_locale();
        self.sync_locale(locale, window, cx);
        let Some((count, is_live, ext_running, draft_empty)) =
            app.read(cx).store.children.get(&self.key).map(|child| {
                let ext_running = child.is_external_running();
                (
                    child.display_events().len(),
                    child.status == ChildStatus::Live || ext_running,
                    ext_running,
                    child.draft.is_empty(),
                )
            })
        else {
            self._poll_task = None;
            return;
        };
        let clear = draft_empty && !self.input.read(cx).value().is_empty();
        if count > self.event_count {
            self.event_count = count;
            if is_live {
                self.scroll.scroll_to_bottom();
            }
        }
        if clear {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.ensure_external_poll(app, window, cx, ext_running);
    }

    fn ensure_external_poll(
        &mut self,
        app: &Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<DesktopShell>,
        running: bool,
    ) {
        if !running {
            self._poll_task = None;
            return;
        }
        if self._poll_task.is_some() {
            return;
        }
        let poll_app = app.clone();
        let poll_key = self.key.clone();
        self._poll_task = Some(window.spawn(cx, async move |cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1_500))
                    .await;
                let keep_going = cx
                    .update(|_, cx| {
                        poll_app.update(cx, |s, cx| {
                            if s.store.active_child() != Some(&poll_key) {
                                return false;
                            }
                            if s.store.refresh_child_transcript(&poll_key) {
                                cx.notify();
                            }
                            s.store
                                .children
                                .get(&poll_key)
                                .is_some_and(ChildThread::is_external_running)
                        })
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    pub(super) fn render(
        &self,
        app: &Entity<AppState>,
        p: &DesktopPalette,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let store = &app.read(cx).store;
        let child = store.children.get(&self.key).expect("selected delegation");
        let log = self.key.entry(store).expect("active work log");
        let locale = store.active_locale();
        let events = child.display_events();
        let ext = child.external.as_ref();
        let ext_running = child.is_external_running();

        // Older records can have a verified completion but no usable child
        // connection. Project that state for display; never enable sending.
        let display_status = if let Some(ext_status) = ext.and_then(|e| e.status) {
            match ext_status {
                ExternalChildStatus::Running => ChildStatus::Live,
                ExternalChildStatus::Completed => ChildStatus::Completed,
                ExternalChildStatus::Failed => ChildStatus::Failed,
            }
        } else {
            match (child.status, log.status) {
                (ChildStatus::Log | ChildStatus::ReadOnly, ToolStatus::Success) => {
                    ChildStatus::Completed
                }
                (
                    ChildStatus::Log | ChildStatus::ReadOnly,
                    ToolStatus::Failed | ToolStatus::Cancelled,
                ) => ChildStatus::Failed,
                (status, _) => status,
            }
        };
        let status = match display_status {
            ChildStatus::Log => tr(locale, "Delegation record", "委派记录"),
            ChildStatus::ReadOnly => tr(locale, "Read-only", "只读"),
            ChildStatus::Live if ext_running => tr(locale, "Running · Read-only", "运行中，只读"),
            ChildStatus::Live if child.is_sending() => tr(locale, "Sending…", "正在发送…"),
            ChildStatus::Live if !child.accepts_input() => {
                tr(locale, "Waiting for the subagent", "等待子代理接收")
            }
            ChildStatus::Live => tr(locale, "Running", "运行中"),
            ChildStatus::Completed => tr(locale, "Completed · Read-only", "已完成，只读"),
            ChildStatus::Failed => tr(locale, "Stopped · Read-only", "已停止，只读"),
            ChildStatus::Disconnected => tr(locale, "Disconnected · Read-only", "连接已断开，只读"),
        };
        // The Developer Tools sample has no session or transport. Its
        // illustrative messages are never mixed with a live transcript.
        let demo = store.is_dev_mode() && log.id.starts_with("inj-tool-child-demo-");
        let active = child.status == ChildStatus::Live;
        let status = if demo && log.status == ToolStatus::Running {
            tr(locale, "Running · Demo", "运行中（演示）")
        } else {
            status
        };
        let step = events.iter().rev().find_map(|event| match event {
            ChildEvent::Step(n) => Some(*n),
            _ => None,
        });
        let (status_id, status_dot) = match display_status {
            ChildStatus::Live => ("child-status-live", p.status_running),
            ChildStatus::Completed => ("child-status-completed", p.success),
            ChildStatus::Failed => ("child-status-stopped", p.danger),
            _ => ("child-status-record", p.text_muted),
        };
        let counts_label = format_event_counts(events, locale);
        let model_badge = ext.and_then(|e| e.model_id.clone());
        let show_refresh = ext.is_some();
        let refresh_app = app.clone();
        let refresh_key = self.key.clone();

        let heading = v_flex()
            .w_full()
            .flex_shrink_0()
            .min_w_0()
            .px_4()
            .pt_4()
            .pb_3()
            .gap_1p5()
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(p.fonts.lg)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(if log.target.is_empty() {
                                log.title.clone()
                            } else {
                                log.target.clone()
                            }),
                    )
                    .when(show_refresh, |row| {
                        let tip = tr(locale, "Refresh subagent transcript", "刷新子代理对话记录");
                        row.child(
                            crate::ui::controls::icon_button(
                                "child-refresh",
                                LucideIcon::RefreshCw,
                                crate::ui::controls::ControlSize::Compact,
                                p,
                            )
                            .accessibility_label(tip)
                            .tooltip(tip)
                            .on_click(move |_, _, cx| {
                                refresh_app.update(cx, |s, cx| {
                                    s.store.refresh_child_transcript(&refresh_key);
                                    cx.notify();
                                });
                            }),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_size(p.fonts.xs)
                    .text_color(p.text_secondary)
                    .child(
                        crate::ui::controls::status_label(status, p.text_secondary, status_dot, p)
                            .id(status_id)
                            .test_support(),
                    )
                    .when_some(model_badge, |row, model| {
                        row.child(div().text_color(p.text_muted).child(format!("· {model}")))
                    })
                    .when_some(step.filter(|_| active), |row, step| {
                        row.child(match locale {
                            Locale::ZhCn => format!("· 第 {step} 步"),
                            Locale::EnUs => format!("· Step {step}"),
                        })
                    })
                    .when_some(counts_label, |row, counts| {
                        row.child(div().text_color(p.text_muted).child(counts))
                    }),
            );

        let mut timeline = v_flex()
            .w_full()
            .max_w(px(820.))
            .min_w_0()
            .gap_3()
            .py_4()
            .flex_shrink_0();
        if demo {
            timeline = timeline.child(render_demo_transcript(locale, log.status, p));
        }
        let last_message = events
            .iter()
            .rposition(|e| matches!(e, ChildEvent::Message { .. }));
        for (index, event) in events.iter().enumerate() {
            if let Some(el) =
                render_child_event(app, &self.key, child, index, event, last_message, p, locale)
            {
                timeline = timeline.child(el);
            }
        }

        let hide_launch_receipt = ext.is_some_and(|e| e.is_async_launch_receipt)
            && !events.is_empty()
            && is_async_launch_receipt(&log.detail_output);

        let result = if hide_launch_receipt {
            None
        } else if !log.detail_output.is_empty() {
            Some(
                serde_json::from_str::<serde_json::Value>(&log.detail_output)
                    .ok()
                    .and_then(|value| value.get("summary")?.as_str().map(str::to_owned))
                    .unwrap_or_else(|| log.detail_output.clone()),
            )
        } else if !demo && !active && !ext_running && !log.summary.is_empty() {
            Some(log.summary.clone())
        } else {
            None
        };
        if let Some(output) = result {
            let duplicate_assistant = events.iter().rev().any(|e| match e {
                ChildEvent::Assistant { text } => text.trim() == output.trim(),
                _ => false,
            });
            if !duplicate_assistant {
                timeline = timeline.child(
                    v_flex()
                        .gap_1()
                        .pt_3()
                        .child(
                            div()
                                .text_size(p.fonts.xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child(tr(locale, "Delegation result", "委派结果")),
                        )
                        .id("child-delegation-result")
                        .min_w_0()
                        .test_support()
                        .child(
                            crate::ui::messages_timeline::code_block::render_selectable_markdown_chunk(
                                app,
                                &format!("child-result-{}", log.id),
                                output,
                                p.fonts.body,
                                p.text_primary,
                                gpui_kit::relative(1.6),
                                p,
                                locale,
                            ),
                        ),
                );
            }
        } else if ext_running {
            timeline = timeline.child(
                div()
                    .pt_2()
                    .text_size(p.fonts.xs)
                    .text_color(p.text_muted)
                    .child(tr(
                        locale,
                        "Subagent is running in background · transcript updates automatically…",
                        "子代理正在后台运行，对话与思考过程会自动刷新…",
                    )),
            );
        } else if !demo && events.is_empty() && !log.summary.is_empty() {
            timeline = timeline.child(log.summary.clone());
        }

        let send = app.clone();
        let owner = self.key.clone();
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let editable = child.accepts_input() && store.workspace_storage_error.is_none();
        let send_label = tr(locale, "Send to subagent", "发送给子代理");
        let feedback = if child.is_sending() && !active {
            Some(tr(
                locale,
                "Delivery unconfirmed. Draft retained.",
                "未确认送达，草稿已保留。",
            ))
        } else if child.rejected {
            Some(tr(
                locale,
                "Message rejected. Try a shorter message.",
                "消息未发送，请缩短内容后再试。",
            ))
        } else if store.workspace_storage_error.is_some() {
            Some(tr(
                locale,
                "Workspace storage unavailable",
                "工作区存储不可用",
            ))
        } else {
            None
        };
        let composer = v_flex()
            .id("child-composer")
            .w_full()
            .min_w_0()
            .bg(p.bg_surface)
            .rounded_lg()
            .border_1()
            .border_color(if editable && focused {
                p.border_focus
            } else {
                p.border_subtle
            })
            .p_2()
            .gap_1()
            .when(
                child.status == ChildStatus::Live || !child.draft.is_empty(),
                |card| {
                    card.child(crate::ui::context_menu::with_textarea_edit_context_menu(
                        Textarea::new(&self.input)
                            .appearance(false)
                            .bordered(false)
                            .readonly(!editable),
                        &self.input,
                        app,
                    ))
                },
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(p.fonts.sm)
                            .text_color(if child.rejected {
                                p.danger
                            } else {
                                p.text_secondary
                            })
                            .when_some(feedback, gpui_kit::ParentElement::child),
                    )
                    .when(child.status == ChildStatus::Live, |row| {
                        row.child(
                            crate::ui::controls::send_button("child-send", LucideIcon::ArrowUp, p)
                                .accessibility_label(send_label)
                                .tooltip(send_label)
                                .disabled(!editable || child.draft.trim().is_empty())
                                .on_click(move |_, _, cx| submit(&send, &owner, cx)),
                        )
                    }),
            )
            .test_support();
        v_flex()
            .id("child-page")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .size_full()
            .overflow_hidden()
            .text_size(p.fonts.body)
            .text_color(p.text_primary)
            .child(heading)
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .id("child-timeline")
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .items_center()
                            .px_4()
                            .child(
                                crate::ui::document_preview::content_fade::Content::Child {
                                    key: self.key.clone(),
                                    expanded: store.child_review_expanded,
                                }
                                .fade(timeline),
                            )
                            .test_support(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
            .when(
                active || !child.draft.is_empty() || feedback.is_some(),
                |panel| {
                    panel.child(
                        v_flex()
                            .flex_shrink_0()
                            .w_full()
                            .items_center()
                            .px_4()
                            .pb_3()
                            .pt_2()
                            .child(composer),
                    )
                },
            )
            .test_support()
    }
}

fn submit(app: &Entity<AppState>, key: &ChildKey, cx: &mut App) {
    app.update(cx, |s, cx| {
        s.store.submit_child(key);
        cx.notify();
    });
}
