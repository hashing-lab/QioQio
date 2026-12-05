//! CAS 指纹：apply 成功后的系统状态基线，restore 前对拍。
//!
//! 行为基准：stage-9-rust-migration-plan.md §5.3.3
//! （`AppStateFingerprint` = effective + 每 service 持久化 config）与
//! archive/python-legacy/router/system_proxy.py 的 `matches_snapshot`
//! 宽松等价规则。规范化：
//! - `None`/`""`/`0` 与键缺失在 enable=0 时等价；
//! - enable=1 时 host/port 必须精确相等；
//! - `ExceptionsList` 逐项、保序——顺序变化即视为外部变更（宁可让出所有权）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{JsonMap, PROXY_KEYS, boolish, int_of, string_of};

/// matches_snapshot 参与对拍的键（system_proxy.py:579-592，无 ExceptionsList）。
pub const EFFECTIVE_MATCH_KEYS: [&str; 12] = [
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
];

const ENABLE_KEYS: [&str; 5] = [
    "HTTPEnable",
    "HTTPSEnable",
    "SOCKSEnable",
    "ProxyAutoConfigEnable",
    "ProxyAutoDiscoveryEnable",
];

/// 接管后的状态指纹（journal `appliedFingerprint` 字段）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppliedFingerprint {
    /// apply 后的 effective dictionary。
    pub effective: JsonMap,
    /// apply 后每个已写服务的持久化 config（服务名 → config）。
    pub services: BTreeMap<String, JsonMap>,
}

impl AppliedFingerprint {
    /// 从当前状态抓取（apply 完成后调用一次）。
    #[must_use]
    pub fn capture(active: &JsonMap, services: &[(String, &JsonMap)]) -> Self {
        Self {
            effective: active.clone(),
            services: services
                .iter()
                .map(|(name, config)| (name.clone(), (*config).clone()))
                .collect(),
        }
    }

    /// 当前状态是否仍与指纹一致（CAS 判定）。
    ///
    /// `current_services` 需要覆盖指纹里的全部服务；缺服务视为不等
    /// （服务消失本身就是变更）。
    #[must_use]
    pub fn matches_current(
        &self,
        active: &JsonMap,
        current_services: &BTreeMap<String, JsonMap>,
    ) -> bool {
        if !service_configs_equiv(&self.effective, active) {
            return false;
        }
        self.services.iter().all(|(name, recorded)| {
            current_services
                .get(name)
                .is_some_and(|current| service_configs_equiv(recorded, current))
        })
    }

