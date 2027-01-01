use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Selectable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, BoxShadow, ElementId, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px, rgba,
};

use crate::theme::{CodeThemePalette, DesktopPalette};

mod quiet_copy;
mod scroll_fade;
pub use quiet_copy::{QuietCopyButton, QuietCopyIcon};
pub(crate) use scroll_fade::scroll_bottom_fade;

/// Unified sizing tiers for QioQio desktop controls, scaled gently with `palette.controls`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlSize {
    Compact,
    Default,
    Large,
}

/// Semantic visual hierarchy for buttons without ad-hoc outline box noise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlTone {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// Applies optical vertical centering to a single-line text element paired with icons in a flex row.
///
/// GPUI computes baselines via `padding_top = (line_height - ascent - descent) / 2`, which causes
/// fonts with tall `hhea.ascent` headroom (notably CJK fallback fonts) to sit slightly below the
/// geometric midline of adjacent SVG icons. Shifting with `relative().top(-dy)` preserves layout
/// bounds and truncation clipping while aligning ink centerlines across Latin & CJK.
#[must_use]
pub fn optical_text_align<E: gpui_kit::Styled>(
    el: E,
    text: &str,
    font_size: Pixels,
    palette: &DesktopPalette,
) -> E {
    let dy = palette.text_optical_y_offset(text, font_size);
    if f32::from(dy).abs() < 0.01 {
        el
    } else {
        el.relative().top(-dy)
    }
}

/// Single-line `div` with calibrated `text_size`, tight `line_height`, and optical vertical
/// centering so adjacent icons share the exact horizontal midline across Latin & CJK text.
#[must_use]
pub fn inline_label(
    text: impl Into<SharedString>,
    font_size: Pixels,
    palette: &DesktopPalette,
) -> gpui_kit::Div {
    let label: SharedString = text.into();
    optical_text_align(
        div()
            .text_size(font_size)
            .line_height(gpui_kit::relative(1.3)),
        label.as_ref(),
        font_size,
        palette,
    )
    .child(label)
}

/// Returns a unified label + tone `Button` built atop `gpui-kit` without `.outline()` or `.xsmall()` squishing.
#[must_use]
pub fn action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: ControlTone,
    size: ControlSize,
    palette: &DesktopPalette,
) -> Button {
    let label_str: SharedString = label.into();
    let font_size = if size == ControlSize::Compact { palette.fonts.xs } else { palette.fonts.sm };
    control_button(id, tone, size, palette)
        .accessibility_label(label_str.clone())
        .child(
            optical_text_align(
                div().min_w_0().whitespace_nowrap().text_ellipsis().text_size(font_size),
                label_str.as_ref(),
                font_size,
                palette,
            )
            .child(label_str),
        )
}

/// Native button chrome for composed content such as navigation rows and
/// non-text triggers. Set an accessible label at the call site.
#[must_use]
pub fn control_button(
    id: impl Into<ElementId>,
    tone: ControlTone,
    size: ControlSize,
    palette: &DesktopPalette,
) -> Button {
    let m = palette.controls;
    let btn = Button::new(id);
    let btn = match tone {
        ControlTone::Primary => btn.primary(),
        ControlTone::Secondary => {
            if palette.is_dark {
                btn.secondary()
                    .border_1()
                    .border_color(palette.dark_secondary_button_border())
            } else {
                btn.secondary()
            }
        }
        ControlTone::Ghost => btn.ghost(),
        ControlTone::Danger => btn.danger(),
    };
    use gpui_kit::component::Size;
    let (height, radius, kit_size) = match size {
        ControlSize::Compact => (m.compact_h, m.radius_sm, Size::Small),
        ControlSize::Default => (m.default_h, m.radius_md, Size::Medium),
        ControlSize::Large => (m.large_h, m.radius_md, Size::Large),
    };
    let button = btn.with_size(kit_size).rounded(ButtonRounded::Size(radius)).h(height);
    match size {
        ControlSize::Compact => button.px_2p5(),
        ControlSize::Default => button.px_3(),
        ControlSize::Large => button.px_4(),
    }
}

