//! Stage 07：QioQio Plugin System、Manifest 权限校验、9 步生命周期管理与外部 MCP 配置适配。
//!
//! 安全与产品边界（`07_PLUGIN_SYSTEM.md`）：
//! - **不实现任何 QioQio 自建 MCP Tool Server、Tool Registry、Tool Execution Runtime 或 Gateway 内部 Tool Calling Loop**；
//! - **外部 MCP Adapter 仅管理外部 Agent 的 MCP Server 配置元数据（传输、命令/URL 与环境变量键名，严禁存储凭据明文）**；
//! - **默认拒绝（Deny-by-default）**：未知 `pluginApiVersion`、未知 `capabilities` 与未知/越权 `requestedPermissions` 一律拒绝；
//! - **严格隔离**：插件不得跨 Provider 读取密钥、修改系统代理、信任根 CA 或绕过 Endpoint Bypass；
//! - **状态清理与版本回滚**：禁用/卸载清理注册的 Middleware/Hook 资源；更新失败自动回滚到上一已验证版本。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use qioqio_contract::{
    ExternalMcpServerConfig, GatewayHookEvent, GatewayHookSpec, HookKind, HookMode,
    MiddlewareErrorPolicy, MiddlewareKind, MiddlewarePhase, MiddlewareSpec, PLUGIN_API_VERSION,
    PluginLifecycleEvent, PluginLifecycleState, PluginManifest, PluginOrigin, PluginRecord,
    PluginTrustBoundary, PluginUiSlot, PluginValidationResult, PluginVersionRecord,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::extensions::ExtensionStore;
use crate::paths::write_private_atomic;

pub const QIOQIO_HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

const ALLOWED_CAPABILITIES: &[&str] = &[
    "provider_adapter",
    "agent_adapter",
    "routing_strategy",
    "gateway_middleware",
    "gateway_hook",
    "dashboard_slot",
    "usage_analytics_slot",
    "external_mcp_config",
    "skill_pack",
    "executable_tool",
];

