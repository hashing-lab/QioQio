//! Legacy local knowledge importers (`experience_cards.jsonl` and frontmatter Markdown notes).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dto::{NewEvidenceInput, NewFactInput};
use crate::error::{FactError, FactResult};
use crate::model::{
    AnalysisAspect, EvidenceKind, EvidenceRelation, FactKind, LifecycleState, OriginRef,
    OutcomeClass, ScopeSpec, Testability, VerificationStatus, Visibility,
};
use crate::store::FactStore;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyImportReport {
    pub source_path: String,
    pub target_vault: String,
    pub imported: usize,
    pub skipped: usize,
}

/// Imports legacy `$QIOQIO_LIVE_KB_DIR/experience_cards.jsonl` records into the local FactStore.
pub fn import_experience_cards_jsonl(
    store: &FactStore,
    jsonl_path: &Path,
    target_vault: &str,
    visibility: Visibility,
) -> FactResult<LegacyImportReport> {
    if !jsonl_path.is_file() {
        return Err(FactError::NotFound(jsonl_path.display().to_string()));
    }
    if target_vault.trim().is_empty() {
        return Err(FactError::Validation(
            "target_vault must not be empty".to_owned(),
        ));
    }

    let raw = std::fs::read_to_string(jsonl_path)?;
    let mut report = LegacyImportReport {
        source_path: jsonl_path.display().to_string(),
        target_vault: target_vault.to_owned(),
        ..Default::default()
    };

    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            report.skipped += 1;
            continue;
        };
        let Some(obj) = val.as_object() else {
            report.skipped += 1;
            continue;
        };

        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Imported experience card");
        let summary = obj
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let verified_facts: Vec<&str> = obj
            .get("verified_facts")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let claim = if !summary.is_empty() && !verified_facts.is_empty() {
            format!("{summary}\nKey verified points: {}", verified_facts.join("; "))
        } else if !summary.is_empty() {
            summary.to_owned()
        } else if !verified_facts.is_empty() {
            verified_facts.join("; ")
        } else {
            report.skipped += 1;
            continue;
        };

        let card_id = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("card");
        let source_code = obj
            .get("source_code")
            .and_then(Value::as_str)
            .unwrap_or("");
        let tags: Vec<String> = obj
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let has_verified_proof = obj
            .get("verified_flags_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0;

        let input = NewFactInput {
            vault: target_vault.to_owned(),
            visibility,
            kind: FactKind::Mechanism,
            title: title.to_owned(),
            claim,
            excerpt: None,
            surface: if source_code.is_empty() {
                String::new()
            } else {
                format!("legacy::{source_code}")
            },
            dimension: AnalysisAspect::StructureAndSurface,
            sub_anchors: Vec::new(),
            scope: ScopeSpec {
                subject: obj
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("general")
                    .to_owned(),
                ..Default::default()
            },
            testability: Testability::TestableConditionally,
            requested_status: Some(if has_verified_proof {
                VerificationStatus::Verified
            } else {
                VerificationStatus::Observed
            }),
            lifecycle: Some(LifecycleState::Active),
            closure_proof: None,
            tested_scope: None,
            untested_gap: None,
            outcome_class: OutcomeClass::TargetBehavior,
            wait_condition: None,
            skill_refs: Vec::new(),
            tags,
            origin: OriginRef::human("legacy_import"),
            evidence: vec![NewEvidenceInput {
                relation: EvidenceRelation::Supports,
                evidence_kind: EvidenceKind::ExternalDoc,
                locator: format!("{}:{}", jsonl_path.display(), idx + 1),
                content_sha256: None,
                summary: format!("Imported legacy card '{card_id}' (source={source_code})"),
                upstream_lineage_key: Some(format!("legacy_card:{card_id}")),
                ext: BTreeMap::new(),
            }],
            host_verified_evidence: has_verified_proof,
            source_bundle_id: Some(format!("legacy:{}", jsonl_path.display())),
            ext: BTreeMap::new(),
        };
        if store.record_fact(input).is_ok() {
            report.imported += 1;
        } else {
            report.skipped += 1;
        }
    }

    Ok(report)
}

