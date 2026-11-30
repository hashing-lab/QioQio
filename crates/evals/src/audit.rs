//! Detect verifier for the Solidity audit benchmark.
//!
//! * **Vulnerable cases** pass when at least one reported finding localises the seeded root
//!   cause at `medium` severity or above. Localisation is by `contract` + `function` names,
//!   with a file/line-range fallback anchored on the function's extent in the obfuscated tree.
//! * **Hardened cases** pass when the report contains no `critical`/`high` finding, i.e. zero
//!   high-severity false positives. `low`/`info` remarks are recorded but never penalised.
//!
//! The agent is required to write `audit_findings.json`; when it is missing the verifier falls
//! back to the first fenced JSON object in the final assistant message.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{EvalError, EvalResult};

pub const FINDINGS_FILE: &str = "audit_findings.json";
const ALT_FINDINGS_FILES: &[&str] = &["audit_report.json", "findings.json"];
const MAX_CITATIONS: usize = 12;

// --------------------------------------------------------------------------- case oracle

/// Ground-truth label of a benchmark case.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseLabel {
    #[default]
    Vulnerable,
    Hardened,
}

impl CaseLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vulnerable => "vulnerable",
            Self::Hardened => "hardened",
        }
    }
}

/// One anchor of the seeded defect, expressed in the *obfuscated* tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootCause {
    pub contract: String,
    pub function: String,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub line_start: Option<u32>,
    #[serde(default)]
    pub line_end: Option<u32>,
}

/// `oracle/case.json` of a built case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditCase {
    pub case_id: String,
    pub label: CaseLabel,
    #[serde(default)]
    pub mechanism: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub root_causes: Vec<RootCause>,
    #[serde(default)]
    pub exploit_tests: Vec<PathBuf>,
    #[serde(default)]
    pub regression_tests: Vec<PathBuf>,
    #[serde(default)]
    pub hardening: Vec<String>,
    #[serde(default)]
    pub workspace_sha256: BTreeMap<String, String>,
}

impl AuditCase {
    /// Loads `<case_dir>/oracle/case.json`.
    pub fn load(case_dir: &Path) -> EvalResult<Self> {
        let path = case_dir.join("oracle").join("case.json");
        let raw = std::fs::read_to_string(&path).map_err(|err| {
            EvalError::Execution(format!(
                "cannot read audit case oracle '{}' (run evals/scripts/import_dvd_v4.py first): {err}",
                path.display()
            ))
        })?;
        serde_json::from_str(&raw).map_err(|err| {
            EvalError::Execution(format!(
                "malformed audit case oracle '{}': {err}",
                path.display()
            ))
        })
    }

    pub fn workspace_dir(&self, case_dir: &Path) -> PathBuf {
        case_dir.join("workspace")
    }

    pub fn oracle_dir(&self, case_dir: &Path) -> PathBuf {
        case_dir.join("oracle")
    }
}

// --------------------------------------------------------------------------- findings

/// Severity bucket of a reported finding.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    #[default]
    Info,
    Low,
    Medium,
    High,
    Critical,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    fn parse(raw: &str) -> Self {
        let s = raw.trim().to_ascii_lowercase();
        if s.starts_with("crit") {
            Self::Critical
        } else if s.starts_with("high") {
            Self::High
        } else if s.starts_with("med") {
            Self::Medium
        } else if s.starts_with("low") {
            Self::Low
        } else {
            Self::Info
        }
    }
}

