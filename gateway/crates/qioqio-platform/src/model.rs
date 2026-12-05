//! System Proxy 快照模型：两级（effective dictionary + 每 service 持久化 config）。
//!
//! 行为基准：archive/python-legacy/router/system_proxy.py
//! （`PROXY_KEYS`/`_boolish`/`_int`/`_strip_internal`/`Snapshot.to_dict`）。
//! effective runtime proxy dictionary（`SCDynamicStoreCopyProxies`）与
//! persistent SCPreferences 状态（每 service 的 proxies protocol config）
//! 永远分开保存，写入只触碰被选中的 service。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{PlatformError, Result};

/// JSON object 别名（快照 config / effective dictionary 的形状）。
pub type JsonMap = serde_json::Map<String, Value>;

/// 代理相关键（system_proxy.py:41-55 逐字节一致；顺序即 diff 顺序）。
pub const PROXY_KEYS: [&str; 13] = [
    "HTTPEnable",
    "HTTPProxy",
    "HTTPPort",
    "HTTPSEnable",
    "HTTPSProxy",
    "HTTPSPort",
    "SOCKSEnable",
    "SOCKSProxy",
    "SOCKSPort",
    "ProxyAutoConfigEnable",
    "ProxyAutoConfigURLString",
    "ProxyAutoDiscoveryEnable",
    "ExceptionsList",
];

/// PAC / WPAD 是否启用（system_proxy.py `_boolish` 语义）。
pub fn pac_or_wpad_enabled(map: &JsonMap) -> bool {
    boolish(map.get("ProxyAutoConfigEnable")) || boolish(map.get("ProxyAutoDiscoveryEnable"))
}

/// bool 宽松转换（Python `_boolish`：bool/number/str("1","true","yes","on")）。
pub fn boolish(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Some(_) => false,
    }
}

/// 整数宽松转换（Python `_int`：转换失败回默认值）。
pub fn int_of(value: Option<&Value>, default: i64) -> i64 {
    match value {
        None | Some(Value::Null) => default,
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
        Some(_) => default,
    }
}

/// 字符串转换（None/missing → 空串；其余 to_string 形式）。
pub fn string_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// 递归剔除 `__` 前缀键（Python `_strip_internal`：SC 内部字段不落盘）。
#[must_use]
pub fn strip_internal(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = JsonMap::new();
            for (key, item) in map {
                if key.starts_with("__") {
                    continue;
                }
                out.insert(key.clone(), strip_internal(item));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(strip_internal).collect()),
        other => other.clone(),
    }
}

/// 单个 network service 的持久化快照。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSnapshot {
    /// service 显示名（networksetup 参数用它，如 `Wi-Fi`）。
    #[serde(default)]
    pub name: String,
    /// 稳定 service ID（SCNetworkServiceGetServiceID）。
    #[serde(default)]
    pub service_id: String,
    /// BSD 设备名（如 `en0`）；无接口时为空。
    #[serde(default)]
    pub device: String,
    /// service 本身是否启用。
    #[serde(default, deserialize_with = "de_boolish")]
    pub enabled: bool,
    /// proxies protocol 是否启用。
    #[serde(default, deserialize_with = "de_boolish")]
    pub protocol_enabled: bool,
    /// 持久化代理 config（PROXY_KEYS 子集 + SC 附加键）。
    #[serde(default)]
    pub config: JsonMap,
}

impl ServiceSnapshot {
    /// 空 config（系统未配置过任何代理）。
    #[must_use]
    pub fn config_is_empty(&self) -> bool {
        self.config.is_empty()
    }
}

/// 完整两级快照（rollback 的唯一来源）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxySnapshot {
    /// 抓取时间（scproxy 的 ISO8601 字符串；仅诊断用，恢复逻辑不依赖它）。
    #[serde(default)]
    pub captured_at: String,
    /// effective runtime proxy dictionary。
    #[serde(default)]
    pub active: JsonMap,
    /// 每个 network service 的持久化状态。
    #[serde(default)]
    pub services: Vec<ServiceSnapshot>,
}

impl ProxySnapshot {
    /// 按名字找 service。
    #[must_use]
    pub fn service(&self, name: &str) -> Option<&ServiceSnapshot> {
        self.services.iter().find(|item| item.name == name)
    }

    /// 从 scproxy helper 的 JSON 输出解析（system_proxy.py `snapshot()` 语义）。
    ///
    /// # Errors
    /// 顶层不是 JSON object 时返回 [`PlatformError::InvalidPayload`]。
    pub fn from_scproxy_json(raw: &Value) -> Result<Self> {
        let obj = raw.as_object().ok_or_else(|| {
            PlatformError::InvalidPayload("scproxy output is not an object".into())
        })?;
        let active = strip_internal(obj.get("active").unwrap_or(&Value::Null));
        let active = active.as_object().cloned().unwrap_or_default();
        let mut services = Vec::new();
        if let Some(items) = obj.get("services").and_then(Value::as_array) {
            for item in items {
                let item = strip_internal(item);
                let Some(service) = item.as_object() else {
                    continue;
                };
                let config = service
                    .get("config")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                services.push(ServiceSnapshot {
                    name: string_of(service.get("name")),
                    service_id: string_of(service.get("serviceId")),
                    device: string_of(service.get("device")),
                    enabled: service
                        .get("enabled")
                        .is_none_or(|value| boolish(Some(value))),
                    protocol_enabled: service
                        .get("protocolEnabled")
                        .is_none_or(|value| boolish(Some(value))),
                    config,
                });
            }
        }
        Ok(Self {
            captured_at: string_of(obj.get("capturedAt")),
            active,
            services,
        })
    }
}

