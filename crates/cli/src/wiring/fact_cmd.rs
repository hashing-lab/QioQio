//! CLI handlers for `qioqio-harness fact ...` and `qioqio-harness fact-mcp`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use qioqio_adapters::{FactMcpConfig, FactMcpServer};
use qioqio_facts::{
    AnalysisAspect, ClosureProofKind, CompositeRedactor, DefaultPackRedactor, EdgeFidelity,
    EvidenceKind, EvidenceRelation, ExportOptions, FactKind, FactQuery, FactStore, ImportOptions,
    M14HarvestOptions, NewEvidenceInput, NewFactInput, NodeKind, OriginRef, OutcomeClass,
    PackFormat, RelationKind, ReviseAction, ReviseFactRequest, ScopeSpec, Testability,
    VerificationStatus, Visibility, export_pack, harvest_from_m14_blackboard,
    import_experience_cards_jsonl, import_markdown_note, import_pack,
};
use qioqio_plugins::m10_safety_guard::Redactor;
use qioqio_profiles::QioqioHome;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::commands::{FactAddArgs, FactArgs, FactCommand, FactMcpArgs, FactReviseArgs};

pub fn resolve_facts_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit
        && !p.as_os_str().is_empty()
    {
        return p.to_path_buf();
    }
    if let Some(env_p) = std::env::var_os("QIOQIO_FACTS_DIR")
        && !env_p.is_empty()
    {
        return PathBuf::from(env_p);
    }
    QioqioHome::facts_dir(&QioqioHome::resolve(None))
}