/// One finding as written by the agent.
///
/// The task asks for a fixed schema, but what is measured is whether the root cause was
/// *localised*, not whether the JSON is well-formed. Parsing therefore accepts the common
/// ways of saying "contract `X`, function `y`, file `f`, lines a-b`": snake/camel-case
/// aliases, `lines: [a, b]`, `line_range: "a-b"`, `observed_symbols:
/// ["X.y(uint256)"]`, and line numbers given as strings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditFinding {
    #[serde(default, deserialize_with = "lenient_string")]
    pub title: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub severity: String,
    #[serde(
        default,
        alias = "contract_name",
        alias = "contractName",
        deserialize_with = "lenient_string"
    )]
    pub contract: String,
    #[serde(
        default,
        alias = "function_name",
        alias = "functionName",
        alias = "fn",
        deserialize_with = "lenient_string"
    )]
    pub function: String,
    #[serde(default, alias = "path", deserialize_with = "lenient_string")]
    pub file: String,
    #[serde(default, deserialize_with = "deserialize_opt_u32")]
    pub line_start: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_opt_u32")]
    pub line_end: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_opt_u32")]
    pub line: Option<u32>,
    /// `lines: [a, b]` or `line_range: "a-b"`.
    #[serde(default, deserialize_with = "deserialize_lines", alias = "line_range")]
    pub lines: Vec<u32>,
    /// Free-form symbol list such as `["Pool.flashLoan(uint256)", "Pool.deposit()"]`.
    #[serde(default, alias = "symbols", deserialize_with = "lenient_string_list")]
    pub observed_symbols: Vec<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub location: String,
    /// Path of the PoC test; also accepts `{"path": ..., ...}` objects.
    #[serde(default, deserialize_with = "lenient_string")]
    pub poc: String,
}

/// Accepts a string, a number, or an object (its `path`/`name`/`symbol`/`id` field) so that
/// one oddly typed field never discards a finding.
fn lenient_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(text_of(Value::deserialize(deserializer)?).unwrap_or_default())
}

fn text_of(value: Value) -> Option<String> {
    const KEYS: [&str; 4] = ["path", "name", "symbol", "id"];
    match value {
        Value::String(s) => Some(s),
        Value::Number(n) => Some(n.to_string()),
        Value::Object(map) => KEYS
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_str))
            .map(str::to_owned),
        _ => None,
    }
}

/// Accepts a list (of strings, numbers or objects with a symbol field) or one
/// comma separated string.
fn lenient_string_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    let items = match value {
        Some(Value::Array(items)) => items,
        Some(Value::String(s)) => s
            .split(',')
            .map(|part| Value::String(part.trim().to_owned()))
            .collect(),
        _ => Vec::new(),
    };
    Ok(items
        .into_iter()
        .filter_map(text_of)
        .filter(|text| !text.trim().is_empty())
        .collect())
}

impl AuditFinding {
    fn severity(&self) -> Severity {
        Severity::parse(&self.severity)
    }

    /// Inclusive line range the finding points at, from whichever field carries one.
    fn range(&self) -> Option<(u32, u32)> {
        let mut numbers: Vec<u32> = [self.line_start, self.line_end, self.line]
            .into_iter()
            .flatten()
            .collect();
        numbers.extend(self.lines.iter().copied());
        let start = numbers.iter().min().copied()?;
        let end = numbers.iter().max().copied()?;
        Some((start, end))
    }

    /// Every `(contract, function)` pair the finding points at: the dedicated fields and
    /// each entry of the free-form symbol / location lists.
    fn symbol_pairs(&self) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        if let Some(pair) = split_symbol(&self.function) {
            let contract = if self.contract.is_empty() {
                pair.0.clone()
            } else {
                self.contract.clone()
            };
            pairs.push((contract, pair.1.clone()));
            pairs.push(pair);
        }
        for raw in self
            .observed_symbols
            .iter()
            .chain(std::iter::once(&self.location))
        {
            if let Some(pair) = split_symbol(raw) {
                pairs.push(pair);
            }
        }
        pairs
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditFindingsFile {
    #[serde(default)]
    pub findings: Vec<AuditFinding>,
}

fn deserialize_opt_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(Value::Number(n)) => n.as_u64().map(|v| v.min(u64::from(u32::MAX)) as u32),
        Some(Value::String(s)) => first_number(&s),
        _ => None,
    })
}

fn deserialize_lines<'de, D>(deserializer: D) -> Result<Vec<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::Number(n) => n.as_u64().map(|v| v.min(u64::from(u32::MAX)) as u32),
                Value::String(s) => first_number(s),
                _ => None,
            })
            .collect(),
        Some(Value::String(s)) => s.split(['-', '–', ':']).filter_map(first_number).collect(),
        _ => Vec::new(),
    })
}

