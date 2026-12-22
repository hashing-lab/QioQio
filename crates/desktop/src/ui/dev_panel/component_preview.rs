//! Interactive control samples. All state is local to the window; no demo
//! action reads providers, dispatches work, or changes profile settings.

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::{SearchableVec, Select, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    Styled as _, Window, div, px,
};

use crate::domain::ParticipantTag;
use crate::i18n::{Locale, tr};
use crate::theme::DesktopPalette;
use crate::ui::controls::{
    ControlSize, ControlTone, SegmentedOption, action_button, empty_state, icon_button,
    numeric_stepper, segmented_control, status_label, style_surface_card,
};
use crate::ui::motion::{
    SessionDotKind, animate_expand_reveal, animate_message_enter, animate_pulse,
    animate_toast_progress, render_session_status_dot,
};
use crate::ui::room::{render_participant_badge, room_accent_colors};

#[derive(Clone)]
struct Samples {
    toggled: bool,
    checked: bool,
    switched: bool,
    segment: usize,
    count: u8,
    anim_replay_seq: u64,
    reveal_open: bool,
}

impl Default for Samples {
    fn default() -> Self {
        Self {
            toggled: false,
            checked: true,
            switched: false,
            segment: 0,
            count: 16,
            anim_replay_seq: 0,
            reveal_open: true,
        }
    }
}

/// The actual developer-tool contents, also used by the standalone native
/// screenshot fixture. Its palette follows the Desktop's current theme.
#[doc(hidden)]
#[derive(IntoElement)]
pub struct ComponentPreview {
    pub palette: DesktopPalette,
    pub locale: Locale,
}

fn sample_section(title: &str, p: &DesktopPalette) -> gpui_kit::Div {
    style_surface_card(v_flex().w_full().min_w_0().p_3().gap_2(), p).child(
        div()
            .text_size(p.fonts.sm)
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .child(title.to_owned()),
    )
}

fn sample_row() -> gpui_kit::Div {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .flex_wrap()
        .gap_2()
}

fn update(samples: &Entity<Samples>, cx: &mut App, apply: impl FnOnce(&mut Samples)) {
    samples.update(cx, |value, cx| {
        apply(value);
        cx.notify();
    });
}

impl RenderOnce for ComponentPreview {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = &self.palette;
        let locale = self.locale;
        let samples =
            window.use_keyed_state("component-preview-samples", cx, |_, _| Samples::default());
        let input = window.use_keyed_state(
            ("component-preview-input", locale as u32),
            cx,
            |window, cx| {
                InputState::new(window, cx).placeholder(tr(
                    locale,
                    "Type to test focus",
                    "输入文字以试用焦点",
                ))
            },
        );
        let select = window.use_keyed_state(
            ("component-preview-select", locale as u32),
            cx,
            |window, cx| {
                SelectState::new(
                    SearchableVec::new(vec![
                        tr(locale, "Option A", "选项 A"),
                        tr(locale, "Option B", "选项 B"),
                    ]),
                    None,
                    window,
                    cx,
                )
            },
        );
        let v = samples.read(cx).clone();
        let toggle = samples.clone();
        let check = samples.clone();
        let switch = samples.clone();
        let segment = samples.clone();
        let inc = samples.clone();
        let dec = samples.clone();
        let replay = samples.clone();
        let reveal = samples;
        let reduce_motion = cx.reduce_motion();
        let title = tr(locale, "Component preview", "组件预览");
        let toggle_label = tr(locale, "Toggle selection", "切换选中");
        let dialog_label = tr(locale, "Open sample dialog", "打开示例对话框");

