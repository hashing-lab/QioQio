//! A delegated conversation owns a separate composer, focus and scroll position.
//! It never calls the main composer's submit, slash or attachment paths.
use super::*;
use crate::state::app_state::child_threads::{ChildEvent, ChildKey, ChildStatus};
use gpui_kit::AppContext as _;
use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea};
use gpui_kit::component::{Disableable as _, Sizable as _};

pub(super) struct ChildPage {
    pub(super) key: ChildKey,
    input: Entity<TextareaState>,
    scroll: ScrollHandle,
    _subscription: Subscription,
    event_count: usize,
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
        let draft = store
            .children
            .get(&key)
            .map(|c| c.draft.clone())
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
            event_count: 0,
        };
        page.sync(app, window, cx);
        if app
            .read(cx)
            .store
            .children
            .get(&page.key)
            .is_some_and(|c| c.accepts_input())
        {
            page.input.update(cx, |input, cx| input.focus(window, cx));
        }
        page
    }

    pub(super) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.read(cx).focus_handle(cx).is_focused(window)
    }

    pub(super) fn sync(
        &mut self,
        app: &Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<DesktopShell>,
    ) {
        let Some(child) = app.read(cx).store.children.get(&self.key) else {
            return;
        };
        let count = child.events.len();
        let clear = child.draft.is_empty() && !self.input.read(cx).value().is_empty();
        if count > self.event_count {
            self.event_count = count;
            self.scroll.scroll_to_bottom();
        }
        if clear {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    pub(super) fn render(
        &self,
        app: &Entity<AppState>,
        p: &DesktopPalette,
        window: &Window,
        cx: &App,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        let store = &app.read(cx).store;
        let child = store.children.get(&self.key).expect("selected delegation");
        let log = self.key.entry(store).expect("active work log");
        let locale = store.active_locale();
        let status = match child.status {
            ChildStatus::Log => tr(locale, "Delegation record", "委派记录"),
            ChildStatus::ReadOnly => tr(locale, "Read-only", "只读"),
            ChildStatus::Live if child.is_sending() => tr(locale, "Sending…", "正在发送…"),
            ChildStatus::Live if !child.accepts_input() => {
                tr(locale, "Waiting for the subagent", "等待子代理接收")
            }
            ChildStatus::Live => tr(locale, "Running", "运行中"),
            ChildStatus::Completed => tr(locale, "Completed · Read-only", "已完成，只读"),
            ChildStatus::Failed => tr(locale, "Stopped · Read-only", "已停止，只读"),
            ChildStatus::Disconnected => tr(locale, "Disconnected · Read-only", "连接已断开，只读"),
        };
        let active = child.status == ChildStatus::Live;
        let step = child.events.iter().rev().find_map(|event| match event {
            ChildEvent::Step(n) => Some(*n),
            _ => None,
        });
        let status_dot = match child.status {
            ChildStatus::Live => p.status_running,
            ChildStatus::Completed => p.success,
            ChildStatus::Failed => p.danger,
            _ => p.text_muted,
        };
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
                div()
                    .text_size(p.fonts.lg)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(if log.target.is_empty() {
                        log.title.clone()
                    } else {
                        log.target.clone()
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .text_size(p.fonts.xs)
                    .text_color(p.text_secondary)
                    .child(div().size_1p5().rounded_full().bg(status_dot))
                    .child(status)
                    .when_some(step.filter(|_| active), |row, step| {
                        row.child(match locale {
                            Locale::ZhCn => format!("· 第 {step} 步"),
                            Locale::EnUs => format!("· Step {step}"),
                        })
                    }),
            );
        let mut timeline = v_flex().w_full().min_w_0().gap_3().py_4().flex_shrink_0();
        let last_message = child
            .events
            .iter()
            .rposition(|e| matches!(e, ChildEvent::Message { .. }));
        for (index, event) in child.events.iter().enumerate() {
            timeline = match event {
                ChildEvent::Tool { name, failed } => {
                    let display_name = match name.as_str() {
                        "read" => tr(locale, "Read file", "读取文件"),
                        "write" => tr(locale, "Write file", "写入文件"),
                        _ => name.as_str(),
                    };
                    let status = if *failed {
                        tr(locale, "Failed", "失败")
                    } else {
                        tr(locale, "Completed", "已完成")
                    };
                    timeline.child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .text_size(p.fonts.xs)
                            .text_color(if *failed { p.danger } else { p.text_secondary })
                            .child(
                                Icon::new(if *failed {
                                    LucideIcon::CircleAlert
                                } else {
                                    LucideIcon::Check
                                })
                                .size(p.controls.icon_sm),
                            )
                            .child(format!("{display_name} · {status}")),
                    )
                }
                // Generic step numbers are shown once in the heading. The
                // timeline keeps the actual activity, messages and receipts.
                ChildEvent::Step(_) => timeline,
                ChildEvent::Message { text, received } => {
                    let receipt = if *received {
                        tr(locale, "Received by subagent", "子代理已接收")
                    } else if child.status == ChildStatus::Live {
                        tr(locale, "Queued in subagent session", "已进入子会话队列")
                    } else {
                        tr(locale, "Queued · Receipt unconfirmed", "已入队，未确认接收")
                    };
                    timeline.child(
                        v_flex()
                            .w_full()
                            .items_end()
                            .gap_1()
                            .child(
                                div()
                                    .max_w_full()
                                    .bg(p.bg_message_user)
                                    .rounded_lg()
                                    .px_3()
                                    .py_2()
                                    .child(text.clone()),
                            )
                            .child(
                                div()
                                    .text_size(p.fonts.xs)
                                    .text_color(p.text_muted)
                                    .child(receipt)
                                    .map(|label| {
                                        if *received && last_message == Some(index) {
                                            label
                                                .id("child-received")
                                                .test_support()
                                                .into_any_element()
                                        } else {
                                            label.into_any_element()
                                        }
                                    }),
                            ),
                    )
                }
            };
        }
        if !log.detail_output.is_empty() {
            let output = serde_json::from_str::<serde_json::Value>(&log.detail_output)
                .ok()
                .and_then(|value| value.get("summary")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| log.detail_output.clone());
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
                    .child(output),
            );
        } else if child.events.is_empty() && !log.summary.is_empty() {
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
                    card.child(
                        Textarea::new(&self.input)
                            .appearance(false)
                            .bordered(false)
                            .readonly(!editable),
                    )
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
                            .when_some(feedback, |label, notice| label.child(notice)),
                    )
                    .when(child.status == ChildStatus::Live, |row| {
                        row.child(
                            Button::new("child-send")
                                .primary()
                                .with_size(gpui_kit::component::Size::Size(p.controls.default_h))
                                .rounded(ButtonRounded::Size(p.controls.default_h))
                                .p_0()
                                .icon(Icon::new(LucideIcon::ArrowUp))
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
                            .child(timeline)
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
    }
}

fn submit(app: &Entity<AppState>, key: &ChildKey, cx: &mut App) {
    app.update(cx, |s, cx| {
        s.store.submit_child(key);
        cx.notify();
    });
}
