//! LLM endpoint 注册表（archive `router/endpoints.py` 语义迁移）。
//!
//! 两阶段匹配：
//! - pre-TLS（CONNECT）：host + port，决定 MITM 还是 raw tunnel；
//! - request（HTTP/WS）：host + port + method + path(+WebSocket upgrade)，
//!   决定能否改写进 Gateway。
//!
//! 适配器能力表逐条声明支持面；任何声明之外的行为一律安全 passthrough，
//! 绝不强行改写（gemini 识别但 `gateway_support=false`）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::PolicyError;
use crate::glob;

/// wire 协议常量（archive capture/llm.py:18-21 同值）。
pub const PROTOCOL_ANTHROPIC_MESSAGES: &str = "anthropic_messages";
pub const PROTOCOL_OPENAI_RESPONSES: &str = "openai_responses";
pub const PROTOCOL_OPENAI_CHAT: &str = "openai_chat";
pub const PROTOCOL_GEMINI: &str = "gemini";
pub const PROTOCOL_CUSTOM_WEB: &str = "custom_web";

/// 适配器 → wire 协议（`ADAPTER_PROTOCOLS`）。
pub fn adapter_wire_protocol(adapter: &str) -> Option<&'static str> {
    match adapter {
        "openai_responses" => Some(PROTOCOL_OPENAI_RESPONSES),
        "openai_chat" => Some(PROTOCOL_OPENAI_CHAT),
        "openai_compat" => Some(PROTOCOL_OPENAI_CHAT),
        "anthropic_messages" => Some(PROTOCOL_ANTHROPIC_MESSAGES),
        "gemini" => Some(PROTOCOL_GEMINI),
        "custom_web" => Some(PROTOCOL_CUSTOM_WEB),
        _ => None,
    }
}

/// 适配器支持面声明（contract §1.9 / stage-4 task §B）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterCapability {
    pub adapter: &'static str,
    /// wire 协议常量。
    pub protocol: &'static str,
    /// contract §1.9 Provider.protocol 枚举值。
    pub contract_protocol: &'static str,
    pub methods: &'static [&'static str],
    pub paths: &'static [&'static str],
    pub streaming: bool,
    pub websocket: bool,
    /// 我们声明理解的客户端 subprotocol（JSON 文本帧 only → 空）。
    pub subprotocols: &'static [&'static str],
    pub request_schema: &'static str,
    pub response_schema: &'static str,
    pub usage_schema: &'static str,
    pub cancellation: &'static str,
    pub gateway_support: bool,
    pub note: &'static str,
}