const ALLOWED_PERMISSIONS: &[&str] = &[
    "read_routing_config",
    "contribute_middleware",
    "subscribe_gateway_hooks",
    "read_usage_summary",
    "manage_external_mcp_config",
    "provide_skill_guidance",
    "register_ui_slot",
    "execute_plugin_tool",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginsFileDoc {
    #[serde(default)]
    plugins: Vec<PluginRecord>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalMcpFileDoc {
    #[serde(default)]
    servers: Vec<ExternalMcpServerConfig>,
}

/// 插件更新结果（含失败自动回滚标记）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUpdateOutcome {
    pub updated: bool,
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub plugin: PluginRecord,
}

#[derive(Debug, Default)]
struct PluginHostInner {
    plugins: Vec<PluginRecord>,
    external_mcp: Vec<ExternalMcpServerConfig>,
}

/// Daemon Plugin Host：统一管理插件 Manifest 校验、官方内置扩展与外部 MCP 配置元数据。
pub struct PluginHost {
    plugins_path: Option<PathBuf>,
    mcp_path: Option<PathBuf>,
    inner: Mutex<PluginHostInner>,
}

impl PluginHost {
    /// 纯内存测试实例（预置官方内置扩展目录）。
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            plugins_path: None,
            mcp_path: None,
            inner: Mutex::new(PluginHostInner {
                plugins: builtin_plugins(0.0),
                external_mcp: Vec::new(),
            }),
        }
    }

    /// 从 `<home>/config/{plugins,external-mcp}.json` 加载并与官方内置扩展目录合并。
    #[must_use]
    pub fn load_or_init(plugins_path: PathBuf, mcp_path: PathBuf) -> Self {
        let mut loaded = std::fs::read_to_string(&plugins_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PluginsFileDoc>(&raw).ok())
            .unwrap_or_default()
            .plugins;

        for builtin in builtin_plugins(0.0) {
            if let Some(existing) = loaded
                .iter_mut()
                .find(|p| p.manifest.plugin_id == builtin.manifest.plugin_id)
            {
                existing.origin = PluginOrigin::BuiltinOfficial;
                existing.manifest = builtin.manifest;
                existing.trust_boundary = builtin.trust_boundary;
            } else {
                loaded.push(builtin);
            }
        }

        let servers = std::fs::read_to_string(&mcp_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<ExternalMcpFileDoc>(&raw).ok())
            .unwrap_or_default()
            .servers;

        Self {
            plugins_path: Some(plugins_path),
            mcp_path: Some(mcp_path),
            inner: Mutex::new(PluginHostInner {
                plugins: loaded,
                external_mcp: servers,
            }),
        }
    }

    /// 若磁盘上有已启用的声明式/内置扩展插件，启动时同步挂载至 `ExtensionStore`。
    pub fn sync_enabled_to_extensions(&self, extensions: &ExtensionStore, now_secs: f64) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for rec in &mut guard.plugins {
            if rec.state == PluginLifecycleState::Enabled {
                if let Ok(resources) = activate_plugin_resources(rec, extensions, now_secs) {
                    rec.registered_resources = resources;
                } else {
                    rec.state = PluginLifecycleState::Failed;
                    rec.last_error = Some("failed to activate extension resources on boot".into());
                }
            }
        }
    }

    #[must_use]
    pub fn list_plugins(&self) -> Vec<PluginRecord> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .plugins
            .clone()
    }

    #[must_use]
    pub fn validate_manifest(&self, manifest: &PluginManifest) -> PluginValidationResult {
        validate_plugin_manifest(manifest, QIOQIO_HOST_VERSION)
    }

    /// 安装本地声明式插件（强校验 API 版本、权限白名单、版本约束与 Config Schema）。
    ///
    /// # Errors
    /// Manifest 校验失败、Config 不符合 Schema、插件已存在或持久化失败。
    pub fn install(
        &self,
        manifest: PluginManifest,
        config: Value,
        now_secs: f64,
    ) -> Result<PluginRecord, String> {
        let validation = validate_plugin_manifest(&manifest, QIOQIO_HOST_VERSION);
        if !validation.valid {
            return Err(validation.errors.join("; "));
        }
        validate_config_against_schema(&config, &manifest.config_schema)?;

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .plugins
            .iter()
            .any(|p| p.manifest.plugin_id == manifest.plugin_id)
        {
            return Err(format!(
                "plugin '{}' is already installed",
                manifest.plugin_id
            ));
        }

        let record = PluginRecord {
            manifest: manifest.clone(),
            origin: PluginOrigin::LocalDeclarative,
            trust_boundary: PluginTrustBoundary::DeclarativeConfigOnly,
            state: PluginLifecycleState::Installed,
            granted_permissions: validation.granted_permissions,
            config,
            previous_version: None,
            history: vec![PluginLifecycleEvent {
                action: "install".into(),
                from_version: None,
                to_version: Some(manifest.version),
                ok: true,
                detail: Some("validated manifest & installed declarative plugin".into()),
                ts: now_secs,
            }],
            last_error: None,
            registered_resources: Vec::new(),
            updated_at: now_secs,
        };
        guard.plugins.push(record.clone());
        self.persist_plugins(&guard.plugins)?;
        Ok(record)
    }

    /// 启用插件并将其合法 Capability 注册到对应子系统（仅限于已授权范围）。
    ///
    /// # Errors
    /// 插件不存在、校验失败、注册扩展失败或持久化失败。
    pub fn enable(
        &self,
        plugin_id: &str,
        extensions: &ExtensionStore,
        now_secs: f64,
    ) -> Result<PluginRecord, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = guard
            .plugins
            .iter()
            .position(|p| p.manifest.plugin_id == plugin_id)
        else {
            return Err(format!("plugin '{plugin_id}' not found"));
        };
        let validation =
            validate_plugin_manifest(&guard.plugins[pos].manifest, QIOQIO_HOST_VERSION);
        if !validation.valid {
            return Err(validation.errors.join("; "));
        }
        validate_config_against_schema(
            &guard.plugins[pos].config,
            &guard.plugins[pos].manifest.config_schema,
        )?;

        let resources = activate_plugin_resources(&guard.plugins[pos], extensions, now_secs)?;
        let rec = &mut guard.plugins[pos];
        rec.granted_permissions = validation.granted_permissions;
        rec.registered_resources = resources;
        rec.state = PluginLifecycleState::Enabled;
        rec.last_error = None;
        rec.updated_at = now_secs;
        rec.history.push(PluginLifecycleEvent {
            action: "enable".into(),
            from_version: None,
            to_version: Some(rec.manifest.version.clone()),
            ok: true,
            detail: None,
            ts: now_secs,
        });
        let snapshot = rec.clone();
        self.persist_plugins(&guard.plugins)?;
        Ok(snapshot)
    }

    /// 禁用插件并清理所有已向 Gateway/Hooks 注册的资源。
    ///
    /// # Errors
    /// 插件不存在或持久化失败。
    pub fn disable(
        &self,
        plugin_id: &str,
        extensions: &ExtensionStore,
        now_secs: f64,
    ) -> Result<PluginRecord, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = guard
            .plugins
            .iter()
            .position(|p| p.manifest.plugin_id == plugin_id)
        else {
            return Err(format!("plugin '{plugin_id}' not found"));
        };
        cleanup_plugin_resources(&guard.plugins[pos], extensions);
        let rec = &mut guard.plugins[pos];
        rec.registered_resources.clear();
        rec.state = PluginLifecycleState::Disabled;
        rec.updated_at = now_secs;
        rec.history.push(PluginLifecycleEvent {
            action: "disable".into(),
            from_version: None,
            to_version: Some(rec.manifest.version.clone()),
            ok: true,
            detail: Some("cleaned registered resources".into()),
            ts: now_secs,
        });
        let snapshot = rec.clone();
        self.persist_plugins(&guard.plugins)?;
        Ok(snapshot)
    }

    /// 更新插件配置（校验 JSON Schema，若已启用则热同步其注册资源）。
    ///
    /// # Errors
    /// 插件不存在、Schema 校验失败、资源同步失败或写盘失败。
    pub fn configure(
        &self,
        plugin_id: &str,
        config: Value,
        extensions: &ExtensionStore,
        now_secs: f64,
    ) -> Result<PluginRecord, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = guard
            .plugins
            .iter()
            .position(|p| p.manifest.plugin_id == plugin_id)
        else {
            return Err(format!("plugin '{plugin_id}' not found"));
        };
        validate_config_against_schema(&config, &guard.plugins[pos].manifest.config_schema)?;

        let was_enabled = guard.plugins[pos].state == PluginLifecycleState::Enabled;
        let old_cfg = guard.plugins[pos].config.clone();
        guard.plugins[pos].config = config;

        if was_enabled {
            match activate_plugin_resources(&guard.plugins[pos], extensions, now_secs) {
                Ok(resources) => guard.plugins[pos].registered_resources = resources,
                Err(err) => {
                    guard.plugins[pos].config = old_cfg;
                    return Err(err);
                }
            }
        }
        guard.plugins[pos].updated_at = now_secs;
        let ver = guard.plugins[pos].manifest.version.clone();
        guard.plugins[pos].history.push(PluginLifecycleEvent {
            action: "configure".into(),
            from_version: None,
            to_version: Some(ver),
            ok: true,
            detail: None,
            ts: now_secs,
        });
        let snapshot = guard.plugins[pos].clone();
        self.persist_plugins(&guard.plugins)?;
        Ok(snapshot)
    }

    /// 更新插件版本：若校验/激活失败或 `simulate_failure == true`，自动回滚到升级前快照。
    ///
    /// # Errors
    /// 目标插件不存在或持久化失败。
    pub fn update(
        &self,
        plugin_id: &str,
        new_manifest: PluginManifest,
        new_config: Option<Value>,
        simulate_failure: bool,
        extensions: &ExtensionStore,
        now_secs: f64,
    ) -> Result<PluginUpdateOutcome, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = guard
            .plugins
            .iter()
            .position(|p| p.manifest.plugin_id == plugin_id)
        else {
            return Err(format!("plugin '{plugin_id}' not found"));
        };

        let cur = guard.plugins[pos].clone();
        if new_manifest.plugin_id != plugin_id {
            return Err("new manifest pluginId must match target plugin".into());
        }
        let prev_snapshot = PluginVersionRecord {
            version: cur.manifest.version.clone(),
            manifest: cur.manifest.clone(),
            config: cur.config.clone(),
            installed_at: cur.updated_at,
            status: format!("{:?}", cur.state).to_lowercase(),
        };

        let next_cfg = new_config.unwrap_or_else(|| cur.config.clone());
        let val = validate_plugin_manifest(&new_manifest, QIOQIO_HOST_VERSION);
        let schema_res = validate_config_against_schema(&next_cfg, &new_manifest.config_schema);

        if simulate_failure || !val.valid || schema_res.is_err() {
            let reason = if simulate_failure {
                "simulated upgrade activation failure".into()
            } else if !val.valid {
                val.errors.join("; ")
            } else {
                schema_res.unwrap_err()
            };
            let rec = &mut guard.plugins[pos];
            rec.previous_version = Some(prev_snapshot);
            rec.last_error = Some(reason.clone());
            rec.updated_at = now_secs;
            rec.history.push(PluginLifecycleEvent {
                action: "update".into(),
                from_version: Some(cur.manifest.version.clone()),
                to_version: Some(new_manifest.version.clone()),
                ok: false,
                detail: Some(reason.clone()),
                ts: now_secs,
            });
            rec.history.push(PluginLifecycleEvent {
                action: "rollback".into(),
                from_version: Some(new_manifest.version),
                to_version: Some(cur.manifest.version),
                ok: true,
                detail: Some("auto-rolled back after failed update".into()),
                ts: now_secs,
            });
            let snap = rec.clone();
            self.persist_plugins(&guard.plugins)?;
            return Ok(PluginUpdateOutcome {
                updated: false,
                rolled_back: true,
                error: Some(reason),
                plugin: snap,
            });
        }

        let candidate_rec = PluginRecord {
            manifest: new_manifest.clone(),
            origin: cur.origin,
            trust_boundary: cur.trust_boundary,
            state: cur.state,
            granted_permissions: val.granted_permissions.clone(),
            config: next_cfg.clone(),
            previous_version: Some(prev_snapshot.clone()),
            history: cur.history.clone(),
            last_error: None,
            registered_resources: cur.registered_resources.clone(),
            updated_at: now_secs,
        };

        if cur.state == PluginLifecycleState::Enabled {
            cleanup_plugin_resources(&cur, extensions);
            match activate_plugin_resources(&candidate_rec, extensions, now_secs) {
                Ok(new_resources) => {
                    let rec = &mut guard.plugins[pos];
                    *rec = candidate_rec;
                    rec.registered_resources = new_resources;
                }
                Err(err) => {
                    let _ = activate_plugin_resources(&cur, extensions, now_secs);
                    let rec = &mut guard.plugins[pos];
                    rec.last_error = Some(err.clone());
                    rec.updated_at = now_secs;
                    rec.history.push(PluginLifecycleEvent {
                        action: "rollback".into(),
                        from_version: Some(new_manifest.version),
                        to_version: Some(cur.manifest.version),
                        ok: true,
                        detail: Some(format!("auto-rolled back: {err}")),
                        ts: now_secs,
                    });
                    let snap = rec.clone();
                    self.persist_plugins(&guard.plugins)?;
                    return Ok(PluginUpdateOutcome {
                        updated: false,
                        rolled_back: true,
                        error: Some(err),
                        plugin: snap,
                    });
                }
            }
        } else {
            guard.plugins[pos] = candidate_rec;
        }

        let rec = &mut guard.plugins[pos];
        rec.history.push(PluginLifecycleEvent {
            action: "update".into(),
            from_version: Some(prev_snapshot.version),
            to_version: Some(new_manifest.version),
            ok: true,
            detail: None,
            ts: now_secs,
        });
        let snap = rec.clone();
        self.persist_plugins(&guard.plugins)?;
        Ok(PluginUpdateOutcome {
            updated: true,
            rolled_back: false,
            error: None,
            plugin: snap,
        })
    }

    /// 显式回滚到上一已保留版本（重新同步已启用资源）。
    ///
    /// # Errors
    /// 插件不存在、无上一版本快照或持久化失败。
    pub fn rollback(
        &self,
        plugin_id: &str,
        extensions: &ExtensionStore,
        now_secs: f64,
    ) -> Result<PluginRecord, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = guard
            .plugins
            .iter()
            .position(|p| p.manifest.plugin_id == plugin_id)
        else {
            return Err(format!("plugin '{plugin_id}' not found"));
        };
        let Some(prev) = guard.plugins[pos].previous_version.take() else {
            return Err(format!(
                "plugin '{plugin_id}' has no previous version to roll back to"
            ));
        };
        let cur_ver = guard.plugins[pos].manifest.version.clone();
        let was_enabled = guard.plugins[pos].state == PluginLifecycleState::Enabled;
        if was_enabled {
            cleanup_plugin_resources(&guard.plugins[pos], extensions);
        }

        let val = validate_plugin_manifest(&prev.manifest, QIOQIO_HOST_VERSION);
        let rec = &mut guard.plugins[pos];
        rec.manifest = prev.manifest;
        rec.config = prev.config;
        rec.granted_permissions = val.granted_permissions;
        rec.last_error = None;
        rec.updated_at = now_secs;
        if was_enabled {
            rec.registered_resources = activate_plugin_resources(rec, extensions, now_secs)?;
        } else {
            rec.state = PluginLifecycleState::RolledBack;
            rec.registered_resources.clear();
        }
        rec.history.push(PluginLifecycleEvent {
            action: "rollback".into(),
            from_version: Some(cur_ver),
            to_version: Some(rec.manifest.version.clone()),
            ok: true,
            detail: Some("explicitly rolled back".into()),
            ts: now_secs,
        });
        let snap = rec.clone();
        self.persist_plugins(&guard.plugins)?;
        Ok(snap)
    }

    /// 卸载声明式插件（清理已注册资源；官方内置插件仅可禁用不可卸载）。
    ///
    /// # Errors
    /// 插件不存在、为内置官方插件或磁盘持久化失败。
    pub fn uninstall(&self, plugin_id: &str, extensions: &ExtensionStore) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = guard
            .plugins
            .iter()
            .position(|p| p.manifest.plugin_id == plugin_id)
        else {
            return Err(format!("plugin '{plugin_id}' not found"));
        };
        if guard.plugins[pos].origin == PluginOrigin::BuiltinOfficial {
            return Err("builtin official plugins cannot be uninstalled; disable instead".into());
        }
        cleanup_plugin_resources(&guard.plugins[pos], extensions);
        guard.plugins.remove(pos);
        self.persist_plugins(&guard.plugins)?;
        Ok(())
    }

    /// 列出已保存的外部 MCP Server 元数据（返回前对 URL/CLI 参数执行密钥脱敏）。
    #[must_use]
    pub fn list_external_mcp(&self) -> Vec<ExternalMcpServerConfig> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .external_mcp
            .iter()
            .map(sanitize_external_mcp)
            .collect()
    }

    /// 新增或更新外部 MCP Server 配置（仅配置元数据；严禁写入环境变量密钥值）。
    ///
    /// # Errors
    /// 字段空、传输类型不支持、`envKeys` 疑似包含密钥明文或写盘失败。
    pub fn upsert_external_mcp(
        &self,
        mut cfg: ExternalMcpServerConfig,
        now_secs: f64,
    ) -> Result<ExternalMcpServerConfig, String> {
        if cfg.id.trim().is_empty() || cfg.name.trim().is_empty() {
            return Err("external MCP server id and name cannot be empty".into());
        }
        if !matches!(cfg.transport.as_str(), "stdio" | "sse" | "streamable_http") {
            return Err("transport must be stdio, sse, or streamable_http".into());
        }
        if cfg.command_or_url.trim().is_empty() {
            return Err("commandOrUrl cannot be empty".into());
        }
        for k in &cfg.env_keys {
            let trimmed = k.trim();
            if trimmed.is_empty()
                || trimmed.contains('=')
                || trimmed.starts_with("sk-")
                || trimmed.starts_with("Bearer ")
            {
                return Err(format!(
                    "envKeys must declare env variable names only (no secrets or '=' values): '{k}'"
                ));
            }
        }
        cfg.command_or_url = crate::capabilities::sanitize_mcp_command_or_url(&cfg.command_or_url);
        cfg.args = crate::capabilities::sanitize_mcp_args(&cfg.args);
        cfg.updated_at = Some(now_secs);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pos) = guard.external_mcp.iter().position(|s| s.id == cfg.id) {
            guard.external_mcp[pos] = cfg.clone();
        } else {
            guard.external_mcp.push(cfg.clone());
        }
        self.persist_mcp(&guard.external_mcp)?;
        Ok(cfg)
    }

    /// 删除外部 MCP Server 配置条目。
    ///
    /// # Errors
    /// 写盘失败。
    pub fn delete_external_mcp(&self, id: &str) -> Result<bool, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.external_mcp.len();
        guard.external_mcp.retain(|s| s.id != id);
        if guard.external_mcp.len() == before {
            return Ok(false);
        }
        self.persist_mcp(&guard.external_mcp)?;
        Ok(true)
    }

    fn persist_plugins(&self, plugins: &[PluginRecord]) -> Result<(), String> {
        if let Some(path) = self.plugins_path.as_deref() {
            write_json(
                path,
                &PluginsFileDoc {
                    plugins: plugins.to_vec(),
                },
            )?;
        }
        Ok(())
    }

    fn persist_mcp(&self, servers: &[ExternalMcpServerConfig]) -> Result<(), String> {
        if let Some(path) = self.mcp_path.as_deref() {
            write_json(
                path,
                &ExternalMcpFileDoc {
                    servers: servers.to_vec(),
                },
            )?;
        }
        Ok(())
    }
}