pub async fn exec_fact(args: FactArgs) -> Result<Value> {
    let dir = resolve_facts_dir(args.facts_dir.as_deref());
    let store = FactStore::open_dir(&dir)?;

    match args.command {
        FactCommand::Search {
            query,
            vaults,
            subject,
            component,
            version,
            environment,
            surface_prefix,
            kind,
            aspect,
            include_staged,
            include_archived,
            include_refuted,
            limit,
        } => {
            let resp = store.search(&FactQuery {
                query,
                vaults,
                subject,
                component,
                target_version: version,
                target_environment: environment,
                surface_prefix,
                kind: kind.map(|k| FactKind::parse_open(&k)),
                aspect: aspect.map(|a| AnalysisAspect::parse_str(&a)),
                include_staged,
                include_archived,
                include_refuted,
                limit,
            })?;
            Ok(serde_json::to_value(resp)?)
        }
        FactCommand::Get {
            fact_id,
            no_history,
            no_evidence,
        } => {
            let detail = store.get_detail(&fact_id, !no_history, !no_evidence)?;
            Ok(serde_json::to_value(detail)?)
        }
        FactCommand::Graph {
            anchor,
            vaults,
            depth,
            relations,
        } => {
            let rels: Vec<RelationKind> = relations
                .iter()
                .map(|r| RelationKind::parse_open(r))
                .collect();
            let g = store.traverse_graph(&anchor, &vaults, depth, &rels)?;
            Ok(serde_json::to_value(g)?)
        }
        FactCommand::Add(boxed) => {
            let FactAddArgs {
                vault,
                visibility,
                kind,
                title,
                claim,
                surface,
                aspect,
                sub_anchors,
                subject,
                component,
                version_range,
                environment,
                tested_scope,
                untested_gap,
                closure_proof,
                wait_condition,
                excerpt,
                evidence_locator,
                evidence_summary,
                tags,
                verified,
                author,
            } = *boxed;
            let mut evidence = Vec::new();
            if let Some(loc) = evidence_locator.filter(|s| !s.trim().is_empty()) {
                evidence.push(NewEvidenceInput {
                    relation: EvidenceRelation::Supports,
                    evidence_kind: EvidenceKind::HumanReview,
                    locator: loc,
                    content_sha256: None,
                    summary: evidence_summary
                        .unwrap_or_else(|| "Human CLI submitted evidence".to_owned()),
                    upstream_lineage_key: None,
                    ext: BTreeMap::new(),
                });
            }
            let input = NewFactInput {
                vault,
                visibility: Visibility::parse_str(&visibility),
                kind: FactKind::parse_open(&kind),
                title,
                claim,
                excerpt,
                surface,
                dimension: AnalysisAspect::parse_str(&aspect),
                sub_anchors,
                scope: ScopeSpec {
                    subject,
                    component,
                    version_range,
                    environment,
                    preconditions: Vec::new(),
                    attributes: BTreeMap::new(),
                },
                testability: Testability::TestableNow,
                requested_status: verified.then_some(VerificationStatus::Verified),
                lifecycle: None,
                closure_proof: closure_proof.map(|c| ClosureProofKind::parse_str(&c)),
                tested_scope,
                untested_gap,
                outcome_class: OutcomeClass::TargetBehavior,
                wait_condition,
                skill_refs: Vec::new(),
                tags,
                origin: OriginRef::human(author),
                evidence,
                host_verified_evidence: verified,
                source_bundle_id: None,
                ext: BTreeMap::new(),
            };
            let (fact, notes) = store.record_fact(input)?;
            Ok(json!({ "fact": fact, "notes": notes }))
        }
        FactCommand::Revise(boxed) => {
            let FactReviseArgs {
                fact_id,
                action,
                reason,
                new_claim,
                evidence_locator,
                evidence_summary,
                target_id,
                relation_kind,
                group_key,
                to_vault,
                visibility,
                same_scope,
                mark_verified,
                author,
            } = *boxed;
            let act = match action.trim().to_ascii_lowercase().as_str() {
                "update_claim" => ReviseAction::UpdateClaim {
                    new_claim: new_claim
                        .ok_or_else(|| anyhow::anyhow!("update_claim requires --new-claim"))?,
                    new_title: None,
                    new_scope: None,
                    new_untested_gap: None,
                },
                "add_evidence" => ReviseAction::AddEvidence {
                    evidence: NewEvidenceInput {
                        relation: EvidenceRelation::Supports,
                        evidence_kind: EvidenceKind::ReproductionRun,
                        locator: evidence_locator.ok_or_else(|| {
                            anyhow::anyhow!("add_evidence requires --evidence-locator")
                        })?,
                        content_sha256: None,
                        summary: evidence_summary.unwrap_or_else(|| reason.clone()),
                        upstream_lineage_key: None,
                        ext: BTreeMap::new(),
                    },
                    host_verified: true,
                },
                "challenge" => ReviseAction::Challenge {
                    evidence: NewEvidenceInput {
                        relation: EvidenceRelation::Refutes,
                        evidence_kind: EvidenceKind::HumanReview,
                        locator: evidence_locator.ok_or_else(|| {
                            anyhow::anyhow!("challenge requires --evidence-locator")
                        })?,
                        content_sha256: None,
                        summary: evidence_summary.unwrap_or_else(|| reason.clone()),
                        upstream_lineage_key: None,
                        ext: BTreeMap::new(),
                    },
                    host_verified: true,
                    same_scope_override: same_scope,
                    challenger_write_vault: None,
                },
                "verify" => ReviseAction::Verify {
                    evidence: evidence_locator.map(|loc| NewEvidenceInput {
                        relation: EvidenceRelation::Supports,
                        evidence_kind: EvidenceKind::HumanReview,
                        locator: loc,
                        content_sha256: None,
                        summary: evidence_summary.unwrap_or_else(|| reason.clone()),
                        upstream_lineage_key: None,
                        ext: BTreeMap::new(),
                    }),
                },
                "refute" => ReviseAction::Refute {
                    evidence: evidence_locator.map(|loc| NewEvidenceInput {
                        relation: EvidenceRelation::Refutes,
                        evidence_kind: EvidenceKind::HumanReview,
                        locator: loc,
                        content_sha256: None,
                        summary: evidence_summary.unwrap_or_else(|| reason.clone()),
                        upstream_lineage_key: None,
                        ext: BTreeMap::new(),
                    }),
                },
                "retract" => ReviseAction::Retract,
                "supersede" => ReviseAction::Supersede {
                    replacement_fact_id: target_id
                        .ok_or_else(|| anyhow::anyhow!("supersede requires --target-id"))?,
                },
                "promote" => ReviseAction::Promote {
                    target_vault: to_vault
                        .ok_or_else(|| anyhow::anyhow!("promote requires --to-vault"))?,
                    visibility: visibility.map(|v| Visibility::parse_str(&v)),
                },
                "approve_staged" => ReviseAction::ApproveStaged { mark_verified },
                "link_edge" => ReviseAction::LinkEdge {
                    to_id: target_id
                        .ok_or_else(|| anyhow::anyhow!("link_edge requires --target-id"))?,
                    to_kind: NodeKind::Fact,
                    relation_kind: relation_kind
                        .map(|r| RelationKind::parse_open(&r))
                        .unwrap_or(RelationKind::RelatedTo),
                    fidelity: EdgeFidelity::Direct,
                    group_key,
                    note: reason.clone(),
                },
                other => bail!("unsupported revise action '{other}'"),
            };
            let outcome = store.revise_fact(ReviseFactRequest {
                fact_id,
                actor: OriginRef::human(author),
                reason,
                authorized_write_vault: None,
                action: act,
            })?;
            Ok(serde_json::to_value(outcome)?)
        }
        FactCommand::Review { vaults, limit } => {
            let staged = store.list_staged(&vaults, limit)?;
            Ok(json!({ "staged_count": staged.len(), "staged": staged }))
        }
        FactCommand::Harvest {
            from_m14,
            vault,
            subject,
            component,
            version_range,
            session_label,
            activate_invariants,
        } => {
            let rep = harvest_from_m14_blackboard(
                &store,
                &from_m14,
                &M14HarvestOptions {
                    target_vault: vault,
                    subject,
                    component,
                    version_range,
                    visibility: Visibility::Private,
                    activate_invariants,
                    session_label,
                },
            )?;
            Ok(serde_json::to_value(rep)?)
        }
        FactCommand::ImportLegacy {
            experience_cards,
            markdown,
            vault,
            visibility,
        } => {
            if let Some(cards_path) = experience_cards {
                let rep = import_experience_cards_jsonl(
                    &store,
                    &cards_path,
                    &vault,
                    Visibility::parse_str(&visibility),
                )?;
                return Ok(serde_json::to_value(rep)?);
            }
            if let Some(md_path) = markdown {
                let id = import_markdown_note(&store, &md_path, &vault)?;
                return Ok(json!({ "imported_fact_id": id, "source_path": md_path }));
            }
            bail!("specify either --experience-cards <jsonl> or --markdown <md>")
        }
        FactCommand::Export {
            out,
            format,
            vaults,
            since,
            include_internal,
            include_private,
            include_staged,
            summary_md,
            dry_run,
            publisher,
        } => {
            let fmt = match format.trim().to_ascii_lowercase().as_str() {
                "archive" | "tar" | "targz" | "tar.gz" | "ofpack" => PackFormat::Archive,
                "dir" | "directory" => PackFormat::Dir,
                other => bail!("unsupported export format '{other}' (expected 'dir' or 'archive')"),
            };
            let m10 = Redactor::new(&[]);
            let redactor = CompositeRedactor {
                base: DefaultPackRedactor::strict(),
                extra: move |s: &str| m10.redact_str_sync(s),
            };
            let rep = export_pack(
                &store,
                &out,
                &ExportOptions {
                    vaults,
                    format: fmt,
                    since,
                    include_internal,
                    include_private,
                    include_staged,
                    dry_run,
                    publisher,
                    include_summary_md: summary_md,
                },
                &redactor,
            )?;
            Ok(serde_json::to_value(rep)?)
        }
        FactCommand::Import {
            pack_path,
            target_vault,
            dry_run,
        } => {
            let rep = import_pack(
                &store,
                &pack_path,
                &ImportOptions {
                    target_vault,
                    dry_run,
                },
            )?;
            Ok(serde_json::to_value(rep)?)
        }
        FactCommand::Stats { vault, scorecard } => {
            let stats = store.stats(vault.as_deref())?;
            if scorecard {
                let board = store.contributor_scorecard()?;
                Ok(json!({ "stats": stats, "scorecard": board }))
            } else {
                Ok(serde_json::to_value(stats)?)
            }
        }
        FactCommand::RebuildFts => {
            let rebuilt = store.rebuild_fts()?;
            Ok(json!({ "rebuilt_facts": rebuilt, "facts_dir": dir }))
        }
        FactCommand::Push(boxed) => crate::wiring::fact_sync::exec_fact_push(&store, *boxed).await,
        FactCommand::Pull(boxed) => crate::wiring::fact_sync::exec_fact_pull(&store, *boxed).await,
        FactCommand::Ui(ui_args) => crate::wiring::fact_ui::exec_fact_ui(store, ui_args).await,
        FactCommand::Curate { session_id, dry_run } => {
            let redactor = Redactor::new(&[]);
            let report = qioqio_plugins::m15_fact_cloud::curator::curate_session_facts(
                &store,
                session_id.as_deref(),
                &redactor,
                dry_run,
            )
            .map_err(|e| anyhow::anyhow!(e))?;
            Ok(serde_json::to_value(report)?)
        }
    }
}

pub async fn exec_fact_mcp(args: FactMcpArgs) -> Result<()> {
    let dir = resolve_facts_dir(args.facts_dir.as_deref());
    let store = FactStore::open_dir(&dir)?;
    let server = FactMcpServer::new(
        store,
        FactMcpConfig {
            read_vaults: args.read_vaults,
            write_vault: args.write_vault,
            read_only: args.read_only,
            caller_label: args.caller,
        },
    );
    let cancel = CancellationToken::new();
    let ctrl_c_cancel = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_c_cancel.cancel();
        }
    });
    server.serve_stdio(cancel).await?;
    Ok(())
}