/// 全部适配器能力（`ADAPTER_CAPABILITIES`）。
pub static ADAPTER_CAPABILITIES: &[AdapterCapability] = &[
    AdapterCapability {
        adapter: "openai_chat",
        protocol: PROTOCOL_OPENAI_CHAT,
        contract_protocol: "openai-chat",
        methods: &["POST"],
        paths: &["/v1/chat/completions"],
        streaming: true, // SSE，[DONE] 哨兵
        websocket: false,
        subprotocols: &[],
        request_schema: "openai.chat.completions.v1 (model/messages/tools/stream)",
        response_schema: "openai.chat.completion.v1 (choices/message/tool_calls)",
        usage_schema: "openai.usage.v1: prompt_tokens/completion_tokens/total_tokens (+prompt_tokens_details.cached_tokens)",
        cancellation: "client disconnect stops the SSE stream; upstream write errors mark client_disconnected",
        gateway_support: true,
        note: "",
    },
    AdapterCapability {
        adapter: "openai_compat",
        protocol: PROTOCOL_OPENAI_CHAT,
        contract_protocol: "openai-compat",
        methods: &["POST"],
        paths: &["/v1/chat/completions"],
        streaming: true,
        websocket: false,
        subprotocols: &[],
        request_schema: "openai.chat.completions.v1 (OpenAI-compatible custom endpoints)",
        response_schema: "openai.chat.completion.v1",
        usage_schema: "openai.usage.v1",
        cancellation: "client disconnect stops the SSE stream",
        gateway_support: true,
        note: "OpenAI-compatible custom endpoints ride the openai_chat codec; unknown fields must be preserved or the request falls back to safe passthrough",
    },
    AdapterCapability {
        adapter: "openai_responses",
        protocol: PROTOCOL_OPENAI_RESPONSES,
        contract_protocol: "openai-responses",
        methods: &["POST", "GET"], // GET 是原生 WebSocket upgrade
        paths: &["/v1/responses", "/backend-api/codex/responses"],
        streaming: true, // HTTP 走 SSE 事件；WS 走文本帧
        websocket: true,
        subprotocols: &[],
        request_schema: "openai.responses.v1 (model/input/tools/instructions; response.create over WS)",
        response_schema: "openai.response.v1 event stream (response.created/…/response.completed)",
        usage_schema: "openai.responses.usage.v1: input_tokens/output_tokens/total_tokens (+input_tokens_details.cached_tokens)",
        cancellation: "response.interrupt (WS) or client disconnect (SSE)",
        gateway_support: true,
        note: "Codex native WSS path is transparent; WebSocket is never downgraded to HTTP",
    },
    AdapterCapability {
        adapter: "anthropic_messages",
        protocol: PROTOCOL_ANTHROPIC_MESSAGES,
        contract_protocol: "anthropic",
        methods: &["POST"],
        paths: &["/v1/messages"],
        streaming: true, // SSE: message_start/content_block_delta/message_stop
        websocket: false,
        subprotocols: &[],
        request_schema: "anthropic.messages.v1 (model/messages/system/tools/stream)",
        response_schema: "anthropic.message.v1 (content blocks, tool_use)",
        usage_schema: "anthropic.usage.v1: input_tokens/output_tokens (+cache_creation_input_tokens/cache_read_input_tokens)",
        cancellation: "client disconnect stops the SSE stream",
        gateway_support: true,
        note: "",
    },
    AdapterCapability {
        adapter: "gemini",
        protocol: PROTOCOL_GEMINI,
        contract_protocol: "gemini",
        methods: &["POST"],
        paths: &[
            "/v1beta/models/*:generateContent",
            "/v1beta/models/*:streamGenerateContent",
            "/v1/models/*:generateContent",
            "/v1/models/*:streamGenerateContent",
        ],
        streaming: true,
        websocket: false,
        subprotocols: &[],
        request_schema: "gemini.generateContent.v1 (contents/systemInstruction; model in URL path)",
        response_schema: "gemini.generateContent.v1 (candidates/content/parts, SSE/JSON)",
        usage_schema: "gemini.usageMetadata.v1: promptTokenCount/candidatesTokenCount/thoughtsTokenCount/cachedContentTokenCount",
        cancellation: "client disconnect stops the SSE stream",
        gateway_support: true,
        note: "Gemini REST & SSE traffic with path-based model rewriting, x-goog-api-key credential isolation, and usageMetadata accounting",
    },
    AdapterCapability {
        adapter: "custom_web",
        protocol: PROTOCOL_CUSTOM_WEB,
        contract_protocol: "custom-web",
        methods: &["GET", "POST", "PUT", "PATCH", "DELETE"],
        paths: &["/*"],
        streaming: true,
        websocket: true,
        subprotocols: &[],
        request_schema: "qioqio.custom-llm-protocol/v1 (JSON pointer mappings for chat/edit/upload/download)",
        response_schema: "qioqio.custom-llm-protocol/v1 (SSE/NDJSON/JSON/Binary stream)",
        usage_schema: "custom JSON pointer usage mapping or passthrough",
        cancellation: "custom chat_stop operation or client disconnect",
        gateway_support: true,
        note: "User-defined Web/LLM protocol driven by custom-protocols.json; binary uploads/downloads and anti-bot challenges always stream-passthrough cleanly",
    },
];

/// 查适配器能力。
pub fn adapter_capability(adapter: &str) -> Option<&'static AdapterCapability> {
    ADAPTER_CAPABILITIES.iter().find(|c| c.adapter == adapter)
}

/// 本地 Gateway 真正能应答的适配器（由能力表派生）。
pub fn is_gateway_adapter(adapter: &str) -> bool {
    adapter_capability(adapter).is_some_and(|c| c.gateway_support)
}

/// endpoint 路由条目（endpoints.json 文件形状）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointRouteDef {
    pub path: String,
    #[serde(default = "default_methods")]
    pub methods: Vec<String>,
    #[serde(default = "default_protocols")]
    pub protocols: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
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

