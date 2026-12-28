//! 100% domain-agnostic structured tabular/record import (CSV / JSON / JSONL) and export
//! with declarative multi-node entity & directed-link extraction and deterministic upsert.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AssetError, AssetResult};
use crate::model::{
    AssetKind, AssetRecord, LinkAssetInput, LinkState, NewAssetInput, Sensitivity,
    UpsertMatchPolicy,
};
use crate::store::AssetStore;

/// Supported input formats for structured batch import.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructuredFormat {
    #[default]
    Auto,
    Csv,
    Json,
    Jsonl,
}

impl StructuredFormat {
    pub fn parse_strict(raw: &str) -> AssetResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Ok(Self::Auto),
            "csv" => Ok(Self::Csv),
            "json" => Ok(Self::Json),
            "jsonl" | "ndjson" => Ok(Self::Jsonl),
            other => Err(AssetError::Validation(format!(
                "unknown structured format '{other}' (expected auto, csv, json, or jsonl)"
            ))),
        }
    }
}

/// Parsed tabular dataset with ordered column names and stringified row maps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredTable {
    pub columns: Vec<String>,
    pub rows: Vec<BTreeMap<String, String>>,
}

/// Declarative mapping rule producing one entity/asset node per source row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeMappingSpec {
    /// Local alias referenced by `EdgeMappingSpec::src_alias` / `dst_alias`.
    pub alias: String,
    #[serde(default = "default_entity_kind")]
    pub kind: AssetKind,
    /// Title template with `{column}` placeholders (e.g. `"{name}"` or `"{col_a}:{col_b}"`).
    pub title_template: String,
    #[serde(default)]
    pub summary_template: String,
    /// Optional value written to `attrs_json["type"]` for dynamic subtype grouping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    /// Source columns copied into `attrs_json`. When empty and this is the only node rule,
    /// all non-empty columns from the row are copied automatically.
    #[serde(default)]
    pub attr_columns: Vec<String>,
    /// Source columns whose comma/whitespace-separated tokens become asset tags.
    #[serde(default)]
    pub tag_columns: Vec<String>,
    #[serde(default)]
    pub static_tags: Vec<String>,
    #[serde(default)]
    pub dedup_policy: UpsertMatchPolicy,
    #[serde(default)]
    pub sensitivity: Sensitivity,
}

const fn default_entity_kind() -> AssetKind {
    AssetKind::Entity
}

/// Declarative directed relationship rule linking two nodes produced from the same row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeMappingSpec {
    pub src_alias: String,
    pub rel: String,
    pub dst_alias: String,
    #[serde(default)]
    pub state: LinkState,
    #[serde(default)]
    pub note_template: String,
}

/// Reusable, domain-agnostic declarative import specification (serializable to JSON templates).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredImportSpec {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub nodes: Vec<NodeMappingSpec>,
    #[serde(default)]
    pub edges: Vec<EdgeMappingSpec>,
}

impl StructuredImportSpec {
    /// Builds a simple one-node-per-row table mapping specification.
    pub fn simple_table(
        kind: AssetKind,
        title_column: impl Into<String>,
        subtype: Option<String>,
        dedup_attr: Option<String>,
        attr_columns: Vec<String>,
        static_tags: Vec<String>,
    ) -> Self {
        let col = title_column.into();
        let dedup_policy = match dedup_attr.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(key) => UpsertMatchPolicy::ByKindAndAttr {
                key: key.to_owned(),
            },
            None => UpsertMatchPolicy::ByKindAndTitle,
        };
        Self {
            name: "simple-table".to_owned(),
            description: String::new(),
            nodes: vec![NodeMappingSpec {
                alias: "row".to_owned(),
                kind,
                title_template: format!("{{{col}}}"),
                summary_template: String::new(),
                subtype: subtype.filter(|s| !s.trim().is_empty()),
                attr_columns,
                tag_columns: Vec::new(),
                static_tags,
                dedup_policy,
                sensitivity: Sensitivity::Normal,
            }],
            edges: Vec::new(),
        }
    }
}

/// Summary metrics returned by `AssetStore::import_structured_table`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuredImportReport {
    pub rows_processed: usize,
    pub rows_skipped: usize,
    pub nodes_created: usize,
    pub nodes_updated: usize,
    pub edges_upserted: usize,
    pub errors: Vec<String>,
}

/// Reads and parses a CSV, JSON, or JSONL file into a `StructuredTable`.
pub fn parse_structured_file(
    path: &Path,
    format: StructuredFormat,
) -> AssetResult<StructuredTable> {
    let raw = std::fs::read_to_string(path)?;
    let effective = match format {
        StructuredFormat::Auto => detect_format_from_path_or_content(path, &raw),
        explicit => explicit,
    };
    parse_structured_str(&raw, effective)
}

