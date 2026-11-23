//! Stage 06：Daemon Middleware 与 Lifecycle Hooks 持久化及控制面编排。
//!
//! 职责与约束：
//! - 唯一执行真相仍在 `qioqio_gateway::middleware::MiddlewarePipeline` 与 `HookBus`；
//! - `middleware.json` / `hooks.json` 原子 0600 落盘；
//! - 更新配置仅递增长整数版本并原子替换快照，不影响在途请求。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use qioqio_contract::{
    GatewayHookEvent, GatewayHookSpec, HookDeliveryRecord, HookMode, MiddlewareErrorPolicy,
    MiddlewarePreviewResult, MiddlewareSpec,
};
use qioqio_gateway::events::EventSink;
use qioqio_gateway::hooks::{HookBus, HookStats, validate_hook_spec};
use qioqio_gateway::llm::adapter_kind_for;
use qioqio_gateway::middleware::{MiddlewarePipeline, validate_middleware_spec};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::write_private_atomic;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MiddlewareFileDoc {
    version: u64,
    #[serde(default)]
    middlewares: Vec<MiddlewareSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HooksFileDoc {
    #[serde(default)]
    hooks: Vec<GatewayHookSpec>,
}

/// `PATCH /api/middleware/{id}` 补丁载荷。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewarePatchInput {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub order: Option<i32>,
    pub timeout_ms: Option<u64>,
    pub error_policy: Option<MiddlewareErrorPolicy>,
    pub side_effects: Option<Vec<String>>,
    pub io_spec: Option<String>,
    pub config: Option<Value>,
}

/// `POST /api/middleware/preview` 载荷。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MiddlewarePreviewInput {
    #[serde(default)]
    pub adapter: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "default_preview_body")]
    pub body: Value,
}

fn default_preview_body() -> Value {
    serde_json::json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "preview"}]
    })
}

/// `PATCH /api/hooks/{id}` 补丁载荷。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookPatchInput {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub events: Option<Vec<GatewayHookEvent>>,
    pub mode: Option<HookMode>,
    pub timeout_ms: Option<u64>,
    pub target_url: Option<String>,
}

/// `POST /api/hooks/test` 载荷。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookTestInput {
    #[serde(default)]
    pub event: Option<GatewayHookEvent>,
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}

/// Middleware 与 Hook 配置管理存储（数据面共享同一个 `Arc<MiddlewarePipeline>` / `Arc<HookBus>`）。
pub struct ExtensionStore {
    middleware_path: Option<PathBuf>,
    hooks_path: Option<PathBuf>,
    pipeline: Arc<MiddlewarePipeline>,
    hooks: Arc<HookBus>,
    mu: Mutex<()>,
}

impl ExtensionStore {
    /// 纯内存测试实例。
    #[must_use]
    pub fn in_memory(sink: Option<Arc<dyn EventSink>>) -> Self {
        Self {
            middleware_path: None,
            hooks_path: None,
            pipeline: Arc::new(MiddlewarePipeline::new()),
            hooks: Arc::new(HookBus::new(sink)),
            mu: Mutex::new(()),
        }
    }

    /// 从 `<home>/config/{middleware,hooks}.json` 加载。
    #[must_use]
    pub fn load_or_init(
        middleware_path: PathBuf,
        hooks_path: PathBuf,
        sink: Option<Arc<dyn EventSink>>,
    ) -> Self {
        let mw_doc = std::fs::read_to_string(&middleware_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<MiddlewareFileDoc>(&raw).ok())
            .unwrap_or(MiddlewareFileDoc {
                version: 1,
                middlewares: Vec::new(),
            });
        let hk_doc = std::fs::read_to_string(&hooks_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HooksFileDoc>(&raw).ok())
            .unwrap_or_default();

        let pipeline = Arc::new(MiddlewarePipeline::from_specs(
            mw_doc.version.max(1),
            mw_doc.middlewares,
        ));
        let hooks = Arc::new(HookBus::new(sink));
        hooks.replace_all(hk_doc.hooks);

        Self {
            middleware_path: Some(middleware_path),
            hooks_path: Some(hooks_path),
            pipeline,
            hooks,
            mu: Mutex::new(()),
        }
    }