        v_flex()
            .id("component-preview")
            .w_full()
            .min_w_0()
            .gap_3()
            .child(
                v_flex().gap_1()
                    .child(div().text_size(p.fonts.lg).font_weight(gpui_kit::FontWeight::SEMIBOLD).child(title))
                    .child(div().text_size(p.fonts.xs).text_color(p.text_muted).child(tr(
                        locale,
                        "Uses your current theme. Samples won’t change settings or sessions.",
                        "跟随当前主题。这里的操作不会更改设置或会话。",
                    ))),
            )
            .child(
                sample_section(tr(locale, "Buttons", "按钮"), p)
                    .children([
                        (ControlSize::Compact, "compact", tr(locale, "Compact", "紧凑")),
                        (ControlSize::Default, "default", tr(locale, "Default", "标准")),
                        (ControlSize::Large, "large", tr(locale, "Large", "大号")),
                    ].into_iter().map(|(size, id, label)| {
                        v_flex().gap_1()
                            .child(div().text_size(p.fonts.micro).text_color(p.text_muted).child(label))
                            .child(sample_row().children([
                                ("primary", tr(locale, "Primary", "主要"), ControlTone::Primary),
                                ("secondary", tr(locale, "Secondary", "次要"), ControlTone::Secondary),
                                ("quiet", tr(locale, "Quiet", "低强调"), ControlTone::Ghost),
                                ("danger", tr(locale, "Danger", "危险"), ControlTone::Danger),
                            ].into_iter().map(|(name, label, tone)| {
                                action_button(gpui_kit::ElementId::Name(format!("preview-button-{id}-{name}").into()), label, tone, size, p)
                            })))
                    }))
                    .child(
                        sample_row()
                            .child(action_button("preview-toggle", toggle_label, ControlTone::Secondary, ControlSize::Compact, p)
                                .selected(v.toggled)
                                .toggled(v.toggled)
                                .on_click(move |_, _, cx| update(&toggle, cx, |s| s.toggled = !s.toggled)))
                            .child(action_button("preview-disabled", tr(locale, "Disabled", "禁用"), ControlTone::Secondary, ControlSize::Compact, p).disabled(true))
                            .child(action_button("preview-loading", tr(locale, "Loading", "加载中"), ControlTone::Secondary, ControlSize::Compact, p).loading(true))
                            .child(icon_button("preview-info", IconName::Info, ControlSize::Compact, p)
                                .accessibility_label(dialog_label)
                                .tooltip(dialog_label)
                                .on_click(move |_, window, cx| {
                                    window.open_dialog(cx, move |dialog, _, _| {
                                        dialog.title(dialog_label).centered().child(
                                            div().id("preview-dialog-content").test_support().child(tr(
                                                locale, "A local sample. Press Escape to dismiss.", "仅供预览，按 Esc 关闭。",
                                            )),
                                        )
                                    });
                                })),
                    ),
            )
            .child(
                sample_section(tr(locale, "Inputs and choices", "输入与选择"), p)
                    .child(Input::new(&input).small())
                    .child(div().min_w_0().id("preview-select").test_support().child(
                        Select::new(&select).id("preview-select-control").small().w_full()
                            .placeholder(tr(locale, "Select a sample", "选择示例")),
                    ))
                    .child(
                        sample_row()
                            .child(Checkbox::new("preview-check").checked(v.checked)
                                .label(tr(locale, "Checkbox", "复选框"))
                                .on_click(move |value, _, cx| update(&check, cx, |s| s.checked = *value)))
                            .child(Switch::new("preview-switch").checked(v.switched)
                                .label(tr(locale, "Switch", "开关"))
                                .on_change(move |value, _, cx| update(&switch, cx, |s| s.switched = *value))),
                    )
                    .child(
                        sample_row()
                            .child(segmented_control(
                                "preview-segments",
                                vec![
                                    SegmentedOption { id: "preview-segment-a".into(), label: tr(locale, "Name", "名称").into(), icon: None },
                                    SegmentedOption { id: "preview-segment-b".into(), label: tr(locale, "Content", "内容").into(), icon: None },
                                ],
                                v.segment, ControlSize::Compact, p,
                                move |choice, _, cx| update(&segment, cx, |s| s.segment = choice),
                            ))
                            .child(numeric_stepper(
                                "preview-stepper", format!("{} px", v.count), v.count > 14, v.count < 20, p,
                                move |_, cx| update(&dec, cx, |s| s.count = s.count.saturating_sub(1).max(14)),
                                move |_, cx| update(&inc, cx, |s| s.count = s.count.saturating_add(1).min(20)),
                            )),
                    ),
            )
            .child(
                sample_section(tr(locale, "Feedback", "状态与反馈"), p)
                    .child(
                        sample_row()
                            .child(status_label(tr(locale, "Ready", "就绪"), p.success, p.success, p))
                            .child(status_label(tr(locale, "Needs review", "需检查"), p.warning, p.warning, p))
                            .child(status_label(tr(locale, "Failed", "失败"), p.danger, p.danger, p)),
                    )
                    .child(empty_state(tr(locale, "No sample results", "没有示例结果"))),
            )
            .child(
                sample_section(tr(locale, "Motion & Live Indicators", "动效与呼吸灯预览"), p)
                    .child(
                        sample_row()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(render_session_status_dot(SessionDotKind::Running, p.status_running))
                                    .child(div().text_size(p.fonts.xs).text_color(p.text_secondary).child(tr(locale, "Running", "运行中"))),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(render_session_status_dot(SessionDotKind::Waiting, p.session_waiting_accent()))
                                    .child(div().text_size(p.fonts.xs).text_color(p.text_secondary).child(tr(locale, "Waiting", "等待中"))),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(render_session_status_dot(SessionDotKind::Error, p.danger))
                                    .child(div().text_size(p.fonts.xs).text_color(p.text_secondary).child(tr(locale, "Error", "异常"))),
                            )
                            .child(
                                animate_pulse(
                                    h_flex()
                                        .items_center()
                                        .gap_1()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(p.purple_soft)
                                        .child(Icon::new(IconName::Sparkles).size(p.icon(11.0)).text_color(p.purple))
                                        .child(div().text_size(p.fonts.micro).text_color(p.purple).child(tr(locale, "Thinking pulse", "思考呼吸"))),
                                    "preview-thinking-pulse",
                                    0.45,
                                    1600,
                                ),
                            ),
                    )
                    .child(
                        sample_row()
                            .child(
                                action_button(
                                    "preview-replay-motion",
                                    tr(locale, "Replay Entrance", "重播入场动效"),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    p,
                                )
                                .icon(Icon::new(IconName::Play))
                                .on_click(move |_, _, cx| {
                                    update(&replay, cx, |s| s.anim_replay_seq = s.anim_replay_seq.wrapping_add(1));
                                }),
                            )
                            .child(
                                action_button(
                                    "preview-reveal-toggle",
                                    if v.reveal_open {
                                        tr(locale, "Fold Reveal", "收起展开动效")
                                    } else {
                                        tr(locale, "Expand Reveal", "展开披露动效")
                                    },
                                    ControlTone::Ghost,
                                    ControlSize::Compact,
                                    p,
                                )
                                .on_click(move |_, _, cx| {
                                    update(&reveal, cx, |s| s.reveal_open = !s.reveal_open);
                                }),
                            )
                            .child(
                                div()
                                    .text_size(p.fonts.micro)
                                    .text_color(p.text_muted)
                                    .child(if reduce_motion {
                                        tr(locale, "reduce_motion: ON", "减弱动效：已开启")
                                    } else {
                                        tr(locale, "reduce_motion: OFF", "减弱动效：未开启")
                                    }),
                            ),
                    )
                    .child(animate_message_enter(
                        v_flex()
                            .w_full()
                            .rounded_md()
                            .bg(p.bg_code)
                            .border_1()
                            .border_color(p.border_subtle)
                            .pt_2()
                            .gap_1()
                            .child(
                                div()
                                    .px_2p5()
                                    .text_size(p.fonts.xs)
                                    .text_color(p.text_secondary)
                                    .child(match locale {
                                        Locale::ZhCn => format!("消息入场 + Toast 倒计时条（第 {} 次）", v.anim_replay_seq + 1),
                                        Locale::EnUs => format!("Message entrance + Toast countdown (run #{})", v.anim_replay_seq + 1),
                                    }),
                            )
                            .child(animate_toast_progress(
                                p.accent,
                                3200,
                                ElementId::Name(format!("preview-toast-prog-{}", v.anim_replay_seq).into()),
                            )),
                        ElementId::Name(format!("preview-msg-enter-{}", v.anim_replay_seq).into()),
                    ))
                    .when(v.reveal_open, |sec| {
                        sec.child(animate_expand_reveal(
                            div()
                                .id("preview-reveal-body")
                                .w_full()
                                .px_2p5()
                                .py_1p5()
                                .rounded_md()
                                .bg(p.accent_soft)
                                .text_size(p.fonts.xs)
                                .text_color(p.text_primary)
                                .child(tr(
                                    locale,
                                    "Smooth 160ms disclosure reveal container.",
                                    "160ms 平滑展开容器（跟随减弱动效设置）。",
                                ))
                                .test_support(),
                            ElementId::Name(format!("preview-reveal-anim-{}", v.anim_replay_seq).into()),
                        ))
                    }),
            )
            .child(
                sample_section(tr(locale, "Domain Badges & Chips", "业务徽章与状态胶囊"), p)
                    .child(
                        sample_row()
                            .child(render_participant_badge(
                                &ParticipantTag {
                                    member_id: "m-lead".into(),
                                    handle: "lead".into(),
                                    display_name: "Lead".into(),
                                    accent_slot: 0,
                                },
                                "preview-badge-lead",
                                false,
                                p,
                            ))
                            .child(render_participant_badge(
                                &ParticipantTag {
                                    member_id: "m-coder".into(),
                                    handle: "coder".into(),
                                    display_name: "Coder".into(),
                                    accent_slot: 1,
                                },
                                "preview-badge-coder",
                                false,
                                p,
                            ))
                            .child(render_participant_badge(
                                &ParticipantTag {
                                    member_id: "m-reviewer".into(),
                                    handle: "reviewer".into(),
                                    display_name: "Reviewer".into(),
                                    accent_slot: 2,
                                },
                                "preview-badge-reviewer",
                                false,
                                p,
                            )),
                    )
                    .child(
                        sample_row()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(p.accent_soft)
                                    .text_size(p.fonts.micro)
                                    .text_color(p.accent)
                                    .child(Icon::new(IconName::CalendarClock).size(p.icon(11.0)).text_color(p.accent))
                                    .child(tr(locale, "Scheduled · 09:00", "定时触发 · 09:00")),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(p.bg_code)
                                    .border_1()
                                    .border_color(p.border_subtle)
                                    .text_size(p.fonts.micro)
                                    .text_color(p.text_secondary)
                                    .child(tr(locale, "Compacted 148k→19k", "已压缩 148k→19k")),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(p.diff_add_bg)
                                    .text_size(p.fonts.micro)
                                    .text_color(p.diff_add_fg)
                                    .child("+128"),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(p.diff_del_bg)
                                    .text_size(p.fonts.micro)
                                    .text_color(p.diff_del_fg)
                                    .child("-24"),
                            ),
                    ),
            )
            .child(
                sample_section(tr(locale, "Theme Palette & Room Accents", "主题色板与多智能体色槽"), p)
                    .child(
                        sample_row().children(
                            [
                                ("accent", p.accent),
                                ("running", p.status_running),
                                ("success", p.success),
                                ("warning", p.warning),
                                ("danger", p.danger),
                                ("purple", p.purple),
                            ]
                            .into_iter()
                            .map(|(name, color)| {
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(p.bg_code)
                                    .child(div().size(px(10.0)).rounded_full().bg(color))
                                    .child(div().text_size(p.fonts.micro).text_color(p.text_secondary).child(name))
                            }),
                        ),
                    )
                    .child(
                        sample_row().children((0..6u8).map(|slot| {
                            let c = room_accent_colors(slot, p);
                            h_flex()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py_0p5()
                                .rounded_md()
                                .bg(c.bg)
                                .border_1()
                                .border_color(c.border)
                                .child(div().size(px(8.0)).rounded_full().bg(c.fg))
                                .child(div().text_size(p.fonts.micro).text_color(c.fg).child(format!("slot {slot}")))
                        })),
                    ),
            )
            .child(
                sample_section(tr(locale, "Typography Scale", "字体层级标尺"), p)
                    .child(div().text_size(p.fonts.lg).font_weight(gpui_kit::FontWeight::SEMIBOLD).text_color(p.text_primary).child(tr(locale, "Heading · fonts.lg", "标题 · fonts.lg")))
                    .child(div().text_size(p.fonts.body).text_color(p.text_primary).child(tr(locale, "Body copy · fonts.body — QioQio Native GPUI", "正文排印 · fonts.body — QioQio 原生 GPUI")))
                    .child(div().text_size(p.fonts.sm).text_color(p.text_secondary).child(tr(locale, "Control label · fonts.sm", "控件标签 · fonts.sm")))
                    .child(div().text_size(p.fonts.xs).text_color(p.text_muted).child(tr(locale, "Secondary caption · fonts.xs", "辅助说明 · fonts.xs")))
                    .child(div().text_size(p.fonts.micro).text_color(p.text_muted).child(tr(locale, "Micro badge · fonts.micro", "微徽章 · fonts.micro")))
                    .child(
                        div()
                            .w_full()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(p.bg_code)
                            .font_family(p.mono_font_family)
                            .text_size(p.fonts.code)
                            .text_color(p.text_secondary)
                            .child("fn render() -> impl IntoElement { div() }"),
                    ),
            )
            .test_support()
    }
}
