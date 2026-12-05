//! 内存态 System Proxy 后端：自动化测试的唯一后端。
//!
//! 行为基准：archive/python-legacy/tests/test_system_proxy_product.py 的
//! `FakeSCBackend`（effective dict + 每 service config + 按 verb 序数注入
//! 失败）。绝不执行真实 networksetup / scutil / scproxy。

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use crate::backend::{SystemProxyBackend, TakeoverSpec, VerifyExpectation, VerifyReport};
use crate::error::{PlatformError, Result};
use crate::model::{JsonMap, ProxySnapshot, ServiceSnapshot, boolish, int_of, string_of};

/// networksetup 可执行文件的 fake argv 首段（与真实后端 argv 形状一致）。
const NETWORKSETUP_STUB: &str = "/usr/sbin/networksetup";

#[derive(Debug, Default)]
struct FakeState {
    active: JsonMap,
    services: Vec<ServiceSnapshot>,
    calls: Vec<Vec<String>>,
    verb_counts: HashMap<String, usize>,
    fail_verb_on: HashMap<String, usize>,
    fail_verbs_always: HashSet<String>,
    captured_at: String,
}

/// 注入式内存后端。
#[derive(Debug, Default)]
pub struct FakeSystemProxyBackend {
    state: Mutex<FakeState>,
}

impl FakeSystemProxyBackend {
    /// 两个空配置服务（`Wi-Fi` / `Ethernet`），active 全关 + `*.local` bypass，
    /// 与 Python `FakeSCBackend(services=2)` 初始态一致。
    #[must_use]
    pub fn new() -> Self {
        Self::with_services(&["Wi-Fi", "Ethernet"])
    }

    /// 指定服务名的初始态。
    #[must_use]
    pub fn with_services(names: &[&str]) -> Self {
        let services = names
            .iter()
            .enumerate()
            .map(|(index, name)| ServiceSnapshot {
                name: (*name).to_string(),
                service_id: format!("svc-{index}"),
                device: format!("en{index}"),
                enabled: true,
                protocol_enabled: true,
                config: JsonMap::new(),
            })
            .collect();
        let mut active = JsonMap::new();
        active.insert("HTTPEnable".into(), serde_json::json!(0));
        active.insert("HTTPSEnable".into(), serde_json::json!(0));
        active.insert("SOCKSEnable".into(), serde_json::json!(0));
        active.insert("ProxyAutoConfigEnable".into(), serde_json::json!(0));
        active.insert("ProxyAutoDiscoveryEnable".into(), serde_json::json!(0));
        active.insert("ExceptionsList".into(), serde_json::json!(["*.local"]));
        Self {
            state: Mutex::new(FakeState {
                active,
                services,
                captured_at: "2026-11-21T00:00:00Z".into(),
                ..FakeState::default()
            }),
        }
    }

    /// 外部修改注入：改 effective dictionary。
    pub fn set_active(&self, key: &str, value: serde_json::Value) {
        self.state
            .lock()
            .expect("fake backend lock")
            .active
            .insert(key.into(), value);
    }

    /// 外部修改注入：改某服务的持久化 config（键不存在则插入）。
    pub fn set_service_config(&self, service: &str, key: &str, value: serde_json::Value) {
        let mut state = self.state.lock().expect("fake backend lock");
        if let Some(service) = state.services.iter_mut().find(|s| s.name == service) {
            service.config.insert(key.into(), value);
        }
    }

    /// 外部修改注入：用户接管后启用 PAC。
    pub fn enable_pac(&self, url: &str) {
        self.set_active("ProxyAutoConfigEnable", serde_json::json!(1));
        self.set_active("ProxyAutoConfigURLString", serde_json::json!(url));
    }

    /// 外部修改注入：用户接管后启用 WPAD 自动发现。
    pub fn enable_wpad(&self) {
        self.set_active("ProxyAutoDiscoveryEnable", serde_json::json!(1));
    }

