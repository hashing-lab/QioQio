//! 分离式 Model Catalog 注册表与运行期模型选择策略存储。
//!
//! 职责与约束：
//! - Model 与 Provider 分离：同一逻辑模型（如 `gpt-4o`）可挂载多个 `ProviderModelEntry`，
//!   各自携带独立的 `providerModelId`、上下文窗口、输入/输出/缓存价格、价格来源与更新时间、
//!   以及已验证的能力标记；
//! - 未知信息不伪造：发现的模型或未登记价格的条目保持 `price_in_per_1m = None`、
//!   `capabilities = None` 或 `verified = false`；
//! - 同步管理 `<home>/config/models.json`（选择优先级文档）并热更新至 [`LlmGateway`]。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use qioqio_contract::{Model, ProviderModelEntry};
use qioqio_gateway::LlmGateway;
use qioqio_policy::model_selection::{ModelSelectionStrategy, ModelsDocument};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::write_private_atomic;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogFileDoc {
    version: u32,
    #[serde(default)]
    models: Vec<Model>,
}

/// 线程安全 Model Catalog 与 Model Selection 管理器。
#[derive(Debug)]
pub struct ModelCatalogStore {
    catalog_path: Option<PathBuf>,
    models_path: Option<PathBuf>,
    catalog: Mutex<BTreeMap<String, Model>>,
    selection: Mutex<ModelSelectionStrategy>,
}

impl ModelCatalogStore {
    /// 纯内存测试实例。
    #[must_use]
    pub fn in_memory(selection: ModelSelectionStrategy) -> Self {
        Self {
            catalog_path: None,
            models_path: None,
            catalog: Mutex::new(BTreeMap::new()),
            selection: Mutex::new(selection),
        }
    }

    /// 从磁盘加载（缺失 → 空 Catalog + 传入的选择策略）。
    #[must_use]
    pub fn load_or_init(
        catalog_path: PathBuf,
        models_path: PathBuf,
        selection: ModelSelectionStrategy,
    ) -> Self {
        let mut map = BTreeMap::new();
        if let Ok(raw) = std::fs::read_to_string(&catalog_path)
            && let Ok(doc) = serde_json::from_str::<CatalogFileDoc>(&raw)
        {
            for m in doc.models {
                if !m.id.trim().is_empty() {
                    map.insert(m.id.clone(), m);
                }
            }
        }
        Self {
            catalog_path: Some(catalog_path),
            models_path: Some(models_path),
            catalog: Mutex::new(map),
            selection: Mutex::new(selection),
        }
    }