/// endpoint 规则（endpoints.json 条目；canonical 视图见
/// [`EndpointRule::to_contract`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EndpointRule {
    pub id: String,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default = "default_ports")]
    pub ports: Vec<u16>,
    #[serde(default = "default_protocols")]
    pub protocols: Vec<String>,
    #[serde(default = "default_adapter")]
    pub adapter: String,
    #[serde(default)]
    pub routes: Vec<EndpointRouteDef>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_provider() -> String {
    "custom".to_string()
}
fn default_ports() -> Vec<u16> {
    vec![443]
}
fn default_adapter() -> String {
    "openai_responses".to_string()
}

impl Default for EndpointRule {
    fn default() -> Self {
        Self {
            id: "endpoint".to_string(),
            provider: default_provider(),
            hosts: Vec::new(),
            ports: default_ports(),
            protocols: default_protocols(),
            adapter: default_adapter(),
            routes: Vec::new(),
            enabled: true,
        }
    }
}

/// endpoints.json 文档（`{version, endpoints: [...]}`）。
///
/// `endpoints` 缺省（或 null）时落回内置白名单；显式 `[]` = 全部禁用
/// （plan §9.1：显式禁用必须生效，不静默 fail-open）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointDocument {
    #[serde(default = "default_doc_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<Vec<EndpointRule>>,
}

fn default_doc_version() -> u32 {
    1
}

impl EndpointDocument {
    /// 内置默认文档。
    pub fn builtin() -> Self {
        serde_json::from_str(crate::defaults::ENDPOINTS_JSON).expect("built-in fixture parses")
    }

    /// 解析后的 endpoint 列表（缺省 → 内置）。
    pub fn resolved_endpoints(&self) -> Vec<EndpointRule> {
        self.endpoints
            .clone()
            .unwrap_or_else(|| EndpointDocument::builtin().endpoints.unwrap_or_default())
    }
}

impl EndpointRule {
    /// 从 JSON 值解析（Python `_parse_endpoint` 语义：provider/ports/protocols/
    /// adapter/enabled 有默认值；id 缺省 "endpoint"）。
    pub fn from_value(raw: &Value) -> Result<Self, PolicyError> {
        serde_json::from_value(raw.clone())
            .map_err(|e| PolicyError::InvalidEndpoint(format!("{e}")))
    }

    /// 写入校验：启用的 endpoint 必须声明已知适配器（未知适配器明确报错）。
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.id.trim().is_empty() {
            return Err(PolicyError::InvalidEndpoint("endpoint needs an id".into()));
        }
        if self.enabled && adapter_wire_protocol(&self.adapter).is_none() {
            return Err(PolicyError::UnsupportedAdapter(self.adapter.clone()));
        }
        Ok(())
    }

    /// 归一 host（lower + rstrip('.')）。
    pub fn normalized_hosts(&self) -> Vec<String> {
        self.hosts
            .iter()
            .map(|h| h.trim().to_lowercase())
            .map(|h| h.trim_end_matches('.').to_string())
            .filter(|h| !h.is_empty())
            .collect()
    }

    /// pre-TLS 判定：enabled + ports + host glob（大小写不敏感）。
    pub fn host_matches(&self, host: &str, port: u16) -> bool {
        if !self.enabled {
            return false;
        }
        if !self.ports.is_empty() && !self.ports.contains(&port) {
            return false;
        }
        let normalized = host.to_lowercase();
        let normalized = normalized.trim_end_matches('.');
        self.normalized_hosts()
            .iter()
            .any(|pattern| glob::fnmatch_ci(pattern, normalized))
    }

    /// request 阶段：按声明顺序找第一条命中的 route。
    pub fn route_matches(
        &self,
        method: &str,
        path: &str,
        websocket: bool,
    ) -> Option<&EndpointRouteDef> {
        self.routes
            .iter()
            .find(|route| route_matches_def(route, method, path, websocket))
    }

    /// canonical `EndpointConfig` 视图（contract §1.7；`custom` 由 builtin id 集合决定）。
    pub fn to_contract(&self, builtin_ids: &[&str]) -> qioqio_contract::EndpointConfig {
        qioqio_contract::EndpointConfig {
            id: self.id.clone(),
            provider: if self.provider.is_empty() {
                None
            } else {
                Some(self.provider.clone())
            },
            hosts: self.hosts.clone(),
            ports: self.ports.clone(),
            protocols: self
                .protocols
                .iter()
                .filter_map(|p| {
                    serde_json::from_value::<qioqio_contract::EndpointProtocol>(Value::String(
                        p.clone(),
                    ))
                    .ok()
                })
                .collect(),
            adapter: self.adapter.clone(),
            routes: self
                .routes
                .iter()
                .map(|r| qioqio_contract::EndpointRoute {
                    path: r.path.clone(),
                    methods: r.methods.clone(),
                    protocols: r
                        .protocols
                        .iter()
                        .filter_map(|p| {
                            serde_json::from_value::<qioqio_contract::EndpointProtocol>(
                                Value::String(p.clone()),
                            )
                            .ok()
                        })
                        .collect(),
                })
                .collect(),
            enabled: self.enabled,
            custom: !builtin_ids.contains(&self.id.as_str()),
        }
    }
}

