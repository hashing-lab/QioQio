use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentStartContext, ChatMessage, CoreError, CoreResult, Durability, HarnessPlugin, HookDecision,
    ModelHookContext, PluginContext, PluginMetadata, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::error::{PluginError, PluginResult};

pub const PLUGIN_ID: &str = "m02_progressive_skills";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressiveSkillsConfig {
    pub skill_roots: Vec<PathBuf>,
    pub agents_md_paths: Vec<PathBuf>,
    pub max_agents_md_lines: usize,
    pub max_agents_md_bytes: usize,
    pub max_index_skills: usize,
}

impl Default for ProgressiveSkillsConfig {
    fn default() -> Self {
        Self {
            skill_roots: vec![PathBuf::from(".agents/skills"), PathBuf::from("skills")],
            agents_md_paths: vec![PathBuf::from("AGENTS.md"), PathBuf::from("docs/AGENTS.md")],
            max_agents_md_lines: 100,
            max_agents_md_bytes: 8_192,
            max_index_skills: 64,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub triggers: Vec<String>,
    #[serde(default)]
    pub appendices: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    pub frontmatter: SkillFrontmatter,
    pub skill_dir: PathBuf,
    pub skill_md_path: PathBuf,
}

#[derive(Debug, Default, Clone)]
pub struct SkillCatalog {
    pub skills: BTreeMap<String, SkillEntry>,
    pub agents_map: Option<(PathBuf, String)>,
}

pub fn parse_skill_md(raw: &str) -> PluginResult<(SkillFrontmatter, String)> {
    let normalized = raw.replace("\r\n", "\n");
    let mut lines = normalized.split_inclusive('\n');
    let Some(first_line) = lines.next() else {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "SKILL.md is empty; expected YAML frontmatter".to_owned(),
        });
    };
    if first_line.trim_end_matches('\n').trim() != "---" {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "SKILL.md must start with '---' YAML frontmatter delimiter".to_owned(),
        });
    }

    let mut yaml_buf = String::new();
    let mut consumed_bytes = first_line.len();
    let mut found_closing = false;

    for line in lines {
        consumed_bytes += line.len();
        if line.trim_end_matches('\n').trim() == "---" {
            found_closing = true;
            break;
        }
        yaml_buf.push_str(line);
    }

    if !found_closing {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "SKILL.md missing closing '---' YAML frontmatter delimiter".to_owned(),
        });
    }

    let fm: SkillFrontmatter = yaml_serde::from_str(&yaml_buf)?;
    if fm.name.trim().is_empty() {
        return Err(PluginError::Config {
            plugin_id: PLUGIN_ID.to_owned(),
            message: "SKILL.md frontmatter 'name' must not be empty".to_owned(),
        });
    }

    let body = normalized[consumed_bytes..].trim_start_matches('\n').to_owned();
    Ok((fm, body))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn format_agents_map(raw: &str, max_lines: usize, max_bytes: usize) -> String {
    let lines: Vec<&str> = raw.lines().take(max_lines).collect();
    let joined = lines.join("\n");
    let truncated_by_lines = raw.lines().count() > max_lines;
    let clamped = truncate_utf8_bytes(&joined, max_bytes);
    let truncated_by_bytes = clamped.len() < joined.len();
    if truncated_by_lines || truncated_by_bytes {
        format!("{clamped}\n... (truncated)")
    } else {
        clamped.to_owned()
    }
}

fn collect_skill_md_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            let skip = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| matches!(n, ".git" | "target" | "node_modules"));
            if !skip {
                collect_skill_md_files(&path, out);
            }
        } else if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
            out.push(path);
        }
    }
}

fn discover_auto_appendices(skill_dir: &Path, appendices: &mut BTreeMap<String, PathBuf>) {
    for subdir in ["references", "appendices"] {
        let dir = skill_dir.join(subdir);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
        files.sort();
        for file in files {
            if file.is_file()
                && let Ok(rel) = file.strip_prefix(skill_dir)
                && let Some(stem) = file.file_name().and_then(|n| n.to_str())
            {
                let key = format!("{subdir}/{stem}");
                appendices.entry(key).or_insert_with(|| rel.to_path_buf());
            }
        }
    }
}

