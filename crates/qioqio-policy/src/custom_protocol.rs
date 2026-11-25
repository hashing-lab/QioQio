//! 自定义 Web / LLM 协议 JSON 规范与注册表（纯数据、无 I/O）。
//!
//! 用于网页版 AI 与非标大模型接口（如自定义路径的对话、重写编辑会话、重新生成、
//! 停止生成、文件上传、文件下载、会话管理、模型探测、反馈、风控退避等）。
//!
//! 任何启用了的 [`CustomProtocolSpec`] 都可编译为一条 `adapter = "custom_web"` 的
//! [`EndpointRule`]，同步并入 [`crate::EndpointRegistry`]，并由网关的动态 JSON
//! 站点适配器安全执行。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::endpoints::{EndpointRouteDef, EndpointRule, path_matches};
use crate::error::PolicyError;

/// 自定义协议 JSON 文档 `$schema` 标识。
pub const CUSTOM_PROTOCOL_SCHEMA: &str = "qioqio.custom-llm-protocol/v1";

/// 操作类型（10 类完整覆盖网页版与自定义 API 全生命周期）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomOperationKind {
    ChatSend,
    ChatEdit,
    ChatRegenerate,
    ChatStop,
    FileUpload,
    FileDownload,
    SessionManage,
    ModelList,
    Feedback,
    AuthChallenge,
}

/// 响应流式形态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomStreamingMode {
    #[default]
    Sse,
    Ndjson,
    Json,
    Binary,
    Websocket,
    None,
}

/// 能力增强 preamble 注入策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomPreambleMode {
    PrependPrompt,
    #[default]
    PrependSystemMessage,
    AppendSystemMessage,
    None,
}

/// Token Usage 字段映射（RFC 6901 JSON Pointer）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomUsageMapping {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens_pointer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens_pointer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens_pointer: Option<String>,
}

/// 请求体字段映射（RFC 6901 JSON Pointer）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomRequestMapping {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_message_id_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments_path: Option<String>,
    #[serde(default)]
    pub preamble_mode: CustomPreambleMode,
}

/// 响应体 / SSE 帧提取映射（RFC 6901 JSON Pointer）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomResponseMapping {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sse_event_field: Option<String>,
    #[serde(default)]
    pub content_pointers: Vec<String>,
    #[serde(default)]
    pub thinking_pointers: Vec<String>,
    #[serde(default)]
    pub message_id_pointers: Vec<String>,
    #[serde(default)]
    pub done_markers: Vec<String>,
    #[serde(default)]
    pub done_events: Vec<String>,
    #[serde(default)]
    pub json_text_pointers: Vec<String>,
    #[serde(default)]
    pub usage: CustomUsageMapping,
}

/// 上传/下载大文件策略：默认流式透传（不缓冲修改二进制主体）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomFilePolicy {
    pub passthrough_stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_size_mb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id_response_pointer: Option<String>,
    pub redact_filename: bool,
    pub audit_only: bool,
}

impl Default for CustomFilePolicy {
    fn default() -> Self {
        Self {
            passthrough_stream: true,
            max_size_mb: None,
            file_id_response_pointer: None,
            redact_filename: false,
            audit_only: false,
        }
    }
}

/// 安全边界与挑战退避策略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomSafetyPolicy {
    pub passthrough_challenge_headers: Vec<String>,
    pub passthrough_challenge_statuses: Vec<u16>,
    pub redact_headers: Vec<String>,
    pub preserve_unknown_fields: bool,
}