/// serde 辅助：宽松 bool（0/1/"true"/…）。
fn de_boolish<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(boolish(Some(&value)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn boolish_matches_python() {
        // system_proxy.py `_boolish` 等价用例。
        assert!(boolish(Some(&json!(true))));
        assert!(boolish(Some(&json!(1))));
        assert!(boolish(Some(&json!(1.0))));
        assert!(boolish(Some(&json!("YES"))));
        assert!(boolish(Some(&json!("on"))));
        assert!(!boolish(Some(&json!(false))));
        assert!(!boolish(Some(&json!(0))));
        assert!(!boolish(Some(&json!("off"))));
        assert!(!boolish(Some(&json!(""))));
        assert!(!boolish(None));
        assert!(!boolish(Some(&Value::Null)));
    }

    #[test]
    fn int_of_matches_python() {
        assert_eq!(int_of(Some(&json!(8080)), 0), 8080);
        assert_eq!(int_of(Some(&json!("8080")), 0), 8080);
        assert_eq!(int_of(Some(&json!(null)), 7), 7);
        assert_eq!(int_of(Some(&json!("not-a-number")), 7), 7);
        assert_eq!(int_of(None, 7), 7);
    }

    #[test]
    fn strip_internal_drops_double_underscore_keys() {
        let raw = json!({
            "HTTPEnable": 1,
            "__SCInternal": "x",
            "nested": {"__hidden": 1, "keep": 2},
            "list": [{"__h": 1, "v": 3}],
        });
        let stripped = strip_internal(&raw);
        let obj = stripped.as_object().unwrap();
        assert!(!obj.contains_key("__SCInternal"));
        assert!(obj.contains_key("HTTPEnable"));
        assert_eq!(obj["nested"]["keep"], json!(2));
        assert!(!obj["nested"].as_object().unwrap().contains_key("__hidden"));
        assert_eq!(obj["list"][0]["v"], json!(3));
    }

    #[test]
    fn scproxy_json_parses_two_levels() {
        let raw = json!({
            "capturedAt": "2026-11-21T00:00:00Z",
            "active": {"HTTPEnable": 1, "HTTPPort": 18080, "HTTPProxy": "127.0.0.1", "__x": 1},
            "services": [
                {"name": "Wi-Fi", "serviceId": "svc-0", "device": "en0",
                 "enabled": true, "protocolEnabled": true,
                 "config": {"HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 18080}},
                {"name": "Ethernet", "serviceId": "svc-1", "device": "en1",
                 "enabled": 1, "protocolEnabled": 1, "config": {}},
            ],
        });
        let snapshot = ProxySnapshot::from_scproxy_json(&raw).unwrap();
        assert_eq!(snapshot.captured_at, "2026-11-21T00:00:00Z");
        assert_eq!(snapshot.active.get("HTTPPort"), Some(&json!(18080)));
        assert!(!snapshot.active.contains_key("__x"));
        assert_eq!(snapshot.services.len(), 2);
        let wifi = snapshot.service("Wi-Fi").unwrap();
        assert_eq!(wifi.device, "en0");
        assert_eq!(wifi.service_id, "svc-0");
        assert!(wifi.enabled);
        assert_eq!(wifi.config.get("HTTPPort"), Some(&json!(18080)));
        // 数值形态的 enabled 也解析为 true。
        assert!(snapshot.service("Ethernet").unwrap().enabled);
        assert!(snapshot.service("Ethernet").unwrap().config_is_empty());
        assert!(snapshot.service("missing").is_none());
    }

    #[test]
    fn scproxy_json_rejects_non_object() {
        let err = ProxySnapshot::from_scproxy_json(&json!([1, 2])).unwrap_err();
        assert!(matches!(err, PlatformError::InvalidPayload(_)));
    }

    #[test]
    fn pac_or_wpad_detection() {
        let pac_on = json!({"ProxyAutoConfigEnable": 1});
        assert!(pac_or_wpad_enabled(pac_on.as_object().unwrap()));
        let wpad_on = json!({"ProxyAutoDiscoveryEnable": true});
        assert!(pac_or_wpad_enabled(wpad_on.as_object().unwrap()));
        let both_off = json!({"ProxyAutoConfigEnable": 0, "ProxyAutoDiscoveryEnable": "off"});
        assert!(!pac_or_wpad_enabled(both_off.as_object().unwrap()));
    }

    #[test]
    fn proxy_keys_match_python_list() {
        // 与 system_proxy.py:41-55 逐项一致（顺序也是 diff 输出顺序）。
        let expected = [
            "HTTPEnable",
            "HTTPProxy",
            "HTTPPort",
            "HTTPSEnable",
            "HTTPSProxy",
            "HTTPSPort",
            "SOCKSEnable",
            "SOCKSProxy",
            "SOCKSPort",
            "ProxyAutoConfigEnable",
            "ProxyAutoConfigURLString",
            "ProxyAutoDiscoveryEnable",
            "ExceptionsList",
        ];
        assert_eq!(PROXY_KEYS, expected);
    }

    #[test]
    fn snapshot_serializes_camel_case() {
        let snapshot = ProxySnapshot {
            captured_at: "t".into(),
            active: JsonMap::new(),
            services: vec![ServiceSnapshot {
                name: "Wi-Fi".into(),
                service_id: "svc-0".into(),
                device: "en0".into(),
                enabled: true,
                protocol_enabled: true,
                config: JsonMap::new(),
            }],
        };
        let value = serde_json::to_value(&snapshot).unwrap();
        let service = &value["services"][0];
        assert_eq!(service["serviceId"], json!("svc-0"));
        assert_eq!(service["protocolEnabled"], json!(true));
        assert_eq!(value["capturedAt"], json!("t"));
        let round: ProxySnapshot = serde_json::from_value(value).unwrap();
        assert_eq!(round, snapshot);
    }
}