    /// 指纹覆盖的服务中，与当前值仍然一致的服务名列表（逐服务 CAS）。
    #[must_use]
    pub fn still_matching_services(
        &self,
        current_services: &BTreeMap<String, JsonMap>,
    ) -> Vec<String> {
        self.services
            .iter()
            .filter(|(name, recorded)| {
                current_services
                    .get(*name)
                    .is_some_and(|current| service_configs_equiv(recorded, current))
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// 指纹覆盖的服务中，已被外部修改的服务名（external_change 归因）。
    #[must_use]
    pub fn externally_changed_services(
        &self,
        current_services: &BTreeMap<String, JsonMap>,
    ) -> Vec<String> {
        let matching: std::collections::HashSet<String> = self
            .still_matching_services(current_services)
            .into_iter()
            .collect();
        self.services
            .keys()
            .filter(|name| !matching.contains(*name))
            .cloned()
            .collect()
    }
}

/// 服务级持久化 config 等价（PROXY_KEYS 全集，含 ExceptionsList 保序）。
#[must_use]
pub fn service_configs_equiv(recorded: &JsonMap, current: &JsonMap) -> bool {
    PROXY_KEYS
        .iter()
        .all(|&key| proxy_value_equiv(key, recorded.get(key), current.get(key)))
}

/// effective dictionary 等价（matches_snapshot 的 12 键子集）。
#[must_use]
pub fn effective_maps_equiv(recorded: &JsonMap, current: &JsonMap) -> bool {
    EFFECTIVE_MATCH_KEYS
        .iter()
        .all(|&key| proxy_value_equiv(key, recorded.get(key), current.get(key)))
}

/// 单键等价（缺失/None/""/0 与显式零值等价；enable=1 时精确）。
#[must_use]
pub fn proxy_value_equiv(key: &str, recorded: Option<&Value>, current: Option<&Value>) -> bool {
    if key == "ExceptionsList" {
        let recorded = recorded
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let current = current
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        return recorded.len() == current.len()
            && recorded
                .iter()
                .zip(current.iter())
                .all(|(a, b)| string_of(Some(a)) == string_of(Some(b)));
    }
    if ENABLE_KEYS.contains(&key) {
        return boolish(recorded) == boolish(current);
    }
    if key.ends_with("Port") {
        let recorded = int_of(recorded, 0);
        let current = int_of(current, 0);
        return recorded == current;
    }
    // host / URLString：字符串精确相等（"" 等价于缺失）。
    string_of(recorded) == string_of(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(value: serde_json::Value) -> JsonMap {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn normalization_equates_missing_with_zero() {
        // enable=0 时缺失 == 0 == "" == null。
        assert!(proxy_value_equiv("HTTPEnable", None, Some(&json!(0))));
        assert!(proxy_value_equiv(
            "HTTPEnable",
            Some(&json!(1)),
            Some(&json!(true))
        ));
        assert!(!proxy_value_equiv(
            "HTTPEnable",
            Some(&json!(1)),
            Some(&json!(0))
        ));
        assert!(proxy_value_equiv("HTTPProxy", None, Some(&json!(""))));
        assert!(!proxy_value_equiv(
            "HTTPProxy",
            Some(&json!("127.0.0.1")),
            Some(&json!("localhost"))
        ));
        assert!(proxy_value_equiv("HTTPPort", None, Some(&json!(0))));
        assert!(!proxy_value_equiv(
            "HTTPPort",
            Some(&json!(18080)),
            Some(&json!(18081))
        ));
    }

    #[test]
    fn exceptions_list_order_matters() {
        let recorded = json!(["*.local", "192.168.0.0/16"]);
        let reordered = json!(["192.168.0.0/16", "*.local"]);
        assert!(proxy_value_equiv(
            "ExceptionsList",
            Some(&recorded),
            Some(&recorded)
        ));
        // 顺序变化即视为变更（宁可让出所有权）。
        assert!(!proxy_value_equiv(
            "ExceptionsList",
            Some(&recorded),
            Some(&reordered)
        ));
        // 非空 → 空/缺失是变更；空 ↔ 缺失等价。
        assert!(!proxy_value_equiv("ExceptionsList", Some(&recorded), None));
        assert!(proxy_value_equiv("ExceptionsList", Some(&json!([])), None));
    }

    #[test]
    fn fingerprint_matches_only_untouched_state() {
        let active = map(json!({
            "HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 18080,
            "HTTPSEnable": 1, "HTTPSProxy": "127.0.0.1", "HTTPSPort": 18080,
            "SOCKSEnable": 0,
        }));
        let wifi_config = map(json!({
            "HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 18080,
            "HTTPSEnable": 1, "HTTPSProxy": "127.0.0.1", "HTTPSPort": 18080,
            "ExceptionsList": ["*.local"],
        }));
        let fingerprint =
            AppliedFingerprint::capture(&active, &[("Wi-Fi".to_string(), &wifi_config)]);
        let mut current_services = BTreeMap::new();
        current_services.insert("Wi-Fi".to_string(), wifi_config.clone());
        assert!(fingerprint.matches_current(&active, &current_services));

        // 用户改端口。
        let mut user_changed = wifi_config.clone();
        user_changed.insert("HTTPPort".into(), json!(7890));
        current_services.insert("Wi-Fi".to_string(), user_changed);
        assert!(!fingerprint.matches_current(&active, &current_services));
        assert_eq!(
            fingerprint.externally_changed_services(&current_services),
            vec!["Wi-Fi".to_string()]
        );
        assert!(
            fingerprint
                .still_matching_services(&current_services)
                .is_empty()
        );

        // 用户改 effective（ PAC 事后开启）。
        let mut pac_active = active.clone();
        pac_active.insert("ProxyAutoConfigEnable".into(), json!(1));
        let mut restored_services = BTreeMap::new();
        restored_services.insert("Wi-Fi".to_string(), wifi_config.clone());
        assert!(!fingerprint.matches_current(&pac_active, &restored_services));
    }

    #[test]
    fn missing_current_service_counts_as_changed() {
        let fingerprint = AppliedFingerprint::capture(
            &map(json!({"HTTPEnable": 0})),
            &[("Wi-Fi".to_string(), &JsonMap::new())],
        );
        let empty = BTreeMap::new();
        assert!(!fingerprint.matches_current(&map(json!({"HTTPEnable": 0})), &empty));
        assert_eq!(
            fingerprint.externally_changed_services(&empty),
            vec!["Wi-Fi"]
        );
    }

    #[test]
    fn effective_equiv_matches_python_matches_snapshot() {
        // matches_snapshot：缺失键不因显式 0/false 而失败。
        let recorded = map(json!({}));
        let current = map(json!({"HTTPEnable": 0, "HTTPPort": 0, "SOCKSEnable": false}));
        assert!(effective_maps_equiv(&recorded, &current));
        // PAC 缺失 vs 显式 false 也等价；显式 true 不等价。
        let pac_on = map(json!({"ProxyAutoConfigEnable": 1}));
        assert!(!effective_maps_equiv(&recorded, &pac_on));
    }

    #[test]
    fn fingerprint_roundtrips_through_json() {
        let active = map(json!({"HTTPEnable": 1, "HTTPPort": 18080}));
        let config = map(json!({"HTTPEnable": 1, "HTTPPort": 18080}));
        let fingerprint = AppliedFingerprint::capture(&active, &[("Wi-Fi".into(), &config)]);
        let value = serde_json::to_value(&fingerprint).unwrap();
        assert!(value["services"]["Wi-Fi"].is_object());
        let round: AppliedFingerprint = serde_json::from_value(value).unwrap();
        assert_eq!(round, fingerprint);
    }
}