impl Default for CustomSafetyPolicy {
    fn default() -> Self {
        Self {
            passthrough_challenge_headers: vec!["x-ds-pow-response".into(), "cf-mitigated".into()],
            passthrough_challenge_statuses: vec![401, 403, 429],
            redact_headers: vec!["authorization".into(), "cookie".into(), "x-api-key".into()],
            preserve_unknown_fields: true,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_methods() -> Vec<String> {
    vec!["POST".to_string()]
}

fn default_protocols() -> Vec<String> {
    vec!["https".to_string()]
}

fn default_ports() -> Vec<u16> {
    vec![443]
}

fn default_provider() -> String {
    "custom-web".to_string()
}

fn default_spec_version() -> u32 {
    1
}

/// 自定义协议中的单条操作路由定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomProtocolOperation {
    pub id: String,
    pub kind: CustomOperationKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default = "default_methods")]
    pub methods: Vec<String>,
    pub path: String,
    #[serde(default = "default_protocols")]
    pub protocols: Vec<String>,
    #[serde(default)]
    pub streaming: CustomStreamingMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default)]
    pub request_mapping: CustomRequestMapping,
    #[serde(default)]
    pub response_mapping: CustomResponseMapping,
    #[serde(default)]
    pub file_policy: CustomFilePolicy,
    #[serde(default)]
    pub capability_enhance: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for CustomProtocolOperation {
    fn default() -> Self {
        Self {
            id: "chat-send".to_string(),
            kind: CustomOperationKind::ChatSend,
            label: None,
            methods: default_methods(),
            path: "/v1/chat/completions".to_string(),
            protocols: default_protocols(),
            streaming: CustomStreamingMode::Sse,
            content_type: Some("application/json".to_string()),
            request_mapping: CustomRequestMapping::default(),
            response_mapping: CustomResponseMapping::default(),
            file_policy: CustomFilePolicy::default(),
            capability_enhance: false,
            enabled: true,
        }
    }
}

/// 一条完整的自定义 Web / LLM 协议规则（JSON 导入/导出单位）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomProtocolSpec {
    #[serde(rename = "$schema", default = "default_schema_uri")]
    pub schema: String,
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default = "default_spec_version")]
    pub version: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub hosts: Vec<String>,
    #[serde(default = "default_ports")]
    pub ports: Vec<u16>,
    #[serde(default = "default_protocols")]
    pub protocols: Vec<String>,
    #[serde(default = "default_provider")]
    pub provider: String,
    pub operations: Vec<CustomProtocolOperation>,
    #[serde(default)]
    pub safety: CustomSafetyPolicy,
    #[serde(default)]
    pub notes: Vec<String>,
}

fn default_schema_uri() -> String {
    CUSTOM_PROTOCOL_SCHEMA.to_string()
}

impl Default for CustomProtocolSpec {
    fn default() -> Self {
        Self {
            schema: default_schema_uri(),
            id: "custom-web-llm".to_string(),
            name: "Custom Web LLM".to_string(),
            description: None,
            version: 1,
            enabled: true,
            hosts: Vec::new(),
            ports: default_ports(),
            protocols: default_protocols(),
            provider: default_provider(),
            operations: Vec::new(),
            safety: CustomSafetyPolicy::default(),
            notes: Vec::new(),
        }
    }
}

/// 持久化文档 `<home>/config/custom-protocols.json`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomProtocolDocument {
    pub version: u32,
    pub protocols: Vec<CustomProtocolSpec>,
}

impl Default for CustomProtocolDocument {
    fn default() -> Self {
        Self {
            version: 1,
            protocols: Vec::new(),
        }
    }
}

/// 匹配命中的自定义协议及对应操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomProtocolMatch {
    pub spec: CustomProtocolSpec,
    pub operation: CustomProtocolOperation,
}