/// Composer's primary circular action, shared by parent and child views.
#[must_use]
pub fn send_button(id: impl Into<ElementId>, icon: LucideIcon, palette: &DesktopPalette) -> Button {
    let side = palette.controls.default_h;
    control_button(id, ControlTone::Primary, ControlSize::Default, palette)
        .with_size(gpui_kit::component::Size::Size(side))
        .rounded(ButtonRounded::Size(side))
        .size(side)
        .p_0()
        .icon(Icon::new(icon))
}

/// Returns an icon-only `Ghost` button with balanced square hit area (`compact_h` or `default_h`).
#[must_use]
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    size: ControlSize,
    palette: &DesktopPalette,
) -> Button {
    let m = palette.controls;
    let (side, icon_size) = match size {
        ControlSize::Compact => (m.compact_h, m.icon_sm),
        ControlSize::Default => (m.default_h, m.icon_md),
        ControlSize::Large => (m.large_h, m.icon_md),
    };
    control_button(id, ControlTone::Ghost, size, palette)
        .p_0()
        .size(side)
        .icon(Icon::new(icon).size(icon_size))
}

/// An icon over a tinted row needs its own translucent hover fill. GPUI Kit's
/// normal Ghost uses the row color itself; leave its global theme unchanged.
#[must_use]
pub fn row_icon_button(
    id: impl Into<ElementId>,
    icon: LucideIcon,
    size: ControlSize,
    palette: &DesktopPalette,
    cx: &App,
) -> Button {
    icon_button(id, icon, size, palette).custom(
        ButtonCustomVariant::new(cx)
            .foreground(palette.text_primary)
            .hover(palette.action_hover())
            .active(palette.text_primary.opacity(0.22)),
    )
}

/// Native desktop form/settings Select trigger (`default_h`, subtle border, trailing chevron).
/// Uses `gpui-kit` Default + `.outline()` so native hover, active, open/selected, disabled, and
/// focus ring states flow cleanly from `Theme` tokens.
#[must_use]
pub fn select_trigger(
    id: impl Into<ElementId>,
    leading: Option<AnyElement>,
    label: impl Into<SharedString>,
    min_w: Pixels,
    palette: &DesktopPalette,
) -> Button {
    let m = palette.controls;
    let pal = *palette;
    let label_str: SharedString = label.into();
    Button::new(id)
        .outline()
        .rounded(ButtonRounded::Size(m.radius_md))
        .h(m.default_h)
        .min_w(min_w)
        .px_3()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .when_some(leading, gpui_kit::ParentElement::child)
                        .child(
                            optical_text_align(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(pal.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(pal.text_primary),
                                label_str.as_ref(),
                                pal.fonts.xs,
                                &pal,
                            )
                            .child(label_str),
                        ),
                )
                .child(
                    Icon::new(LucideIcon::ChevronDown)
                        .size(m.chevron_sz)
                        .text_color(pal.text_muted),
                ),
        )
}

/// Borderless Ghost toolbar Select trigger for Composer & Sidebar toolbars (`compact_h`).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn toolbar_select_trigger(
    id: impl Into<ElementId>,
    leading: Option<AnyElement>,
    label: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    tint_bg: Option<Hsla>,
    text_color: Hsla,
    max_w: Option<Pixels>,
    palette: &DesktopPalette,
) -> Button {
    toolbar_trigger_with_indicator(
        id,
        leading,
        label,
        trailing,
        LucideIcon::ChevronDown,
        tint_bg,
        text_color,
        max_w,
        palette,
    )
}

/// Borderless Ghost toolbar Filter/Picker trigger using a double-chevron indicator (`ChevronsUpDown`)
/// to distinguish dropdown filters from section collapse arrows.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn toolbar_filter_trigger(
    id: impl Into<ElementId>,
    leading: Option<AnyElement>,
    label: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    tint_bg: Option<Hsla>,
    text_color: Hsla,
    max_w: Option<Pixels>,
    palette: &DesktopPalette,
) -> Button {
    toolbar_trigger_with_indicator(
        id,
        leading,
        label,
        trailing,
        LucideIcon::ChevronsUpDown,
        tint_bg,
        text_color,
        max_w,
        palette,
    )
}