/// Parses raw CSV, JSON, or JSONL text into a `StructuredTable`.
pub fn parse_structured_str(
    raw: &str,
    format: StructuredFormat,
) -> AssetResult<StructuredTable> {
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim();
    if trimmed.is_empty() {
        return Ok(StructuredTable::default());
    }
    let effective = match format {
        StructuredFormat::Auto => {
            if trimmed.starts_with('[') || trimmed.starts_with('{') {
                StructuredFormat::Json
            } else {
                StructuredFormat::Csv
            }
        }
        explicit => explicit,
    };
    match effective {
        StructuredFormat::Csv => parse_csv_records(trimmed),
        StructuredFormat::Json | StructuredFormat::Jsonl | StructuredFormat::Auto => {
            parse_json_or_jsonl_records(trimmed)
        }
    }
}

fn detect_format_from_path_or_content(path: &Path, raw: &str) -> StructuredFormat {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("csv") => StructuredFormat::Csv,
        Some("jsonl" | "ndjson") => StructuredFormat::Jsonl,
        Some("json") => StructuredFormat::Json,
        _ => {
            let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim_start();
            if trimmed.starts_with('[') || trimmed.starts_with('{') {
                StructuredFormat::Json
            } else {
                StructuredFormat::Csv
            }
        }
    }
}

/// RFC-4180 CSV parser supporting UTF-8 BOM, quoted multiline fields, and escaped `""` quotes.
pub fn parse_csv_records(raw: &str) -> AssetResult<StructuredTable> {
    let input = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let parsed_rows = parse_csv_raw_rows(input)?;
    let mut iter = parsed_rows
        .into_iter()
        .filter(|r| r.iter().any(|cell| !cell.trim().is_empty()));
    let Some(header_row) = iter.next() else {
        return Ok(StructuredTable::default());
    };

    let mut columns = Vec::with_capacity(header_row.len());
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, raw_col) in header_row.into_iter().enumerate() {
        let base = raw_col.trim();
        let name = if base.is_empty() {
            format!("col_{}", idx + 1)
        } else {
            base.to_owned()
        };
        let count = seen.entry(name.clone()).or_insert(0);
        *count += 1;
        if *count == 1 {
            columns.push(name);
        } else {
            columns.push(format!("{name}_{}", *count));
        }
    }

    let mut rows = Vec::new();
    for raw_row in iter {
        let mut map = BTreeMap::new();
        for (idx, col) in columns.iter().enumerate() {
            let val = raw_row
                .get(idx)
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            if !val.is_empty() {
                map.insert(col.clone(), val);
            }
        }
        if !map.is_empty() {
            rows.push(map);
        }
    }

    Ok(StructuredTable { columns, rows })
}

fn parse_csv_raw_rows(input: &str) -> AssetResult<Vec<Vec<String>>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => {
                    in_quotes = true;
                }
                ',' => {
                    current_row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    current_row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut current_row));
                }
                '\n' => {
                    current_row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut current_row));
                }
                other => field.push(other),
            }
        }
    }

    if in_quotes {
        return Err(AssetError::Validation(
            "unterminated quoted field in CSV input".to_owned(),
        ));
    }
    if !field.is_empty() || !current_row.is_empty() {
        current_row.push(field);
        rows.push(current_row);
    }
    Ok(rows)
}

/// Parses JSON array, wrapped object (`results` / `data` / `items` / `rows`), or newline-delimited JSONL.
pub fn parse_json_or_jsonl_records(raw: &str) -> AssetResult<StructuredTable> {
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim();
    if trimmed.is_empty() {
        return Ok(StructuredTable::default());
    }

    let objects: Vec<serde_json::Map<String, Value>> = match serde_json::from_str::<Value>(trimmed)
    {
        Ok(Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| match v {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .collect(),
        Ok(Value::Object(map)) => {
            let wrapped = ["results", "data", "items", "rows", "records"]
                .into_iter()
                .find_map(|k| map.get(k).and_then(Value::as_array));
            if let Some(arr) = wrapped {
                arr.iter()
                    .filter_map(|v| v.as_object().cloned())
                    .collect()
            } else {
                vec![map]
            }
        }
        Ok(_) => {
            return Err(AssetError::Validation(
                "JSON input must contain an object, an array of objects, or JSONL lines".to_owned(),
            ));
        }
        Err(_) => {
            let mut parsed = Vec::new();
            for (line_no, line) in trimmed.lines().enumerate() {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                let val: Value = serde_json::from_str(t).map_err(|e| {
                    AssetError::Validation(format!("invalid JSONL on line {}: {e}", line_no + 1))
                })?;
                if let Value::Object(map) = val {
                    parsed.push(map);
                }
            }
            parsed
        }
    };

    let mut columns = Vec::new();
    let mut seen_cols: BTreeSet<String> = BTreeSet::new();
    let mut rows = Vec::with_capacity(objects.len());

    for obj in objects {
        let mut row = BTreeMap::new();
        for (k, v) in obj {
            let key = k.trim().to_owned();
            if key.is_empty() {
                continue;
            }
            let Some(cell) = stringify_json_cell(&v) else {
                continue;
            };
            if seen_cols.insert(key.clone()) {
                columns.push(key.clone());
            }
            row.insert(key, cell);
        }
        if !row.is_empty() {
            rows.push(row);
        }
    }

    Ok(StructuredTable { columns, rows })
}

fn stringify_json_cell(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().filter_map(stringify_json_cell).collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        }
        Value::Object(_) => Some(val.to_string()),
    }
}

