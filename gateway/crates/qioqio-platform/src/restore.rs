//! 恢复配置的构造与字段级 CAS 过滤。
//!
//! 职责划分：CAS 判定（是否允许写）在 [`crate::fingerprint`] 与事务层；
//! 这里把「允许写」翻译成 backend [`crate::backend::SystemProxyBackend::restore`]
//! 的精确 config 形状。字段级 CAS：当前值仍等于 QioQio 当时写入值的字段
//! 才保留；用户改过的字段被剔除 → backend 对缺席字段不触碰，绝不覆盖。

use crate::fingerprint::proxy_value_equiv;
use crate::model::{JsonMap, PROXY_KEYS};
use serde_json::json;

/// 显式全关 config（空配置服务的恢复形状；plan §5.3.2 修复 Python 跳过缺陷）。
#[must_use]
pub fn explicit_off_config() -> JsonMap {
    let mut config = JsonMap::new();
    for key in [
        "HTTPEnable",
        "HTTPSEnable",
        "SOCKSEnable",
        "ProxyAutoConfigEnable",
        "ProxyAutoDiscoveryEnable",
    ] {
        config.insert(key.to_string(), json!(false));
    }
    // ExceptionsList 缺席即「写 Empty」（restore 语义），显式放入更清晰。
    config.insert("ExceptionsList".to_string(), json!([]));
    config
}

/// 字段级 CAS 过滤：只保留「当前值仍等于当时写入值」的键。
///
/// 返回 (过滤后 config, 被剔除键列表)。被剔除的键 = 用户/其他程序运行期间
/// 主动修改的字段；恢复时对缺席字段不触碰，绝不覆盖它们。
#[must_use]
pub fn cas_filtered_config(recorded: &JsonMap, current: &JsonMap) -> (JsonMap, Vec<String>) {
    let mut kept = JsonMap::new();
    let mut dropped = Vec::new();
    for key in PROXY_KEYS {
        let Some(recorded_value) = recorded.get(key) else {
            continue;
        };
        if proxy_value_equiv(key, Some(recorded_value), current.get(key)) {
            kept.insert(key.to_string(), recorded_value.clone());
        } else {
            dropped.push(key.to_string());
        }
    }
    (kept, dropped)
}

/// 服务是否为「空配置」：没有任何 PROXY_KEYS 键（值为零不算空）。
#[must_use]
pub fn recorded_config_is_empty(recorded: &JsonMap) -> bool {
    PROXY_KEYS.iter().all(|key| !recorded.contains_key(*key))
}

/// 快照记录的 config + 显式全关兜底的组合：
/// 空记录 → [`explicit_off_config`]；否则原样（CAS 过滤前）。
#[must_use]
pub fn restore_config_or_off(recorded: &JsonMap) -> JsonMap {
    if recorded_config_is_empty(recorded) {
        explicit_off_config()
    } else {
        recorded.clone()
    }
}

/// scheme 三键（enable/host/port）是否在过滤后的 config 中保持完整等价。
#[must_use]
pub fn scheme_kept(filtered: &JsonMap, recorded: &JsonMap, prefix: &str) -> bool {
    ["Enable", "Proxy", "Port"].iter().all(|suffix| {
        let key = format!("{prefix}{suffix}");
        recorded.get(key.as_str()).is_some() == filtered.get(key.as_str()).is_some()
    })
}

/// CAS 基线：restore 时「当前值必须仍等于 QioQio 当时写入的值」中的
/// 「当时写入的值」。
///
/// - 指纹存在：直接用指纹里该服务的 config（apply 后抓取）；
/// - 无指纹（v1 / prepared 中途崩溃）：按 takeover 写入形状推导
///   （HTTP/HTTPS(/SOCKS) = 我们的 host/port + on），其余键取 snapshot 原状；
/// - 归一化：bypass / PAC enable / WPAD enable 缺席一律按「空/关」参与 CAS
///   （这样空配置服务也会显式写 Empty/off，满足 plan §5.3.2）。
#[must_use]
pub fn cas_baseline_for_service(
    fingerprint_config: Option<&JsonMap>,
    snapshot_config: &JsonMap,
    expected_host: &str,
    expected_port: u16,
    socks_port: Option<u16>,
) -> JsonMap {
    let mut baseline = match fingerprint_config {
        Some(config) => config.clone(),
        None => {
            let mut derived = snapshot_config.clone();
            let port = serde_json::json!(expected_port);
            derived.insert("HTTPEnable".into(), serde_json::json!(1));
            derived.insert("HTTPProxy".into(), serde_json::json!(expected_host));
            derived.insert("HTTPPort".into(), port.clone());
            derived.insert("HTTPSEnable".into(), serde_json::json!(1));
            derived.insert("HTTPSProxy".into(), serde_json::json!(expected_host));
            derived.insert("HTTPSPort".into(), port);
            if let Some(socks) = socks_port {
                derived.insert("SOCKSEnable".into(), serde_json::json!(1));
                derived.insert("SOCKSProxy".into(), serde_json::json!(expected_host));
                derived.insert("SOCKSPort".into(), serde_json::json!(socks));
            }
            derived
        }
    };
    baseline
        .entry("ExceptionsList".to_string())
        .or_insert_with(|| serde_json::json!([]));
    baseline
        .entry("ProxyAutoConfigEnable".to_string())
        .or_insert_with(|| serde_json::json!(false));
    baseline
        .entry("ProxyAutoDiscoveryEnable".to_string())
        .or_insert_with(|| serde_json::json!(false));
    baseline
}