#[allow(clippy::too_many_arguments)]
fn toolbar_trigger_with_indicator(
    id: impl Into<ElementId>,
    leading: Option<AnyElement>,
    label: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    indicator: LucideIcon,
    tint_bg: Option<Hsla>,
    text_color: Hsla,
    max_w: Option<Pixels>,
    palette: &DesktopPalette,
) -> Button {
    let m = palette.controls;
    let label_str: SharedString = label.into();
    let inner = h_flex()
        .min_w_0()
        .items_center()
        .gap_1p5()
        .when_some(max_w, gpui_kit::Styled::max_w)
        .when_some(leading, gpui_kit::ParentElement::child)
        .child(
            optical_text_align(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(palette.fonts.xs)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(text_color),
                label_str.as_ref(),
                palette.fonts.xs,
                palette,
            )
            .child(label_str),
        )
        .when_some(trailing, gpui_kit::ParentElement::child)
        .child(
            Icon::new(indicator)
                .size(m.chevron_sz)
                .text_color(palette.text_muted),
        );

    Button::new(id)
        .ghost()
        .with_size(gpui_kit::component::Size::Small)
        .rounded(ButtonRounded::Size(m.radius_sm))
        .h(m.compact_h)
        .px_2()
        .when_some(tint_bg, gpui_kit::Styled::bg)
        .child(inner)
}

/// Consistent interactive single-line option row inside Select / Popover dropdown menus.
#[allow(clippy::too_many_arguments)]
pub fn select_menu_row(
    id: impl Into<ElementId>,
    leading: Option<AnyElement>,
    label: impl Into<SharedString>,
    trailing_meta: Option<SharedString>,
    selected: bool,
    mono_font: Option<&'static str>,
    palette: &DesktopPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    bubble_menu_row(
        id,
        leading,
        label,
        trailing_meta,
        None,
        selected,
        mono_font,
        palette,
        on_click,
    )
}

/// Canonical single-line floating-bubble menu row (`min_h = compact_h`, `px(9px)`, `py(4.5px)`,
/// concentric `FLOATING_BUBBLE_ROW_RADIUS`, `fonts.xs` label, muted `fonts.micro` trailing meta,
/// optional hover tooltip, and right-aligned accent checkmark).
#[allow(clippy::too_many_arguments)]
pub fn bubble_menu_row(
    id: impl Into<ElementId>,
    leading: Option<AnyElement>,
    label: impl Into<SharedString>,
    trailing_meta: Option<SharedString>,
    tooltip: Option<String>,
    selected: bool,
    mono_font: Option<&'static str>,
    palette: &DesktopPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let pal = *palette;
    let label_str: SharedString = label.into();
    h_flex()
        .id(id)
        .cursor_pointer()
        .w_full()
        .min_h(pal.controls.compact_h)
        .px(px(9.0))
        .py(px(4.5))
        .gap_2()
        .items_center()
        .map(style_menu_row)
        .bg(if selected {
            pal.bg_row_active
        } else {
            gpui_kit::transparent_black()
        })
        .hover(move |s| s.bg(pal.action_hover()))
        .active(move |s| s.bg(pal.bg_row_active))
        .when_some(tooltip, |row, tip| {
            row.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        })
        .on_click(move |_, window, cx| on_click(window, cx))
        .when_some(leading, gpui_kit::ParentElement::child)
        .child({
            let mut txt = optical_text_align(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .line_height(gpui_kit::relative(1.3))
                    .text_size(pal.fonts.xs)
                    .font_weight(if selected {
                        gpui_kit::FontWeight::SEMIBOLD
                    } else {
                        gpui_kit::FontWeight::NORMAL
                    })
                    .text_color(pal.text_primary),
                label_str.as_ref(),
                pal.fonts.xs,
                &pal,
            )
            .child(label_str);
            if let Some(font) = mono_font {
                txt = txt.font_family(font);
            }
            txt
        })
        .when_some(trailing_meta, |row, meta| {
            row.child(
                optical_text_align(
                    div()
                        .flex_shrink_0()
                        .pl_2()
                        .max_w(px(196.0))
                        .truncate()
                        .line_height(gpui_kit::relative(1.3))
                        .text_size(pal.fonts.micro)
                        .text_color(pal.text_muted),
                    meta.as_ref(),
                    pal.fonts.micro,
                    &pal,
                )
                .child(meta),
            )
        })
        .when(selected, |row| {
            row.child(
                Icon::new(LucideIcon::Check)
                    .size(pal.controls.icon_sm)
                    .text_color(pal.accent),
            )
        })
        .test_support()
        .into_any_element()
}