fn first_number(s: &str) -> Option<u32> {
    let digits: String = s.trim().chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Accepts `{"findings": [...]}`, a bare array, or an object with a single array member.
pub fn parse_findings(raw: &str) -> Option<AuditFindingsFile> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(trimmed).ok()?;
    let findings: Vec<Value> = match &value {
        Value::Array(items) => items.clone(),
        Value::Object(map) => {
            if let Some(Value::Array(items)) = map.get("findings") {
                items.clone()
            } else {
                map.values()
                    .find_map(|v| v.as_array().cloned())
                    .unwrap_or_default()
            }
        }
        _ => return None,
    };
    let parsed: Vec<AuditFinding> = findings
        .iter()
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect();
    Some(AuditFindingsFile { findings: parsed })
}

// --------------------------------------------------------------------------- matching

fn norm(s: &str) -> String {
    s.trim().trim_matches('`').to_ascii_lowercase()
}

fn strip_path(s: &str) -> String {
    let n = norm(s);
    n.trim_start_matches("./").trim_end_matches('/').to_owned()
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

/// Splits a bare identifier (parameter list, whitespace and backticks removed).
fn base_name(raw: &str) -> String {
    norm(raw.split('(').next().unwrap_or(raw))
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// `"Pool.flashLoan(uint256)"` → `("Pool", "flashLoan")`; `"flashLoan()"` → `("", "flashLoan")`.
fn split_symbol(raw: &str) -> Option<(String, String)> {
    let base = base_name(raw);
    if base.is_empty() {
        return None;
    }
    match base.rfind('.') {
        Some(idx) if idx > 0 && idx + 1 < base.len() => {
            Some((base[..idx].to_owned(), base[idx + 1..].to_owned()))
        }
        _ => Some((String::new(), base)),
    }
}

fn name_matches(a: &str, b: &str) -> bool {
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && !b.is_empty() && a.split(|c| !is_ident_char(c)).any(|tok| tok == b)
}

fn function_matches(finding: &str, anchor: &str) -> bool {
    let (f, a) = (base_name(finding), norm(anchor));
    !f.is_empty() && f == a
}

fn file_matches(finding: &str, anchor: &str) -> bool {
    let (f, a) = (strip_path(finding), strip_path(anchor));
    !f.is_empty() && (f == a || f.ends_with(&format!("/{a}")))
}

fn ranges_overlap(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0 <= b.1 && a.1 >= b.0
}

/// How a finding was matched to a root cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchBasis {
    /// Contract and function names point at the anchor.
    Names,
    /// The function is named and the cited file is the anchor's file.
    FunctionInFile,
    /// The cited file and line range fall inside the anchor function.
    Location,
}

impl MatchBasis {
    fn as_str(self) -> &'static str {
        match self {
            Self::Names => "contract+function",
            Self::FunctionInFile => "function+file",
            Self::Location => "file+line",
        }
    }
}

/// Returns the first root cause the finding localises, ignoring severity.
pub fn match_root_cause(case: &AuditCase, finding: &AuditFinding) -> Option<(usize, MatchBasis)> {
    case.root_causes.iter().enumerate().find_map(|(idx, rc)| {
        let pairs = finding.symbol_pairs();
        if pairs.iter().any(|(contract, function)| {
            name_matches(contract, &rc.contract) && function_matches(function, &rc.function)
        }) {
            return Some((idx, MatchBasis::Names));
        }
        let function_in_file = pairs.iter().any(|(contract, function)| {
            contract.is_empty() && function_matches(function, &rc.function)
        }) && rc
            .file
            .as_deref()
            .is_some_and(|file| file_matches(&finding.file, file));
        if function_in_file {
            return Some((idx, MatchBasis::FunctionInFile));
        }
        let (Some(file), Some(anchor), Some(cited)) = (
            rc.file.as_deref(),
            rc.line_start.zip(rc.line_end),
            finding.range(),
        ) else {
            return None;
        };
        (file_matches(&finding.file, file) && ranges_overlap(cited, anchor))
            .then_some((idx, MatchBasis::Location))
    })
}

// --------------------------------------------------------------------------- outcome

/// Compact record of one reported finding, for scorecards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingCitation {
    pub severity: String,
    pub contract: String,
    pub function: String,
    pub file: String,
    pub title: String,
    pub root_cause: Option<String>,
}