/// route 条目匹配（Python `RouteRule.matches`）。
fn route_matches_def(route: &EndpointRouteDef, method: &str, path: &str, websocket: bool) -> bool {
    if !route.enabled {
        return false;
    }
    if !route.methods.iter().any(|m| m.eq_ignore_ascii_case(method)) {
        return false;
    }
    if websocket && !route.protocols.iter().any(|p| p == "websocket") {
        return false;
    }
    if !websocket && !route.protocols.iter().any(|p| p == "https") {
        return false;
    }
    path_matches(path, &route.path)
}

/// 路径匹配（Python `_path_matches`）：先剥离 query；
/// `re:` 前缀 → regex fullmatch；含 glob 字符 → fnmatch；否则按去尾 `/` 精确比较。
pub fn path_matches(path: &str, pattern: &str) -> bool {
    let value = path.split('?').next().unwrap_or("");
    let value = if value.is_empty() { "/" } else { value };
    if let Some(regex_source) = pattern.strip_prefix("re:") {
        return regex::Regex::new(regex_source)
            .map(|re| re.is_match(value) && full_match(&re, value))
            .unwrap_or(false);
    }
    if pattern.contains(['*', '?', '[']) {
        return glob::fnmatch(pattern, value);
    }
    strip_slash(value) == strip_slash(pattern)
}

fn full_match(re: &regex::Regex, value: &str) -> bool {
    // re.fullmatch 语义：整串匹配。
    re.find(value)
        .is_some_and(|m| m.start() == 0 && m.end() == value.len())
}

fn strip_slash(s: &str) -> &str {
    s.strip_suffix('/').unwrap_or(s)
}

/// 命中结果（request 阶段；Python `EndpointMatch`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointMatch {
    pub endpoint_id: String,
    pub provider: String,
    pub adapter: String,
    /// wire 协议常量。
    pub protocol: String,
    pub host: String,
    pub port: u16,
    pub route_path: String,
    pub websocket: bool,
}

impl EndpointMatch {
    /// Gateway 是否实现了该适配器（未实现 → 安全 passthrough）。
    pub fn supported_by_gateway(&self) -> bool {
        is_gateway_adapter(&self.adapter)
    }

    pub fn capability(&self) -> Option<&'static AdapterCapability> {
        adapter_capability(&self.adapter)
    }
}

/// endpoint 注册表（纯内存；文件热重载/last-good 由 daemon 负责喂新文档）。
#[derive(Debug, Clone, Default)]
pub struct EndpointRegistry {
    endpoints: Vec<EndpointRule>,
}

impl EndpointRegistry {
    /// 内置注册表（白名单 6 条：5 enabled + 1 disabled 示例）。
    pub fn builtin() -> Self {
        Self::from_document_str(crate::defaults::ENDPOINTS_JSON)
            .expect("built-in endpoints fixture must parse")
    }

    /// 从 JSON 文档构造（严格：坏条目报错，由调用方决定 last-good）。
    pub fn from_document_str(json: &str) -> Result<Self, PolicyError> {
        let doc: EndpointDocument = serde_json::from_str(json)
            .map_err(|e| PolicyError::InvalidDocument(format!("endpoints: {e}")))?;
        Self::from_document(&doc)
    }

    /// 从文档构造；逐条校验（未知 adapter → 明确报错）。
    pub fn from_document(doc: &EndpointDocument) -> Result<Self, PolicyError> {
        let mut endpoints = Vec::new();
        for endpoint in doc.resolved_endpoints() {
            endpoint.validate()?;
            endpoints.push(endpoint);
        }
        Ok(Self { endpoints })
    }