    #[must_use]
    pub fn pipeline(&self) -> Arc<MiddlewarePipeline> {
        Arc::clone(&self.pipeline)
    }

    #[must_use]
    pub fn hooks(&self) -> Arc<HookBus> {
        Arc::clone(&self.hooks)
    }

    #[must_use]
    pub fn list_middleware(&self) -> (u64, Vec<MiddlewareSpec>) {
        self.pipeline.list()
    }

    /// 新增或全量替换一条 Middleware 规则，校验安全边界并原子落盘。
    ///
    /// # Errors
    /// 规则非法、企图修改受保护头/凭据键或磁盘写入失败。
    pub fn upsert_middleware(
        &self,
        mut spec: MiddlewareSpec,
        now_secs: f64,
    ) -> Result<(u64, MiddlewareSpec), String> {
        validate_middleware_spec(&spec)?;
        spec.updated_at = Some(now_secs);

        let _lock = self
            .mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (cur_ver, mut list) = self.pipeline.list();
        if let Some(pos) = list.iter().position(|x| x.id == spec.id) {
            list[pos] = spec.clone();
        } else {
            list.push(spec.clone());
        }
        let next_ver = cur_ver + 1;
        list.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        self.persist_middleware(next_ver, &list)?;
        self.pipeline.replace_all(next_ver, list);
        Ok((next_ver, spec))
    }

    /// 局部更新一条 Middleware 配置。
    ///
    /// # Errors
    /// 参数越界、触碰安全禁区或落盘失败。
    pub fn patch_middleware(
        &self,
        id: &str,
        patch: MiddlewarePatchInput,
        now_secs: f64,
    ) -> Result<Option<(u64, MiddlewareSpec)>, String> {
        let _lock = self
            .mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (cur_ver, mut list) = self.pipeline.list();
        let Some(pos) = list.iter().position(|x| x.id == id) else {
            return Ok(None);
        };
        let mut next = list[pos].clone();
        if let Some(v) = patch.name {
            next.name = v;
        }
        if let Some(v) = patch.enabled {
            next.enabled = v;
        }
        if let Some(v) = patch.order {
            next.order = v;
        }
        if let Some(v) = patch.timeout_ms {
            next.timeout_ms = v;
        }
        if let Some(v) = patch.error_policy {
            next.error_policy = v;
        }
        if let Some(v) = patch.side_effects {
            next.side_effects = v;
        }
        if let Some(v) = patch.io_spec {
            next.io_spec = v;
        }
        if let Some(v) = patch.config {
            next.config = v;
        }
        next.updated_at = Some(now_secs);
        validate_middleware_spec(&next)?;

        list[pos] = next.clone();
        let next_ver = cur_ver + 1;
        list.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        self.persist_middleware(next_ver, &list)?;
        self.pipeline.replace_all(next_ver, list);
        Ok(Some((next_ver, next)))
    }

    /// 删除一条 Middleware，使请求路径不再执行该步骤。
    ///
    /// # Errors
    /// 磁盘写入失败。
    pub fn delete_middleware(&self, id: &str) -> Result<Option<u64>, String> {
        let _lock = self
            .mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (cur_ver, mut list) = self.pipeline.list();
        let before = list.len();
        list.retain(|x| x.id != id);
        if list.len() == before {
            return Ok(None);
        }
        let next_ver = cur_ver + 1;
        self.persist_middleware(next_ver, &list)?;
        self.pipeline.replace_all(next_ver, list);
        Ok(Some(next_ver))
    }