/// Interpolates `{col}` placeholders from `row`.
/// Returns `None` if placeholders are present but every referenced placeholder resolved to empty.
fn render_template(template: &str, row: &BTreeMap<String, String>) -> Option<String> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len() + 16);
    let mut chars = trimmed.chars().peekable();
    let mut saw_placeholder = false;
    let mut non_empty_placeholders = 0usize;
    let mut missing_required = false;

    while let Some(ch) = chars.next() {
        if ch == '{' {
            let mut key = String::new();
            let mut closed = false;
            for inner in chars.by_ref() {
                if inner == '}' {
                    closed = true;
                    break;
                }
                key.push(inner);
            }
            if closed && !key.trim().is_empty() {
                saw_placeholder = true;
                let col_name = key.trim();
                if let Some(val) = row.get(col_name).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    out.push_str(val);
                    non_empty_placeholders += 1;
                } else {
                    missing_required = true;
                }
            } else {
                out.push('{');
                out.push_str(&key);
            }
        } else {
            out.push(ch);
        }
    }

    if saw_placeholder && (non_empty_placeholders == 0 || missing_required) {
        return None;
    }
    let final_str = out.trim().to_owned();
    (!final_str.is_empty()).then_some(final_str)
}

pub(crate) fn import_structured_table(
    store: &AssetStore,
    table: &StructuredTable,
    spec: &StructuredImportSpec,
) -> AssetResult<StructuredImportReport> {
    if spec.nodes.is_empty() {
        return Err(AssetError::Validation(
            "structured import spec must define at least one node mapping".to_owned(),
        ));
    }
    let single_node_mode = spec.nodes.len() == 1;
    let mut report = StructuredImportReport::default();
    let mut seen_nodes: HashMap<String, bool> = HashMap::new();
    let mut seen_edges: BTreeSet<(String, String, String)> = BTreeSet::new();

    for (row_idx, row) in table.rows.iter().enumerate() {
        let mut alias_to_id: HashMap<String, String> = HashMap::new();
        let mut produced_any = false;

        for node_spec in &spec.nodes {
            let Some(title) = render_template(&node_spec.title_template, row) else {
                continue;
            };
            let summary = render_template(&node_spec.summary_template, row).unwrap_or_default();
            let mut attrs = BTreeMap::new();
            if let Some(sub) = node_spec
                .subtype
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                attrs.insert("type".to_owned(), Value::String(sub.to_owned()));
            }
            if node_spec.attr_columns.is_empty() && single_node_mode {
                for (k, v) in row {
                    if !v.trim().is_empty() {
                        attrs.insert(k.clone(), parse_scalar_value(v));
                    }
                }
            } else {
                for col in &node_spec.attr_columns {
                    let col_trim = col.trim();
                    if let Some(val) = row.get(col_trim).filter(|s| !s.trim().is_empty()) {
                        attrs.insert(col_trim.to_owned(), parse_scalar_value(val));
                    }
                }
            }

            let mut tags = node_spec.static_tags.clone();
            for col in &node_spec.tag_columns {
                if let Some(raw_tags) = row.get(col.trim()) {
                    for piece in raw_tags.split([',', '，', ';']) {
                        let t = piece.trim().trim_start_matches('#');
                        if !t.is_empty() {
                            tags.push(t.to_owned());
                        }
                    }
                }
            }

            let mut input = NewAssetInput::inline(node_spec.kind, title, String::new());
            input.summary = summary;
            input.attrs_json = attrs;
            input.tags = tags;
            input.sensitivity = node_spec.sensitivity;

            match store.upsert(input, &node_spec.dedup_policy) {
                Ok(res) => {
                    produced_any = true;
                    let id = res.record.id.clone();
                    if !seen_nodes.contains_key(&id) {
                        seen_nodes.insert(id.clone(), res.created);
                        if res.created {
                            report.nodes_created += 1;
                        } else {
                            report.nodes_updated += 1;
                        }
                    }
                    alias_to_id.insert(node_spec.alias.clone(), id);
                }
                Err(err) => {
                    if report.errors.len() < 20 {
                        report
                            .errors
                            .push(format!("row {} ({}): {err}", row_idx + 1, node_spec.alias));
                    }
                }
            }
        }

        if produced_any {
            report.rows_processed += 1;
        } else {
            report.rows_skipped += 1;
            continue;
        }

        for edge_spec in &spec.edges {
            let rel = edge_spec.rel.trim();
            if rel.is_empty() {
                continue;
            }
            let Some(src_id) = alias_to_id.get(&edge_spec.src_alias) else {
                continue;
            };
            let Some(dst_id) = alias_to_id.get(&edge_spec.dst_alias) else {
                continue;
            };
            if src_id == dst_id {
                continue;
            }
            let note = render_template(&edge_spec.note_template, row).unwrap_or_default();
            let edge_key = (src_id.clone(), rel.to_owned(), dst_id.clone());
            match store.link(LinkAssetInput {
                src_id: src_id.clone(),
                rel: rel.to_owned(),
                dst_id: dst_id.clone(),
                state: edge_spec.state,
                evidence_asset_id: None,
                note,
            }) {
                Ok(_) => {
                    if seen_edges.insert(edge_key) {
                        report.edges_upserted += 1;
                    }
                }
                Err(err) => {
                    if report.errors.len() < 20 {
                        report
                            .errors
                            .push(format!("row {} link '{rel}': {err}", row_idx + 1));
                    }
                }
            }
        }
    }

    Ok(report)
}

