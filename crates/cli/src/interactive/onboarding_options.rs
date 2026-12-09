use crate::auth::model_discovery::builtin_models_for_provider;
use crate::auth::{BUILTIN_PROVIDERS, canonical_provider_name};
use crate::i18n::Locale;
use crate::interactive::onboarding::{OnboardingSession, SetupStep, default_model_for_provider};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupOption {
    pub token: String,
    pub label: String,
}

pub fn options_for_step(session: &OnboardingSession) -> Vec<SetupOption> {
    let mut opts = Vec::new();
    match session.step {
        SetupStep::Step1Language => {
            if session.locale == Locale::ZhCn {
                opts.push(SetupOption {
                    token: "zh".to_owned(),
                    label: "简体中文 (zh-CN) *".to_owned(),
                });
                opts.push(SetupOption {
                    token: "en".to_owned(),
                    label: "English (en-US)".to_owned(),
                });
            } else {
                opts.push(SetupOption {
                    token: "en".to_owned(),
                    label: "English (en-US) *".to_owned(),
                });
                opts.push(SetupOption {
                    token: "zh".to_owned(),
                    label: "简体中文 (zh-CN)".to_owned(),
                });
            }
        }
        SetupStep::Step2Credentials => {
            for (idx, c) in session.report.credentials.iter().enumerate() {
                let model_cnt = if c.models.is_empty() {
                    c.model_hint
                        .as_deref()
                        .map(|m| format!(" · {m}"))
                        .unwrap_or_default()
                } else {
                    format!(" · {} model(s)", c.models.len())
                };
                opts.push(SetupOption {
                    token: (idx + 1).to_string(),
                    label: format!(
                        "{} [{}] · {}{}",
                        c.provider,
                        c.masked(),
                        c.source.display_label(),
                        model_cnt
                    ),
                });
            }
            opts.push(SetupOption {
                token: "ollama".to_owned(),
                label: match session.locale {
                    Locale::EnUs => "Ollama (local http://127.0.0.1:11434/v1)".to_owned(),
                    Locale::ZhCn => "Ollama（本地免密钥 http://127.0.0.1:11434/v1）".to_owned(),
                },
            });
            opts.push(SetupOption {
                token: "manual".to_owned(),
                label: match session.locale {
                    Locale::EnUs => "Manual API Key / Custom Gateway".to_owned(),
                    Locale::ZhCn => "手动输入 API Key / 自定义网关".to_owned(),
                },
            });
            opts.push(SetupOption {
                token: "skip".to_owned(),
                label: match session.locale {
                    Locale::EnUs => "Skip for now (use offline/env later)".to_owned(),
                    Locale::ZhCn => "暂时跳过（稍后通过环境变量或 /login 配置）".to_owned(),
                },
            });
        }
        SetupStep::Step2PickAction(_) => {
            opts.push(SetupOption {
                token: "import".to_owned(),
                label: match session.locale {
                    Locale::EnUs => "Import API Key into ~/.qioqio/credentials.toml (0600)".to_owned(),
                    Locale::ZhCn => "直接导入 API Key 至 credentials.toml (0600)".to_owned(),
                },
            });
            opts.push(SetupOption {
                token: "external_ref".to_owned(),
                label: match session.locale {
                    Locale::EnUs => "Reference in-place via external_ref (recommended)".to_owned(),
                    Locale::ZhCn => "原位引用外部配置文件 (external_ref 推荐)".to_owned(),
                },
            });
            opts.push(SetupOption {
                token: "skip".to_owned(),
                label: match session.locale {
                    Locale::EnUs => "Skip".to_owned(),
                    Locale::ZhCn => "跳过".to_owned(),
                },
            });
        }
        SetupStep::Step2ManualProvider => {
            for &p in BUILTIN_PROVIDERS {
                opts.push(SetupOption {
                    token: p.to_owned(),
                    label: p.to_owned(),
                });
            }
        }
        SetupStep::Step3Model => {
            let active_prov = session
                .active_setup_provider()
                .map(canonical_provider_name)
                .unwrap_or_else(|| "anthropic".to_owned());
            let mut seen = std::collections::BTreeSet::new();

            // 1. Models discovered from the selected or matching external agent credential
            if let Some((cred_models, src_lbl)) = session.active_cred_models() {
                for m in cred_models {
                    if seen.insert(m.clone()) {
                        opts.push(SetupOption {
                            token: m.clone(),
                            label: format!("{m} ({active_prov} · {src_lbl})"),
                        });
                    }
                }
            }
            // 2. Suggested default model
            let suggested = default_model_for_provider(&active_prov);
            if !suggested.is_empty() && seen.insert(suggested.to_owned()) {
                opts.push(SetupOption {
                    token: suggested.to_owned(),
                    label: format!("{suggested} ({active_prov} · recommended)"),
                });
            }
            // 3. All built-in catalog models for the selected provider
            for &m in builtin_models_for_provider(&active_prov) {
                if seen.insert(m.to_owned()) {
                    opts.push(SetupOption {
                        token: m.to_owned(),
                        label: format!("{m} ({active_prov} · built-in)"),
                    });
                }
            }
            // 4. Other ready external-agent models across providers so user can filter anything
            for c in &session.report.credentials {
                let mut mlist = c.models.clone();
                if let Some(h) = &c.model_hint
                    && !mlist.contains(h)
                {
                    mlist.insert(0, h.clone());
                }
                for m in mlist {
                    if seen.insert(m.clone()) {
                        opts.push(SetupOption {
                            token: m.clone(),
                            label: format!("{m} ({} · {})", c.provider, c.source.display_label()),
                        });
                    }
                }
            }
        }
        SetupStep::Step4Scenario => {
            for (id, desc_en, desc_zh) in [
                ("software-dev", "Software engineering & verification", "软件开发与确定性验证"),
                ("code-audit", "Read-only code & security audit", "只读代码与安全审计"),
                ("cyber", "Sandboxed authorized cyber / pentest / CTF", "沙箱隔离授权安全 / 渗透 / CTF"),
                ("general-collab-proposal", "Multi-agent debate & proposal", "多 Agent 协同辩论与方案"),
            ] {
                let lbl = match session.locale {
                    Locale::EnUs => format!("{id} — {desc_en}"),
                    Locale::ZhCn => format!("{id} — {desc_zh}"),
                };
                opts.push(SetupOption {
                    token: id.to_owned(),
                    label: lbl,
                });
            }
        }
        SetupStep::Step2ManualBaseUrl | SetupStep::Step2ManualKey | SetupStep::Completed => {}
    }
    opts
}

pub fn filter_options(session: &OnboardingSession) -> Vec<SetupOption> {
    let opts = options_for_step(session);
    if matches!(
        session.step,
        SetupStep::Step2ManualBaseUrl | SetupStep::Step2ManualKey | SetupStep::Completed
    ) {
        return opts;
    }
    let q = session.input_buf.trim().to_ascii_lowercase();
    if q.is_empty() {
        return opts;
    }
    opts.into_iter()
        .filter(|o| {
            o.token.to_ascii_lowercase().contains(&q)
                || o.label.to_ascii_lowercase().contains(&q)
        })
        .collect()
}
