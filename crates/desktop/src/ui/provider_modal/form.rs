//! Provider destinations, form controls and the API template picker.
use super::*;
use gpui_kit::Focusable as _;
use url::{Host, Origin, Url};

pub(super) fn endpoint(value: &str) -> Option<Url> {
    let url = Url::parse(value.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

pub(crate) fn origin(value: &str) -> Option<Origin> {
    endpoint(value).map(|url| url.origin())
}

pub(super) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

pub(super) fn selected_template(index: usize, url: &str) -> usize {
    let template = &PROVIDER_TEMPLATES[index];
    if !template.abuse_blocked && !template.local && origin(url) == origin(template.base_url) {
        return index;
    }
    PROVIDER_TEMPLATES
        .iter()
        .position(|t| t.id == "custom-provider")
        .expect("custom API template")
}

pub(super) struct Form<'a> {
    pub app: &'a Entity<AppState>,
    pub name: &'a Entity<InputState>,
    pub url: &'a Entity<InputState>,
    pub key: &'a Entity<InputState>,
    pub limits: &'a LimitInputs,
    pub model: &'a Entity<InputState>,
    pub palette: &'a DesktopPalette,
    pub locale: Locale,
}

impl Form<'_> {
    pub fn input(
        &self,
        id: &'static str,
        state: &Entity<InputState>,
        window: &Window,
        cx: &App,
    ) -> Input {
        let focused = state.read(cx).focus_handle(cx).is_focused(window);
        let input = Input::new(state)
            .id(id)
            .aria_label(match id {
                "add-prov-name" => t(self.locale, UiText::ProvidersDisplayName),
                "add-prov-url" => t(self.locale, UiText::ProvidersBaseUrl),
                "add-prov-key" => tr(self.locale, "API key", "API 密钥"),
                "add-prov-context" => tr(self.locale, "Context window (tokens)", "上下文窗口（Token）"),
                "add-prov-output" => tr(self.locale, "Maximum output (tokens)", "最大输出（Token）"),
                _ => tr(self.locale, "Model ID", "模型 ID"),
            })
            .small()
            .focus_bordered(false)
            .border_color(if focused {
                self.palette.border_focus
            } else {
                self.palette.border
            });
        crate::ui::context_menu::with_input_edit_context_menu(input, state, self.app)
    }

    pub fn feedback(
        &self,
        id: &'static str,
        result: Result<String, String>,
        modal_height: gpui_kit::Pixels,
    ) -> impl IntoElement + use<> {
        let palette = self.palette;
        let (icon, color, message) = match result {
            Ok(msg) => (LucideIcon::Check, palette.success, msg),
            Err(msg) => (LucideIcon::CircleAlert, palette.danger, msg),
        };
        h_flex()
            .id(id)
            .flex_shrink_0()
            .items_start()
            .px_5()
            .py_2()
            .gap_2()
            .bg(color.opacity(0.08))
            .text_color(color)
            .child(Icon::new(icon).size(palette.controls.icon_sm))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .max_h(modal_height * 0.18)
                    .overflow_y_scrollbar()
                    .id("add-prov-feedback-text")
                    .text_size(palette.fonts.xs)
                    .child(message),
            )
            .test_support()
    }

    pub fn templates(&self, selected: usize, width: f32, cx: &App) -> impl IntoElement + use<> {
        let palette = self.palette;
        let locale = self.locale;
        let existing = &self.app.read(cx).store.live_providers;
        let templates: Vec<_> = PROVIDER_TEMPLATES
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.local)
            .collect();
        let columns = if width >= 548. * palette.ui_scale {
            4
        } else if width >= 410. * palette.ui_scale {
            3
        } else {
            2
        };
        let mut grid = v_flex().w_full().gap_1p5().flex_shrink_0();
        if !existing.is_empty() {
            grid = grid.child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .text_size(palette.fonts.xs)
                    .text_color(palette.text_secondary)
                    .child(tr(locale, "Provider template", "供应商模板"))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Icon::new(LucideIcon::Check)
                                    .size(palette.controls.icon_sm)
                                    .text_color(palette.success),
                            )
                            .child(tr(locale, "Already configured", "已配置")),
                    ),
            );
        }
        for row in templates.chunks(columns) {
            let mut line = h_flex().w_full().gap_1p5().items_center();
            for &(index, tpl) in row {
                let id = ElementId::Name(format!("add-prov-tpl-{}", tpl.id).into());
                let logo = render_brand_icon(
                    BrandIcon::for_provider_or_model(&format!("{} {}", tpl.id, tpl.label)),
                    palette.controls.icon_md,
                    palette,
                );
                if tpl.abuse_blocked {
                    line = line.child(
                        crate::ui::controls::control_button(
                            id,
                            ControlTone::Ghost,
                            ControlSize::Default,
                            palette,
                        )
                        .flex_1()
                        .min_w_0()
                        .border_1()
                        .border_color(palette.border_subtle)
                        .accessibility_label(tpl.label_for(locale))
                        .disabled(true)
                        .cursor_not_allowed()
                        .tooltip(ANTI_ABUSE_TOOLTIP)
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .opacity(0.6)
                                .child(logo)
                                .child(
                                    div()
                                        .text_size(palette.fonts.xs)
                                        .child(tpl.label_for(locale)),
                                ),
                        ),
                    );
                    continue;
                }
                let active = index == selected;
                let configured = existing
                    .iter()
                    .any(|p| p.id == tpl.id && origin(&p.base_url) == origin(tpl.base_url));
                let app = self.app.clone();
                let name = self.name.clone();
                let url = self.url.clone();
                let model = self.model.clone();
                let fields = self.limits.clone();
                let key = self.key.clone();
                line = line.child(
                    h_flex()
                        .id(id)
                        .flex_1()
                        .min_w_0()
                        .role(gpui_kit::Role::Button)
                        .aria_label(tpl.label_for(locale))
                        .aria_selected(active)
                        .h(palette.controls.default_h)
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .cursor_pointer()
                        .rounded(palette.controls.radius_md)
                        .border_1()
                        .border_color(if active {
                            palette.accent
                        } else {
                            palette.border_subtle
                        })
                        .bg(if active {
                            palette.bg_row_active
                        } else {
                            palette.bg_surface
                        })
                        .text_size(palette.fonts.xs)
                        .text_color(if active {
                            palette.text_primary
                        } else {
                            palette.text_secondary
                        })
                        .when(active, |el| el.font_weight(gpui_kit::FontWeight::SEMIBOLD))
                        .when(!active, |el| el.hover(|s| s.bg(palette.bg_row_hover)))
                        .child(logo)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(tpl.label_for(locale)),
                        )
                        .when(configured, |el| {
                            el.child(
                                Icon::new(LucideIcon::Check)
                                    .size(palette.controls.icon_sm)
                                    .text_color(palette.success),
                            )
                        })
                        .on_click(move |_, window, cx| {
                            if origin(url.read(cx).value().as_ref()) != origin(tpl.base_url) {
                                key.update(cx, |i, cx| i.set_value("", window, cx));
                            }
                            name.update(cx, |i, cx| i.set_value(tpl.name, window, cx));
                            url.update(cx, |i, cx| i.set_value(tpl.base_url, window, cx));
                            fields.load(Default::default(), window, cx);
                            model.update(cx, |i, cx| {
                                i.set_value(tpl.default_test_model, window, cx)
                            });
                            app.update(cx, |s, cx| {
                                s.store.add_provider_template = index;
                                s.store.add_provider_protocol = tpl.protocol.to_owned();
                                s.store.invalidate_provider_probe();
                                cx.notify();
                            });
                        })
                        .test_support(),
                );
            }
            grid = grid.child(line);
        }
        grid
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_and_key_are_scoped_to_the_parsed_origin() {
        let index = |id| PROVIDER_TEMPLATES.iter().position(|t| t.id == id).unwrap();
        let official = index("openai");
        assert_eq!(
            selected_template(official, "https://API.OPENAI.COM:443/another"),
            official
        );
        for url in [
            "https://api.openai.com.example.org/v1",
            "http://api.openai.com",
            "https://api.openai.com:8443",
            "https://custom.example/v1",
            "",
        ] {
            assert_eq!(selected_template(official, url), index("custom-provider"));
        }
        assert!(endpoint("https://secret@example.org/v1").is_none());
        assert!(endpoint("file:///tmp").is_none());
        assert!(!is_loopback(
            &endpoint("http://localhost.example.org").unwrap()
        ));
        assert!(is_loopback(&endpoint("http://[::1]:8000/v1").unwrap()));
    }
}