    /// 按显式 ID 列表重排 Middleware 执行顺序（分配 `10, 20, ...` 确定性 `order`）。
    ///
    /// # Errors
    /// ID 列表包含未知 ID / 重复 ID 或漏掉现有规则。
    pub fn reorder_middleware(
        &self,
        ordered_ids: &[String],
        now_secs: f64,
    ) -> Result<(u64, Vec<MiddlewareSpec>), String> {
        let _lock = self
            .mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (cur_ver, mut list) = self.pipeline.list();
        let mut seen = BTreeSet::new();
        for id in ordered_ids {
            if !seen.insert(id.as_str()) {
                return Err(format!("duplicate middleware id in reorder list: '{id}'"));
            }
            if !list.iter().any(|x| &x.id == id) {
                return Err(format!("unknown middleware id in reorder list: '{id}'"));
            }
        }
        if seen.len() != list.len() {
            return Err("reorder list must contain every configured middleware id".into());
        }
        for (idx, id) in ordered_ids.iter().enumerate() {
            if let Some(item) = list.iter_mut().find(|x| &x.id == id) {
                item.order = ((idx + 1) * 10) as i32;
                item.updated_at = Some(now_secs);
            }
        }
        list.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        let next_ver = cur_ver + 1;
        self.persist_middleware(next_ver, &list)?;
        self.pipeline.replace_all(next_ver, list.clone());
        Ok((next_ver, list))
    }

    /// 无副作用执行当前冻结 Middleware 管道预览。
    pub async fn preview_middleware(&self, input: MiddlewarePreviewInput) -> MiddlewarePreviewResult {
        let adapter = input.adapter.as_deref().and_then(adapter_kind_for);
        self.pipeline
            .preview(adapter, &input.headers, input.body)
            .await
    }

    #[must_use]
    pub fn list_hooks(
        &self,
    ) -> (
        Vec<GatewayHookSpec>,
        Vec<HookDeliveryRecord>,
        BTreeMap<String, HookStats>,
    ) {
        (
            self.hooks.list(),
            self.hooks.recent_deliveries(),
            self.hooks.stats(),
        )
    }

    /// 新增或替换一条 Hook 规则。
    ///
    /// # Errors
    /// `LocalWebhook` 非 loopback、超时越界或写盘失败。
    pub fn upsert_hook(
        &self,
        mut spec: GatewayHookSpec,
        now_secs: f64,
    ) -> Result<GatewayHookSpec, String> {
        validate_hook_spec(&spec)?;
        spec.updated_at = Some(now_secs);

        let _lock = self
            .mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut list = self.hooks.list();
        if let Some(pos) = list.iter().position(|x| x.id == spec.id) {
            list[pos] = spec.clone();
        } else {
            list.push(spec.clone());
        }
        self.persist_hooks(&list)?;
        self.hooks.replace_all(list);
        Ok(spec)
    }

    /// 局部更新 Hook 规则。
    ///
    /// # Errors
    /// 校验或写盘失败。
    pub fn patch_hook(
        &self,
        id: &str,
        patch: HookPatchInput,
        now_secs: f64,
    ) -> Result<Option<GatewayHookSpec>, String> {
        let _lock = self
            .mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut list = self.hooks.list();
        let Some(pos) = list.iter().position(|x| x.id == id) else {
            return Ok(None);
        };
        let mut next = list[pos].clone();
        if let Some(v) = patch.name {
            next.name = v;
        }
        if let Some(v) = patch.enabled {
            next.enabled = v;
        }
        if let Some(v) = patch.events {
            next.events = v;
        }
        if let Some(v) = patch.mode {
            next.mode = v;
        }
        if let Some(v) = patch.timeout_ms {
            next.timeout_ms = v;
        }
        if let Some(v) = patch.target_url {
            next.target_url = if v.trim().is_empty() { None } else { Some(v) };
        }
        next.updated_at = Some(now_secs);
        validate_hook_spec(&next)?;

        list[pos] = next.clone();
        self.persist_hooks(&list)?;
        self.hooks.replace_all(list);
        Ok(Some(next))
    }

    /// 删除指定 Hook。
    ///
    /// # Errors
    /// 写盘失败。
    pub fn delete_hook(&self, id: &str) -> Result<bool, String> {
        let _lock = self
            .mu
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut list = self.hooks.list();
        let before = list.len();
        list.retain(|x| x.id != id);
        if list.len() == before {
            return Ok(false);
        }
        self.persist_hooks(&list)?;
        self.hooks.replace_all(list);
        Ok(true)
    }