/// Option descriptor for [`segmented_control`].
pub struct SegmentedOption {
    pub id: ElementId,
    pub label: SharedString,
    pub icon: Option<LucideIcon>,
}

/// Recessed single-track SegmentedControl for mutually exclusive choices.
pub fn segmented_control(
    track_id: impl Into<ElementId>,
    options: Vec<SegmentedOption>,
    selected_index: usize,
    size: ControlSize,
    palette: &DesktopPalette,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let pal = *palette;
    let m = pal.controls;
    let h = match size {
        ControlSize::Compact => m.compact_h,
        ControlSize::Default => m.default_h,
        ControlSize::Large => m.large_h,
    };
    let on_select = std::rc::Rc::new(on_select);
    let inset = px(2.0);
    let item_radius = (m.radius_md - inset).max(px(0.0));

    let active_bg = pal.segmented_active_bg();
    let active_border = pal.segmented_active_border();

    h_flex()
        .id(track_id)
        .h(h)
        .p(inset)
        .gap(px(2.0))
        .items_center()
        .flex_shrink_0()
        .rounded(m.radius_md)
        .bg(pal.bg_row_hover)
        .border_1()
        .border_color(pal.border_subtle)
        .children(options.into_iter().enumerate().map(|(idx, opt)| {
            let active = idx == selected_index;
            let cb = on_select.clone();
            action_button(opt.id, opt.label, ControlTone::Ghost, size, &pal)
                .h_full()
                .rounded(ButtonRounded::Size(item_radius))
                .selected(active)
                .toggled(active)
                .when(active, |b| {
                    b.bg(active_bg)
                        .border_1()
                        .border_color(active_border)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(pal.text_primary)
                })
                .when(!active, |b| b.text_color(pal.text_secondary))
                .when_some(opt.icon, |btn, icon| {
                    btn.icon(Icon::new(icon).size(m.icon_sm))
                })
                .on_click(move |_, window, cx| cb(idx, window, cx))
        }))
        .test_support()
        .into_any_element()
}

/// Joined `[ − | value | + ]` numeric stepper aligned to `palette.controls.default_h`.
pub fn numeric_stepper(
    id_prefix: &str,
    value_label: impl Into<SharedString>,
    can_dec: bool,
    can_inc: bool,
    palette: &DesktopPalette,
    on_dec: impl Fn(&mut Window, &mut App) + 'static,
    on_inc: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    numeric_stepper_with_reset(
        id_prefix,
        value_label,
        can_dec,
        can_inc,
        false,
        "",
        None,
        palette,
        on_dec,
        on_inc,
        |_, _| {},
    )
}

