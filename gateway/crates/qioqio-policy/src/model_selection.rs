//! 模型选择与会话亲和（archive `router/model_selection.py` 语义迁移）。
//!
//! 优先级：manual > session > application > endpoint > default。
//! allowed_models 限制所有层级的模型。会话粘性只记录 model（provider 由
//! default.provider 决定，与归档一致）。
//!
//! **刻意不实现**：任务难度自动分类 / 自动模型选择（不属于 MVP）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::PolicyError;

/// 内置兜底默认模型（archive `DEFAULT_MODELS`）。
pub const DEFAULT_PROVIDER: &str = "mock";
pub const DEFAULT_MODEL: &str = "mock-fast";
pub const DEFAULT_ALLOWED_MODELS: &[&str] = &["mock-fast", "mock-strong"];

/// 模型选择来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionSource {
    Manual,
    Session,
    Application,
    Endpoint,
    Default,
}

/// 一次模型选择的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSelection {
    pub provider: String,
    pub model: String,
    pub source: SelectionSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// 模型条目（models.json 的 default/endpoints/applications 值）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelEntry {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: String,
}

/// models.json 文档（键名与 archive 文件逐字一致：`allowed_models` 为 snake_case；
/// 缺省键按 Python 语义落到内置默认——serde default 即浅合并）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelsDocument {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_entry")]
    pub default: ModelEntry,
    #[serde(default)]
    pub endpoints: BTreeMap<String, ModelEntry>,
    #[serde(default)]
    pub applications: BTreeMap<String, ModelEntry>,
    /// 强类型：session id → model（P1 修复 #9：必须是 map[str,str]）。
    #[serde(default)]
    pub sessions: BTreeMap<String, String>,
    #[serde(default = "default_allowed")]
    pub allowed_models: Vec<String>,
}

fn default_version() -> u32 {
    1
}
fn default_allowed() -> Vec<String> {
    DEFAULT_ALLOWED_MODELS
        .iter()
        .map(std::string::ToString::to_string)
        .collect()
}
fn default_entry() -> ModelEntry {
    ModelEntry {
        provider: Some(DEFAULT_PROVIDER.to_string()),
        model: DEFAULT_MODEL.to_string(),
    }
}

impl Default for ModelsDocument {
    fn default() -> Self {
        Self {
            version: default_version(),
            default: default_entry(),
            endpoints: BTreeMap::new(),
            applications: BTreeMap::new(),
            sessions: BTreeMap::new(),
            allowed_models: default_allowed(),
        }
    }
}

impl ModelsDocument {
    /// 从 JSON 解析（缺省键按字段默认值浅合并，archive `_apply` 语义）。
    pub fn from_value(raw: &Value) -> Result<Self, PolicyError> {
        if raw.is_null() {
            return Ok(Self::default());
        }
        serde_json::from_value(raw.clone())
            .map_err(|e| PolicyError::InvalidDocument(format!("models: {e}")))
    }

    /// 全量写校验（archive `write` 语义 + P1 修复 #9：sessions 强类型）。
    ///
    /// 通过后由 daemon 原子落盘；失败不产生文件。
    pub fn validate_for_write(raw: &Value) -> Result<Self, PolicyError> {
        if !raw.is_object() {
            return Err(PolicyError::InvalidModelDocument);
        }
        // sessions 必须是 map[str,str]（先于反序列化检查，保证精确错误码）。
        if let Some(sessions) = raw.get("sessions") {
            if !sessions.is_null() && !sessions.is_object() {
                return Err(PolicyError::InvalidSessions);
            }
            if let Some(map) = sessions.as_object() {
                for value in map.values() {
                    if !value.is_string() {
                        return Err(PolicyError::InvalidSessions);
                    }
                }
            }
        }
        let doc = Self::from_value(raw)?;
        let allowed = doc.effective_allowed_models();
        for (key, entry) in std::iter::once(("default", &doc.default))
            .chain(doc.endpoints.iter().map(|(k, v)| (k.as_str(), v)))
            .chain(doc.applications.iter().map(|(k, v)| (k.as_str(), v)))
        {
            if entry.model.is_empty() {
                return Err(PolicyError::ModelEntryNeedsModel(
                    "section".into(),
                    key.into(),
                ));
            }
            if !allowed.contains(&entry.model.as_str()) {
                return Err(PolicyError::UnsupportedModel(entry.model.clone()));
            }
        }
        Ok(doc)
    }

    /// 生效的 allowed_models（空列表 = 回退内置默认表，archive `_selection`
    /// 的 falsy 语义；选择与写校验共用同一生效表）。
    pub fn effective_allowed_models(&self) -> Vec<&str> {
        if self.allowed_models.is_empty() {
            DEFAULT_ALLOWED_MODELS.to_vec()
        } else {
            self.allowed_models.iter().map(String::as_str).collect()
        }
    }
}

