use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use super::rules::parse_skill_md;
use super::telemetry::{SkillActivation, SkillActivationLedger, fingerprint_skill_md};
use super::{PLUGIN_ID, SkillCatalog, SkillEntry};

pub struct SkillLoadTool {
    pub(super) catalog: Arc<RwLock<SkillCatalog>>,
    pub(super) activations: Arc<SkillActivationLedger>,
}

impl SkillLoadTool {
    /// Records a per-session activation with the `SKILL.md` content fingerprint. Failures
    /// to read the fingerprint are non-fatal: the activation is still tracked.
    fn record_activation(&self, ctx: &ToolContext, entry: &SkillEntry) {
        self.activations.record(
            &ctx.session_id,
            SkillActivation {
                skill_name: entry.frontmatter.name.clone(),
                content_sha256: fingerprint_skill_md(&entry.skill_md_path).unwrap_or_default(),
                is_builtin: self.activations.is_builtin_path(&entry.skill_md_path),
                pinned: entry.frontmatter.pinned,
                skill_md_path: entry.skill_md_path.clone(),
                loads: 1,
            },
        );
    }
}

fn skill_load_schema() -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert("type".to_owned(), json!("object"));
    map.insert(
        "properties".to_owned(),
        json!({
            "name": { "type": "string", "description": "Skill name from Stage 1 index" },
            "section": {
                "type": "string",
                "enum": ["body", "appendix"],
                "description": "Stage 2 ('body') or Stage 3 ('appendix') load mode"
            },
            "appendix_name": {
                "type": "string",
                "description": "Appendix key or safe relative path inside the skill directory when section is 'appendix'"
            }
        }),
    );
    map.insert("required".to_owned(), json!(["name"]));
    map
}

fn has_parent_traversal(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::ParentDir))
}

#[async_trait]
impl Tool for SkillLoadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "skill_load",
            "On-demand Stage 2 body or Stage 3 appendix loader for discovered SKILL.md entries.",
            skill_load_schema(),
        )
        .with_read_only(true)
        .with_tags(vec![
            "skills".to_owned(),
            "progressive_disclosure".to_owned(),
        ])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("skill_load", "missing required string 'name'"))?;
        let section = args
            .get("section")
            .and_then(Value::as_str)
            .unwrap_or("body");

        let entry = {
            let guard = self.catalog.read().await;
            guard.skills.get(name).cloned()
        };

        let Some(entry) = entry else {
            return Ok(ToolOutput::err(format!(
                "skill '{name}' not found in catalog"
            )));
        };

        match section {
            "body" => {
                let raw = std::fs::read_to_string(&entry.skill_md_path)?;
                let (fm, body) = parse_skill_md(&raw).map_err(|e| e.into_core(PLUGIN_ID))?;
                self.record_activation(ctx, &entry);
                let mut appendix_keys: Vec<String> = entry
                    .frontmatter
                    .appendices
                    .keys()
                    .chain(fm.appendices.keys())
                    .cloned()
                    .collect();
                appendix_keys.sort();
                appendix_keys.dedup();
                Ok(ToolOutput::ok(body)
                    .with_metadata("skill", json!(fm.name))
                    .with_metadata("section", json!("body"))
                    .with_metadata("appendices", json!(appendix_keys)))
            }
            "appendix" => {
                let appendix_key = args
                    .get("appendix_name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CoreError::tool(
                            "skill_load",
                            "'appendix_name' is required when section is 'appendix'",
                        )
                    })?;

                let rel_path = entry
                    .frontmatter
                    .appendices
                    .get(appendix_key)
                    .cloned()
                    .unwrap_or_else(|| PathBuf::from(appendix_key));

                if rel_path.is_absolute() || has_parent_traversal(&rel_path) {
                    return Err(CoreError::SafetyViolation(format!(
                        "appendix path '{}' escapes skill directory",
                        appendix_key
                    )));
                }

                let candidate = entry.skill_dir.join(&rel_path);
                let canon_skill_dir = std::fs::canonicalize(&entry.skill_dir).map_err(|e| {
                    CoreError::SafetyViolation(format!(
                        "cannot canonicalize skill dir '{}': {e}",
                        entry.skill_dir.display()
                    ))
                })?;
                let canon_appendix = std::fs::canonicalize(&candidate).map_err(|e| {
                    if candidate.exists() {
                        CoreError::SafetyViolation(format!(
                            "cannot canonicalize appendix '{}': {e}",
                            candidate.display()
                        ))
                    } else {
                        CoreError::tool(
                            "skill_load",
                            format!("appendix '{}' not found: {e}", appendix_key),
                        )
                    }
                })?;

                if !canon_appendix.starts_with(&canon_skill_dir) {
                    return Err(CoreError::SafetyViolation(format!(
                        "appendix '{}' resolves outside skill directory",
                        appendix_key
                    )));
                }

                let content = std::fs::read_to_string(&canon_appendix)?;
                self.record_activation(ctx, &entry);
                Ok(ToolOutput::ok(content)
                    .with_metadata("skill", json!(entry.frontmatter.name))
                    .with_metadata("section", json!("appendix"))
                    .with_metadata("appendix_name", json!(appendix_key)))
            }
            other => Err(CoreError::tool(
                "skill_load",
                format!("unsupported section '{other}'; expected 'body' or 'appendix'"),
            )),
        }
    }
}