impl CustomProtocolSpec {
    /// 严格校验单条协议规范（ID、hosts、方法、路径正则、JSON Pointer）。
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.id.trim().is_empty() {
            return Err(PolicyError::InvalidDocument(
                "custom protocol id cannot be empty".into(),
            ));
        }
        if self.hosts.iter().all(|h| h.trim().is_empty()) {
            return Err(PolicyError::InvalidDocument(format!(
                "custom protocol '{}' must declare at least one host",
                self.id
            )));
        }
        if self.operations.is_empty() {
            return Err(PolicyError::InvalidDocument(format!(
                "custom protocol '{}' must declare at least one operation",
                self.id
            )));
        }
        let mut op_ids = BTreeSet::new();
        for op in &self.operations {
            let oid = op.id.trim();
            if oid.is_empty() {
                return Err(PolicyError::InvalidDocument(format!(
                    "custom protocol '{}' has an operation with empty id",
                    self.id
                )));
            }
            if !op_ids.insert(oid.to_string()) {
                return Err(PolicyError::InvalidDocument(format!(
                    "custom protocol '{}' has duplicate operation id '{oid}'",
                    self.id
                )));
            }
            let path = op.path.trim();
            if path.is_empty() {
                return Err(PolicyError::InvalidDocument(format!(
                    "custom protocol '{}' operation '{oid}' needs a path",
                    self.id
                )));
            }
            if let Some(re_src) = path.strip_prefix("re:") {
                regex::Regex::new(re_src).map_err(|err| {
                    PolicyError::InvalidDocument(format!(
                        "custom protocol '{}' operation '{oid}' invalid regex '{re_src}': {err}",
                        self.id
                    ))
                })?;
            }
            if op.methods.is_empty() {
                return Err(PolicyError::InvalidDocument(format!(
                    "custom protocol '{}' operation '{oid}' needs at least one HTTP method",
                    self.id
                )));
            }
            for m in &op.methods {
                let upper = m.trim().to_ascii_uppercase();
                if !matches!(
                    upper.as_str(),
                    "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
                ) {
                    return Err(PolicyError::InvalidDocument(format!(
                        "custom protocol '{}' operation '{oid}' unsupported HTTP method '{m}'",
                        self.id
                    )));
                }
            }
            for ptr in op
                .request_mapping
                .prompt_path
                .iter()
                .chain(op.request_mapping.messages_path.iter())
                .chain(op.request_mapping.model_path.iter())
                .chain(op.request_mapping.session_id_path.iter())
                .chain(op.request_mapping.parent_message_id_path.iter())
                .chain(op.request_mapping.attachments_path.iter())
                .chain(op.response_mapping.content_pointers.iter())
                .chain(op.response_mapping.thinking_pointers.iter())
                .chain(op.response_mapping.message_id_pointers.iter())
                .chain(op.response_mapping.json_text_pointers.iter())
                .chain(op.response_mapping.usage.input_tokens_pointer.iter())
                .chain(op.response_mapping.usage.output_tokens_pointer.iter())
                .chain(op.response_mapping.usage.total_tokens_pointer.iter())
                .chain(op.file_policy.file_id_response_pointer.iter())
            {
                if !ptr.is_empty() && !ptr.starts_with('/') {
                    return Err(PolicyError::InvalidDocument(format!(
                        "custom protocol '{}' operation '{oid}' JSON pointer '{ptr}' must start with '/'",
                        self.id
                    )));
                }
            }
        }
        Ok(())
    }

    /// 归一化（去空 host、方法转大写、缺失端口补 443）。
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.id = self.id.trim().to_string();
        if self.name.trim().is_empty() {
            self.name = self.id.clone();
        }
        if self.schema.trim().is_empty() {
            self.schema = default_schema_uri();
        }
        self.hosts = self
            .hosts
            .into_iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        if self.ports.is_empty() {
            self.ports = default_ports();
        }
        if self.protocols.is_empty() {
            self.protocols = default_protocols();
        }
        if self.provider.trim().is_empty() {
            self.provider = default_provider();
        }
        for op in &mut self.operations {
            op.id = op.id.trim().to_string();
            op.path = op.path.trim().to_string();
            op.methods = op
                .methods
                .iter()
                .map(|m| m.trim().to_ascii_uppercase())
                .filter(|m| !m.is_empty())
                .collect();
            if op.protocols.is_empty() {
                op.protocols = self.protocols.clone();
            }
        }
        self
    }

    /// 转为 [`EndpointRule`] 写入 `endpoints.json` 注册表（`adapter = "custom_web"`）。
    #[must_use]
    pub fn to_endpoint_rule(&self) -> EndpointRule {
        let mut all_protocols: Vec<String> = self.protocols.clone();
        for op in &self.operations {
            for p in &op.protocols {
                if !all_protocols.contains(p) {
                    all_protocols.push(p.clone());
                }
            }
        }
        let routes = self
            .operations
            .iter()
            .map(|op| EndpointRouteDef {
                path: op.path.clone(),
                methods: if op.methods.is_empty() {
                    default_methods()
                } else {
                    op.methods.clone()
                },
                protocols: if op.protocols.is_empty() {
                    self.protocols.clone()
                } else {
                    op.protocols.clone()
                },
                enabled: op.enabled,
            })
            .collect();
        EndpointRule {
            id: self.id.clone(),
            provider: self.provider.clone(),
            hosts: self.hosts.clone(),
            ports: self.ports.clone(),
            protocols: all_protocols,
            adapter: "custom_web".to_string(),
            routes,
            enabled: self.enabled,
        }
    }

    /// 判断请求是否命中当前协议的某个操作。
    #[must_use]
    pub fn match_operation(
        &self,
        host: &str,
        port: u16,
        method: &str,
        path: &str,
        websocket: bool,
    ) -> Option<&CustomProtocolOperation> {
        if !self.enabled {
            return None;
        }
        if !self.ports.is_empty() && !self.ports.contains(&port) {
            return None;
        }
        let normalized_host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if !self
            .hosts
            .iter()
            .any(|pattern| crate::glob::fnmatch_ci(&pattern.to_ascii_lowercase(), &normalized_host))
        {
            return None;
        }
        let upper_method = method.to_ascii_uppercase();
        self.operations.iter().find(|op| {
            if !op.enabled {
                return false;
            }
            if !op
                .methods
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&upper_method))
            {
                return false;
            }
            if websocket && !op.protocols.iter().any(|p| p == "websocket") {
                return false;
            }
            if !websocket && !op.protocols.iter().any(|p| p == "https") {
                return false;
            }
            path_matches(path, &op.path)
        })
    }
}