/// 选择输入。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChooseInput<'a> {
    pub endpoint_id: &'a str,
    pub application_key: &'a str,
    pub session_id: &'a str,
    /// 手动覆盖（最高优先级；非法时静默落到下一优先级）。
    pub manual: Option<&'a ModelEntry>,
}

/// 模型选择策略（纯内存；持久化与落盘归 daemon）。
#[derive(Debug, Clone, Default)]
pub struct ModelSelectionStrategy {
    data: ModelsDocument,
    sessions: BTreeMap<String, String>,
}

impl ModelSelectionStrategy {
    /// 内置默认。
    pub fn builtin() -> Self {
        Self::from_document_str(crate::defaults::MODELS_JSON)
            .expect("built-in models fixture parses")
    }

    /// 从 JSON 文档构造。
    pub fn from_document_str(json: &str) -> Result<Self, PolicyError> {
        let raw: Value = serde_json::from_str(json)
            .map_err(|e| PolicyError::InvalidDocument(format!("models: {e}")))?;
        Ok(Self {
            data: ModelsDocument::from_value(&raw)?,
            sessions: BTreeMap::new(),
        })
    }

    /// 从文档构造（快照恢复路径）。
    pub fn from_document(doc: ModelsDocument) -> Self {
        Self {
            sessions: doc.sessions.clone(),
            data: doc,
        }
    }

    /// 当前文档（含活会话表）。
    pub fn document(&self) -> ModelsDocument {
        let mut doc = self.data.clone();
        doc.sessions = self.sessions.clone();
        doc
    }

    /// 快照 JSON（/api/models legacy 形状；无 path 字段——路径归 daemon）。
    pub fn snapshot(&self) -> Value {
        serde_json::to_value(self.document()).expect("models document serializes")
    }

    /// 替换配置（调用方先经 [`ModelsDocument::validate_for_write`]）。
    pub fn apply_document(&mut self, doc: ModelsDocument) {
        self.sessions = doc.sessions.clone();
        self.data = doc;
    }

    /// 选择（优先级 manual > session > application > endpoint > default）。
    pub fn choose(&mut self, input: &ChooseInput<'_>) -> ModelSelection {
        if let Some(selection) = input.manual.and_then(|manual| {
            self.selection(Some(manual), SelectionSource::Manual, input.session_id)
        }) {
            return selection;
        }
        if !input.session_id.is_empty() {
            let sticky = self.sessions.get(input.session_id).cloned();
            if let Some(selection) = sticky.and_then(|model| {
                let entry = ModelEntry {
                    provider: self.data.default.provider.clone(),
                    model,
                };
                self.selection(Some(&entry), SelectionSource::Session, input.session_id)
            }) {
                return selection;
            }
        }
        let application = self
            .data
            .applications
            .get(input.application_key)
            .and_then(|entry| {
                self.selection(Some(entry), SelectionSource::Application, input.session_id)
            });
        if let Some(selection) = application {
            self.remember(input.session_id, &selection.model);
            return selection;
        }
        let endpoint_hit = self
            .data
            .endpoints
            .get(input.endpoint_id)
            .and_then(|entry| {
                self.selection(Some(entry), SelectionSource::Endpoint, input.session_id)
            });
        if let Some(selection) = endpoint_hit {
            self.remember(input.session_id, &selection.model);
            return selection;
        }
        // default：archive 用 assert 保证非 None；这里以内置兜底替换崩溃
        // （default 模型不在 allowed 时如实降级到内置观察默认）。
        match self.selection(
            Some(&self.data.default.clone()),
            SelectionSource::Default,
            input.session_id,
        ) {
            Some(selection) => {
                self.remember(input.session_id, &selection.model);
                selection
            }
            None => ModelSelection {
                provider: self
                    .data
                    .default
                    .provider
                    .clone()
                    .unwrap_or_else(|| DEFAULT_PROVIDER.to_string()),
                model: DEFAULT_MODEL.to_string(),
                source: SelectionSource::Default,
                session_id: non_empty(input.session_id).map(std::string::ToString::to_string),
            },
        }
    }

    /// 条目 → 选择（model 必须存在且在 allowed 内；archive `_selection`）。
    fn selection(
        &self,
        entry: Option<&ModelEntry>,
        source: SelectionSource,
        session_id: &str,
    ) -> Option<ModelSelection> {
        let entry = entry?;
        if entry.model.is_empty() {
            return None;
        }
        let allowed = self.data.effective_allowed_models();
        if !allowed.is_empty() && !allowed.contains(&entry.model.as_str()) {
            return None;
        }
        Some(ModelSelection {
            provider: entry.provider.clone().unwrap_or_else(|| {
                self.data
                    .default
                    .provider
                    .clone()
                    .unwrap_or_else(|| DEFAULT_PROVIDER.to_string())
            }),
            model: entry.model.clone(),
            source,
            session_id: non_empty(session_id).map(std::string::ToString::to_string),
        })
    }

    /// 会话亲和：记录 session → model（archive `_remember`）。
    fn remember(&mut self, session_id: &str, model: &str) {
        if !session_id.is_empty() {
            self.sessions
                .insert(session_id.to_string(), model.to_string());
        }
    }
}