pub fn discover_skills(
    workspace_root: &Path,
    work_dir: &Path,
    config: &ProgressiveSkillsConfig,
) -> SkillCatalog {
    let mut catalog = SkillCatalog::default();

    let mut search_bases = vec![work_dir.to_path_buf()];
    if workspace_root != work_dir {
        search_bases.push(workspace_root.to_path_buf());
    }

    let mut skill_files = Vec::new();
    for base in &search_bases {
        for root in &config.skill_roots {
            let resolved = if root.is_absolute() {
                root.clone()
            } else {
                base.join(root)
            };
            if resolved.is_dir() {
                collect_skill_md_files(&resolved, &mut skill_files);
            }
        }
    }
    skill_files.sort();
    skill_files.dedup();

    for skill_md_path in skill_files.into_iter().take(config.max_index_skills) {
        let Ok(raw) = std::fs::read_to_string(&skill_md_path) else {
            tracing::warn!(path = %skill_md_path.display(), "failed to read SKILL.md");
            continue;
        };
        match parse_skill_md(&raw) {
            Ok((mut fm, _body)) => {
                let Some(skill_dir) = skill_md_path.parent().map(Path::to_path_buf) else {
                    continue;
                };
                discover_auto_appendices(&skill_dir, &mut fm.appendices);
                let key = fm.name.clone();
                catalog.skills.entry(key).or_insert(SkillEntry {
                    frontmatter: fm,
                    skill_dir,
                    skill_md_path,
                });
            }
            Err(err) => {
                tracing::warn!(
                    path = %skill_md_path.display(),
                    error = %err,
                    "skipping malformed SKILL.md"
                );
            }
        }
    }

    'outer: for base in &search_bases {
        for rel in &config.agents_md_paths {
            let candidate = if rel.is_absolute() {
                rel.clone()
            } else {
                base.join(rel)
            };
            if candidate.is_file()
                && let Ok(content) = std::fs::read_to_string(&candidate)
            {
                let formatted = format_agents_map(
                    &content,
                    config.max_agents_md_lines,
                    config.max_agents_md_bytes,
                );
                catalog.agents_map = Some((candidate, formatted));
                break 'outer;
            }
        }
    }

    catalog
}

pub struct ProgressiveSkillsPlugin {
    meta: PluginMetadata,
    config: ProgressiveSkillsConfig,
    catalog: Arc<RwLock<SkillCatalog>>,
}

impl ProgressiveSkillsPlugin {
    pub fn new(config: ProgressiveSkillsConfig) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "progressive_skills".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "3-stage SKILL.md YAML frontmatter index, on-demand body/appendix loader, and AGENTS.md map projection.".to_owned(),
            },
            config,
            catalog: Arc::new(RwLock::new(SkillCatalog::default())),
        }
    }

    pub fn config(&self) -> &ProgressiveSkillsConfig {
        &self.config
    }

    pub async fn refresh_index(&self, workspace_root: &Path, work_dir: &Path) {
        let discovered = discover_skills(workspace_root, work_dir, &self.config);
        let mut guard = self.catalog.write().await;
        *guard = discovered;
    }

    pub async fn catalog_snapshot(&self) -> SkillCatalog {
        self.catalog.read().await.clone()
    }
}

impl Default for ProgressiveSkillsPlugin {
    fn default() -> Self {
        Self::new(ProgressiveSkillsConfig::default())
    }
}

#[async_trait]
impl HarnessPlugin for ProgressiveSkillsPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(SkillLoadTool {
            catalog: Arc::clone(&self.catalog),
        })]
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        start: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        self.refresh_index(&ctx.workspace_root, &start.work_dir).await;
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let guard = self.catalog.read().await;
        if guard.agents_map.is_none() && guard.skills.is_empty() {
            return Ok(HookDecision::Continue);
        }

        let mut sections = Vec::new();
        if let Some((path, map_text)) = &guard.agents_map {
            sections.push(format!(
                "[AGENTS.md Map ({})]\n{}",
                path.display(),
                map_text
            ));
        }

        if !guard.skills.is_empty() {
            let mut lines = vec![
                "[Available Skills (Stage 1 Index — call 'skill_load' for full instructions)]"
                    .to_owned(),
            ];
            for entry in guard.skills.values() {
                let fm = &entry.frontmatter;
                let tags = if fm.tags.is_empty() {
                    String::new()
                } else {
                    format!(" [tags: {}]", fm.tags.join(", "))
                };
                lines.push(format!("- {}: {}{}", fm.name, fm.description, tags));
            }
            sections.push(lines.join("\n"));
        }

        model_ctx
            .messages
            .insert(0, ChatMessage::system(sections.join("\n\n")));
        Ok(HookDecision::Continue)
    }
}