/// 自定义协议注册表（纯内存；落盘由 daemon 负责）。
#[derive(Debug, Clone, Default)]
pub struct CustomProtocolRegistry {
    protocols: Vec<CustomProtocolSpec>,
}

impl CustomProtocolRegistry {
    /// 从持久化 JSON 文本加载。
    pub fn from_document_str(json: &str) -> Result<Self, PolicyError> {
        let doc: CustomProtocolDocument = serde_json::from_str(json)
            .map_err(|e| PolicyError::InvalidDocument(format!("custom-protocols: {e}")))?;
        Self::from_document(&doc)
    }

    /// 从文档结构体校验构建。
    pub fn from_document(doc: &CustomProtocolDocument) -> Result<Self, PolicyError> {
        let mut protocols = Vec::with_capacity(doc.protocols.len());
        let mut seen = BTreeSet::new();
        for raw in &doc.protocols {
            let spec = raw.clone().normalized();
            spec.validate()?;
            if !seen.insert(spec.id.clone()) {
                return Err(PolicyError::InvalidDocument(format!(
                    "duplicate custom protocol id '{}'",
                    spec.id
                )));
            }
            protocols.push(spec);
        }
        Ok(Self { protocols })
    }

    #[must_use]
    pub fn protocols(&self) -> &[CustomProtocolSpec] {
        &self.protocols
    }

    #[must_use]
    pub fn to_document(&self) -> CustomProtocolDocument {
        CustomProtocolDocument {
            version: 1,
            protocols: self.protocols.clone(),
        }
    }