    /// 测试触发一次生命周期事件，观察同步/异步隔离投递结果。
    pub async fn test_hook(&self, input: HookTestInput) -> Vec<HookDeliveryRecord> {
        let event = input.event.unwrap_or(GatewayHookEvent::RequestReceived);
        let conn = input
            .connection_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "conn-hook-test".into());
        self.hooks.emit(event, &conn, input.metadata).await
    }

    fn persist_middleware(&self, version: u64, middlewares: &[MiddlewareSpec]) -> Result<(), String> {
        if let Some(path) = self.middleware_path.as_deref() {
            write_json(
                path,
                &MiddlewareFileDoc {
                    version,
                    middlewares: middlewares.to_vec(),
                },
            )?;
        }
        Ok(())
    }

    fn persist_hooks(&self, hooks: &[GatewayHookSpec]) -> Result<(), String> {
        if let Some(path) = self.hooks_path.as_deref() {
            write_json(
                path,
                &HooksFileDoc {
                    hooks: hooks.to_vec(),
                },
            )?;
        }
        Ok(())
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
    use qioqio_contract::{HookKind, MiddlewareKind, MiddlewarePhase};

    #[tokio::test]
    async fn extension_store_crud_reorder_preview_and_loopback_guard() {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-ext-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = ExtensionStore::load_or_init(
            dir.join("middleware.json"),
            dir.join("hooks.json"),
            None,
        );

        let mw1 = MiddlewareSpec {
            id: "mw-1".into(),
            name: "Alias".into(),
            kind: MiddlewareKind::ModelAlias,
            phase: MiddlewarePhase::Request,
            enabled: true,
            order: 20,
            timeout_ms: 50,
            error_policy: MiddlewareErrorPolicy::FailOpen,
            side_effects: vec![],
            io_spec: "body -> body".into(),
            config: serde_json::json!({"aliases":{"fast":"gpt-4o-mini"}}),
            updated_at: None,
        };
        let mw2 = MiddlewareSpec {
            id: "mw-2".into(),
            name: "Params".into(),
            kind: MiddlewareKind::ParamTransform,
            phase: MiddlewarePhase::Request,
            enabled: true,
            order: 10,
            timeout_ms: 50,
            error_policy: MiddlewareErrorPolicy::FailOpen,
            side_effects: vec![],
            io_spec: "body -> body".into(),
            config: serde_json::json!({"overrides":{"temperature":0.2}}),
            updated_at: None,
        };
        store.upsert_middleware(mw1, 1.0).unwrap();
        store.upsert_middleware(mw2, 2.0).unwrap();
        let (_ver, reordered) = store
            .reorder_middleware(&["mw-1".into(), "mw-2".into()], 3.0)
            .unwrap();
        assert_eq!(reordered[0].id, "mw-1");
        assert_eq!(reordered[0].order, 10);

        let preview = store
            .preview_middleware(MiddlewarePreviewInput {
                adapter: Some("openai_chat".into()),
                headers: BTreeMap::new(),
                body: serde_json::json!({"model":"fast","messages":[{"role":"user","content":"hi"}]}),
            })
            .await;
        assert!(preview.allowed);
        assert!(preview.modified);
        assert_eq!(preview.body["model"], "gpt-4o-mini");
        assert_eq!(preview.body["temperature"], 0.2);

        let bad_hook = GatewayHookSpec {
            id: "hk-remote".into(),
            name: "Bad".into(),
            kind: HookKind::LocalWebhook,
            enabled: true,
            events: vec![GatewayHookEvent::RequestReceived],
            mode: HookMode::Async,
            timeout_ms: 50,
            target_url: Some("https://remote.invalid/hook".into()),
            updated_at: None,
        };
        assert!(store.upsert_hook(bad_hook, 4.0).is_err());
        assert!(dir.join("middleware.json").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