fn sanitize_external_mcp(cfg: &ExternalMcpServerConfig) -> ExternalMcpServerConfig {
    let mut out = cfg.clone();
    out.command_or_url = crate::capabilities::sanitize_mcp_command_or_url(&cfg.command_or_url);
    out.args = crate::capabilities::sanitize_mcp_args(&cfg.args);
    out
}

/// 严格校验 PluginManifest（默认拒绝未知 API 版本、未知 Capability 与越权 Permission）。
#[must_use]
pub fn validate_plugin_manifest(
    manifest: &PluginManifest,
    host_version: &str,
) -> PluginValidationResult {
    let mut errors = Vec::new();
    let valid_id = !manifest.plugin_id.trim().is_empty()
        && manifest
            .plugin_id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if !valid_id {
        errors.push("invalid pluginId (must match [a-z0-9._-]+)".into());
    }
    if manifest.name.trim().is_empty() {
        errors.push("manifest name cannot be empty".into());
    }
    if parse_semver(&manifest.version).is_none() {
        errors.push(format!("invalid semver version '{}'", manifest.version));
    }
    if manifest.plugin_api_version != PLUGIN_API_VERSION {
        errors.push(format!(
            "unsupported pluginApiVersion {} (host supports {})",
            manifest.plugin_api_version, PLUGIN_API_VERSION
        ));
    }
    if !check_version_constraint(host_version, &manifest.supported_qioqio_versions) {
        errors.push(format!(
            "host version {host_version} does not satisfy '{}'",
            manifest.supported_qioqio_versions
        ));
    }
    if !manifest.config_schema.is_object() {
        errors.push("configSchema must be a JSON object".into());
    }
    if let Some(ref int) = manifest.integrity
        && let Some(ref sha) = int.sha256
        && (sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()))
    {
        errors.push("integrity.sha256 must be 64 hex characters".into());
    }

    let caps: BTreeSet<&str> = manifest.capabilities.iter().map(String::as_str).collect();
    if caps.is_empty() {
        errors.push("manifest must declare at least one capability".into());
    }
    for cap in &manifest.capabilities {
        if !ALLOWED_CAPABILITIES.contains(&cap.as_str()) {
            errors.push(format!("unknown_capability:{cap}"));
        }
    }

    let mut granted = Vec::new();
    for perm in &manifest.requested_permissions {
        if !ALLOWED_PERMISSIONS.contains(&perm.as_str()) {
            errors.push(format!("unknown_or_forbidden_permission:{perm}"));
            continue;
        }
        // 权限必须由声明的对应 capability 支撑，防止权限越界申请。
        let cap_ok = match perm.as_str() {
            "contribute_middleware" => caps.contains("gateway_middleware"),
            "subscribe_gateway_hooks" => caps.contains("gateway_hook"),
            "read_usage_summary" => {
                caps.contains("usage_analytics_slot") || caps.contains("dashboard_slot")
            }
            "manage_external_mcp_config" => caps.contains("external_mcp_config"),
            "provide_skill_guidance" => caps.contains("skill_pack"),
            "register_ui_slot" => {
                caps.contains("dashboard_slot") || caps.contains("usage_analytics_slot")
            }
            "read_routing_config" => {
                caps.contains("routing_strategy") || caps.contains("gateway_middleware")
            }
            "execute_plugin_tool" => caps.contains("executable_tool"),
            _ => false,
        };
        if !cap_ok {
            errors.push(format!("permission '{perm}' lacks supporting capability"));
        } else {
            granted.push(perm.clone());
        }
    }

    PluginValidationResult {
        valid: errors.is_empty(),
        errors,
        granted_permissions: granted,
    }
}