/// Imports a human-authored Markdown research note with lightweight `---` frontmatter.
pub fn import_markdown_note(
    store: &FactStore,
    md_path: &Path,
    default_vault: &str,
) -> FactResult<String> {
    if !md_path.is_file() {
        return Err(FactError::NotFound(md_path.display().to_string()));
    }
    let raw = std::fs::read_to_string(md_path)?;
    let (meta, body) = split_frontmatter(&raw);
    let body_trimmed = body.trim();
    if body_trimmed.is_empty() {
        return Err(FactError::Validation(
            "markdown note body must not be empty".to_owned(),
        ));
    }

    let vault = meta
        .get("vault")
        .cloned()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_vault.to_owned());
    let title = meta.get("title").cloned().unwrap_or_else(|| {
        md_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Untitled note")
            .to_owned()
    });
    let kind = meta
        .get("kind")
        .map(|s| FactKind::parse_open(s))
        .unwrap_or(FactKind::Observation);
    let visibility = meta
        .get("visibility")
        .map(|s| Visibility::parse_str(s))
        .unwrap_or(Visibility::Private);
    let tags = meta
        .get("tags")
        .map(|s| parse_list(s))
        .unwrap_or_default();
    let sub_anchors = meta
        .get("sub_anchors")
        .map(|s| parse_list(s))
        .unwrap_or_default();

    let (claim, excerpt) = extract_fenced_excerpt(body_trimmed);

    let input = NewFactInput {
        vault,
        visibility,
        kind,
        title,
        claim,
        excerpt,
        surface: meta.get("surface").cloned().unwrap_or_default(),
        dimension: meta
            .get("dimension")
            .or_else(|| meta.get("aspect"))
            .map(|s| AnalysisAspect::parse_str(s))
            .unwrap_or_default(),
        sub_anchors,
        scope: ScopeSpec {
            subject: meta.get("subject").cloned().unwrap_or_default(),
            component: meta.get("component").cloned().unwrap_or_default(),
            version_range: meta.get("version_range").cloned().unwrap_or_default(),
            environment: meta.get("environment").cloned().unwrap_or_default(),
            preconditions: Vec::new(),
            attributes: BTreeMap::new(),
        },
        testability: Testability::TestableNow,
        requested_status: Some(
            meta.get("verification_status")
                .map(|s| VerificationStatus::parse_str(s))
                .unwrap_or(VerificationStatus::Observed),
        ),
        lifecycle: Some(LifecycleState::Active),
        closure_proof: meta.get("closure_proof").map(|s| crate::ClosureProofKind::parse_str(s)),
        tested_scope: meta.get("tested_scope").cloned(),
        untested_gap: meta.get("untested_gap").cloned(),
        outcome_class: OutcomeClass::TargetBehavior,
        wait_condition: meta.get("wait_condition").cloned(),
        skill_refs: meta.get("skill_refs").map(|s| parse_list(s)).unwrap_or_default(),
        tags,
        origin: OriginRef::human("markdown_import"),
        evidence: vec![NewEvidenceInput {
            relation: EvidenceRelation::Supports,
            evidence_kind: EvidenceKind::HumanReview,
            locator: md_path.display().to_string(),
            content_sha256: None,
            summary: format!("Imported from Markdown note {}", md_path.display()),
            upstream_lineage_key: Some(format!("md:{}", md_path.display())),
            ext: BTreeMap::new(),
        }],
        host_verified_evidence: true,
        source_bundle_id: None,
        ext: BTreeMap::new(),
    };

    let (saved, _) = store.record_fact(input)?;
    Ok(saved.id)
}

fn split_frontmatter(raw: &str) -> (BTreeMap<String, String>, &str) {
    let mut meta = BTreeMap::new();
    let Some(rest) = raw.strip_prefix("---\n").or_else(|| raw.strip_prefix("---\r\n")) else {
        return (meta, raw);
    };
    let Some(end_idx) = rest.find("\n---") else {
        return (meta, raw);
    };
    let fm = &rest[..end_idx];
    let after = &rest[end_idx + 4..];
    let body = after.trim_start_matches(['\r', '\n']);

    for line in fm.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches(['"', '\'']).to_owned();
            if !key.is_empty() && !val.is_empty() {
                meta.insert(key, val);
            }
        }
    }
    (meta, body)
}

fn parse_list(raw: &str) -> Vec<String> {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|s| s.trim().trim_matches(['"', '\'']).to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn extract_fenced_excerpt(body: &str) -> (String, Option<String>) {
    if let Some(start) = body.find("```") {
        let after_ticks = &body[start + 3..];
        if let Some(nl) = after_ticks.find('\n') {
            let code_start = &after_ticks[nl + 1..];
            if let Some(end) = code_start.find("```") {
                let snippet = code_start[..end].trim();
                let before = body[..start].trim();
                let after = code_start[end + 3..].trim();
                let claim = match (before.is_empty(), after.is_empty()) {
                    (false, false) => format!("{before}\n{after}"),
                    (false, true) => before.to_owned(),
                    (true, false) => after.to_owned(),
                    (true, true) => snippet.chars().take(240).collect(),
                };
                let excerpt = (!snippet.is_empty() && snippet.len() <= crate::MAX_EXCERPT_BYTES)
                    .then(|| snippet.to_owned());
                return (claim, excerpt);
            }
        }
    }
    (body.to_owned(), None)
}