    /// 外部修改注入：用户把 HTTP/HTTPS/SOCKS 全部关闭（Python 缺陷修复用例）。
    pub fn disable_all(&self) {
        for key in ["HTTPEnable", "HTTPSEnable", "SOCKSEnable"] {
            self.set_active(key, serde_json::json!(0));
            for service in self.service_names() {
                self.set_service_config(&service, key, serde_json::json!(0));
            }
        }
    }

    /// 失败注入：某 verb 第 `nth` 次调用（1-based）失败。
    pub fn fail_verb_on_nth(&self, verb: &str, nth: usize) {
        self.state
            .lock()
            .expect("fake backend lock")
            .fail_verb_on
            .insert(verb.into(), nth);
    }

    /// 失败注入：某 verb 从现在起每次都失败。
    pub fn fail_verb_always(&self, verb: &str) {
        self.state
            .lock()
            .expect("fake backend lock")
            .fail_verbs_always
            .insert(verb.into());
    }

    /// 清除全部失败注入。
    pub fn clear_injections(&self) {
        let mut state = self.state.lock().expect("fake backend lock");
        state.fail_verb_on.clear();
        state.fail_verbs_always.clear();
    }

    /// 全部调用记录（argv 形状，与真实 networksetup 一致）。
    #[must_use]
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.state.lock().expect("fake backend lock").calls.clone()
    }

    /// 某 verb 的调用次数。
    #[must_use]
    pub fn verb_calls(&self, verb: &str) -> usize {
        self.state
            .lock()
            .expect("fake backend lock")
            .calls
            .iter()
            .filter(|argv| argv.len() > 1 && argv[1] == verb)
            .count()
    }

    /// 当前服务名列表。
    #[must_use]
    pub fn service_names(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("fake backend lock")
            .services
            .iter()
            .map(|service| service.name.clone())
            .collect()
    }

    /// effective dictionary 克隆。
    #[must_use]
    pub fn active_map(&self) -> JsonMap {
        self.state.lock().expect("fake backend lock").active.clone()
    }

    /// 某服务持久化 config 克隆。
    #[must_use]
    pub fn service_config(&self, service: &str) -> JsonMap {
        self.state
            .lock()
            .expect("fake backend lock")
            .services
            .iter()
            .find(|s| s.name == service)
            .map(|s| s.config.clone())
            .unwrap_or_default()
    }

    fn run(&self, argv: &[String]) -> Result<()> {
        let mut state = self.state.lock().expect("fake backend lock");
        let verb = argv.get(1).map(String::as_str).unwrap_or("");
        let service = argv.get(2).map(String::as_str).unwrap_or("");
        // 列表类查询不计数、不失败（Python fake 同语义）。
        if verb == "-listallnetworkservices" {
            // 调用方从 read_snapshot 获取列表；这里仅为 argv 兼容保留。
            return Ok(());
        }
        state.calls.push(argv.to_vec());
        let count = {
            let count = state.verb_counts.entry(verb.to_string()).or_insert(0);
            *count += 1;
            *count
        };
        if state.fail_verbs_always.contains(verb)
            || state
                .fail_verb_on
                .get(verb)
                .is_some_and(|nth| *nth == count)
        {
            return Err(PlatformError::NetworkSetup {
                code: 1,
                detail: format!("networksetup {verb} failed (injected)"),
            });
        }
        Self::apply_verb(&mut state, verb, service, argv);
        Ok(())
    }

    fn apply_verb(state: &mut FakeState, verb: &str, service: &str, argv: &[String]) {
        let arg = |index: usize| argv.get(index).map(String::as_str).unwrap_or("");
        let on = |value: &str| value == "on";
        // (scheme 前缀) 形式的三类 host/port 写入。
        let host_port_update = |state: &mut FakeState, service: &str, prefix: &str| {
            let host = arg(3).to_string();
            let port = arg(4).parse::<i64>().unwrap_or(0);
            let updates: Vec<(String, serde_json::Value)> = vec![
                (format!("{prefix}Enable"), serde_json::json!(1)),
                (format!("{prefix}Proxy"), serde_json::json!(host.clone())),
                (format!("{prefix}Port"), serde_json::json!(port)),
            ];
            if let Some(config) = state
                .services
                .iter_mut()
                .find(|s| s.name == service)
                .map(|s| &mut s.config)
            {
                for (key, value) in &updates {
                    config.insert(key.clone(), value.clone());
                }
            }
            updates
        };
        // state verb：返回 (active updates, 要从 active 删除的键)。
        // SC effective dict 语义：scheme 关闭后 host/port（与 PAC URL）不再
        // 出现在 effective dictionary；持久化 service config 仍保留 host/port。
        let state_update = |state: &mut FakeState,
                            service: &str,
                            prefix: &str|
         -> (Vec<(String, serde_json::Value)>, Vec<String>) {
            let enabled = on(arg(3));
            let key = format!("{prefix}Enable");
            if let Some(config) = state
                .services
                .iter_mut()
                .find(|s| s.name == service)
                .map(|s| &mut s.config)
            {
                config.insert(key.clone(), serde_json::json!(i64::from(enabled)));
            }
            if enabled {
                (vec![(key, serde_json::json!(1))], Vec::new())
            } else {
                (
                    vec![(key, serde_json::json!(0))],
                    vec![format!("{prefix}Proxy"), format!("{prefix}Port")],
                )
            }
        };
        let mut active_updates: Vec<(String, serde_json::Value)> = Vec::new();
        let mut active_removals: Vec<String> = Vec::new();
        match verb {
            "-setwebproxy" => active_updates = host_port_update(state, service, "HTTP"),
            "-setsecurewebproxy" => active_updates = host_port_update(state, service, "HTTPS"),
            "-setsocksfirewallproxy" => {
                active_updates = host_port_update(state, service, "SOCKS");
            }
            "-setwebproxystate" => {
                let (updates, removals) = state_update(state, service, "HTTP");
                active_updates = updates;
                active_removals = removals;
            }
            "-setsecurewebproxystate" => {
                let (updates, removals) = state_update(state, service, "HTTPS");
                active_updates = updates;
                active_removals = removals;
            }
            "-setsocksfirewallproxystate" => {
                let (updates, removals) = state_update(state, service, "SOCKS");
                active_updates = updates;
                active_removals = removals;
            }
            "-setautoproxyurl" => {
                let mut updates = vec![
                    ("ProxyAutoConfigEnable".to_string(), serde_json::json!(1)),
                    (
                        "ProxyAutoConfigURLString".to_string(),
                        serde_json::json!(arg(3)),
                    ),
                ];
                if let Some(config) = state
                    .services
                    .iter_mut()
                    .find(|s| s.name == service)
                    .map(|s| &mut s.config)
                {
                    config.insert("ProxyAutoConfigEnable".into(), serde_json::json!(1));
                    config.insert("ProxyAutoConfigURLString".into(), serde_json::json!(arg(3)));
                }
                active_updates.append(&mut updates);
            }
            "-setautoproxystate" => {
                let enabled = on(arg(3));
                if let Some(config) = state
                    .services
                    .iter_mut()
                    .find(|s| s.name == service)
                    .map(|s| &mut s.config)
                {
                    config.insert(
                        "ProxyAutoConfigEnable".into(),
                        serde_json::json!(i64::from(enabled)),
                    );
                }
                active_updates.push((
                    "ProxyAutoConfigEnable".into(),
                    serde_json::json!(i64::from(enabled)),
                ));
                if !enabled {
                    // PAC 关闭后 URL 不再出现在 effective dictionary。
                    active_removals.push("ProxyAutoConfigURLString".to_string());
                }
            }
            "-setproxyautodiscovery" => {
                let value = serde_json::json!(i64::from(on(arg(3))));
                if let Some(config) = state
                    .services
                    .iter_mut()
                    .find(|s| s.name == service)
                    .map(|s| &mut s.config)
                {
                    config.insert("ProxyAutoDiscoveryEnable".into(), value.clone());
                }
                active_updates.push(("ProxyAutoDiscoveryEnable".into(), value));
            }
            "-setproxybypassdomains" => {
                let domains: Vec<String> = if arg(3) == "Empty" {
                    Vec::new()
                } else {
                    argv.iter().skip(3).cloned().collect()
                };
                let value = serde_json::json!(domains);
                if let Some(config) = state
                    .services
                    .iter_mut()
                    .find(|s| s.name == service)
                    .map(|s| &mut s.config)
                {
                    config.insert("ExceptionsList".into(), value.clone());
                }
                active_updates.push(("ExceptionsList".into(), value));
            }
            _ => {}
        }
        for (key, value) in active_updates {
            state.active.insert(key, value);
        }
        for key in active_removals {
            state.active.remove(&key);
        }
    }
}