/// 基于插件声明的 `configSchema` 轻量校验用户配置对象（`required` 与基础字段类型）。
///
/// # Errors
/// 配置非对象、缺失必填键或字段类型与 schema 不符。
pub fn validate_config_against_schema(config: &Value, schema: &Value) -> Result<(), String> {
    let Some(cfg_obj) = config.as_object() else {
        return Err("plugin config must be a JSON object".into());
    };
    if let Some(req_arr) = schema.get("required").and_then(Value::as_array) {
        for req_key in req_arr {
            if let Some(k) = req_key.as_str()
                && !cfg_obj.contains_key(k)
            {
                return Err(format!("plugin config missing required field '{k}'"));
            }
        }
    }
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (k, prop_schema) in props {
            if let Some(val) = cfg_obj.get(k)
                && let Some(expected_ty) = prop_schema.get("type").and_then(Value::as_str)
            {
                let ok = match expected_ty {
                    "string" => val.is_string(),
                    "number" => val.is_number(),
                    "integer" => val.as_i64().is_some() || val.as_u64().is_some(),
                    "boolean" => val.is_boolean(),
                    "object" => val.is_object(),
                    "array" => val.is_array(),
                    _ => true,
                };
                if !ok {
                    return Err(format!("config field '{k}' must be {expected_ty}"));
                }
            }
        }
    }
    Ok(())
}