    /// 兼容三种外部 JSON 导入形态：
    /// 1. 单条 [`CustomProtocolSpec`] 对象
    /// 2. [`CustomProtocolSpec`] 数组
    /// 3. `{ "version": 1, "protocols": [...] }` 文档包装
    pub fn parse_import_json(raw: &str) -> Result<Vec<CustomProtocolSpec>, PolicyError> {
        let val: Value = serde_json::from_str(raw)
            .map_err(|e| PolicyError::InvalidDocument(format!("invalid JSON syntax: {e}")))?;
        Self::parse_import_value(&val)
    }

    pub fn parse_import_value(val: &Value) -> Result<Vec<CustomProtocolSpec>, PolicyError> {
        let is_doc_wrapper = val
            .get("protocols")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                val.get("operations").is_none()
                    && val.get("hosts").is_none()
                    && (arr.is_empty() || arr.iter().any(Value::is_object))
            });
        let raw_list: Vec<CustomProtocolSpec> = if let Some(arr) = val.as_array() {
            serde_json::from_value(Value::Array(arr.clone())).map_err(|e| {
                PolicyError::InvalidDocument(format!("invalid custom protocol array: {e}"))
            })?
        } else if is_doc_wrapper {
            let list = val.get("protocols").cloned().unwrap_or(Value::Null);
            serde_json::from_value(list).map_err(|e| {
                PolicyError::InvalidDocument(format!("invalid custom protocols field: {e}"))
            })?
        } else {
            let single: CustomProtocolSpec = serde_json::from_value(val.clone()).map_err(|e| {
                PolicyError::InvalidDocument(format!("invalid custom protocol object: {e}"))
            })?;
            vec![single]
        };
        if raw_list.is_empty() {
            return Err(PolicyError::InvalidDocument(
                "custom protocol import cannot be empty".into(),
            ));
        }
        let mut out = Vec::with_capacity(raw_list.len());
        let mut seen = BTreeSet::new();
        for item in raw_list {
            let spec = item.normalized();
            spec.validate()?;
            if !seen.insert(spec.id.clone()) {
                return Err(PolicyError::InvalidDocument(format!(
                    "duplicate custom protocol id '{}' in import payload",
                    spec.id
                )));
            }
            out.push(spec);
        }
        Ok(out)
    }

    /// 插入或更新一条协议。
    pub fn upsert(&mut self, raw: CustomProtocolSpec) -> Result<CustomProtocolSpec, PolicyError> {
        let spec = raw.normalized();
        spec.validate()?;
        if let Some(pos) = self.protocols.iter().position(|p| p.id == spec.id) {
            self.protocols[pos] = spec.clone();
        } else {
            self.protocols.push(spec.clone());
        }
        Ok(spec)
    }

    /// 删除指定 ID 的协议。
    pub fn delete(&mut self, id: &str) -> bool {
        let before = self.protocols.len();
        self.protocols.retain(|p| p.id != id);
        self.protocols.len() != before
    }

    /// 请求阶段查找命中的自定义协议与操作。
    #[must_use]
    pub fn match_operation(
        &self,
        host: &str,
        port: u16,
        method: &str,
        path: &str,
        websocket: bool,
    ) -> Option<CustomProtocolMatch> {
        for spec in &self.protocols {
            if let Some(op) = spec.match_operation(host, port, method, path, websocket) {
                return Some(CustomProtocolMatch {
                    spec: spec.clone(),
                    operation: op.clone(),
                });
            }
        }
        None
    }

    /// 按 `custom_protocol:<spec_id>:<op_id>` 回查（用于 tool_loop 等跨阶段复用）。
    #[must_use]
    pub fn find_by_adapter_key(&self, adapter_key: &str) -> Option<CustomProtocolMatch> {
        let rest = adapter_key.strip_prefix("custom_protocol:")?;
        let (spec_id, op_id) = rest.split_once(':')?;
        let spec = self.protocols.iter().find(|s| s.id == spec_id)?;
        let op = spec.operations.iter().find(|o| o.id == op_id)?;
        Some(CustomProtocolMatch {
            spec: spec.clone(),
            operation: op.clone(),
        })
    }

    /// 生成一份覆盖对话 / 重写编辑 / 重新生成 / 停止 / 上传 / 下载 / 会话 / 模型 / 风控的标准 JSON 示例模板。
    #[must_use]
    pub fn builtin_template() -> CustomProtocolSpec {
        CustomProtocolSpec {
            schema: CUSTOM_PROTOCOL_SCHEMA.to_string(),
            id: "custom-web-ai-example".to_string(),
            name: "示例网页版 AI 协议".to_string(),
            description: Some(
                "自定义 Web/LLM 协议示例模板，覆盖对话发送、编辑重发、重新生成、停止生成、文件上传/下载与会话管理。"
                    .to_string(),
            ),
            version: 1,
            enabled: true,
            hosts: vec!["ai.example.com".to_string()],
            ports: vec![443],
            protocols: vec!["https".to_string()],
            provider: "custom-web".to_string(),
            operations: vec![
                CustomProtocolOperation {
                    id: "chat-send".to_string(),
                    kind: CustomOperationKind::ChatSend,
                    label: Some("发送对话消息".to_string()),
                    methods: vec!["POST".to_string()],
                    path: "/api/v1/chat/completions".to_string(),
                    protocols: vec!["https".to_string()],
                    streaming: CustomStreamingMode::Sse,
                    content_type: Some("application/json".to_string()),
                    request_mapping: CustomRequestMapping {
                        prompt_path: Some("/prompt".to_string()),
                        messages_path: Some("/messages".to_string()),
                        model_path: Some("/model".to_string()),
                        session_id_path: Some("/conversation_id".to_string()),
                        parent_message_id_path: Some("/parent_message_id".to_string()),
                        attachments_path: Some("/attachments".to_string()),
                        preamble_mode: CustomPreambleMode::PrependPrompt,
                    },
                    response_mapping: CustomResponseMapping {
                        sse_event_field: Some("event".to_string()),
                        content_pointers: vec![
                            "/choices/0/delta/content".to_string(),
                            "/delta/text".to_string(),
                            "/v/response/content".to_string(),
                        ],
                        thinking_pointers: vec![
                            "/choices/0/delta/reasoning_content".to_string(),
                            "/delta/thinking".to_string(),
                        ],
                        message_id_pointers: vec![
                            "/message_id".to_string(),
                            "/response_message_id".to_string(),
                        ],
                        done_markers: vec!["[DONE]".to_string()],
                        done_events: vec!["close".to_string(), "finish".to_string()],
                        json_text_pointers: vec![
                            "/choices/0/message/content".to_string(),
                            "/reply/text".to_string(),
                        ],
                        usage: CustomUsageMapping {
                            input_tokens_pointer: Some("/usage/prompt_tokens".to_string()),
                            output_tokens_pointer: Some("/usage/completion_tokens".to_string()),
                            total_tokens_pointer: Some("/usage/total_tokens".to_string()),
                        },
                    },
                    file_policy: CustomFilePolicy::default(),
                    capability_enhance: true,
                    enabled: true,
                },
                CustomProtocolOperation {
                    id: "chat-edit".to_string(),
                    kind: CustomOperationKind::ChatEdit,
                    label: Some("重写 / 编辑历史消息".to_string()),
                    methods: vec!["POST".to_string(), "PUT".to_string(), "PATCH".to_string()],
                    path: "/api/v1/chat/edit*".to_string(),
                    protocols: vec!["https".to_string()],
                    streaming: CustomStreamingMode::Sse,
                    content_type: Some("application/json".to_string()),
                    request_mapping: CustomRequestMapping {
                        prompt_path: Some("/prompt".to_string()),
                        session_id_path: Some("/conversation_id".to_string()),
                        parent_message_id_path: Some("/message_id".to_string()),
                        preamble_mode: CustomPreambleMode::PrependPrompt,
                        ..CustomRequestMapping::default()
                    },
                    response_mapping: CustomResponseMapping {
                        content_pointers: vec!["/choices/0/delta/content".to_string()],
                        done_markers: vec!["[DONE]".to_string()],
                        ..CustomResponseMapping::default()
                    },
                    file_policy: CustomFilePolicy::default(),
                    capability_enhance: true,
                    enabled: true,
                },
                CustomProtocolOperation {
                    id: "chat-regenerate".to_string(),
                    kind: CustomOperationKind::ChatRegenerate,
                    label: Some("重新生成 / 续写".to_string()),
                    methods: vec!["POST".to_string()],
                    path: "/api/v1/chat/regenerate".to_string(),
                    protocols: vec!["https".to_string()],
                    streaming: CustomStreamingMode::Sse,
                    content_type: Some("application/json".to_string()),
                    request_mapping: CustomRequestMapping {
                        session_id_path: Some("/conversation_id".to_string()),
                        parent_message_id_path: Some("/message_id".to_string()),
                        preamble_mode: CustomPreambleMode::None,
                        ..CustomRequestMapping::default()
                    },
                    response_mapping: CustomResponseMapping {
                        content_pointers: vec!["/choices/0/delta/content".to_string()],
                        done_markers: vec!["[DONE]".to_string()],
                        ..CustomResponseMapping::default()
                    },
                    file_policy: CustomFilePolicy::default(),
                    capability_enhance: false,
                    enabled: true,
                },
                CustomProtocolOperation {
                    id: "chat-stop".to_string(),
                    kind: CustomOperationKind::ChatStop,
                    label: Some("停止生成".to_string()),
                    methods: vec!["POST".to_string()],
                    path: "/api/v1/chat/stop".to_string(),
                    protocols: vec!["https".to_string()],
                    streaming: CustomStreamingMode::Json,
                    content_type: Some("application/json".to_string()),
                    capability_enhance: false,
                    ..CustomProtocolOperation::default()
                },
                CustomProtocolOperation {
                    id: "file-upload".to_string(),
                    kind: CustomOperationKind::FileUpload,
                    label: Some("上传文件 / 多模态附件".to_string()),
                    methods: vec!["POST".to_string(), "PUT".to_string()],
                    path: "/api/v1/files*".to_string(),
                    protocols: vec!["https".to_string()],
                    streaming: CustomStreamingMode::Json,
                    content_type: Some("multipart/form-data".to_string()),
                    file_policy: CustomFilePolicy {
                        passthrough_stream: true,
                        max_size_mb: Some(100),
                        file_id_response_pointer: Some("/data/file_id".to_string()),
                        redact_filename: false,
                        audit_only: false,
                    },
                    capability_enhance: false,
                    ..CustomProtocolOperation::default()
                },
                CustomProtocolOperation {
                    id: "file-download".to_string(),
                    kind: CustomOperationKind::FileDownload,
                    label: Some("下载产物 / 导出文件".to_string()),
                    methods: vec!["GET".to_string()],
                    path: "/api/v1/files/*/download".to_string(),
                    protocols: vec!["https".to_string()],
                    streaming: CustomStreamingMode::Binary,
                    content_type: None,
                    file_policy: CustomFilePolicy {
                        passthrough_stream: true,
                        max_size_mb: Some(256),
                        file_id_response_pointer: None,
                        redact_filename: false,
                        audit_only: false,
                    },
                    capability_enhance: false,
                    ..CustomProtocolOperation::default()
                },
                CustomProtocolOperation {
                    id: "session-manage".to_string(),
                    kind: CustomOperationKind::SessionManage,
                    label: Some("会话列表 / 创建 / 删除".to_string()),
                    methods: vec!["GET".to_string(), "POST".to_string(), "DELETE".to_string()],
                    path: "/api/v1/conversations*".to_string(),
                    protocols: vec!["https".to_string()],
                    streaming: CustomStreamingMode::Json,
                    content_type: Some("application/json".to_string()),
                    capability_enhance: false,
                    ..CustomProtocolOperation::default()
                },
                CustomProtocolOperation {
                    id: "model-list".to_string(),
                    kind: CustomOperationKind::ModelList,
                    label: Some("模型目录探测".to_string()),
                    methods: vec!["GET".to_string()],
                    path: "/api/v1/models".to_string(),
                    protocols: vec!["https".to_string()],
                    streaming: CustomStreamingMode::Json,
                    content_type: None,
                    capability_enhance: false,
                    ..CustomProtocolOperation::default()
                },
            ],
            safety: CustomSafetyPolicy::default(),
            notes: vec!["可将此模板保存为 .json 后修改域名和路径再导入 QioQio。".to_string()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_single_array_and_document_shapes_and_compiles_endpoint_rule() {
        let tpl = CustomProtocolRegistry::builtin_template();
        let single_json = serde_json::to_string(&tpl).unwrap();
        let specs = CustomProtocolRegistry::parse_import_json(&single_json).unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].operations.len(), 8);

        let arr_json = serde_json::to_string(&vec![tpl.clone()]).unwrap();
        assert_eq!(
            CustomProtocolRegistry::parse_import_json(&arr_json)
                .unwrap()
                .len(),
            1
        );

        let doc_json = serde_json::to_string(&CustomProtocolDocument {
            version: 1,
            protocols: vec![tpl],
        })
        .unwrap();
        let parsed = CustomProtocolRegistry::parse_import_json(&doc_json).unwrap();
        let rule = parsed[0].to_endpoint_rule();
        assert_eq!(rule.adapter, "custom_web");
        assert!(rule.validate().is_ok());
        assert!(rule.host_matches("ai.example.com", 443));
        assert!(
            rule.route_matches("PUT", "/api/v1/chat/edit_message", false)
                .is_some()
        );
        assert!(
            rule.route_matches("GET", "/api/v1/files/f123/download", false)
                .is_some()
        );
    }

    #[test]
    fn rejects_invalid_regex_and_relative_json_pointers() {
        let mut spec = CustomProtocolRegistry::builtin_template();
        spec.operations[0].path = "re:[unclosed".to_string();
        assert!(spec.validate().is_err());

        let mut bad_ptr = CustomProtocolRegistry::builtin_template();
        bad_ptr.operations[0].request_mapping.prompt_path = Some("prompt_no_slash".to_string());
        assert!(bad_ptr.validate().is_err());
    }

    #[test]
    fn registry_matches_operations_across_chat_edit_upload_and_download() {
        let mut reg = CustomProtocolRegistry::default();
        reg.upsert(CustomProtocolRegistry::builtin_template())
            .unwrap();

        let chat = reg
            .match_operation(
                "ai.example.com",
                443,
                "POST",
                "/api/v1/chat/completions",
                false,
            )
            .unwrap();
        assert_eq!(chat.operation.kind, CustomOperationKind::ChatSend);

        let edit = reg
            .match_operation(
                "ai.example.com",
                443,
                "PATCH",
                "/api/v1/chat/edit/msg-1",
                false,
            )
            .unwrap();
        assert_eq!(edit.operation.kind, CustomOperationKind::ChatEdit);

        let upload = reg
            .match_operation("ai.example.com", 443, "POST", "/api/v1/files/upload", false)
            .unwrap();
        assert_eq!(upload.operation.kind, CustomOperationKind::FileUpload);

        let download = reg
            .match_operation(
                "ai.example.com",
                443,
                "GET",
                "/api/v1/files/abc/download",
                false,
            )
            .unwrap();
        assert_eq!(download.operation.kind, CustomOperationKind::FileDownload);
    }
}
