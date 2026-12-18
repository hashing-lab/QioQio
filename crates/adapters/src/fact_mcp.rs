//! Local stdio MCP server exposing the OpenFact `FactStore` over `rmcp` (NDJSON-RPC 2.0).
//!
//! Decouples OpenFact from any single harness so external agents (Claude Code, Codex, custom
//! research scripts, or Hackman) can query and submit host-gated facts against the same local DB.

use std::collections::BTreeMap;

use qioqio_facts::{
    AnalysisAspect, ClosureProofKind, EvidenceKind, EvidenceRelation, FactKind, FactQuery,
    FactStore, FeedbackOutcome, NewEvidenceInput, NewFactInput, NodeKind, OriginRef, OutcomeClass,
    RelationKind, ReviseAction, ReviseFactRequest, ScopeSpec, Testability, Visibility,
};
use rmcp::{
    ErrorData, ServerHandler, ServiceExt as _,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

use crate::error::{AdapterError, AdapterResult};

#[derive(Clone, Debug)]
pub struct FactMcpConfig {
    pub read_vaults: Vec<String>,
    pub write_vault: String,
    pub read_only: bool,
    pub caller_label: String,
}

impl Default for FactMcpConfig {
    fn default() -> Self {
        Self {
            read_vaults: vec!["global".to_owned()],
            write_vault: "global".to_owned(),
            read_only: false,
            caller_label: "mcp_client".to_owned(),
        }
    }
}

#[derive(Clone)]
pub struct FactMcpServer {
    store: FactStore,
    config: FactMcpConfig,
}

impl FactMcpServer {
    pub fn new(store: FactStore, config: FactMcpConfig) -> Self {
        Self { store, config }
    }

    pub async fn serve_stdio(self, cancel: CancellationToken) -> AdapterResult<()> {
        let handler = FactMcpHandler::from_server(self);
        let running = handler
            .serve_with_ct(rmcp::transport::stdio_pipes(), cancel)
            .await
            .map_err(|err| AdapterError::Mcp(format!("failed to start fact MCP stdio server: {err}")))?;
        running
            .waiting()
            .await
            .map_err(|err| AdapterError::Mcp(format!("fact MCP stdio server failed: {err}")))?;
        Ok(())
    }

    pub async fn serve_stream<S>(self, stream: S, cancel: CancellationToken) -> AdapterResult<()>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let handler = FactMcpHandler::from_server(self);
        let running = handler
            .serve_with_ct(stream, cancel)
            .await
            .map_err(|err| AdapterError::Mcp(format!("failed to start fact MCP stream server: {err}")))?;
        running
            .waiting()
            .await
            .map_err(|err| AdapterError::Mcp(format!("fact MCP stream server failed: {err}")))?;
        Ok(())
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpFactSearchArgs {
    query: Option<String>,
    subject: Option<String>,
    component: Option<String>,
    version: Option<String>,
    kind: Option<String>,
    include_staged: Option<bool>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpFactGetArgs {
    fact_id: String,
    include_history: Option<bool>,
    include_evidence: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpFactGraphArgs {
    anchor: String,
    depth: Option<usize>,
    relation_kinds: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpFactRecordArgs {
    kind: String,
    title: String,
    claim: String,
    surface: Option<String>,
    aspect: Option<String>,
    sub_anchors: Option<Vec<String>>,
    subject: Option<String>,
    component: Option<String>,
    version_range: Option<String>,
    environment: Option<String>,
    tested_scope: Option<String>,
    untested_gap: Option<String>,
    closure_proof: Option<String>,
    evidence_locator: Option<String>,
    evidence_summary: Option<String>,
    wait_condition: Option<String>,
    excerpt: Option<String>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpFactReviseArgs {
    fact_id: String,
    action: String,
    reason: String,
    new_claim: Option<String>,
    evidence_locator: Option<String>,
    evidence_summary: Option<String>,
    target_id: Option<String>,
    relation_kind: Option<String>,
    group_key: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpFactFeedbackArgs {
    fact_id: String,
    outcome: String,
    note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct McpFactStatsArgs {
    vault: Option<String>,
}

#[derive(Clone)]
struct FactMcpHandler {
    store: FactStore,
    config: FactMcpConfig,
    tool_router: ToolRouter<Self>,
}

impl FactMcpHandler {
    fn from_server(server: FactMcpServer) -> Self {
        Self {
            store: server.store,
            config: server.config,
            tool_router: Self::tool_router(),
        }
    }

    fn origin(&self) -> OriginRef {
        OriginRef::agent(
            self.config.caller_label.clone(),
            "mcp",
            "",
            self.config.caller_label.clone(),
        )
    }

    fn ensure_writable(&self) -> Result<(), ErrorData> {
        if self.config.read_only {
            return Err(ErrorData::invalid_params(
                "fact-mcp server is running in --read-only mode",
                None,
            ));
        }
        Ok(())
    }
}

#[tool_router]
impl FactMcpHandler {
    #[tool(name = "fact_search", description = "Search local OpenFact store with 4-state status, ScoreBreakdown, and scope-drift warnings")]
    async fn fact_search(
        &self,
        Parameters(args): Parameters<McpFactSearchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let query = FactQuery {
            query: args.query.unwrap_or_default(),
            vaults: self.config.read_vaults.clone(),
            subject: args.subject,
            component: args.component,
            target_version: args.version,
            kind: args.kind.map(|k| FactKind::parse_open(&k)),
            include_staged: args.include_staged.unwrap_or(false),
            limit: args.limit.unwrap_or(15),
            ..Default::default()
        };
        let resp = self
            .store
            .search(&query)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::structured(
            serde_json::to_value(resp).unwrap_or_else(|_| json!({})),
        ))
    }

    #[tool(name = "fact_get", description = "Get full details, evidence refs, edges, and audit history for a fact")]
    async fn fact_get(
        &self,
        Parameters(args): Parameters<McpFactGetArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let detail = self
            .store
            .get_detail(
                &args.fact_id,
                args.include_history.unwrap_or(true),
                args.include_evidence.unwrap_or(true),
            )
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        if !self.config.read_vaults.is_empty()
            && !self.config.read_vaults.contains(&detail.fact.vault)
            && detail.fact.vault != self.config.write_vault
        {
            return Err(ErrorData::invalid_params(
                "fact is outside authorized read_vaults",
                None,
            ));
        }
        Ok(CallToolResult::structured(
            serde_json::to_value(detail).unwrap_or_else(|_| json!({})),
        ))
    }

    #[tool(name = "fact_graph", description = "Traverse prerequisite/reachability/contradiction edges from a fact ID or surface prefix")]
    async fn fact_graph(
        &self,
        Parameters(args): Parameters<McpFactGraphArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let rels: Vec<RelationKind> = args
            .relation_kinds
            .unwrap_or_default()
            .into_iter()
            .map(|r| RelationKind::parse_open(&r))
            .collect();
        let mut vaults = self.config.read_vaults.clone();
        if !vaults.contains(&self.config.write_vault) {
            vaults.push(self.config.write_vault.clone());
        }
        let g = self
            .store
            .traverse_graph(&args.anchor, &vaults, args.depth.unwrap_or(2), &rels)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::structured(
            serde_json::to_value(g).unwrap_or_else(|_| json!({})),
        ))
    }

    #[tool(name = "fact_record", description = "Record a host-gated fact into the configured write_vault")]
    async fn fact_record(
        &self,
        Parameters(args): Parameters<McpFactRecordArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.ensure_writable()?;
        let mut evidence = Vec::new();
        if let Some(loc) = args.evidence_locator.filter(|s| !s.trim().is_empty()) {
            evidence.push(NewEvidenceInput {
                relation: EvidenceRelation::Supports,
                evidence_kind: EvidenceKind::RuntimeTrace,
                locator: loc,
                content_sha256: None,
                summary: args
                    .evidence_summary
                    .unwrap_or_else(|| "MCP submitted evidence".to_owned()),
                upstream_lineage_key: None,
                ext: BTreeMap::new(),
            });
        }
        let input = NewFactInput {
            vault: self.config.write_vault.clone(),
            visibility: Visibility::Private,
            kind: FactKind::parse_open(&args.kind),
            title: args.title,
            claim: args.claim,
            excerpt: args.excerpt,
            surface: args.surface.unwrap_or_default(),
            dimension: args
                .aspect
                .map(|a| AnalysisAspect::parse_str(&a))
                .unwrap_or_default(),
            sub_anchors: args.sub_anchors.unwrap_or_default(),
            scope: ScopeSpec {
                subject: args.subject.unwrap_or_default(),
                component: args.component.unwrap_or_default(),
                version_range: args.version_range.unwrap_or_default(),
                environment: args.environment.unwrap_or_default(),
                preconditions: Vec::new(),
                attributes: BTreeMap::new(),
            },
            testability: Testability::TestableNow,
            requested_status: None,
            lifecycle: None,
            closure_proof: args.closure_proof.map(|s| ClosureProofKind::parse_str(&s)),
            tested_scope: args.tested_scope,
            untested_gap: args.untested_gap,
            outcome_class: OutcomeClass::TargetBehavior,
            wait_condition: args.wait_condition,
            skill_refs: Vec::new(),
            tags: args.tags.unwrap_or_default(),
            origin: self.origin(),
            evidence,
            host_verified_evidence: false,
            source_bundle_id: None,
            ext: BTreeMap::new(),
        };
        let (fact, notes) = self
            .store
            .record_fact(input)
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        Ok(CallToolResult::structured(json!({
            "fact_id": fact.id,
            "vault": fact.vault,
            "verification_status": fact.verification_status,
            "notes": notes,
        })))
    }

    #[tool(name = "fact_revise", description = "Revise, add evidence, challenge, retract, supersede, or link an edge on a fact")]
    async fn fact_revise(
        &self,
        Parameters(args): Parameters<McpFactReviseArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.ensure_writable()?;
        let action = match args.action.trim().to_ascii_lowercase().as_str() {
            "update_claim" => ReviseAction::UpdateClaim {
                new_claim: args.new_claim.ok_or_else(|| {
                    ErrorData::invalid_params("update_claim requires new_claim", None)
                })?,
                new_title: None,
                new_scope: None,
                new_untested_gap: None,
            },
            "add_evidence" => ReviseAction::AddEvidence {
                evidence: NewEvidenceInput {
                    relation: EvidenceRelation::Supports,
                    evidence_kind: EvidenceKind::ReproductionRun,
                    locator: args.evidence_locator.ok_or_else(|| {
                        ErrorData::invalid_params("add_evidence requires evidence_locator", None)
                    })?,
                    content_sha256: None,
                    summary: args.evidence_summary.unwrap_or_else(|| args.reason.clone()),
                    upstream_lineage_key: None,
                    ext: BTreeMap::new(),
                },
                host_verified: false,
            },
            "challenge" => ReviseAction::Challenge {
                evidence: NewEvidenceInput {
                    relation: EvidenceRelation::Refutes,
                    evidence_kind: EvidenceKind::RuntimeTrace,
                    locator: args.evidence_locator.ok_or_else(|| {
                        ErrorData::invalid_params("challenge requires evidence_locator", None)
                    })?,
                    content_sha256: None,
                    summary: args.evidence_summary.unwrap_or_else(|| args.reason.clone()),
                    upstream_lineage_key: None,
                    ext: BTreeMap::new(),
                },
                host_verified: false,
                same_scope_override: false,
                challenger_write_vault: Some(self.config.write_vault.clone()),
            },
            "retract" => ReviseAction::Retract,
            "supersede" => ReviseAction::Supersede {
                replacement_fact_id: args.target_id.ok_or_else(|| {
                    ErrorData::invalid_params("supersede requires target_id", None)
                })?,
            },
            "link_edge" => ReviseAction::LinkEdge {
                to_id: args.target_id.ok_or_else(|| {
                    ErrorData::invalid_params("link_edge requires target_id", None)
                })?,
                to_kind: NodeKind::Fact,
                relation_kind: args
                    .relation_kind
                    .map(|r| RelationKind::parse_open(&r))
                    .unwrap_or(RelationKind::RelatedTo),
                fidelity: qioqio_facts::EdgeFidelity::Direct,
                group_key: args.group_key,
                note: args.reason.clone(),
            },
            other => {
                return Err(ErrorData::invalid_params(
                    format!("unsupported action '{other}'"),
                    None,
                ));
            }
        };
        let outcome = self
            .store
            .revise_fact(ReviseFactRequest {
                fact_id: args.fact_id,
                actor: self.origin(),
                reason: args.reason,
                authorized_write_vault: Some(self.config.write_vault.clone()),
                action,
            })
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        Ok(CallToolResult::structured(
            serde_json::to_value(outcome).unwrap_or_else(|_| json!({})),
        ))
    }

    #[tool(name = "fact_feedback", description = "Record downstream reuse feedback for a fact")]
    async fn fact_feedback(
        &self,
        Parameters(args): Parameters<McpFactFeedbackArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.ensure_writable()?;
        let outcome = match args.outcome.trim().to_ascii_lowercase().as_str() {
            "helpful_yield" => FeedbackOutcome::HelpfulYield,
            "breakthrough" => FeedbackOutcome::Breakthrough,
            "scope_drift" => FeedbackOutcome::ScopeDrift,
            "misdirection" => FeedbackOutcome::Misdirection,
            other => {
                return Err(ErrorData::invalid_params(
                    format!("invalid outcome '{other}'"),
                    None,
                ));
            }
        };
        let fact = self
            .store
            .record_feedback(
                &args.fact_id,
                outcome,
                &self.origin().origin_key,
                args.note.as_deref().unwrap_or(""),
            )
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        Ok(CallToolResult::structured(json!({
            "fact_id": fact.id,
            "reuse_count": fact.reuse_count,
            "positive_yield_cnt": fact.positive_yield_cnt,
            "misdirection_cnt": fact.misdirection_cnt,
        })))
    }

    #[tool(name = "fact_stats", description = "Inspect local OpenFact store counts and schema versions")]
    async fn fact_stats(
        &self,
        Parameters(args): Parameters<McpFactStatsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let stats = self
            .store
            .stats(args.vault.as_deref())
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(CallToolResult::structured(
            serde_json::to_value(stats).unwrap_or_else(|_| json!({})),
        ))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for FactMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Local OpenFact MCP server exposing fact_search, fact_get, fact_graph, fact_record, fact_revise, fact_feedback, and fact_stats.",
        )
    }
}