fn activate_plugin_resources(
    rec: &PluginRecord,
    extensions: &ExtensionStore,
    now_secs: f64,
) -> Result<Vec<String>, String> {
    let mut resources = Vec::new();
    let pid = &rec.manifest.plugin_id;
    let has_mw = rec
        .granted_permissions
        .iter()
        .any(|p| p == "contribute_middleware");
    let has_hook = rec
        .granted_permissions
        .iter()
        .any(|p| p == "subscribe_gateway_hooks");

    if has_mw
        && rec
            .manifest
            .capabilities
            .iter()
            .any(|c| c == "gateway_middleware")
    {
        let mw_id = format!("mw-plugin-{pid}");
        let hdr_name = rec
            .config
            .get("headerName")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("x-qioqio-plugin");
        let hdr_val = rec
            .config
            .get("headerValue")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(pid);
        let spec = MiddlewareSpec {
            id: mw_id.clone(),
            name: format!("Plugin: {}", rec.manifest.name),
            kind: MiddlewareKind::HeaderNormalize,
            phase: MiddlewarePhase::Request,
            enabled: true,
            order: 90,
            timeout_ms: 25,
            error_policy: MiddlewareErrorPolicy::FailOpen,
            side_effects: vec![format!("plugin:{pid}")],
            io_spec: "headers -> headers".into(),
            config: json!({ "set": { hdr_name: hdr_val } }),
            updated_at: Some(now_secs),
        };
        extensions.upsert_middleware(spec, now_secs)?;
        resources.push(mw_id);
    }

    if has_hook
        && rec
            .manifest
            .capabilities
            .iter()
            .any(|c| c == "gateway_hook")
    {
        let hk_id = format!("hk-plugin-{pid}");
        let mode = match rec.config.get("mode").and_then(Value::as_str) {
            Some("sync") => HookMode::Sync,
            _ => HookMode::Async,
        };
        let hook = GatewayHookSpec {
            id: hk_id.clone(),
            name: format!("Plugin Hook: {}", rec.manifest.name),
            kind: HookKind::AuditLog,
            enabled: true,
            events: vec![
                GatewayHookEvent::RequestReceived,
                GatewayHookEvent::ResponseCompleted,
            ],
            mode,
            timeout_ms: 100,
            target_url: None,
            updated_at: Some(now_secs),
        };
        extensions.upsert_hook(hook, now_secs)?;
        resources.push(hk_id);
    }

    Ok(resources)
}