/// Joined `[ − | value | + ]` numeric stepper with optional keyboard focus stepping
/// (`ArrowLeft`/`ArrowDown`/`-`, `ArrowRight`/`ArrowUp`/`+`, `0`/`r` reset) and quiet reset-to-default button.
#[allow(clippy::too_many_arguments)]
pub fn numeric_stepper_with_reset(
    id_prefix: &str,
    value_label: impl Into<SharedString>,
    can_dec: bool,
    can_inc: bool,
    can_reset: bool,
    reset_tooltip: impl Into<SharedString>,
    focus_handle: Option<&FocusHandle>,
    palette: &DesktopPalette,
    on_dec: impl Fn(&mut Window, &mut App) + 'static,
    on_inc: impl Fn(&mut Window, &mut App) + 'static,
    on_reset: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let pal = *palette;
    let m = pal.controls;
    let val: SharedString = value_label.into();
    let reset_tooltip: SharedString = reset_tooltip.into();
    let dec_cb = std::rc::Rc::new(on_dec);
    let inc_cb = std::rc::Rc::new(on_inc);
    let reset_cb = std::rc::Rc::new(on_reset);
    let dec_click = dec_cb.clone();
    let inc_click = inc_cb.clone();
    let reset_click = reset_cb.clone();
    let focus_clone = focus_handle.cloned();

    let stepper_box = h_flex()
        .id(ElementId::Name(format!("{id_prefix}-stepper").into()))
        .h(m.default_h)
        .items_center()
        .flex_shrink_0()
        .rounded(m.radius_md)
        .bg(pal.bg_surface)
        .border_1()
        .border_color(pal.border)
        .overflow_hidden()
        .when_some(focus_clone, |box_el, fh| {
            let dec_k = dec_cb.clone();
            let inc_k = inc_cb.clone();
            let reset_k = reset_cb.clone();
            box_el
                .track_focus(&fh)
                .focus(|s| s.border_color(pal.border_focus))
                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                    let key = ev.keystroke.key.as_str();
                    match key {
                        "left" | "down" | "-" if can_dec => {
                            dec_k(window, cx);
                            cx.stop_propagation();
                        }
                        "right" | "up" | "+" | "=" if can_inc => {
                            inc_k(window, cx);
                            cx.stop_propagation();
                        }
                        "0" | "r" if can_reset => {
                            reset_k(window, cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                })
        })
        .child(
            div()
                .id(ElementId::Name(format!("{id_prefix}-dec").into()))
                .role(gpui_kit::Role::Button)
                .aria_label("Decrease")
                .w(m.default_h)
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .border_r_1()
                .border_color(pal.border_subtle)
                .when(can_dec, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(pal.action_hover()))
                        .active(move |s| s.bg(pal.bg_row_active))
                        .on_click(move |_, window, cx| dec_click(window, cx))
                })
                .when(!can_dec, |d| d.cursor_not_allowed().opacity(0.38))
                .child(
                    Icon::new(LucideIcon::Minus)
                        .size(m.icon_sm)
                        .text_color(pal.text_primary),
                )
                .test_support(),
        )
        .child(
            optical_text_align(
                div()
                    .id(ElementId::Name(format!("{id_prefix}-val").into()))
                    .min_w(px(64.0))
                    .px_2p5()
                    .text_center()
                    .whitespace_nowrap()
                    .line_height(gpui_kit::relative(1.3))
                    .text_size(pal.fonts.xs)
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(pal.text_primary),
                val.as_ref(),
                pal.fonts.xs,
                &pal,
            )
            .child(val),
        )
        .child(
            div()
                .id(ElementId::Name(format!("{id_prefix}-inc").into()))
                .role(gpui_kit::Role::Button)
                .aria_label("Increase")
                .w(m.default_h)
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_color(pal.border_subtle)
                .when(can_inc, |d| {
                    d.cursor_pointer()
                        .hover(move |s| s.bg(pal.action_hover()))
                        .active(move |s| s.bg(pal.bg_row_active))
                        .on_click(move |_, window, cx| inc_click(window, cx))
                })
                .when(!can_inc, |d| d.cursor_not_allowed().opacity(0.38))
                .child(
                    Icon::new(LucideIcon::Plus)
                        .size(m.icon_sm)
                        .text_color(pal.text_primary),
                )
                .test_support(),
        )
        .test_support();

    if !can_reset {
        return stepper_box.into_any_element();
    }

    h_flex()
        .items_center()
        .gap_1p5()
        .flex_shrink_0()
        .child(
            icon_button(
                ElementId::Name(format!("{id_prefix}-reset").into()),
                LucideIcon::RotateCcw,
                ControlSize::Compact,
                &pal,
            )
            .when(!reset_tooltip.is_empty(), |b| b.tooltip(reset_tooltip))
            .on_click(move |_, window, cx| reset_click(window, cx)),
        )
        .child(stepper_box)
        .into_any_element()
}

/// Formats the reset-to-default tooltip directly from a `*_FONT_SIZE_DEFAULT` constant
/// so UI copy never drifts from the actual default px value.
#[must_use]
pub fn format_font_reset_tooltip(locale: crate::i18n::Locale, default_px: f32) -> String {
    let num = if default_px.fract().abs() < 0.01 {
        format!("{default_px:.0}")
    } else {
        format!("{default_px:.1}")
    };
    match locale {
        crate::i18n::Locale::EnUs => format!("Reset to default ({num} px)"),
        crate::i18n::Locale::ZhCn => format!("恢复默认 ({num} px)"),
    }
}