fn argv_of(parts: &[&str]) -> Vec<String> {
    let mut argv = vec![NETWORKSETUP_STUB.to_string()];
    argv.extend(parts.iter().map(|part| (*part).to_string()));
    argv
}

impl SystemProxyBackend for FakeSystemProxyBackend {
    fn read_snapshot(&self) -> Result<ProxySnapshot> {
        let state = self.state.lock().expect("fake backend lock");
        Ok(ProxySnapshot {
            captured_at: state.captured_at.clone(),
            active: state.active.clone(),
            services: state.services.clone(),
        })
    }

    fn read_active(&self) -> Result<JsonMap> {
        Ok(self.state.lock().expect("fake backend lock").active.clone())
    }

    fn apply(&self, service: &str, spec: &TakeoverSpec) -> Result<()> {
        // 与 Python `_set_https` → `_set_http` → `_set_socks` 顺序一致。
        let port = spec.listen_port.to_string();
        self.run(&argv_of(&[
            "-setsecurewebproxy",
            service,
            &spec.listen_host,
            &port,
        ]))?;
        self.run(&argv_of(&["-setsecurewebproxystate", service, "on"]))?;
        self.run(&argv_of(&[
            "-setwebproxy",
            service,
            &spec.listen_host,
            &port,
        ]))?;
        self.run(&argv_of(&["-setwebproxystate", service, "on"]))?;
        if let Some(socks) = &spec.socks {
            self.run(&argv_of(&[
                "-setsocksfirewallproxy",
                service,
                &socks.host,
                &socks.port.to_string(),
            ]))?;
            self.run(&argv_of(&["-setsocksfirewallproxystate", service, "on"]))?;
        }
        // PAC / discovery / bypass 保持原状：接管写绝不触碰它们。
        Ok(())
    }