fn cleanup_plugin_resources(rec: &PluginRecord, extensions: &ExtensionStore) {
    for res_id in &rec.registered_resources {
        if res_id.starts_with("mw-plugin-") {
            let _ = extensions.delete_middleware(res_id);
        } else if res_id.starts_with("hk-plugin-") {
            let _ = extensions.delete_hook(res_id);
        }
    }
}

fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let core = s.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn check_version_constraint(host: &str, expr: &str) -> bool {
    let trimmed = expr.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return true;
    }
    let Some(host_v) = parse_semver(host) else {
        return false;
    };
    for clause in trimmed.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let ok = if let Some(rest) = clause.strip_prefix(">=") {
            parse_semver(rest).is_some_and(|v| host_v >= v)
        } else if let Some(rest) = clause.strip_prefix("<=") {
            parse_semver(rest).is_some_and(|v| host_v <= v)
        } else if let Some(rest) = clause.strip_prefix('>') {
            parse_semver(rest).is_some_and(|v| host_v > v)
        } else if let Some(rest) = clause.strip_prefix('<') {
            parse_semver(rest).is_some_and(|v| host_v < v)
        } else if let Some(rest) = clause.strip_prefix('^') {
            parse_semver(rest).is_some_and(|v| host_v.0 == v.0 && host_v >= v)
        } else {
            parse_semver(clause.trim_start_matches('=')).is_some_and(|v| host_v == v)
        };
        if !ok {
            return false;
        }
    }
    true
}