/// Miniature `24x16px` code-editor syntax swatch (`bg` + tiny `keyword/function/string/type` bars)
/// so theme pickers read as code palettes rather than circular status indicator dots.
#[must_use]
pub fn code_theme_mini_swatch(theme_pal: CodeThemePalette, border_color: Hsla) -> AnyElement {
    v_flex()
        .w(px(24.0))
        .h(px(16.0))
        .flex_shrink_0()
        .rounded(px(4.0))
        .bg(theme_pal.bg)
        .border_1()
        .border_color(border_color)
        .p(px(2.5))
        .justify_between()
        .child(
            h_flex()
                .gap(px(2.0))
                .child(div().w(px(6.0)).h(px(2.0)).rounded_full().bg(theme_pal.keyword))
                .child(div().w(px(8.0)).h(px(2.0)).rounded_full().bg(theme_pal.function)),
        )
        .child(
            h_flex()
                .pl(px(3.0))
                .gap(px(2.0))
                .child(div().w(px(9.0)).h(px(2.0)).rounded_full().bg(theme_pal.string))
                .child(div().w(px(4.0)).h(px(2.0)).rounded_full().bg(theme_pal.fg.opacity(0.55))),
        )
        .child(
            h_flex()
                .gap(px(2.0))
                .child(div().w(px(7.0)).h(px(2.0)).rounded_full().bg(theme_pal.ty))
                .child(div().w(px(5.0)).h(px(2.0)).rounded_full().bg(theme_pal.number)),
        )
        .into_any_element()
}

/// Concentric floating bubble outer radius (`12px = 5px padding + 7px row radius`).
pub const FLOATING_BUBBLE_RADIUS: f32 = 12.0;
/// Concentric inner radius for edge-flush children inside `style_floating_bubble` (`12px - 1px`).
/// GPUI's `overflow_hidden()` uses a rectangular clip, so opaque child surfaces touching outer
/// corners must match this radius to avoid square triangles bleeding past the 1px border.
pub const FLOATING_BUBBLE_INNER_RADIUS: f32 = FLOATING_BUBBLE_RADIUS - 1.0;
/// Outer container padding for unified floating bubbles & context menus (`5px`).
pub const FLOATING_BUBBLE_PADDING: f32 = 5.0;
/// Concentric interactive row radius inside floating bubbles & context menus (`7px`).
pub const FLOATING_BUBBLE_ROW_RADIUS: f32 = 7.0;

/// Calibrated 1px border color for elevated floating bubbles (subtle bright rim on dark themes,
/// clean hairline border on Light / Cream themes).
#[must_use]
pub fn floating_bubble_border(palette: &DesktopPalette) -> Hsla {
    if palette.is_dark {
        rgba(0xFFFF_FF1A).into()
    } else {
        palette.border
    }
}

/// Calibrated dual-layer GPUI elevation shadow for floating bubbles & context menus.
///
/// GPUI's box-shadow blur radius is Gaussian sigma (`CSS blur / 2`), so tight radii (`9px`/`2.5px`)
/// produce a crisp ambient lift without muddy gray haze.
#[must_use]
pub fn floating_bubble_shadow(palette: &DesktopPalette) -> Vec<BoxShadow> {
    if palette.is_dark {
        vec![
            BoxShadow::new(px(0.0), px(8.0), hsla(0.0, 0.0, 0.0, 0.42))
                .blur_radius(px(10.0))
                .spread_radius(px(-2.0)),
            BoxShadow::new(px(0.0), px(2.0), hsla(0.0, 0.0, 0.0, 0.26))
                .blur_radius(px(3.0))
                .spread_radius(px(-1.0)),
        ]
    } else if palette.theme == crate::domain::ResolvedTheme::QioQioCream {
        vec![
            BoxShadow::new(px(0.0), px(8.0), hsla(34.0 / 360.0, 0.16, 0.22, 0.06))
                .blur_radius(px(9.0))
                .spread_radius(px(-2.0)),
            BoxShadow::new(px(0.0), px(2.0), hsla(34.0 / 360.0, 0.16, 0.22, 0.035))
                .blur_radius(px(2.5))
                .spread_radius(px(-1.0)),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.0), px(8.0), hsla(0.0, 0.0, 0.0, 0.08))
                .blur_radius(px(9.0))
                .spread_radius(px(-2.0)),
            BoxShadow::new(px(0.0), px(2.0), hsla(0.0, 0.0, 0.0, 0.06))
                .blur_radius(px(2.5))
                .spread_radius(px(-1.0)),
        ]
    }
}

