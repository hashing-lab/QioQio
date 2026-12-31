//! Model-specific limits in the provider editor. An empty field inherits its default.
use super::*;
use qioqio_contract::{ModelTokenLimits, ProviderModelLimits};

#[derive(Clone)]
pub struct LimitInputs {
    pub context: Entity<InputState>,
    pub output: Entity<InputState>,
}

impl LimitInputs {
    pub(crate) fn load(&self, limits: ModelTokenLimits, window: &mut Window, cx: &mut App) {
        for (input, value) in [
            (&self.context, limits.context_window),
            (&self.output, limits.max_output_tokens),
        ] {
            input.update(cx, |i, cx| {
                i.set_value(value.map(|v| v.to_string()).unwrap_or_default(), window, cx);
            });
        }
    }

    pub(super) fn changes(
        &self,
        model: &str,
        current: Option<&ProviderModelLimits>,
        locale: Locale,
        cx: &App,
    ) -> Result<ProviderModelLimits, &'static str> {
        let model = model.trim();
        let parse = |field: &Entity<InputState>| {
            let value = field.read(cx).value();
            let value = value.trim();
            if value.is_empty() {
                return Ok(None);
            }
            value
                .parse::<u32>()
                .ok()
                .filter(|&n| n > 0)
                .map(Some)
                .ok_or_else(|| {
                    tr(
                        locale,
                        "Enter positive whole token counts or leave the fields blank.",
                        "Token 数量须为正整数，不设置请留空。",
                    )
                })
        };
        let limits = ModelTokenLimits {
            context_window: parse(&self.context)?,
            max_output_tokens: parse(&self.output)?,
        };
        if !limits.is_valid() {
            return Err(tr(
                locale,
                "Maximum output cannot exceed the context window.",
                "最大输出不能超过上下文窗口。",
            ));
        }
        let previous = current
            .and_then(|m| m.get(model))
            .copied()
            .unwrap_or_default();
        if limits == previous {
            return Ok(ProviderModelLimits::new());
        }
        if model.is_empty() || model.chars().any(char::is_control) {
            return Err(tr(
                locale,
                "Enter a model ID to save its limits.",
                "请填写要设置上限的模型 ID。",
            ));
        }
        Ok([(model.to_owned(), limits)].into())
    }
}

impl form::Form<'_> {
    pub(super) fn model_fields(&self, window: &Window, cx: &App) -> impl IntoElement + use<> {
        let locale = self.locale;
        let palette = self.palette;
        let field = |id, label: &'static str, state: &Entity<InputState>| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_size(palette.fonts.xs)
                        .text_color(palette.text_secondary)
                        .child(label),
                )
                .child(self.input(id, state, window, cx))
        };
        let store = &self.app.read(cx).store;
        let provider = store
            .editing_provider_id
            .as_ref()
            .and_then(|id| store.live_providers.iter().find(|p| &p.id == id));
        let saved = provider.map(|p| &p.model_limits);
        let name = self.model.read(cx).value();
        let mut group = v_flex()
            .id("add-prov-test-model-field")
            .flex_shrink_0()
            .gap_2();
        if let Some(entries) = saved.filter(|m| m.len() > 1) {
            let mut choices = h_flex().gap_1().flex_wrap();
            for (i, (model, &entry)) in entries.iter().enumerate() {
                let id = model.clone();
                let input = self.model.clone();
                let fields = self.limits.clone();
                let app = self.app.clone();
                choices = choices.child(
                    action_button(
                        ElementId::Name(format!("add-prov-saved-model-{i}").into()),
                        model.clone(),
                        if model == name.trim() {
                            ControlTone::Secondary
                        } else {
                            ControlTone::Ghost
                        },
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_, window, cx| {
                        input.update(cx, |s, cx| s.set_value(id.clone(), window, cx));
                        fields.load(entry, window, cx);
                        app.update(cx, |s, cx| {
                            s.store.invalidate_provider_probe();
                            cx.notify();
                        });
                    }),
                );
            }
            group = group.child(choices);
        }
        group
            .child(h_flex().child(field(
                "add-prov-model",
                tr(locale, "Model ID", "模型 ID"),
                self.model,
            )))
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(field(
                        "add-prov-context",
                        tr(locale, "Context window (tokens)", "上下文窗口（Token）"),
                        &self.limits.context,
                    ))
                    .child(field(
                        "add-prov-output",
                        tr(locale, "Maximum output (tokens)", "最大输出（Token）"),
                        &self.limits.output,
                    )),
            )
            .child(
                div()
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_secondary)
                    .child(tr(
                        locale,
                        "Limits apply to this model only. Leave blank for defaults.",
                        "上限仅对该模型生效。留空使用默认值。",
                    )),
            )
            .test_support()
    }
}