fn non_empty(v: &str) -> Option<&str> {
    if v.is_empty() { None } else { Some(v) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(model: &str) -> ModelEntry {
        ModelEntry {
            provider: None,
            model: model.to_string(),
        }
    }

    #[test]
    fn default_and_endpoint() {
        let mut s = ModelSelectionStrategy::builtin();
        assert_eq!(
            s.choose(&ChooseInput {
                endpoint_id: "unknown",
                ..ChooseInput::default()
            })
            .model,
            "mock-fast"
        );
        assert_eq!(
            s.choose(&ChooseInput {
                endpoint_id: "openai-responses",
                ..ChooseInput::default()
            })
            .model,
            "mock-strong"
        );
    }

    #[test]
    fn application_and_manual_precedence() {
        // Python test_strategy() 的数据：application 层显式覆盖。
        let mut s = ModelSelectionStrategy::from_document_str(
            r#"{
                "default": {"provider": "mock", "model": "mock-fast"},
                "endpoints": {"openai-responses": {"model": "mock-strong"}},
                "applications": {"signing:com.example.agent": {"model": "mock-strong"}},
                "allowed_models": ["mock-fast", "mock-strong"]
            }"#,
        )
        .unwrap();
        let selection = s.choose(&ChooseInput {
            endpoint_id: "openai-responses",
            application_key: "signing:com.example.agent",
            ..ChooseInput::default()
        });
        assert_eq!(selection.model, "mock-strong");
        assert_eq!(selection.source, SelectionSource::Application);
        // manual 最高优先级。
        let manual = s.choose(&ChooseInput {
            endpoint_id: "openai-responses",
            application_key: "signing:com.example.agent",
            session_id: "",
            manual: Some(&entry("mock-fast")),
        });
        assert_eq!(manual.model, "mock-fast");
        assert_eq!(manual.source, SelectionSource::Manual);
    }

    #[test]
    fn session_stickiness() {
        let mut s = ModelSelectionStrategy::builtin();
        let first = s.choose(&ChooseInput {
            endpoint_id: "unknown",
            session_id: "s1",
            ..ChooseInput::default()
        });
        assert_eq!(first.source, SelectionSource::Default);
        let second = s.choose(&ChooseInput {
            endpoint_id: "openai-responses",
            session_id: "s1",
            ..ChooseInput::default()
        });
        assert_eq!(second.source, SelectionSource::Session);
        assert_eq!(second.model, first.model);
    }

    #[test]
    fn disallowed_manual_falls_through() {
        // manual 指向 allowed 之外的模型 → 落到 application/endpoint/default。
        let mut s = ModelSelectionStrategy::builtin();
        let selection = s.choose(&ChooseInput {
            endpoint_id: "openai-responses",
            manual: Some(&entry("gpt-5-real")),
            ..ChooseInput::default()
        });
        assert_eq!(selection.source, SelectionSource::Endpoint);
        assert_eq!(selection.model, "mock-strong");
    }

    #[test]
    fn invalid_model_write_rejected() {
        let raw = serde_json::json!({"default": {"model": "gpt-5-real"}});
        let err = ModelsDocument::validate_for_write(&raw).unwrap_err();
        assert!(matches!(err, PolicyError::UnsupportedModel(_)));
    }

    #[test]
    fn sessions_must_be_string_map() {
        // P1 修复 #9：sessions 强类型校验，失败不落盘。
        let bad = serde_json::json!({"sessions": {"s1": {"model": "mock-fast"}}});
        assert!(matches!(
            ModelsDocument::validate_for_write(&bad),
            Err(PolicyError::InvalidSessions)
        ));
        let good = serde_json::json!({"sessions": {"s1": "mock-strong"}});
        let doc = ModelsDocument::validate_for_write(&good).unwrap();
        assert_eq!(
            doc.sessions.get("s1").map(String::as_str),
            Some("mock-strong")
        );
    }

    #[test]
    fn entry_needs_model_on_write() {
        let raw = serde_json::json!({"endpoints": {"openai-responses": {"provider": "mock"}}});
        assert!(matches!(
            ModelsDocument::validate_for_write(&raw),
            Err(PolicyError::ModelEntryNeedsModel(_, _))
        ));
    }

    #[test]
    fn builtin_fixture_merges_defaults() {
        // archive models.json 只有部分键；default/endpoints/applications/sessions
        // 缺省键回内置默认。
        let mut s = ModelSelectionStrategy::builtin();
        assert_eq!(
            s.choose(&ChooseInput {
                endpoint_id: "anthropic-messages",
                ..ChooseInput::default()
            })
            .model,
            "mock-fast",
            "未覆盖的 endpoint 落 default"
        );
        assert_eq!(
            s.choose(&ChooseInput {
                endpoint_id: "openai-codex-backend",
                ..ChooseInput::default()
            })
            .model,
            "mock-strong"
        );
    }
}