/// Applies the unified QioQio floating bubble container surface (`12px` radius, elevated surface,
/// crisp 1px rim, calibrated dual-layer shadow).
#[must_use]
pub fn style_floating_bubble<E: gpui_kit::Styled>(el: E, palette: &DesktopPalette) -> E {
    el.rounded(px(FLOATING_BUBBLE_RADIUS))
        .bg(palette.bg_surface_elevated)
        .border_1()
        .border_color(floating_bubble_border(palette))
        .shadow(floating_bubble_shadow(palette))
}

/// Refined 1px inset hairline divider for floating menus and popover bubbles.
#[must_use]
pub fn bubble_divider(palette: &DesktopPalette) -> AnyElement {
    div()
        .w_auto()
        .h(px(1.0))
        .mx_2()
        .my_1()
        .bg(palette.border_subtle)
        .into_any_element()
}

/// Unified section heading inside floating popover bubbles (`px(9px)`, `fonts.micro`, muted).
#[must_use]
pub fn bubble_section_heading(
    label: impl Into<SharedString>,
    palette: &DesktopPalette,
) -> AnyElement {
    div()
        .px(px(9.0))
        .pt_1()
        .pb_0p5()
        .truncate()
        .text_size(palette.fonts.micro)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(palette.text_muted)
        .child(label.into())
        .into_any_element()
}

/// A quiet, hairline-separated settings or inspector section. No card nesting.
#[must_use]
pub fn style_flat_section<E: gpui_kit::Styled>(element: E, palette: &DesktopPalette) -> E {
    element.border_t_1().border_color(palette.border_subtle)
}

/// Standard embedded group/table surface. Overflow is owned by the caller.
#[must_use]
pub fn style_surface_card<E: gpui_kit::Styled>(element: E, palette: &DesktopPalette) -> E {
    element
        .rounded(palette.controls.radius_lg)
        .bg(palette.bg_surface)
        .border_1()
        .border_color(palette.border_subtle)
}

/// Larger floating inspector/search surface, distinct from a compact popup.
#[must_use]
pub fn style_floating_panel<E: gpui_kit::Styled>(element: E, palette: &DesktopPalette) -> E {
    style_floating_bubble(element, palette).rounded(px(FLOATING_PANEL_RADIUS))
}

/// Whisper-soft elevation shadow for persistent right-side workspace cards (Summary / Outline)
/// so they lift gently above the canvas without casting a heavy popup smudge.
#[must_use]
pub fn workspace_floating_panel_shadow(palette: &DesktopPalette) -> Vec<BoxShadow> {
    if palette.is_dark {
        vec![
            BoxShadow::new(px(0.0), px(6.0), hsla(0.0, 0.0, 0.0, 0.30))
                .blur_radius(px(10.0))
                .spread_radius(px(-2.0)),
            BoxShadow::new(px(0.0), px(1.5), hsla(0.0, 0.0, 0.0, 0.18))
                .blur_radius(px(2.5))
                .spread_radius(px(-1.0)),
        ]
    } else if palette.theme == crate::domain::ResolvedTheme::QioQioCream {
        vec![
            BoxShadow::new(px(0.0), px(6.0), hsla(34.0 / 360.0, 0.16, 0.24, 0.045))
                .blur_radius(px(10.0))
                .spread_radius(px(-2.0)),
            BoxShadow::new(px(0.0), px(1.5), hsla(34.0 / 360.0, 0.16, 0.24, 0.025))
                .blur_radius(px(2.5))
                .spread_radius(px(-1.0)),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.0), px(6.0), hsla(0.0, 0.0, 0.0, 0.05))
                .blur_radius(px(10.0))
                .spread_radius(px(-2.0)),
            BoxShadow::new(px(0.0), px(1.5), hsla(0.0, 0.0, 0.0, 0.03))
                .blur_radius(px(2.5))
                .spread_radius(px(-1.0)),
        ]
    }
}