    pub fn endpoints(&self) -> &[EndpointRule] {
        &self.endpoints
    }

    /// 内置 endpoint id 集合。
    pub fn builtin_ids(&self) -> Vec<&'static str> {
        crate::defaults::BUILTIN_ENDPOINT_IDS.to_vec()
    }

    /// pre-TLS host 匹配：按文档顺序返回第一条 enabled 命中。
    pub fn host_match(&self, host: &str, port: u16) -> Option<&EndpointRule> {
        let normalized = host.to_lowercase();
        let normalized = normalized.trim_end_matches('.');
        self.endpoints
            .iter()
            .find(|endpoint| endpoint.host_matches(normalized, port))
    }

    /// request 阶段匹配：同一 host 可有多条 endpoint，逐条尝试 route。
    pub fn match_request(
        &self,
        host: &str,
        port: u16,
        method: &str,
        path: &str,
        websocket: bool,
    ) -> Option<EndpointMatch> {
        let normalized = host.to_lowercase();
        let normalized = normalized.trim_end_matches('.');
        for endpoint in &self.endpoints {
            if !endpoint.host_matches(normalized, port) {
                continue;
            }
            let Some(route) = endpoint.route_matches(&method.to_uppercase(), path, websocket)
            else {
                continue;
            };
            let Some(protocol) = adapter_wire_protocol(&endpoint.adapter) else {
                continue;
            };
            return Some(EndpointMatch {
                endpoint_id: endpoint.id.clone(),
                provider: endpoint.provider.clone(),
                adapter: endpoint.adapter.clone(),
                protocol: protocol.to_string(),
                host: normalized.to_string(),
                port,
                route_path: route.path.clone(),
                websocket,
            });
        }
        None
    }

    /// 已知 host（enabled endpoint 的全部 host，去重保序）。
    pub fn known_hosts(&self) -> Vec<String> {
        let mut hosts = Vec::new();
        for endpoint in &self.endpoints {
            if !endpoint.enabled {
                continue;
            }
            for host in endpoint.normalized_hosts() {
                if !hosts.contains(&host) {
                    hosts.push(host);
                }
            }
        }
        hosts
    }

    /// canonical endpoints 视图（contract §1.7）。
    pub fn to_contract(&self) -> Vec<qioqio_contract::EndpointConfig> {
        let builtin_ids = self.builtin_ids();
        self.endpoints
            .iter()
            .map(|endpoint| endpoint.to_contract(&builtin_ids))
            .collect()
    }

    /// 导出可持久化的 `EndpointDocument`。
    pub fn to_document(&self) -> EndpointDocument {
        EndpointDocument {
            version: 1,
            endpoints: Some(self.endpoints.clone()),
        }
    }

    /// 将 contract `EndpointConfig` 转为内部校验通过的 `EndpointRule`。
    pub fn rule_from_contract(
        cfg: &qioqio_contract::EndpointConfig,
    ) -> Result<EndpointRule, PolicyError> {
        let id = cfg.id.trim().to_string();
        if id.is_empty() {
            return Err(PolicyError::InvalidDocument(
                "endpoint id cannot be empty".into(),
            ));
        }
        let adapter = cfg.adapter.trim().to_string();
        let protocols: Vec<String> = if cfg.protocols.is_empty() {
            default_protocols()
        } else {
            cfg.protocols
                .iter()
                .filter_map(|p| serde_json::to_value(p).ok()?.as_str().map(str::to_string))
                .collect()
        };
        let routes: Vec<EndpointRouteDef> = cfg
            .routes
            .iter()
            .map(|r| EndpointRouteDef {
                path: r.path.clone(),
                methods: if r.methods.is_empty() {
                    default_methods()
                } else {
                    r.methods.clone()
                },
                protocols: if r.protocols.is_empty() {
                    protocols.clone()
                } else {
                    r.protocols
                        .iter()
                        .filter_map(|p| serde_json::to_value(p).ok()?.as_str().map(str::to_string))
                        .collect()
                },
                enabled: true,
            })
            .collect();
        let rule = EndpointRule {
            id,
            provider: cfg
                .provider
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("custom")
                .to_string(),
            hosts: cfg.hosts.clone(),
            ports: if cfg.ports.is_empty() {
                default_ports()
            } else {
                cfg.ports.clone()
            },
            protocols,
            adapter,
            routes,
            enabled: cfg.enabled,
        };
        rule.validate()?;
        Ok(rule)
    }

    /// 整表替换（`PUT /api/endpoints`）。
    pub fn replace_from_contract(
        &mut self,
        items: &[qioqio_contract::EndpointConfig],
    ) -> Result<(), PolicyError> {
        let mut next = Vec::with_capacity(items.len());
        let mut seen = std::collections::BTreeSet::new();
        for item in items {
            let rule = Self::rule_from_contract(item)?;
            if !seen.insert(rule.id.clone()) {
                return Err(PolicyError::InvalidDocument(format!(
                    "duplicate endpoint id '{}'",
                    rule.id
                )));
            }
            next.push(rule);
        }
        self.endpoints = next;
        Ok(())
    }

    /// 新增或更新自定义 Endpoint，返回 canonical 视图。
    pub fn upsert_from_contract(
        &mut self,
        cfg: &qioqio_contract::EndpointConfig,
    ) -> Result<qioqio_contract::EndpointConfig, PolicyError> {
        let rule = Self::rule_from_contract(cfg)?;
        let builtin_ids = self.builtin_ids();
        if let Some(pos) = self.endpoints.iter().position(|e| e.id == rule.id) {
            self.endpoints[pos] = rule.clone();
        } else {
            self.endpoints.push(rule.clone());
        }
        Ok(rule.to_contract(&builtin_ids))
    }

    /// 局部分补丁更新 Endpoint（内置 Endpoint 仅允许修改 enabled / hosts / ports / routes；adapter 受保护或校验）。
    pub fn patch_from_value(
        &mut self,
        id: &str,
        patch: &Value,
    ) -> Result<Option<qioqio_contract::EndpointConfig>, PolicyError> {
        let builtin_ids = self.builtin_ids();
        let Some(pos) = self.endpoints.iter().position(|e| e.id == id) else {
            return Ok(None);
        };
        let mut updated = self.endpoints[pos].clone();
        let mut merged_contract = updated.to_contract(&builtin_ids);
        if let Some(en) = patch.get("enabled").and_then(Value::as_bool) {
            merged_contract.enabled = en;
        }
        if let Some(p) = patch.get("provider").and_then(Value::as_str) {
            merged_contract.provider = (!p.trim().is_empty()).then(|| p.trim().to_string());
        }
        if let Some(h) = patch.get("hosts")
            && let Ok(hosts) = serde_json::from_value::<Vec<String>>(h.clone())
        {
            merged_contract.hosts = hosts;
        }
        if let Some(ports_val) = patch.get("ports")
            && let Ok(ports) = serde_json::from_value::<Vec<u16>>(ports_val.clone())
        {
            merged_contract.ports = ports;
        }
        if let Some(a) = patch.get("adapter").and_then(Value::as_str) {
            merged_contract.adapter = a.to_string();
        }
        if let Some(r) = patch.get("routes")
            && let Ok(routes) =
                serde_json::from_value::<Vec<qioqio_contract::EndpointRoute>>(r.clone())
        {
            merged_contract.routes = routes;
        }
        if let Some(p) = patch.get("protocols")
            && let Ok(protocols) =
                serde_json::from_value::<Vec<qioqio_contract::EndpointProtocol>>(p.clone())
        {
            merged_contract.protocols = protocols;
        }
        updated = Self::rule_from_contract(&merged_contract)?;
        self.endpoints[pos] = updated.clone();
        Ok(Some(updated.to_contract(&builtin_ids)))
    }

    /// 删除自定义 Endpoint；内置 Endpoint 禁止删除。
    pub fn delete_custom(&mut self, id: &str) -> Result<bool, PolicyError> {
        if self.builtin_ids().contains(&id) {
            return Err(PolicyError::InvalidDocument(format!(
                "builtin endpoint '{id}' cannot be deleted (disable it instead)"
            )));
        }
        let before = self.endpoints.len();
        self.endpoints.retain(|e| e.id != id);
        Ok(self.endpoints.len() != before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_declare_full_surface() {
        // Python test_adapter_capabilities: 每个适配器必须声明完整支持面。
        for cap in ADAPTER_CAPABILITIES {
            assert!(
                !cap.methods.is_empty(),
                "{} must declare methods",
                cap.adapter
            );
            assert!(!cap.paths.is_empty(), "{} must declare paths", cap.adapter);
            assert!(!cap.request_schema.is_empty());
            assert!(!cap.response_schema.is_empty());
            assert!(!cap.usage_schema.is_empty());
            assert!(
                !cap.cancellation.is_empty(),
                "{} must declare cancellation",
                cap.adapter
            );
        }
    }

    #[test]
    fn gemini_adapter_is_supported() {
        let cap = adapter_capability("gemini").unwrap();
        assert!(cap.gateway_support);
        assert!(cap.note.to_ascii_lowercase().contains("gemini"));
        let registry = EndpointRegistry::builtin();
        let m = registry
            .match_request(
                "generativelanguage.googleapis.com",
                443,
                "POST",
                "/v1beta/models/gemini-2.0-flash:generateContent",
                false,
            )
            .unwrap();
        assert_eq!(m.adapter, "gemini");
        assert!(m.supported_by_gateway());
        assert!(m.capability().unwrap().gateway_support);
    }

    #[test]
    fn openai_compat_shares_chat_codec() {
        assert_eq!(
            adapter_wire_protocol("openai_compat"),
            adapter_wire_protocol("openai_chat")
        );
        assert_eq!(
            adapter_capability("openai_compat")
                .unwrap()
                .contract_protocol,
            "openai-compat"
        );
        let doc = EndpointDocument {
            version: 1,
            endpoints: Some(vec![EndpointRule {
                id: "my-compat".into(),
                provider: "self-hosted".into(),
                hosts: vec!["llm.corp.internal".into()],
                ports: vec![443],
                protocols: vec!["https".into()],
                adapter: "openai_compat".into(),
                routes: vec![route_def("/v1/chat/completions", &["POST"], &["https"])],
                enabled: true,
            }]),
        };
        let registry = EndpointRegistry::from_document(&doc).unwrap();
        let m = registry
            .match_request(
                "llm.corp.internal",
                443,
                "POST",
                "/v1/chat/completions",
                false,
            )
            .unwrap();
        assert!(m.supported_by_gateway());
    }

    #[test]
    fn unknown_adapter_write_rejected() {
        let doc: EndpointDocument = serde_json::from_str(
            r#"{"version":1,"endpoints":[{"id":"weird","provider":"x","hosts":["weird.example"],
                "ports":[443],"adapter":"not_a_real_adapter","routes":[{"path":"/","methods":["POST"]}]}]}"#,
        )
        .unwrap();
        let err = EndpointRegistry::from_document(&doc).unwrap_err();
        assert!(matches!(err, PolicyError::UnsupportedAdapter(_)));
    }

    fn route_def(path: &str, methods: &[&str], protocols: &[&str]) -> EndpointRouteDef {
        EndpointRouteDef {
            path: path.into(),
            methods: methods.iter().map(std::string::ToString::to_string).collect(),
            protocols: protocols.iter().map(std::string::ToString::to_string).collect(),
            enabled: true,
        }
    }

    #[test]
    fn route_def_defaults() {
        let raw: Value = serde_json::json!({"path": "/v1/messages"});
        let route: EndpointRouteDef = serde_json::from_value(raw).unwrap();
        assert_eq!(route.methods, vec!["POST".to_string()]);
        assert_eq!(route.protocols, vec!["https".to_string()]);
        assert!(route.enabled);
    }

    #[test]
    fn path_matching_semantics() {
        assert!(path_matches("/v1/messages", "/v1/messages"));
        assert!(path_matches("/v1/messages/", "/v1/messages"));
        assert!(path_matches("/v1/messages?x=1", "/v1/messages"));
        assert!(path_matches(
            "/v1beta/models/x:generateContent",
            "/v1beta/models/*:generateContent"
        ));
        assert!(!path_matches("/v1/models", "/v1/messages"));
        // re: 前缀走 regex fullmatch。
        assert!(path_matches(
            "/v1/models/gemini-1:generateContent",
            "re:/v1\\d*/models/.*"
        ));
        assert!(!path_matches("/x/v1/models/gemini", "re:/v1\\d*/models/.*"));
        // 非法 regex 不 panic，按不匹配处理。
        assert!(!path_matches("/anything", "re:(["));
    }
}