fn builtin_plugins(now_secs: f64) -> Vec<PluginRecord> {
    vec![
        builtin_record(
            PluginManifest {
                plugin_id: "qioqio.builtin.safe-header-hygiene".into(),
                name: "Safe Header Hygiene".into(),
                version: "1.0.0".into(),
                description: "向出站请求注入非敏感插件标记头（严格受保护头禁区限制）。".into(),
                publisher: "QioQio Official".into(),
                plugin_api_version: PLUGIN_API_VERSION,
                supported_qioqio_versions: ">=0.1.0".into(),
                capabilities: vec!["gateway_middleware".into()],
                requested_permissions: vec!["contribute_middleware".into()],
                entrypoint: "builtin::safe_header_hygiene".into(),
                adapter_type: "middleware".into(),
                config_schema: json!({
                    "type": "object",
                    "properties": {
                        "headerName": { "type": "string" },
                        "headerValue": { "type": "string" }
                    },
                    "required": ["headerName", "headerValue"]
                }),
                integrity: None,
                ui_slot: None,
                update_url: None,
                homepage: None,
            },
            PluginTrustBoundary::InProcessBuiltin,
            json!({ "headerName": "x-qioqio-plugin", "headerValue": "safe-header-hygiene" }),
            vec!["contribute_middleware".into()],
            now_secs,
        ),
        builtin_record(
            PluginManifest {
                plugin_id: "qioqio.builtin.lifecycle-audit".into(),
                name: "Gateway Lifecycle Audit Hook".into(),
                version: "1.0.0".into(),
                description: "异步订阅 request_received 与 response_completed 事件用于审计记录。"
                    .into(),
                publisher: "QioQio Official".into(),
                plugin_api_version: PLUGIN_API_VERSION,
                supported_qioqio_versions: ">=0.1.0".into(),
                capabilities: vec!["gateway_hook".into()],
                requested_permissions: vec!["subscribe_gateway_hooks".into()],
                entrypoint: "builtin::lifecycle_audit".into(),
                adapter_type: "hook".into(),
                config_schema: json!({
                    "type": "object",
                    "properties": { "mode": { "type": "string" } }
                }),
                integrity: None,
                ui_slot: None,
                update_url: None,
                homepage: None,
            },
            PluginTrustBoundary::InProcessBuiltin,
            json!({ "mode": "async" }),
            vec!["subscribe_gateway_hooks".into()],
            now_secs,
        ),
        builtin_record(
            PluginManifest {
                plugin_id: "qioqio.builtin.external-mcp-adapter".into(),
                name: "External MCP Config Adapter".into(),
                version: "1.0.0".into(),
                description: "仅管理外部 Agent 的 MCP Server 声明式配置；绝不构建内置工具运行时。"
                    .into(),
                publisher: "QioQio Official".into(),
                plugin_api_version: PLUGIN_API_VERSION,
                supported_qioqio_versions: ">=0.1.0".into(),
                capabilities: vec!["external_mcp_config".into()],
                requested_permissions: vec!["manage_external_mcp_config".into()],
                entrypoint: "builtin::external_mcp_config_adapter".into(),
                adapter_type: "mcp_config_adapter".into(),
                config_schema: json!({ "type": "object" }),
                integrity: None,
                ui_slot: Some(PluginUiSlot::SettingsSection),
                update_url: None,
                homepage: None,
            },
            PluginTrustBoundary::DeclarativeConfigOnly,
            json!({}),
            vec!["manage_external_mcp_config".into()],
            now_secs,
        ),
        builtin_record(
            PluginManifest {
                plugin_id: "qioqio.builtin.agent-skill-pack".into(),
                name: "QioQio Agent Guidance Pack".into(),
                version: "1.0.0".into(),
                description: "向受支持 Agent 提供 QioQio 代理配置与故障排查说明（非可执行工具）。"
                    .into(),
                publisher: "QioQio Official".into(),
                plugin_api_version: PLUGIN_API_VERSION,
                supported_qioqio_versions: ">=0.1.0".into(),
                capabilities: vec!["skill_pack".into()],
                requested_permissions: vec!["provide_skill_guidance".into()],
                entrypoint: "builtin::agent_skill_pack".into(),
                adapter_type: "skill_pack".into(),
                config_schema: json!({
                    "type": "object",
                    "properties": { "targetAgent": { "type": "string" } }
                }),
                integrity: None,
                ui_slot: None,
                update_url: None,
                homepage: None,
            },
            PluginTrustBoundary::DeclarativeConfigOnly,
            json!({ "targetAgent": "claude-code" }),
            vec!["provide_skill_guidance".into()],
            now_secs,
        ),
        builtin_record(
            PluginManifest {
                plugin_id: "qioqio.builtin.analytics-slot".into(),
                name: "Traffic Usage Analytics Slot".into(),
                version: "1.0.0".into(),
                description: "在流量分析页扩展独立只读统计 Slot（展示模型/Middleware 观测概览）。"
                    .into(),
                publisher: "QioQio Official".into(),
                plugin_api_version: PLUGIN_API_VERSION,
                supported_qioqio_versions: ">=0.1.0".into(),
                capabilities: vec!["usage_analytics_slot".into(), "dashboard_slot".into()],
                requested_permissions: vec!["read_usage_summary".into(), "register_ui_slot".into()],
                entrypoint: "builtin::analytics_slot".into(),
                adapter_type: "ui_slot".into(),
                config_schema: json!({ "type": "object" }),
                integrity: None,
                ui_slot: Some(PluginUiSlot::TrafficAnalytics),
                update_url: None,
                homepage: None,
            },
            PluginTrustBoundary::InProcessBuiltin,
            json!({}),
            vec!["read_usage_summary".into(), "register_ui_slot".into()],
            now_secs,
        ),
    ]
}