/// Persistent right-side workspace floating card (Summary / Outline) matching the composer's
/// calm `bg_surface` fill with a hairline rim and whisper-soft ambient shadow.
#[must_use]
pub fn style_workspace_floating_panel<E: gpui_kit::Styled>(
    element: E,
    palette: &DesktopPalette,
) -> E {
    element
        .rounded(px(FLOATING_PANEL_RADIUS))
        .bg(palette.floating_panel_bg())
        .border_1()
        .border_color(if palette.is_dark {
            floating_bubble_border(palette)
        } else {
            palette.border_subtle
        })
        .shadow(workspace_floating_panel_shadow(palette))
}

pub(crate) const FLOATING_PANEL_RADIUS: f32 = 14.0;
/// Concentric inner radius for edge-flush children inside `style_floating_panel` /
/// `style_dialog_panel` (`14px - 1px`).
pub const FLOATING_PANEL_INNER_RADIUS: f32 = FLOATING_PANEL_RADIUS - 1.0;

/// Concentric inner radius for edge-flush children inside `style_surface_card` (`radius_lg - 1px`).
#[must_use]
pub fn surface_card_inner_radius(palette: &DesktopPalette) -> Pixels {
    (palette.controls.radius_lg - px(1.0)).max(px(0.0))
}

/// Rounds all 4 corners of a full-window overlay or modal scrim to match `WindowBorder`,
/// preventing GPUI's rectangular `overflow_hidden()` clip from bleeding square corners outside
/// the rounded client-side window frame.
#[must_use]
pub fn clip_to_window_corners<E: gpui_kit::Styled>(el: E, window: &Window, cx: &App) -> E {
    let radii = gpui_kit::component::window_corner_radii(window, cx);
    el.rounded_tl(radii.top_left)
        .rounded_tr(radii.top_right)
        .rounded_bl(radii.bottom_left)
        .rounded_br(radii.bottom_right)
}

/// Rounds the bottom-left and/or bottom-right corners of an opaque edge-flush pane to match the
/// active window frame corners.
#[must_use]
pub fn round_window_bottom_corners<E: gpui_kit::Styled>(
    mut el: E,
    round_bl: bool,
    round_br: bool,
    window: &Window,
    cx: &App,
) -> E {
    let radii = gpui_kit::component::window_corner_radii(window, cx);
    if round_bl {
        el = el.rounded_bl(radii.bottom_left);
    }
    if round_br {
        el = el.rounded_br(radii.bottom_right);
    }
    el
}

/// Shared menu-item silhouette. Search and completion retain their row heights
/// because they contain richer result metadata than context menu choices.
#[must_use]
pub fn style_menu_row<E: gpui_kit::Styled>(element: E) -> E {
    element.rounded(px(FLOATING_BUBBLE_ROW_RADIUS))
}

/// Text-only empty state for an embedded collection; product welcomes can add
/// their own actions instead of pretending to be missing data.
#[must_use]
pub fn empty_state(message: impl Into<SharedString>) -> gpui_kit::component::empty::Empty {
    use gpui_kit::component::empty::{Empty, EmptyDescription, EmptyHeader};
    Empty::new().border_0().flex_none().header(
        EmptyHeader::new().description(EmptyDescription::new().child(message.into())),
    )
}

/// Stable, non-interactive status presentation. Text is always present so
/// differences do not depend on color or a legend.
#[must_use]
pub fn status_label(
    text: impl Into<SharedString>,
    foreground: Hsla,
    dot: Hsla,
    palette: &DesktopPalette,
) -> gpui_kit::Div {
    h_flex()
        .min_w_0()
        .items_center()
        .gap_1p5()
        .child(div().flex_shrink_0().size_1p5().rounded_full().bg(dot))
        .child(
            inline_label(text, palette.fonts.xs, palette)
                .min_w_0()
                .truncate()
                .text_color(foreground),
        )
}

/// Common modal body styling for screens that still own their overlay state.
/// Native Dialog and AlertDialog remain preferred for new ordinary dialogs.
#[must_use]
pub fn style_dialog_panel<E: gpui_kit::Styled>(element: E, palette: &DesktopPalette) -> E {
    style_floating_panel(element, palette).border_color(palette.border)
}