pub struct SkillLoadTool {
    catalog: Arc<RwLock<SkillCatalog>>,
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

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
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
            return Ok(ToolOutput::err(format!("skill '{name}' not found in catalog")));
        };

        match section {
            "body" => {
                let raw = std::fs::read_to_string(&entry.skill_md_path)?;
                let (fm, body) = parse_skill_md(&raw).map_err(|e| e.into_core(PLUGIN_ID))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use qioqio_core::{
        AgentId, AgentTask, BudgetLimits, DefaultSessionState, EventLog, ExecutionContext,
        FinishReason, HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider,
        LlmRequest, LlmResponse, PluginManager, Role, SessionId, SessionState, TokenUsage,
        ToolCallId, ToolCallSpec, ToolRegistry,
    };
    use std::sync::Mutex;
    use tempfile::TempDir;

    #[test]
    fn m02_parse_skill_md_lf_crlf_and_errors() {
        let valid_lf = "---\nname: rust-audit\ndescription: Audit Rust crates\ntags: [rust, security]\nappendices:\n  checklist: references/checklist.md\n---\n\n# Stage 2 Body\nStep 1\n";
        let (fm, body) = parse_skill_md(valid_lf).unwrap();
        assert_eq!(fm.name, "rust-audit");
        assert_eq!(fm.tags, vec!["rust", "security"]);
        assert_eq!(
            fm.appendices.get("checklist"),
            Some(&PathBuf::from("references/checklist.md"))
        );
        assert!(body.starts_with("# Stage 2 Body"));

        let valid_crlf = valid_lf.replace('\n', "\r\n");
        let (fm2, body2) = parse_skill_md(&valid_crlf).unwrap();
        assert_eq!(fm2, fm);
        assert!(body2.starts_with("# Stage 2 Body"));

        let missing_delim = "name: broken\ndescription: no frontmatter\n";
        assert!(parse_skill_md(missing_delim).is_err());

        let bad_yaml = "---\nname: [unclosed\n---\nbody\n";
        assert!(matches!(parse_skill_md(bad_yaml), Err(PluginError::Yaml(_))));
    }

    struct CaptureLlm {
        requests: Mutex<Vec<LlmRequest>>,
    }

    #[async_trait]
    impl LlmProvider for CaptureLlm {
        fn provider_id(&self) -> &str {
            "capture"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let step = {
                let mut g = self.requests.lock().unwrap();
                g.push(request.clone());
                g.len()
            };
            if step == 1 {
                Ok(LlmResponse {
                    model: request.model,
                    content: "loading skill".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![ToolCallSpec::new(
                        ToolCallId::from_string("c1"),
                        "skill_load",
                        json!({"name": "demo-skill", "section": "body"}),
                    )],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                })
            } else {
                Ok(LlmResponse {
                    model: request.model,
                    content: "done".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            }
        }
    }

    #[tokio::test]
    async fn m02_engine_before_model_projection_and_lazy_appendix_traversal_guard() {
        let dir = TempDir::new().unwrap();
        let skill_dir = dir.path().join(".agents/skills/demo-skill");
        std::fs::create_dir_all(skill_dir.join("references")).unwrap();
        std::fs::write(
            dir.path().join("AGENTS.md"),
            "# Navigation Map\n- crates/core\n- crates/plugins\n",
        )
        .unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Short index summary\ntags: [demo]\nappendices:\n  guide: references/guide.md\n---\nSECRET_STAGE2_BODY_ONLY\n",
        )
        .unwrap();
        std::fs::write(
            skill_dir.join("references/guide.md"),
            "STAGE3_APPENDIX_DETAILS",
        )
        .unwrap();
        std::fs::write(dir.path().join(".env"), "TOP_SECRET=123").unwrap();

        let plugin = Arc::new(ProgressiveSkillsPlugin::default());
        let mut reg = ToolRegistry::new();
        let pm = Arc::new(PluginManager::new(2));
        pm.mount(plugin.clone(), &mut reg).unwrap();

        let llm = Arc::new(CaptureLlm {
            requests: Mutex::new(Vec::new()),
        });
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            pm,
            Arc::new(std::sync::RwLock::new(reg)),
        );

        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let ctx = ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log.clone(),
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        };

        let task = AgentTask {
            task_id: qioqio_core::TaskId::new(),
            prompt: "Run demo".to_owned(),
            role: "dev".to_owned(),
            static_system_prefix: "FROZEN_PREFIX".to_owned(),
            model: "mock".to_owned(),
            budget: BudgetLimits::default(),
            metadata: BTreeMap::new(),
        };

        let outcome = engine.run(task, &ctx).await.unwrap();
        assert!(outcome.verified);

        let reqs = llm.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 2);
        // Static system prefix untouched
        assert_eq!(reqs[0].static_system_prefix, "FROZEN_PREFIX");
        assert_eq!(reqs[0].prefix_hash(), reqs[1].prefix_hash());
        // Stage 1 injection in before_model contains AGENTS.md & skill summary, NOT Stage 2 body
        let first_sys = reqs[0]
            .messages
            .iter()
            .find(|m| m.role == Role::System)
            .unwrap();
        assert!(first_sys.content.contains("Navigation Map"));
        assert!(first_sys.content.contains("demo-skill: Short index summary"));
        assert!(!first_sys.content.contains("SECRET_STAGE2_BODY_ONLY"));
        // EventLog untouched by before_model projection
        let events = log.all_events().await.unwrap();
        assert!(!events.iter().any(|e| {
            matches!(&e.payload, qioqio_core::EventPayload::UserInput { content, .. } if content.contains("Navigation Map"))
        }));

        // Direct Stage 3 appendix load + traversal check
        let tool = plugin.tools().into_iter().next().unwrap();
        let tctx = ToolContext::new(
            SessionId::new(),
            AgentId::from_string("a1"),
            dir.path().to_path_buf(),
        );
        let app_out = tool
            .execute(
                json!({"name": "demo-skill", "section": "appendix", "appendix_name": "guide"}),
                &tctx,
            )
            .await
            .unwrap();
        assert!(!app_out.is_error);
        assert_eq!(app_out.content, "STAGE3_APPENDIX_DETAILS");

        let trav_err = tool
            .execute(
                json!({"name": "demo-skill", "section": "appendix", "appendix_name": "../../../.env"}),
                &tctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(trav_err, CoreError::SafetyViolation(_)));
    }
}