fn builtin_record(
    manifest: PluginManifest,
    trust_boundary: PluginTrustBoundary,
    config: Value,
    granted_permissions: Vec<String>,
    now_secs: f64,
) -> PluginRecord {
    PluginRecord {
        manifest,
        origin: PluginOrigin::BuiltinOfficial,
        trust_boundary,
        state: PluginLifecycleState::Discovered,
        granted_permissions,
        config,
        previous_version: None,
        history: Vec::new(),
        last_error: None,
        registered_resources: Vec::new(),
        updated_at: now_secs,
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|err| format!("serialize {} failed: {err}", path.display()))?;
    write_private_atomic(path, &bytes)
        .map_err(|err| format!("persist {} failed: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(id: &str, ver: &str) -> PluginManifest {
        PluginManifest {
            plugin_id: id.into(),
            name: "Custom Decl Plugin".into(),
            version: ver.into(),
            description: "Declarative middleware extension".into(),
            publisher: "QioQio Test".into(),
            plugin_api_version: PLUGIN_API_VERSION,
            supported_qioqio_versions: ">=0.1.0".into(),
            capabilities: vec!["gateway_middleware".into()],
            requested_permissions: vec!["contribute_middleware".into()],
            entrypoint: "decl::header".into(),
            adapter_type: "middleware".into(),
            config_schema: json!({
                "type": "object",
                "properties": {
                    "headerName": { "type": "string" },
                    "headerValue": { "type": "string" }
                },
                "required": ["headerName", "headerValue"]
            }),
            integrity: None,
            ui_slot: None,
            update_url: None,
            homepage: None,
        }
    }

    #[test]
    fn manifest_validation_rejects_unknown_api_capability_and_forbidden_permissions() {
        let mut bad_api = sample_manifest("com.test.bad", "1.0.0");
        bad_api.plugin_api_version = 99;
        let res_api = validate_plugin_manifest(&bad_api, QIOQIO_HOST_VERSION);
        assert!(!res_api.valid);
        assert!(
            res_api
                .errors
                .iter()
                .any(|e| e.contains("pluginApiVersion"))
        );

        let mut bad_cap = sample_manifest("com.test.cap", "1.0.0");
        bad_cap.capabilities.push("built_in_mcp_executor".into());
        let res_cap = validate_plugin_manifest(&bad_cap, QIOQIO_HOST_VERSION);
        assert!(!res_cap.valid);
        assert!(
            res_cap
                .errors
                .iter()
                .any(|e| e.contains("unknown_capability"))
        );

        let mut bad_perm = sample_manifest("com.test.perm", "1.0.0");
        bad_perm
            .requested_permissions
            .push("read_other_provider_keys".into());
        let res_perm = validate_plugin_manifest(&bad_perm, QIOQIO_HOST_VERSION);
        assert!(!res_perm.valid);
        assert!(
            res_perm
                .errors
                .iter()
                .any(|e| e.contains("unknown_or_forbidden_permission"))
        );
    }

    #[test]
    fn enable_disable_registers_and_cleans_extension_resources() {
        let host = PluginHost::in_memory();
        let exts = ExtensionStore::in_memory(None);
        let enabled = host
            .enable("qioqio.builtin.safe-header-hygiene", &exts, 10.0)
            .unwrap();
        assert_eq!(enabled.state, PluginLifecycleState::Enabled);
        assert_eq!(
            enabled.registered_resources,
            vec!["mw-plugin-qioqio.builtin.safe-header-hygiene"]
        );
        assert_eq!(exts.list_middleware().1.len(), 1);

        let disabled = host
            .disable("qioqio.builtin.safe-header-hygiene", &exts, 11.0)
            .unwrap();
        assert_eq!(disabled.state, PluginLifecycleState::Disabled);
        assert!(disabled.registered_resources.is_empty());
        assert!(exts.list_middleware().1.is_empty());
    }

    #[test]
    fn update_failure_rolls_back_cleanly_to_previous_version() {
        let dir = std::env::temp_dir().join(format!("qioqio-plugin-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let host =
            PluginHost::load_or_init(dir.join("plugins.json"), dir.join("external-mcp.json"));
        let exts = ExtensionStore::in_memory(None);

        let m1 = sample_manifest("com.test.hdr", "1.0.0");
        host.install(m1, json!({"headerName":"x-v","headerValue":"v1"}), 1.0)
            .unwrap();
        host.enable("com.test.hdr", &exts, 2.0).unwrap();

        let m2_bad = sample_manifest("com.test.hdr", "2.0.0");
        let outcome = host
            .update(
                "com.test.hdr",
                m2_bad,
                Some(json!({"headerName":"x-v","headerValue":"v2"})),
                true,
                &exts,
                3.0,
            )
            .unwrap();
        assert!(!outcome.updated);
        assert!(outcome.rolled_back);
        assert_eq!(outcome.plugin.manifest.version, "1.0.0");
        assert_eq!(exts.list_middleware().1[0].config["set"]["x-v"], "v1");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_mcp_config_rejects_raw_secrets_and_persists_cleanly() {
        let host = PluginHost::in_memory();
        let bad = ExternalMcpServerConfig {
            id: "mcp-1".into(),
            name: "Leak".into(),
            transport: "stdio".into(),
            command_or_url: "npx".into(),
            args: vec![],
            env_keys: vec!["API_KEY=sk-123456".into()],
            target_agents: vec![],
            enabled: true,
            note: None,
            updated_at: None,
        };
        assert!(host.upsert_external_mcp(bad, 1.0).is_err());

        let good = ExternalMcpServerConfig {
            id: "mcp-2".into(),
            name: "Git".into(),
            transport: "stdio".into(),
            command_or_url: "npx".into(),
            args: vec!["@modelcontextprotocol/server-git".into()],
            env_keys: vec!["GITHUB_TOKEN".into()],
            target_agents: vec!["claude-code".into()],
            enabled: true,
            note: None,
            updated_at: None,
        };
        host.upsert_external_mcp(good, 2.0).unwrap();
        assert_eq!(host.list_external_mcp().len(), 1);
        assert!(host.delete_external_mcp("mcp-2").unwrap());
        assert!(host.list_external_mcp().is_empty());
    }

    #[test]
    fn parse_semver_and_constraints_handle_multi_digit_minor_and_build_metadata() {
        assert_eq!(parse_semver("0.10.0+abc123.release"), Some((0, 10, 0)));
        assert_eq!(parse_semver("v0.11.2-rc.1"), Some((0, 11, 2)));
        assert!(check_version_constraint("0.10.0", ">=0.9.0"));
        assert!(check_version_constraint("0.11.0", ">0.10.0"));
        assert!(!check_version_constraint("0.9.0", ">=0.10.0"));
        assert!(check_version_constraint("0.10.0-rc.1", ">=0.10.0"));
    }
}