    /// 列出全部 Model 目录条目。
    #[must_use]
    pub fn list_catalog(&self) -> Vec<Model> {
        self.catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// 按 ID 查询单个 Model 条目。
    #[must_use]
    pub fn get_model(&self, model_id: &str) -> Option<Model> {
        self.catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(model_id)
            .cloned()
    }

    /// 基于持久化 `models.json` 选择策略解析逻辑模型与来源。
    #[must_use]
    pub fn choose_selection(
        &self,
        endpoint_id: &str,
        application_key: &str,
        session_id: &str,
    ) -> (String, String) {
        let mut selection = self
            .selection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let chosen = selection.choose(&qioqio_policy::ChooseInput {
            endpoint_id,
            application_key,
            session_id,
            manual: None,
        });
        (
            chosen.model,
            qioqio_gateway::llm::selection_source_word(chosen.source),
        )
    }

    /// 整表替换（`PATCH /api/models/catalog`）。
    ///
    /// # Errors
    /// 模型 ID 为空或持久化失败。
    pub fn replace_catalog(&self, models: Vec<Model>) -> Result<Vec<Model>, String> {
        let mut next = BTreeMap::new();
        for mut m in models {
            m.id = m.id.trim().to_string();
            if m.id.is_empty() {
                return Err("model id cannot be empty".into());
            }
            if m.label.trim().is_empty() {
                m.label = m.id.clone();
            }
            sync_providers_from_entries(&mut m);
            next.insert(m.id.clone(), m);
        }
        let doc = CatalogFileDoc {
            version: 1,
            models: next.values().cloned().collect(),
        };
        if let Some(path) = self.catalog_path.as_deref() {
            persist_catalog(path, &doc)?;
        }
        *self
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        Ok(doc.models)
    }

    /// 手工新增或合并同一模型在不同 Provider 下的维度（保留其他 Provider 的条目）。
    ///
    /// # Errors
    /// 模型 ID 为空或持久化失败。
    pub fn upsert_model(&self, mut model: Model) -> Result<Model, String> {
        model.id = model.id.trim().to_string();
        if model.id.is_empty() {
            return Err("model id cannot be empty".into());
        }
        if model.label.trim().is_empty() {
            model.label = model.id.clone();
        }
        sync_providers_from_entries(&mut model);

        let (merged, doc) = {
            let mut guard = self
                .catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = guard.get_mut(&model.id) {
                existing.label = model.label.clone();
                if model.alias.is_some() {
                    existing.alias = model.alias.clone();
                }
                if !model.context.trim().is_empty() && model.context != "Unknown" {
                    existing.context = model.context.clone();
                }
                existing.enabled = model.enabled;
                if model.api_family.is_some() {
                    existing.api_family = model.api_family.clone();
                }
                if model.default_route.is_some() {
                    existing.default_route = model.default_route;
                }
                for p in &model.providers {
                    if !existing.providers.contains(p) {
                        existing.providers.push(p.clone());
                    }
                }
                if let Some(ref new_entries) = model.provider_entries {
                    let entries = existing.provider_entries.get_or_insert_with(Vec::new);
                    for ne in new_entries {
                        if let Some(pos) =
                            entries.iter().position(|e| e.provider_id == ne.provider_id)
                        {
                            entries[pos] = ne.clone();
                        } else {
                            entries.push(ne.clone());
                        }
                    }
                }
                sync_providers_from_entries(existing);
            } else {
                guard.insert(model.id.clone(), model.clone());
            }
            let out = guard.get(&model.id).cloned().unwrap_or(model);
            let doc = CatalogFileDoc {
                version: 1,
                models: guard.values().cloned().collect(),
            };
            (out, doc)
        };
        if let Some(path) = self.catalog_path.as_deref() {
            persist_catalog(path, &doc)?;
        }
        Ok(merged)
    }

    /// 删除模型条目。
    ///
    /// # Errors
    /// 持久化失败。
    pub fn delete_model(&self, model_id: &str) -> Result<bool, String> {
        let (removed, doc) = {
            let mut guard = self
                .catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = guard.remove(model_id).is_some();
            if !removed {
                return Ok(false);
            }
            let doc = CatalogFileDoc {
                version: 1,
                models: guard.values().cloned().collect(),
            };
            (true, doc)
        };
        if let Some(path) = self.catalog_path.as_deref() {
            persist_catalog(path, &doc)?;
        }
        Ok(removed)
    }

    /// 合并从 Provider 探测到的模型 ID（不编造价格或未验证能力）。
    pub fn merge_discovered(&self, provider_id: &str, api_family: &str, discovered_ids: &[String]) {
        let doc = {
            let mut guard = self
                .catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for raw_id in discovered_ids {
                let id = raw_id.trim();
                if id.is_empty() {
                    continue;
                }
                let entry = ProviderModelEntry {
                    provider_id: provider_id.to_string(),
                    provider_model_id: id.to_string(),
                    api_family: Some(api_family.to_string()),
                    context_window: None,
                    price_in_per_1m: None,
                    price_out_per_1m: None,
                    price_cache_read_per_1m: None,
                    price_source: None,
                    price_updated_at: None,
                    price_verified: None,
                    capabilities: None,
                    default_route: None,
                    enabled: true,
                };
                if let Some(existing) = guard.get_mut(id) {
                    if !existing.providers.iter().any(|p| p == provider_id) {
                        existing.providers.push(provider_id.to_string());
                    }
                    let entries = existing.provider_entries.get_or_insert_with(Vec::new);
                    if !entries.iter().any(|e| e.provider_id == provider_id) {
                        entries.push(entry);
                    }
                } else {
                    guard.insert(
                        id.to_string(),
                        Model {
                            id: id.to_string(),
                            label: id.to_string(),
                            alias: None,
                            context: "Unknown".to_string(),
                            providers: vec![provider_id.to_string()],
                            enabled: true,
                            api_family: Some(api_family.to_string()),
                            default_route: None,
                            provider_entries: Some(vec![entry]),
                        },
                    );
                }
            }
            CatalogFileDoc {
                version: 1,
                models: guard.values().cloned().collect(),
            }
        };
        if let Some(path) = self.catalog_path.as_deref() {
            let _ = persist_catalog(path, &doc);
        }
    }

    /// 查找指定 `(provider_id, model_id)` 的已配置每百万 token 价格（未知 → None）。
    #[must_use]
    pub fn lookup_price(
        &self,
        provider_id: &str,
        model_id: &str,
    ) -> Option<(f64, f64, Option<f64>)> {
        let guard = self
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let model = guard.get(model_id)?;
        let entry = model
            .provider_entries
            .as_ref()?
            .iter()
            .find(|e| e.provider_id == provider_id)?;
        Some((
            entry.price_in_per_1m?,
            entry.price_out_per_1m?,
            entry.price_cache_read_per_1m,
        ))
    }

    /// 返回 `/api/models` 选择配置文档快照。
    #[must_use]
    pub fn selection_snapshot(&self) -> Value {
        self.selection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot()
    }

    /// 校验并更新 `/api/models` 文档，写回 `<home>/config/models.json` 并热同步到 `LlmGateway`。
    ///
    /// # Errors
    /// 校验失败或落盘失败。
    pub fn put_selection(&self, raw: &Value, llm: &LlmGateway) -> Result<Value, String> {
        let doc = ModelsDocument::validate_for_write(raw).map_err(|e| e.to_string())?;
        if let Some(path) = self.models_path.as_deref() {
            let bytes = serde_json::to_vec_pretty(&doc)
                .map_err(|err| format!("serialize models.json failed: {err}"))?;
            write_private_atomic(path, &bytes)
                .map_err(|err| format!("persist models.json failed: {err}"))?;
        }
        let next = ModelSelectionStrategy::from_document(doc);
        let snapshot = next.snapshot();
        {
            let mut guard = self
                .selection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = next.clone();
        }
        llm.update_selection(next);
        Ok(snapshot)
    }
}

fn sync_providers_from_entries(model: &mut Model) {
    if let Some(ref entries) = model.provider_entries {
        for e in entries {
            if !e.provider_id.trim().is_empty() && !model.providers.contains(&e.provider_id) {
                model.providers.push(e.provider_id.clone());
            }
        }
    }
    if model.context.trim().is_empty() {
        model.context = model
            .provider_entries
            .as_ref()
            .and_then(|v| v.iter().find_map(|e| e.context_window))
            .map_or_else(|| "Unknown".to_string(), |w| w.to_string());
    }
}

fn persist_catalog(path: &Path, doc: &CatalogFileDoc) -> Result<(), String> {
    let raw = serde_json::to_vec_pretty(doc)
        .map_err(|err| format!("serialize models-catalog failed: {err}"))?;
    write_private_atomic(path, &raw).map_err(|err| format!("persist models-catalog failed: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_same_model_across_multiple_providers_and_preserves_unknown_fields() {
        let store = ModelCatalogStore::in_memory(ModelSelectionStrategy::builtin());
        store.merge_discovered("openai", "openai_responses", &["gpt-4o".into()]);
        store.merge_discovered("openrouter", "openai_compat", &["gpt-4o".into()]);

        let list = store.list_catalog();
        assert_eq!(list.len(), 1);
        let m = &list[0];
        assert_eq!(m.providers, vec!["openai", "openrouter"]);
        assert_eq!(m.context, "Unknown");
        let entries = m.provider_entries.as_ref().unwrap();
        assert_eq!(entries.len(), 2);
        // 发现阶段绝不伪造价格或未验证能力
        assert!(entries[0].price_in_per_1m.is_none());
        assert!(entries[0].capabilities.is_none());
        assert!(store.lookup_price("openai", "gpt-4o").is_none());

        // 仅给 openai 维度的 gpt-4o 补全价格，不影响 openrouter 维度
        store
            .upsert_model(Model {
                id: "gpt-4o".into(),
                label: "GPT-4o".into(),
                alias: None,
                context: "128k".into(),
                providers: vec!["openai".into()],
                enabled: true,
                api_family: None,
                default_route: Some(true),
                provider_entries: Some(vec![ProviderModelEntry {
                    provider_id: "openai".into(),
                    provider_model_id: "gpt-4o".into(),
                    api_family: Some("openai_responses".into()),
                    context_window: Some(128_000),
                    price_in_per_1m: Some(2.5),
                    price_out_per_1m: Some(10.0),
                    price_cache_read_per_1m: None,
                    price_source: Some("official_pricing".into()),
                    price_updated_at: Some(1000.0),
                    price_verified: Some(true),
                    capabilities: None,
                    default_route: Some(true),
                    enabled: true,
                }]),
            })
            .unwrap();

        assert_eq!(
            store.lookup_price("openai", "gpt-4o"),
            Some((2.5, 10.0, None))
        );
        assert!(store.lookup_price("openrouter", "gpt-4o").is_none());
    }
}