fn parse_scalar_value(raw: &str) -> Value {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if t.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    if (!t.starts_with('0') || t == "0")
        && let Ok(i) = t.parse::<i64>()
    {
        return Value::from(i);
    }
    Value::String(t.to_owned())
}

fn csv_escape(raw: &str) -> String {
    if raw.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw.to_owned()
    }
}

fn attr_value_to_cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// Exports asset records as RFC-4180 CSV with base metadata columns + requested `attr_columns`.
/// Returns `(csv_content, skipped_secret_count)`.
pub fn export_records_csv(
    records: &[AssetRecord],
    attr_columns: &[String],
    include_secrets: bool,
) -> (String, usize) {
    let mut skipped_secrets = 0usize;
    let mut effective_attrs: Vec<String> = if attr_columns.is_empty() {
        let mut keys = BTreeSet::new();
        for rec in records {
            if rec.sensitivity == Sensitivity::Secret && !include_secrets {
                continue;
            }
            for k in rec.attrs_json.keys() {
                keys.insert(k.clone());
            }
        }
        keys.into_iter().collect()
    } else {
        attr_columns.to_vec()
    };
    effective_attrs.retain(|k| !k.trim().is_empty());

    let mut header = vec![
        "id".to_owned(),
        "scope".to_owned(),
        "kind".to_owned(),
        "title".to_owned(),
        "summary".to_owned(),
        "status".to_owned(),
        "tags".to_owned(),
        "updated_at".to_owned(),
    ];
    header.extend(effective_attrs.iter().cloned());

    let mut out = String::new();
    out.push_str(
        &header
            .iter()
            .map(|h| csv_escape(h))
            .collect::<Vec<_>>()
            .join(","),
    );
    out.push('\n');

    for rec in records {
        if rec.sensitivity == Sensitivity::Secret && !include_secrets {
            skipped_secrets += 1;
            continue;
        }
        let mut row = vec![
            rec.id.clone(),
            rec.scope.as_str().to_owned(),
            rec.kind.as_str().to_owned(),
            rec.title.clone(),
            rec.summary.clone(),
            rec.status.clone(),
            rec.tags.join("; "),
            rec.updated_at.clone(),
        ];
        for key in &effective_attrs {
            let cell = rec
                .attrs_json
                .get(key)
                .map(attr_value_to_cell)
                .unwrap_or_default();
            row.push(cell);
        }
        out.push_str(
            &row.iter()
                .map(|c| csv_escape(c))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');
    }

    (out, skipped_secrets)
}

/// Exports asset records as newline-delimited JSON (JSONL).
/// Returns `(jsonl_content, skipped_secret_count)`.
pub fn export_records_jsonl(records: &[AssetRecord], include_secrets: bool) -> (String, usize) {
    let mut skipped_secrets = 0usize;
    let mut out = String::new();
    for rec in records {
        if rec.sensitivity == Sensitivity::Secret && !include_secrets {
            skipped_secrets += 1;
            continue;
        }
        if let Ok(line) = serde_json::to_string(rec) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    (out, skipped_secrets)
}