/// 把 CAS 过滤后（仍属于我们）的键投影为「要写回的目标状态」：
/// 值取 snapshot（接管前的用户原状）；snapshot 缺席的键写成显式零值
/// （enable→false、bypass→[]），host/port/URL 缺席则不写入
/// （restore 语义：scheme 只剩 enable → 显式 off）。
#[must_use]
pub fn project_to_snapshot(filtered: &JsonMap, snapshot: &JsonMap) -> JsonMap {
    let mut out = JsonMap::new();
    for key in filtered.keys() {
        if let Some(value) = snapshot.get(key) {
            out.insert(key.clone(), value.clone());
        } else if key.ends_with("Enable") {
            out.insert(key.clone(), serde_json::json!(false));
        } else if key == "ExceptionsList" {
            out.insert(key.clone(), serde_json::json!([]));
        }
        // host/port/URLString：snapshot 缺席时不写入（配合 enable=false → off）。
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::boolish;
    use serde_json::Value;

    fn map(value: Value) -> JsonMap {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn cas_filter_keeps_untouched_fields_and_drops_user_changes() {
        let recorded = map(serde_json::json!({
            "HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 18080,
            "HTTPSEnable": 1, "HTTPSProxy": "127.0.0.1", "HTTPSPort": 18080,
            "ExceptionsList": ["*.local"],
            "ProxyAutoConfigEnable": 0,
        }));
        // 用户把 HTTPS 端口改成 7890。
        let mut current = recorded.clone();
        current.insert("HTTPSPort".to_string(), serde_json::json!(7890));
        let (filtered, dropped) = cas_filtered_config(&recorded, &current);
        assert_eq!(dropped, vec!["HTTPSPort".to_string()]);
        assert!(filtered.contains_key("HTTPEnable"));
        assert!(filtered.contains_key("HTTPSProxy"));
        assert!(!filtered.contains_key("HTTPSPort"));
        assert!(filtered.contains_key("ExceptionsList"));
    }

    #[test]
    fn empty_recorded_yields_explicit_off() {
        let empty = JsonMap::new();
        assert!(recorded_config_is_empty(&empty));
        let config = restore_config_or_off(&empty);
        assert!(!boolish(config.get("HTTPEnable")));
        assert!(!boolish(config.get("HTTPSEnable")));
        assert!(!boolish(config.get("SOCKSEnable")));
        assert!(!boolish(config.get("ProxyAutoConfigEnable")));
        assert!(!boolish(config.get("ProxyAutoDiscoveryEnable")));
        assert_eq!(config.get("ExceptionsList"), Some(&serde_json::json!([])));
    }

    #[test]
    fn all_user_changed_drops_everything() {
        let recorded = map(serde_json::json!({
            "HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 18080,
        }));
        let current = map(serde_json::json!({
            "HTTPEnable": 0, "HTTPProxy": "proxy.corp", "HTTPPort": 7890,
        }));
        let (filtered, dropped) = cas_filtered_config(&recorded, &current);
        assert_eq!(dropped.len(), 3);
        assert!(filtered.is_empty());
        assert!(!scheme_kept(&filtered, &recorded, "HTTP"));
    }

    #[test]
    fn scheme_partial_drop_detected() {
        let recorded = map(serde_json::json!({
            "HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 18080,
        }));
        let mut current = recorded.clone();
        current.insert("HTTPPort".to_string(), serde_json::json!(7890));
        let (filtered, _) = cas_filtered_config(&recorded, &current);
        assert!(!scheme_kept(&filtered, &recorded, "HTTP"));
        assert!(scheme_kept(&filtered, &recorded, "HTTPS"));
    }

    #[test]
    fn derived_baseline_covers_our_keys_and_normalized_offs() {
        // 空 snapshot（无指纹）：基线 = 我们写入的键 + 归一化 off 键。
        let baseline =
            cas_baseline_for_service(None, &JsonMap::new(), "127.0.0.1", 18_080, Some(18_083));
        for key in [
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
            "ProxyAutoDiscoveryEnable",
            "ExceptionsList",
        ] {
            assert!(baseline.contains_key(key), "baseline must contain {key}");
        }
        assert!(!boolish(baseline.get("ProxyAutoConfigEnable")));
        assert_eq!(baseline.get("ExceptionsList"), Some(&serde_json::json!([])));
    }

    #[test]
    fn fingerprint_baseline_used_verbatim_plus_normalization() {
        let fingerprint = map(serde_json::json!({
            "HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 18080,
        }));
        let baseline = cas_baseline_for_service(
            Some(&fingerprint),
            &map(serde_json::json!({"HTTPEnable": 0})), // snapshot 不应混入
            "127.0.0.1",
            18_080,
            None,
        );
        assert_eq!(int_of_baseline(&baseline, "HTTPPort"), 18_080);
        // snapshot 的 enable=0 不覆盖指纹（指纹才是「我们写入的值」）。
        assert!(boolish(baseline.get("HTTPEnable")));
        assert_eq!(baseline.get("ExceptionsList"), Some(&serde_json::json!([])));
    }

    fn int_of_baseline(baseline: &JsonMap, key: &str) -> i64 {
        baseline.get(key).and_then(Value::as_i64).unwrap_or(0)
    }

    #[test]
    fn projection_maps_kept_keys_to_snapshot_values() {
        // filtered = CAS 后仍属于我们的键（全保留）。
        let filtered = map(serde_json::json!({
            "HTTPEnable": 1, "HTTPProxy": "127.0.0.1", "HTTPPort": 18080,
            "HTTPSEnable": 1,
            "ExceptionsList": ["x"],
        }));
        let snapshot = map(serde_json::json!({
            "HTTPEnable": 1, "HTTPProxy": "proxy.corp", "HTTPPort": 7890,
        }));
        let projected = project_to_snapshot(&filtered, &snapshot);
        // snapshot 有的键 → 用 snapshot 值（恢复用户原状，非我们写入的值）。
        assert_eq!(
            projected.get("HTTPProxy"),
            Some(&serde_json::json!("proxy.corp"))
        );
        assert_eq!(projected.get("HTTPPort"), Some(&serde_json::json!(7890)));
        assert_eq!(projected.get("HTTPEnable"), Some(&serde_json::json!(1)));
        // snapshot 缺席 → 显式零值（HTTPSEnable→false → restore 显式关掉；
        // bypass→[] → restore 写 Empty）。
        assert_eq!(
            projected.get("HTTPSEnable"),
            Some(&serde_json::json!(false))
        );
        assert_eq!(
            projected.get("ExceptionsList"),
            Some(&serde_json::json!([]))
        );
    }

    #[test]
    fn projection_with_dropped_port_turns_scheme_off() {
        // 用户改了端口 → HTTPPort 被 CAS 剔除 → host 在、port 缺 → restore off。
        let filtered = map(serde_json::json!({
            "HTTPEnable": 1, "HTTPProxy": "proxy.corp",
        }));
        let snapshot = map(serde_json::json!({
            "HTTPEnable": 1, "HTTPProxy": "proxy.corp", "HTTPPort": 7890,
        }));
        let projected = project_to_snapshot(&filtered, &snapshot);
        assert!(
            !projected.contains_key("HTTPPort"),
            "dropped key must not appear"
        );
        assert_eq!(
            projected.get("HTTPProxy"),
            Some(&serde_json::json!("proxy.corp"))
        );
        assert_eq!(projected.get("HTTPEnable"), Some(&serde_json::json!(1)));
    }

    #[test]
    fn projection_of_empty_snapshot_is_explicit_off() {
        let baseline = cas_baseline_for_service(None, &JsonMap::new(), "127.0.0.1", 18_080, None);
        let (filtered, _) = cas_filtered_config(&baseline, &baseline.clone());
        let projected = project_to_snapshot(&filtered, &JsonMap::new());
        assert!(!boolish(projected.get("HTTPEnable")));
        assert!(!boolish(projected.get("HTTPSEnable")));
        assert!(!boolish(projected.get("SOCKSEnable")));
        assert!(!boolish(projected.get("ProxyAutoConfigEnable")));
        assert!(!boolish(projected.get("ProxyAutoDiscoveryEnable")));
        assert_eq!(
            projected.get("ExceptionsList"),
            Some(&serde_json::json!([]))
        );
        // 与 explicit_off_config 等效（空配置服务的显式全关）。
        let explicit = explicit_off_config();
        for key in projected.keys() {
            assert_eq!(projected.get(key), explicit.get(key), "key {key}");
        }
    }
}
