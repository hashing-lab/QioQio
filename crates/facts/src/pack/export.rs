//! Deterministic OpenFact Pack export (Git-friendly directory OR `.ofpack.tar.gz` archive).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::epistemic::sha256_hex;
use crate::error::{FactError, FactResult};
use crate::model::{
    CurationEvent, EntityAlias, EvidenceRef, FactRecord, LifecycleState, RelationEdge, Visibility,
};
use crate::store::FactStore;
use crate::store::schema::{
    FACT_SELECT_COLS, PACK_SCHEMA_VERSION, map_alias_row, map_curation_row, map_edge_row,
    map_evidence_row, map_fact_row,
};

use super::redactor::{PackRedactor, RedactionReport};
use super::tar_gz::write_deterministic_tar_gz;

pub const FILE_MANIFEST: &str = "manifest.json";
pub const FILE_FACTS: &str = "facts.jsonl";
pub const FILE_EVIDENCE: &str = "evidence_refs.jsonl";
pub const FILE_EDGES: &str = "relation_edges.jsonl";
pub const FILE_ALIASES: &str = "entity_aliases.jsonl";
pub const FILE_CURATIONS: &str = "curation_log.jsonl";
pub const FILE_SUMMARY: &str = "SUMMARY.md";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackFormat {
    #[default]
    Dir,
    Archive,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportMode {
    #[default]
    Full,
    Delta,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExportOptions {
    /// Vaults to export (empty = all vaults).
    pub vaults: Vec<String>,
    /// Export format: Git-friendly unpacked directory or `.ofpack.tar.gz` archive.
    pub format: PackFormat,
    /// Optional RFC3339 lower bound (`updated_at >= since`) for incremental delta export.
    pub since: Option<String>,
    /// Default exports `Shareable` ONLY; set true to explicitly include `Internal`.
    pub include_internal: bool,
    /// Default exports `Shareable` ONLY; set true to explicitly include `Private`.
    pub include_private: bool,
    /// Include `Staged` candidates (default false).
    pub include_staged: bool,
    /// Dry-run preview: computes full manifest & redaction counts without writing files.
    pub dry_run: bool,
    /// Optional publisher label stored in `manifest.json`.
    pub publisher: Option<String>,
    /// Emit human-readable `SUMMARY.md` alongside JSONL files.
    pub include_summary_md: bool,
}

impl ExportOptions {
    pub fn visibility_ceiling(&self) -> Visibility {
        if self.include_private {
            Visibility::Private
        } else if self.include_internal {
            Visibility::Internal
        } else {
            Visibility::Shareable
        }
    }

    fn allows_visibility(&self, v: Visibility) -> bool {
        match v {
            Visibility::Shareable => true,
            Visibility::Internal => self.include_internal || self.include_private,
            Visibility::Private => self.include_private,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackRecordCounts {
    pub facts: usize,
    pub evidence_refs: usize,
    pub relation_edges: usize,
    pub entity_aliases: usize,
    pub curation_log: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackManifest {
    pub pack_schema_version: String,
    pub bundle_id: String,
    pub export_mode: ExportMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    pub exported_at: String,
    pub vaults: Vec<String>,
    pub visibility_ceiling: Visibility,
    pub record_counts: PackRecordCounts,
    pub sha256_checksums: BTreeMap<String, String>,
    pub redaction_report: RedactionReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportReport {
    pub manifest: PackManifest,
    pub output_path: String,
    pub bytes_written: u64,
    pub dry_run: bool,
    pub warnings: Vec<String>,
}

/// Exports facts, evidence, edges, aliases, and curation history as a deterministic OpenFact Pack.
pub fn export_pack(
    store: &FactStore,
    out_path: &Path,
    opts: &ExportOptions,
    redactor: &dyn PackRedactor,
) -> FactResult<ExportReport> {
    let conn = store.lock_conn()?;
    let mut warnings = Vec::new();
    if opts.include_private {
        warnings.push(
            "WARNING: --include-private enabled; private facts are included (still passed through secret/path redactor). Audit redaction_report before sharing."
                .to_owned(),
        );
    } else if opts.include_internal {
        warnings.push(
            "NOTICE: --include-internal enabled; internal-visibility facts are included."
                .to_owned(),
        );
    }

    let (mut facts, mut evidence, mut edges, mut aliases, mut curations) =
        collect_export_records(&conn, opts)?;

    // Apply mandatory redaction pipeline across all user-authored text fields.
    let mut redaction_report = RedactionReport::default();
    for f in &mut facts {
        redact_fact(f, redactor, &mut redaction_report);
    }
    for e in &mut evidence {
        e.locator = redactor.redact_text(&e.locator, &mut redaction_report);
        e.summary = redactor.redact_text(&e.summary, &mut redaction_report);
        for v in e.ext.values_mut() {
            redact_json_value(v, redactor, &mut redaction_report);
        }
    }
    for edge in &mut edges {
        edge.note = redactor.redact_text(&edge.note, &mut redaction_report);
        for v in edge.properties.values_mut() {
            redact_json_value(v, redactor, &mut redaction_report);
        }
    }
    for al in &mut aliases {
        al.reason = redactor.redact_text(&al.reason, &mut redaction_report);
        for v in al.fingerprint.values_mut() {
            redact_json_value(v, redactor, &mut redaction_report);
        }
    }
    for cur in &mut curations {
        cur.reason = redactor.redact_text(&cur.reason, &mut redaction_report);
        redact_json_value(&mut cur.diff, redactor, &mut redaction_report);
    }

    // Deterministic ordering guarantees zero-noise Git diffs.
    facts.sort_by(|a, b| a.id.cmp(&b.id));
    evidence.sort_by(|a, b| a.fact_id.cmp(&b.fact_id).then_with(|| a.id.cmp(&b.id)));
    edges.sort_by(|a, b| a.id.cmp(&b.id));
    aliases.sort_by(|a, b| a.id.cmp(&b.id));
    curations.sort_by(|a, b| {
        a.recorded_at
            .cmp(&b.recorded_at)
            .then_with(|| a.id.cmp(&b.id))
    });

    let facts_jsonl = encode_jsonl(&facts)?;
    let evidence_jsonl = encode_jsonl(&evidence)?;
    let edges_jsonl = encode_jsonl(&edges)?;
    let aliases_jsonl = encode_jsonl(&aliases)?;
    let curations_jsonl = encode_jsonl(&curations)?;

    let mut checksums = BTreeMap::new();
    checksums.insert(FILE_FACTS.to_owned(), sha256_hex(facts_jsonl.as_bytes()));
    checksums.insert(FILE_EVIDENCE.to_owned(), sha256_hex(evidence_jsonl.as_bytes()));
    checksums.insert(FILE_EDGES.to_owned(), sha256_hex(edges_jsonl.as_bytes()));
    checksums.insert(FILE_ALIASES.to_owned(), sha256_hex(aliases_jsonl.as_bytes()));
    checksums.insert(FILE_CURATIONS.to_owned(), sha256_hex(curations_jsonl.as_bytes()));

    let exported_vaults: Vec<String> = facts
        .iter()
        .map(|f| f.vault.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let manifest = PackManifest {
        pack_schema_version: PACK_SCHEMA_VERSION.to_owned(),
        bundle_id: format!("ofpack-{}", Uuid::new_v4()),
        export_mode: if opts.since.is_some() {
            ExportMode::Delta
        } else {
            ExportMode::Full
        },
        since: opts.since.clone(),
        exported_at: Utc::now().to_rfc3339(),
        vaults: if exported_vaults.is_empty() {
            opts.vaults.clone()
        } else {
            exported_vaults
        },
        visibility_ceiling: opts.visibility_ceiling(),
        record_counts: PackRecordCounts {
            facts: facts.len(),
            evidence_refs: evidence.len(),
            relation_edges: edges.len(),
            entity_aliases: aliases.len(),
            curation_log: curations.len(),
        },
        sha256_checksums: checksums,
        redaction_report,
        publisher: opts.publisher.clone(),
    };

    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    let mut files = BTreeMap::new();
    files.insert(FILE_MANIFEST.to_owned(), manifest_json.into_bytes());
    files.insert(FILE_FACTS.to_owned(), facts_jsonl.into_bytes());
    files.insert(FILE_EVIDENCE.to_owned(), evidence_jsonl.into_bytes());
    files.insert(FILE_EDGES.to_owned(), edges_jsonl.into_bytes());
    files.insert(FILE_ALIASES.to_owned(), aliases_jsonl.into_bytes());
    files.insert(FILE_CURATIONS.to_owned(), curations_jsonl.into_bytes());

    if opts.include_summary_md {
        let summary = render_summary_md(&manifest, &facts);
        files.insert(FILE_SUMMARY.to_owned(), summary.into_bytes());
    }

    if opts.dry_run {
        let total: u64 = files.values().map(|v| v.len() as u64).sum();
        return Ok(ExportReport {
            manifest,
            output_path: out_path.display().to_string(),
            bytes_written: total,
            dry_run: true,
            warnings,
        });
    }

    let bytes_written = match opts.format {
        PackFormat::Dir => {
            std::fs::create_dir_all(out_path)?;
            let mut total = 0u64;
            for (name, bytes) in &files {
                let target = out_path.join(name);
                std::fs::write(&target, bytes)?;
                total += bytes.len() as u64;
            }
            total
        }
        PackFormat::Archive => write_deterministic_tar_gz(out_path, &files)?,
    };

    Ok(ExportReport {
        manifest,
        output_path: out_path.display().to_string(),
        bytes_written,
        dry_run: false,
        warnings,
    })
}

type ExportTuple = (
    Vec<FactRecord>,
    Vec<EvidenceRef>,
    Vec<RelationEdge>,
    Vec<EntityAlias>,
    Vec<CurationEvent>,
);

fn collect_export_records(conn: &Connection, opts: &ExportOptions) -> FactResult<ExportTuple> {
    let mut clauses = Vec::new();
    let mut values = Vec::new();
    if !opts.vaults.is_empty() {
        let ph = vec!["?"; opts.vaults.len()].join(",");
        clauses.push(format!("vault IN ({ph})"));
        values.extend(opts.vaults.iter().cloned());
    }
    if let Some(since) = opts.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("updated_at >= ?".to_owned());
        values.push(since.to_owned());
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };

    let sql = format!("SELECT {FACT_SELECT_COLS} FROM facts {where_sql} ORDER BY id ASC");
    let mut stmt = conn.prepare(&sql)?;
    let raw_facts = stmt
        .query_map(params_from_iter(values.iter()), map_fact_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let facts: Vec<FactRecord> = raw_facts
        .into_iter()
        .filter(|f| opts.allows_visibility(f.visibility))
        .filter(|f| opts.include_staged || f.lifecycle != LifecycleState::Staged)
        .collect();

    let fact_ids: BTreeSet<String> = facts.iter().map(|f| f.id.clone()).collect();
    let vaults: BTreeSet<String> = facts.iter().map(|f| f.vault.clone()).collect();

    let mut evidence = Vec::new();
    if !fact_ids.is_empty() {
        let mut ev_stmt = conn.prepare(
            "SELECT id, fact_id, relation, evidence_kind, locator, content_sha256, summary,
                    upstream_lineage_key, origin_key, origin_json, retired, ext_json, recorded_at
             FROM evidence_refs ORDER BY fact_id ASC, id ASC",
        )?;
        for row in ev_stmt.query_map([], map_evidence_row)? {
            let ev = row?;
            if fact_ids.contains(&ev.fact_id) {
                evidence.push(ev);
            }
        }
    }

    let mut edges = Vec::new();
    let mut edge_stmt = conn.prepare(
        "SELECT id, vault, from_kind, from_id, to_kind, to_id, relation_kind, fidelity,
                group_key, evidence_id, constraint_keys_json, status, note, properties_json,
                origin_key, created_at, updated_at
         FROM relation_edges ORDER BY id ASC",
    )?;
    for row in edge_stmt.query_map([], map_edge_row)? {
        let edge = row?;
        let touches_exported = fact_ids.contains(&edge.from_id) || fact_ids.contains(&edge.to_id);
        let vault_ok = opts.vaults.is_empty() || opts.vaults.contains(&edge.vault);
        if touches_exported && vault_ok {
            edges.push(edge);
        }
    }

    let mut aliases = Vec::new();
    let mut al_stmt = conn.prepare(
        "SELECT id, vault, supersedes_prefix, active_prefix, entity_kind, mutability,
                fingerprint_json, reason, ledger_version, ext_json, updated_at
         FROM entity_aliases ORDER BY id ASC",
    )?;
    for row in al_stmt.query_map([], map_alias_row)? {
        let al = row?;
        let in_scope = vaults.contains(&al.vault)
            || (!opts.vaults.is_empty() && opts.vaults.contains(&al.vault));
        let since_ok = opts
            .since
            .as_deref()
            .is_none_or(|s| al.updated_at.as_str() >= s);
        if in_scope && since_ok {
            aliases.push(al);
        }
    }

    let mut curations = Vec::new();
    let mut cur_stmt = conn.prepare(
        "SELECT id, vault, fact_id, kind, from_rev, to_rev, actor, reason, diff_json, recorded_at
         FROM curation_log ORDER BY recorded_at ASC, id ASC",
    )?;
    for row in cur_stmt.query_map([], map_curation_row)? {
        let cur = row?;
        let fact_ok = cur.fact_id.as_deref().is_some_and(|id| fact_ids.contains(id));
        let since_ok = opts
            .since
            .as_deref()
            .is_none_or(|s| cur.recorded_at.as_str() >= s);
        if fact_ok && since_ok {
            curations.push(cur);
        }
    }

    Ok((facts, evidence, edges, aliases, curations))
}

fn redact_json_value(val: &mut Value, redactor: &dyn PackRedactor, report: &mut RedactionReport) {
    match val {
        Value::String(s) => {
            *s = redactor.redact_text(s, report);
        }
        Value::Array(items) => {
            for item in items {
                redact_json_value(item, redactor, report);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                redact_json_value(v, redactor, report);
            }
        }
        _ => {}
    }
}

fn redact_fact(fact: &mut FactRecord, redactor: &dyn PackRedactor, report: &mut RedactionReport) {
    fact.title = redactor.redact_text(&fact.title, report);
    fact.claim = redactor.redact_text(&fact.claim, report);
    if let Some(ex) = &fact.excerpt {
        fact.excerpt = Some(redactor.redact_text(ex, report));
    }
    fact.surface = redactor.redact_text(&fact.surface, report);
    for sa in &mut fact.sub_anchors {
        *sa = redactor.redact_text(sa, report);
    }
    for t in &mut fact.tags {
        *t = redactor.redact_text(t, report);
    }
    fact.scope.subject = redactor.redact_text(&fact.scope.subject, report);
    fact.scope.component = redactor.redact_text(&fact.scope.component, report);
    fact.scope.version_range = redactor.redact_text(&fact.scope.version_range, report);
    fact.scope.environment = redactor.redact_text(&fact.scope.environment, report);
    for v in fact.ext.values_mut() {
        redact_json_value(v, redactor, report);
    }
    if let Some(ts) = &fact.tested_scope {
        fact.tested_scope = Some(redactor.redact_text(ts, report));
    }
    if let Some(ug) = &fact.untested_gap {
        fact.untested_gap = Some(redactor.redact_text(ug, report));
    }
    if let Some(wc) = &fact.wait_condition {
        fact.wait_condition = Some(redactor.redact_text(wc, report));
    }
    for p in &mut fact.scope.preconditions {
        *p = redactor.redact_text(p, report);
    }
    for v in fact.scope.attributes.values_mut() {
        *v = redactor.redact_text(v, report);
    }
}

fn encode_jsonl<T: Serialize>(items: &[T]) -> FactResult<String> {
    let mut out = String::new();
    for item in items {
        let line = serde_json::to_string(item).map_err(FactError::from)?;
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

fn render_summary_md(manifest: &PackManifest, facts: &[FactRecord]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# OpenFact Pack Summary (`{}`)\n", manifest.bundle_id);
    let _ = writeln!(out, "- **Schema**: `{}`", manifest.pack_schema_version);
    let _ = writeln!(out, "- **Export Mode**: `{:?}`", manifest.export_mode);
    let _ = writeln!(out, "- **Exported At**: `{}`", manifest.exported_at);
    let _ = writeln!(out, "- **Vaults**: {}", manifest.vaults.join(", "));
    let _ = writeln!(
        out,
        "- **Counts**: {} facts, {} evidence refs, {} edges, {} aliases, {} curations",
        manifest.record_counts.facts,
        manifest.record_counts.evidence_refs,
        manifest.record_counts.relation_edges,
        manifest.record_counts.entity_aliases,
        manifest.record_counts.curation_log
    );
    let _ = writeln!(
        out,
        "- **Redactions**: {} secrets, {} local paths ({} fields)\n",
        manifest.redaction_report.secrets_redacted,
        manifest.redaction_report.local_paths_redacted,
        manifest.redaction_report.fields_touched
    );
    let _ = writeln!(out, "## Included Facts\n");
    for f in facts.iter().take(100) {
        let _ = writeln!(
            out,
            "- `[{} | {}]` **{}** (`{}` · `{}`)",
            f.kind.as_str(),
            f.verification_status.as_str(),
            f.title,
            f.surface,
            f.scope.version_range
        );
    }
    out
}
