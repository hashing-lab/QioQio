use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use qioqio_core::{CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use super::CleanCriticPlugin;
use super::citations::CitationVerifier;
use super::types::{CitationRef, CleanCriticConfig, CriticPanelMember, ReviewArtifact};

pub(super) struct CriticReviewTool {
    pub(super) config: CleanCriticConfig,
    pub(super) panel: Vec<CriticPanelMember>,
}

#[async_trait]
impl Tool for CriticReviewTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "task_prompt": {"type": "string"},
                "submission_text": {"type": "string"},
                "evidence_excerpts": {"type": "array", "items": {"type": "string"}},
                "author_id": {"type": "string"},
                "author_model": {"type": "string"},
                "verify_citations": {"type": "boolean"}
            }),
        );
        s.insert(
            "required".to_owned(),
            json!(["task_prompt", "submission_text"]),
        );
        ToolSpec::new(
            "critic_review",
            "Invokes clean-context anonymized rubric review panel and optional citation verification.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["review".to_owned(), "critic".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let task_prompt = args
            .get("task_prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("critic_review", "missing 'task_prompt'"))?
            .to_owned();
        let submission_text = args
            .get("submission_text")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("critic_review", "missing 'submission_text'"))?
            .to_owned();
        let evidence_excerpts = args
            .get("evidence_excerpts")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let author_id = args
            .get("author_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let author_model = args
            .get("author_model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let verify_citations = args
            .get("verify_citations")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let mut cfg = self.config.clone();
        if !verify_citations {
            cfg.require_valid_citations = false;
        }
        let plugin = CleanCriticPlugin::new(cfg, self.panel.clone());
        let artifact = ReviewArtifact {
            candidate_key: "submission".to_owned(),
            task_prompt,
            submission_text,
            evidence_excerpts,
            author_id,
            author_model,
        };
        let mut report = plugin.review_single(&artifact, &ctx.work_dir).await?;
        if !verify_citations {
            report.citation_report = None;
        }
        let out_text = serde_json::to_string_pretty(&report)?;
        if report.majority_passed {
            Ok(ToolOutput::ok(out_text))
        } else {
            Ok(ToolOutput::err(out_text))
        }
    }
}

pub(super) struct VerifyCitationsTool {
    pub(super) strict_line_symbol_match: bool,
}

#[async_trait]
impl Tool for VerifyCitationsTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "text": {"type": "string"},
                "citations": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "line": {"type": "integer"},
                            "end_line": {"type": "integer"},
                            "symbol": {"type": "string"}
                        },
                        "required": ["path"]
                    }
                }
            }),
        );
        ToolSpec::new(
            "verify_citations",
            "Verifies file/line/symbol citations against files inside the workspace root.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["review".to_owned(), "citations".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let mut citations = Vec::new();
        if let Some(text) = args.get("text").and_then(Value::as_str) {
            citations.extend(CitationVerifier::extract_citations(text));
        }
        if let Some(arr) = args.get("citations").and_then(Value::as_array) {
            for item in arr {
                let path = item
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| CoreError::tool("verify_citations", "citation missing 'path'"))?;
                let line = item
                    .get("line")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok());
                let end_line = item
                    .get("end_line")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok());
                let symbol = item
                    .get("symbol")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                citations.push(CitationRef {
                    raw: path.to_owned(),
                    path: PathBuf::from(path),
                    line,
                    end_line,
                    symbol,
                });
            }
        }

        let report = CitationVerifier::verify_in_workspace(
            &ctx.work_dir,
            &citations,
            self.strict_line_symbol_match,
        );
        let text = serde_json::to_string_pretty(&report)?;
        if report.all_valid {
            Ok(ToolOutput::ok(text))
        } else {
            Ok(ToolOutput::err(text))
        }
    }
}