    fn restore(&self, service: &str, config: &JsonMap) -> Result<()> {
        // 「写 config 描述的状态；缺席键不触碰」语义（见 backend trait 文档）。
        // Python restore_service 的行为 = 调用方传入完整 recorded config；
        // 显式全关 = 调用方传入 restore::explicit_off_config()。
        let host_port_scheme = |prefix: &str, proxy_verb: &str, state_verb: &str| -> Result<()> {
            let host = string_of(config.get(&format!("{prefix}Proxy")));
            let port = int_of(config.get(&format!("{prefix}Port")), 0);
            let enable_key = format!("{prefix}Enable");
            if !host.is_empty() && port > 0 {
                self.run(&argv_of(&[proxy_verb, service, &host, &port.to_string()]))?;
                let on = boolish(config.get(enable_key.as_str()));
                self.run(&argv_of(&[
                    state_verb,
                    service,
                    if on { "on" } else { "off" },
                ]))?;
            } else if config.get(enable_key.as_str()).is_some() {
                // enable 键存在但 host/port 缺席 → 显式关闭该 scheme。
                self.run(&argv_of(&[state_verb, service, "off"]))?;
            }
            Ok(())
        };
        host_port_scheme("HTTPS", "-setsecurewebproxy", "-setsecurewebproxystate")?;
        host_port_scheme("HTTP", "-setwebproxy", "-setwebproxystate")?;
        host_port_scheme(
            "SOCKS",
            "-setsocksfirewallproxy",
            "-setsocksfirewallproxystate",
        )?;
        // PAC：URL 存在 → 写 URL + 开关；URL 缺席但 enable 键存在 → 显式关闭。
        let pac_url = string_of(config.get("ProxyAutoConfigURLString"));
        if !pac_url.is_empty() {
            self.run(&argv_of(&["-setautoproxyurl", service, &pac_url]))?;
            self.run(&argv_of(&[
                "-setautoproxystate",
                service,
                if boolish(config.get("ProxyAutoConfigEnable")) {
                    "on"
                } else {
                    "off"
                },
            ]))?;
        } else if config.contains_key("ProxyAutoConfigEnable") {
            self.run(&argv_of(&["-setautoproxystate", service, "off"]))?;
        }
        // WPAD：enable 键存在才触碰。
        if config.contains_key("ProxyAutoDiscoveryEnable") {
            self.run(&argv_of(&[
                "-setproxyautodiscovery",
                service,
                if boolish(config.get("ProxyAutoDiscoveryEnable")) {
                    "on"
                } else {
                    "off"
                },
            ]))?;
        }
        // bypass：ExceptionsList 存在才触碰；空列表 → Empty。
        if let Some(items) = config.get("ExceptionsList") {
            let domains: Vec<String> = items
                .as_array()
                .map(|values| {
                    values
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .filter(|value| !value.is_empty())
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if domains.is_empty() {
                self.run(&argv_of(&["-setproxybypassdomains", service, "Empty"]))?;
            } else {
                let mut parts = vec!["-setproxybypassdomains", service];
                parts.extend(domains.iter().map(String::as_str));
                self.run(&argv_of(&parts))?;
            }
        }
        Ok(())
    }

    fn verify(&self, expected: &VerifyExpectation) -> Result<VerifyReport> {
        let active = self.read_active()?;
        let http = boolish(active.get("HTTPEnable"))
            && string_of(active.get("HTTPProxy")) == expected.host
            && int_of(active.get("HTTPPort"), 0) == i64::from(expected.http_port);
        let https = boolish(active.get("HTTPSEnable"))
            && string_of(active.get("HTTPSProxy")) == expected.host
            && int_of(active.get("HTTPSPort"), 0) == i64::from(expected.http_port);
        let socks = expected.socks_port.map(|socks_port| {
            boolish(active.get("SOCKSEnable"))
                && string_of(active.get("SOCKSProxy")) == expected.host
                && int_of(active.get("SOCKSPort"), 0) == i64::from(socks_port)
        });
        let mut ok = http && https;
        if let Some(socks_ok) = socks {
            ok = ok && socks_ok;
        }
        Ok(VerifyReport {
            ok,
            http,
            https,
            socks,
            active,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::SocksTarget;
    use serde_json::json;

    fn spec(socks: bool) -> TakeoverSpec {
        TakeoverSpec {
            listen_host: "127.0.0.1".into(),
            listen_port: 18_080,
            socks: socks.then_some(SocksTarget {
                host: "127.0.0.1".into(),
                port: 18_083,
            }),
        }
    }

    #[test]
    fn apply_sets_http_https_and_optional_socks() {
        let fake = FakeSystemProxyBackend::new();
        fake.apply("Wi-Fi", &spec(true)).unwrap();
        let active = fake.active_map();
        assert_eq!(active["HTTPEnable"], json!(1));
        assert_eq!(active["HTTPProxy"], json!("127.0.0.1"));
        assert_eq!(active["HTTPPort"], json!(18_080));
        assert_eq!(active["HTTPSEnable"], json!(1));
        assert_eq!(active["SOCKSEnable"], json!(1));
        assert_eq!(active["SOCKSPort"], json!(18_083));
        // PAC/WPAD/bypass 保持原状。
        assert_eq!(active["ProxyAutoConfigEnable"], json!(0));
        assert_eq!(active["ProxyAutoDiscoveryEnable"], json!(0));
        assert_eq!(active["ExceptionsList"], json!(["*.local"]));
        // service config 同步更新（持久化两级一致）。
        let config = fake.service_config("Wi-Fi");
        assert_eq!(config["HTTPPort"], json!(18_080));
        assert_eq!(config["SOCKSPort"], json!(18_083));
    }

    #[test]
    fn injected_failure_fires_on_nth_call() {
        let fake = FakeSystemProxyBackend::new();
        fake.fail_verb_on_nth("-setwebproxystate", 1);
        let err = fake.apply("Wi-Fi", &spec(false)).unwrap_err();
        assert!(matches!(err, PlatformError::NetworkSetup { .. }));
        // 第一步 HTTPS 已写入（部分应用），正是回滚要处理的形态。
        assert_eq!(fake.active_map()["HTTPSEnable"], json!(1));
        assert_eq!(fake.verb_calls("-setsecurewebproxy"), 1);
        fake.clear_injections();
        assert!(fake.apply("Ethernet", &spec(false)).is_ok());
    }

    #[test]
    fn restore_missing_keys_are_untouched() {
        // 「缺席键不触碰」：只恢复 HTTP 的 config 不得影响 HTTPS/SOCKS。
        let fake = FakeSystemProxyBackend::new();
        fake.apply("Wi-Fi", &spec(true)).unwrap();
        let mut http_only = JsonMap::new();
        http_only.insert("HTTPEnable".into(), json!(0));
        fake.restore("Wi-Fi", &http_only).unwrap();
        let active = fake.active_map();
        assert_eq!(active["HTTPEnable"], json!(0), "HTTP 被显式关闭");
        assert_eq!(active["HTTPSEnable"], json!(1), "HTTPS 未被触碰");
        assert_eq!(active["SOCKSEnable"], json!(1), "SOCKS 未被触碰");
        assert_eq!(
            active["ExceptionsList"],
            json!(["*.local"]),
            "bypass 未被触碰"
        );
    }

    #[test]
    fn restore_explicit_off_config_turns_everything_off() {
        let fake = FakeSystemProxyBackend::new();
        fake.apply("Wi-Fi", &spec(false)).unwrap();
        fake.restore("Wi-Fi", &crate::restore::explicit_off_config())
            .unwrap();
        let active = fake.active_map();
        assert_eq!(active["HTTPEnable"], json!(0));
        assert_eq!(active["HTTPSEnable"], json!(0));
        assert_eq!(active["SOCKSEnable"], json!(0));
        assert_eq!(active["ProxyAutoConfigEnable"], json!(0));
        assert_eq!(active["ProxyAutoDiscoveryEnable"], json!(0));
        assert_eq!(active["ExceptionsList"], json!([]));
        let calls = fake.calls();
        // 空 config 服务也必须显式全关（不跳过）。
        assert!(
            calls
                .iter()
                .any(|argv| argv[1] == "-setwebproxystate" && argv[3] == "off")
        );
        assert!(
            calls
                .iter()
                .any(|argv| argv[1] == "-setsecurewebproxystate" && argv[3] == "off")
        );
        assert!(
            calls
                .iter()
                .any(|argv| argv[1] == "-setsocksfirewallproxystate" && argv[3] == "off")
        );
        assert!(
            calls
                .iter()
                .any(|argv| argv[1] == "-setautoproxystate" && argv[3] == "off")
        );
        assert!(
            calls
                .iter()
                .any(|argv| argv[1] == "-setproxyautodiscovery" && argv[3] == "off")
        );
        assert!(
            calls
                .iter()
                .any(|argv| argv[1] == "-setproxybypassdomains" && argv[3] == "Empty")
        );
    }

    #[test]
    fn restore_recorded_config_roundtrip() {
        // 完整 recorded config 写回（Python restore_service 等价）。
        let fake = FakeSystemProxyBackend::new();
        fake.set_service_config("Wi-Fi", "HTTPEnable", json!(1));
        fake.set_service_config("Wi-Fi", "HTTPProxy", json!("proxy.corp"));
        fake.set_service_config("Wi-Fi", "HTTPPort", json!(7890));
        fake.set_service_config("Wi-Fi", "HTTPSEnable", json!(0));
        fake.set_service_config("Wi-Fi", "SOCKSProxy", json!("socks.corp"));
        fake.set_service_config("Wi-Fi", "SOCKSPort", json!(1080));
        fake.set_service_config("Wi-Fi", "SOCKSEnable", json!(1));
        fake.set_service_config(
            "Wi-Fi",
            "ProxyAutoConfigURLString",
            json!("http://pac/x.pac"),
        );
        fake.set_service_config("Wi-Fi", "ProxyAutoConfigEnable", json!(1));
        fake.set_service_config("Wi-Fi", "ExceptionsList", json!(["a.local", "b.local"]));
        let recorded = fake.service_config("Wi-Fi");
        fake.restore("Wi-Fi", &recorded).unwrap();
        let active = fake.active_map();
        assert_eq!(active["HTTPProxy"], json!("proxy.corp"));
        assert_eq!(active["HTTPPort"], json!(7890));
        assert_eq!(active["HTTPEnable"], json!(1));
        assert_eq!(active["HTTPSEnable"], json!(0));
        assert_eq!(active["SOCKSProxy"], json!("socks.corp"));
        assert_eq!(active["SOCKSPort"], json!(1080));
        assert_eq!(
            active["ProxyAutoConfigURLString"],
            json!("http://pac/x.pac")
        );
        assert_eq!(active["ProxyAutoConfigEnable"], json!(1));
        assert_eq!(active["ExceptionsList"], json!(["a.local", "b.local"]));
    }

    #[test]
    fn verify_matches_python_checks() {
        let fake = FakeSystemProxyBackend::new();
        let expectation = VerifyExpectation {
            host: "127.0.0.1".into(),
            http_port: 18_080,
            socks_port: None,
        };
        assert!(!fake.verify(&expectation).unwrap().ok);
        fake.apply("Wi-Fi", &spec(false)).unwrap();
        let report = fake.verify(&expectation).unwrap();
        assert!(report.ok);
        assert!(report.http && report.https);
        assert!(report.socks.is_none());
        // socks 纳入校验。
        let with_socks = VerifyExpectation {
            socks_port: Some(18_083),
            ..expectation
        };
        assert!(!fake.verify(&with_socks).unwrap().ok);
        let fake2 = FakeSystemProxyBackend::new();
        fake2.apply("Wi-Fi", &spec(true)).unwrap();
        assert!(fake2.verify(&with_socks).unwrap().ok);
    }

    #[test]
    fn external_modifications_are_visible() {
        let fake = FakeSystemProxyBackend::new();
        fake.apply("Wi-Fi", &spec(false)).unwrap();
        fake.set_service_config("Wi-Fi", "HTTPPort", json!(7890));
        fake.enable_pac("http://pac.example/proxy.pac");
        fake.disable_all();
        let active = fake.active_map();
        assert_eq!(active["HTTPEnable"], json!(0));
        assert_eq!(active["ProxyAutoConfigEnable"], json!(1));
        assert_eq!(fake.service_config("Wi-Fi")["HTTPPort"], json!(7890));
    }
}