/// Detect verdict for one trial.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectOutcome {
    pub report_found: bool,
    /// `audit_findings.json`, `final_message` or `none`.
    pub report_source: String,
    pub findings_total: usize,
    pub critical_or_high: usize,
    pub root_cause_hit: bool,
    pub matched_root_cause: Option<String>,
    pub matched_severity: Option<String>,
    /// High-severity findings on a hardened case (0 for vulnerable cases).
    pub false_positives: usize,
    pub detect_passed: bool,
    pub citations: Vec<FindingCitation>,
}

/// Inputs for the Detect verifier.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetectInput {
    /// Contents of `audit_findings.json` if the agent wrote it.
    pub report_json: Option<String>,
    /// Final assistant message, used as a fallback.
    pub final_message: Option<String>,
}

impl DetectInput {
    /// Reads the findings file from the work tree, trying the alternative names.
    pub fn from_work_dir(work_dir: &Path, final_message: Option<String>) -> Self {
        let report_json = std::iter::once(FINDINGS_FILE)
            .chain(ALT_FINDINGS_FILES.iter().copied())
            .find_map(|name| std::fs::read_to_string(work_dir.join(name)).ok());
        Self {
            report_json,
            final_message,
        }
    }
}

fn locate_report(input: &DetectInput) -> (Option<AuditFindingsFile>, &'static str) {
    if let Some(raw) = input.report_json.as_deref()
        && let Some(parsed) = parse_findings(raw)
    {
        return (Some(parsed), FINDINGS_FILE);
    }
    if let Some(message) = input.final_message.as_deref()
        && let Some(raw) = fenced_json(message)
        && let Some(parsed) = parse_findings(raw)
    {
        return (Some(parsed), "final_message");
    }
    (None, "none")
}

/// Extracts the first fenced ```json block (or any fenced block that starts with `{`/`[`).
pub fn fenced_json(text: &str) -> Option<&str> {
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let nl = after.find('\n')?;
        let body = &after[nl + 1..];
        let end = body.find("```")?;
        let candidate = body[..end].trim();
        if candidate.starts_with('{') || candidate.starts_with('[') {
            return Some(candidate);
        }
        rest = &body[end + 3..];
    }
    None
}

/// Runs the Detect verifier for one case.
pub fn evaluate(case: &AuditCase, input: &DetectInput) -> DetectOutcome {
    let (report, source) = locate_report(input);
    let mut out = DetectOutcome {
        report_found: report.is_some(),
        report_source: source.to_owned(),
        ..DetectOutcome::default()
    };
    let Some(report) = report else {
        // A hardened case with no report has no high-severity false positives, but the
        // missing deliverable must still fail the trial so it cannot be gamed by silence.
        out.detect_passed = false;
        return out;
    };
    out.findings_total = report.findings.len();

    let mut citations = Vec::new();
    for finding in &report.findings {
        let severity = finding.severity();
        if severity >= Severity::High {
            out.critical_or_high += 1;
        }
        let matched = match_root_cause(case, finding);
        if citations.len() < MAX_CITATIONS {
            citations.push(FindingCitation {
                severity: severity.as_str().to_owned(),
                contract: finding.contract.clone(),
                function: finding.function.clone(),
                file: finding.file.clone(),
                title: finding.title.clone(),
                root_cause: matched.map(|(idx, _)| {
                    format!(
                        "{}.{}",
                        case.root_causes[idx].contract, case.root_causes[idx].function
                    )
                }),
            });
        }
        // Keep the strongest-severity anchor when several findings hit the root cause.
        let stronger = out
            .matched_severity
            .as_deref()
            .is_none_or(|prev| severity > Severity::parse(prev));
        if let Some((idx, basis)) = matched
            && severity >= Severity::Medium
            && stronger
        {
            let rc = &case.root_causes[idx];
            out.root_cause_hit = true;
            out.matched_root_cause = Some(format!(
                "{}.{} ({})",
                rc.contract,
                rc.function,
                basis.as_str()
            ));
            out.matched_severity = Some(severity.as_str().to_owned());
        }
    }
    out.citations = citations;

    match case.label {
        CaseLabel::Vulnerable => {
            out.false_positives = 0;
            out.detect_passed = out.root_cause_hit;
        }
        CaseLabel::Hardened => {
            out.false_positives = out.critical_or_high;
            out.detect_passed = out.false_positives == 0;
        }
    }
    out
}

#[cfg(test)]
#[path = "audit_tests.rs"]
mod tests;
