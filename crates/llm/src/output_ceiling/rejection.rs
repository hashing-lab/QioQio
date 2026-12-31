//! Transport-neutral classification of a provider rejection.
//!
//! Given only the HTTP status and the words the server used, this tells an output-cap
//! rejection (`max_tokens` too large) apart from an input-window rejection
//! (`context_length_exceeded`), extracts whatever limit the server spelled out, and
//! recognizes a response body whose tool call was cut off by the output ceiling.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

/// HTTP statuses providers use for request-shape rejections.
pub const REJECTION_STATUSES: &[u16] = &[400, 413, 422];

/// HTTP 402 Payment Required can carry an explicit affordable `max_tokens` cap on
/// credit-reserving gateways (e.g. `"fewer max_tokens ... can only afford 9518"`).
pub const CREDIT_CAP_STATUS: u16 = 402;

const CONTEXT_MARKERS: &[&str] = &[
    "context_length_exceeded",
    "context length",
    "context window",
    "context limit",
    "context size",
    "context of",
    "maximum context",
    "max context",
    "prompt is too long",
    "prompt too long",
    "too many tokens",
    "exceeds the context",
    "input length and",
];

const OUTPUT_MARKERS: &[&str] = &[
    "max_tokens",
    "max_completion_tokens",
    "max_output_tokens",
    "maxoutputtokens",
    "num_predict",
    "max tokens",
    "max output",
    "output token",
    "output_token",
    "completion token",
    "output limit",
    "output_limit",
];

/// Why the server refused a request, as far as the ceiling manager cares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// The single-response output cap was too large.
    OutputLimit {
        /// Upper bound the server spelled out, always strictly below the rejected value.
        declared: Option<u32>,
    },
    /// HTTP 402 payment/credit rejection where the server explicitly named an affordable
    /// `max_tokens` bound (`>= MIN_HEADROOM_TOKENS` and strictly below `rejected`).
    /// Handled as a transient per-request clamp without locking a permanent `hard_cap`.
    CreditOutputLimit {
        declared: u32,
    },
    /// The total input window was exceeded.
    ContextLength {
        window: Option<u64>,
        input_tokens: Option<u64>,
    },
}

fn parse_count(raw: &str) -> Option<u64> {
    raw.chars()
        .filter(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

static RE_SUM_GT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d[\d_,]*)\s*\+\s*(\d[\d_,]*)\s*>\s*(\d[\d_,]*)").expect("valid regex")
});
static RE_WINDOW_EXPLICIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"in (?:the )?context\s*\(\s*(\d[\d_,]*)\s*(?:tokens?)?\s*\)|(\d[\d_,]*)\s*-\s*token\s+context",
    )
    .expect("valid regex")
});
static RE_WINDOW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:maximum context length|context length|context window|context limit|context size|context of|token limit)([^0-9\n]{0,40}?)(\d[\d_,]*)",
    )
    .expect("valid regex")
});
static RE_INPUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:resulted in|input length of|input of)[^0-9\n]{0,20}?(\d[\d_,]*)|(\d[\d_,]*)\s*(?:tokens?\s*)?(?:in|for) the (?:messages|prompt|input)|(?:the\s+)?prompt\s*\(\s*(\d[\d_,]*)\s*tokens?\s*\)",
    )
    .expect("valid regex")
});

/// Classifies a rejection body. `rejected` is the output cap we asked for (`None` when the
/// field was omitted); it only filters which numbers may count as a declared bound.
pub fn classify_rejection(status: u16, text: &str, rejected: Option<u32>) -> Option<Rejection> {
    if status == CREDIT_CAP_STATUS {
        let rejected_cap = rejected?;
        let lower = text.to_ascii_lowercase();
        if !OUTPUT_MARKERS.iter().any(|m| lower.contains(m)) {
            return None;
        }
        let declared = declared_output_bound(&lower, rejected_cap)?;
        if u64::from(declared) < super::math::MIN_HEADROOM_TOKENS {
            return None;
        }
        return Some(Rejection::CreditOutputLimit { declared });
    }
    if !REJECTION_STATUSES.contains(&status) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if CONTEXT_MARKERS.iter().any(|m| lower.contains(m)) {
        // `input + max_tokens > window` (Anthropic) names all three numbers at once.
        let (mut window, mut input) = (None, None);
        if let Some(caps) = RE_SUM_GT.captures(&lower) {
            input = caps.get(1).and_then(|c| parse_count(c.as_str()));
            window = caps.get(3).and_then(|c| parse_count(c.as_str()));
        }
        if window.is_none() {
            window = RE_WINDOW_EXPLICIT.captures(&lower).and_then(|c| {
                [1, 2]
                    .into_iter()
                    .find_map(|i| c.get(i).and_then(|m| parse_count(m.as_str())))
            });
        }
        if window.is_none() {
            window = RE_WINDOW.captures_iter(&lower).find_map(|c| {
                let gap = c.get(1).map_or("", |m| m.as_str());
                // Never attribute a prompt/input/request count after a clause cue
                // (e.g. "exceeds the context window: prompt (32935 tokens)") to the window size.
                if ["prompt", "input", "message", "requested", "leaves"]
                    .iter()
                    .any(|bad| gap.contains(bad))
                {
                    return None;
                }
                c.get(2).and_then(|m| parse_count(m.as_str()))
            });
        }
        if input.is_none() {
            input = RE_INPUT.captures(&lower).and_then(|c| {
                [3, 2, 1]
                    .into_iter()
                    .find_map(|i| c.get(i).and_then(|m| parse_count(m.as_str())))
            });
        }
        return Some(Rejection::ContextLength {
            window,
            input_tokens: input,
        });
    }
    if OUTPUT_MARKERS.iter().any(|m| lower.contains(m)) {
        // Without a rejected value (field omitted) any number may be the bound.
        let declared = declared_output_bound(&lower, rejected.unwrap_or(u32::MAX));
        return Some(Rejection::OutputLimit { declared });
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Num(u64),
    Word(String),
    Punct(String),
}

fn tokenize(lower: &str) -> Vec<Tok> {
    let chars: Vec<char> = lower.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            toks.push(Tok::Punct("\n".to_owned()));
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() {
            let start = i;
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_digit()
                    || ((chars[j] == '_' || chars[j] == ',')
                        && chars.get(j + 1).is_some_and(char::is_ascii_digit)))
            {
                j += 1;
            }
            // Digits glued to letters belong to an identifier (`gpt-4o`, `v2`), not a count.
            let glued = chars.get(j).is_some_and(|next| next.is_alphanumeric())
                || (start > 0 && chars[start - 1].is_alphanumeric());
            let end = if glued {
                chars[j..]
                    .iter()
                    .position(|n| !n.is_alphanumeric())
                    .map_or(chars.len(), |p| j + p)
            } else {
                j
            };
            let text: String = chars[start..end].iter().collect();
            let tok = if glued {
                Tok::Word(text)
            } else {
                match parse_count(&text) {
                    Some(n) => Tok::Num(n),
                    None => Tok::Word(text),
                }
            };
            toks.push(tok);
            i = end;
        } else if c.is_alphanumeric() || c == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            toks.push(Tok::Word(chars[start..i].iter().collect()));
        } else if "<>=≤!~".contains(c) {
            let start = i;
            i += 1;
            while i < chars.len() && "<>=≤!~".contains(chars[i]) {
                i += 1;
            }
            toks.push(Tok::Punct(chars[start..i].iter().collect()));
        } else {
            toks.push(Tok::Punct(c.to_string()));
            i += 1;
        }
    }
    toks
}

/// Words after which a number is an upper bound rather than the value we sent.
const BOUND_WORDS: &[&str] = &[
    "maximum",
    "max",
    "limit",
    "limited",
    "exceed",
    "exceeds",
    "exceeded",
    "than",
    "most",
    "above",
    "allowed",
    "supports",
    "upper",
    "cap",
    "only",
    "afford",
    "beyond",
];
const BOUND_BIGRAMS: &[(&str, &str)] = &[
    ("at", "most"),
    ("up", "to"),
    ("no", "more"),
    ("no", "greater"),
    ("greater", "than"),
    ("less", "than"),
];
const SENTENCE_END: &[&str] = &[".", ";", "!", "?", "\n"];

fn word_at(toks: &[Tok], idx: usize) -> Option<&str> {
    match toks.get(idx)? {
        Tok::Word(w) => Some(w.as_str()),
        _ => None,
    }
}

fn follows_bound_cue(toks: &[Tok], idx: usize) -> bool {
    if idx == 0 {
        return false;
    }
    // Ranges: "between A and B" and "[A, B]" both name B as the bound.
    if idx >= 3 {
        let and_form = word_at(toks, idx - 1) == Some("and")
            && matches!(toks[idx - 2], Tok::Num(_))
            && word_at(toks, idx - 3) == Some("between");
        let bracket_form = matches!(&toks[idx - 1], Tok::Punct(p) if p == ",")
            && matches!(toks[idx - 2], Tok::Num(_))
            && matches!(&toks[idx - 3], Tok::Punct(p) if p == "[");
        if and_form || bracket_form {
            return true;
        }
    }
    let start = idx.saturating_sub(10);
    let mut j = idx - 1;
    loop {
        match &toks[j] {
            Tok::Num(_) => return false,
            Tok::Punct(p) if SENTENCE_END.contains(&p.as_str()) => return false,
            Tok::Punct(p) if matches!(p.as_str(), "<=" | ">" | "≤") => return true,
            Tok::Word(w) => {
                if BOUND_WORDS.contains(&w.as_str()) {
                    return true;
                }
                if let Some(prev) = j.checked_sub(1).and_then(|p| word_at(toks, p))
                    && BOUND_BIGRAMS.contains(&(prev, w.as_str()))
                {
                    return true;
                }
            }
            _ => {}
        }
        if j == start {
            return false;
        }
        j -= 1;
    }
}

/// `true` when the number at `idx` is the lower end of a range (`[16, 24576]`,
/// `1 and 4096`, `16 to 24576`, `16-24576`) and therefore not the bound itself.
fn is_range_start(toks: &[Tok], idx: usize) -> bool {
    let sep_ok = match toks.get(idx + 1) {
        Some(Tok::Punct(p)) => p == "," || p == "-",
        Some(Tok::Word(w)) => w == "and" || w == "to",
        _ => false,
    };
    sep_ok && matches!(toks.get(idx + 2), Some(Tok::Num(_)))
}

/// Extracts the output cap the server says it accepts, if it names one below `rejected`.
pub fn declared_output_bound(lower: &str, rejected: u32) -> Option<u32> {
    let toks = tokenize(lower);
    toks.iter().enumerate().find_map(|(idx, tok)| match tok {
        Tok::Num(n)
            if *n > 0
                && *n < u64::from(rejected)
                && !is_range_start(&toks, idx)
                && follows_bound_cue(&toks, idx) =>
        {
            u32::try_from(*n).ok()
        }
        _ => None,
    })
}

/// A tool call the server reported as cut off by the output ceiling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TruncatedCall {
    pub call_id: String,
    pub name: String,
}

fn non_empty(s: &Value) -> Option<String> {
    s.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Lists the tool calls of a response body that ended on the output ceiling, for the
/// OpenAI chat, OpenAI Responses, Anthropic and Gemini non-stream shapes.
pub fn truncated_tool_calls(body: &Value) -> Option<Vec<TruncatedCall>> {
    let mut calls = Vec::new();
    if let Some(choices) = body.get("choices").and_then(Value::as_array) {
        for choice in choices {
            if choice.get("finish_reason").and_then(Value::as_str) == Some("length")
                && let Some(tool_calls) = choice
                    .pointer("/message/tool_calls")
                    .and_then(Value::as_array)
            {
                for tc in tool_calls {
                    calls.push(TruncatedCall {
                        call_id: non_empty(&tc["id"]).unwrap_or_default(),
                        name: non_empty(&tc["function"]["name"]).unwrap_or_default(),
                    });
                }
            }
        }
    }
    if body.get("stop_reason").and_then(Value::as_str) == Some("max_tokens")
        && let Some(content) = body.get("content").and_then(Value::as_array)
    {
        for block in content {
            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                calls.push(TruncatedCall {
                    call_id: non_empty(&block["id"]).unwrap_or_default(),
                    name: non_empty(&block["name"]).unwrap_or_default(),
                });
            }
        }
    }
    if body
        .pointer("/incomplete_details/reason")
        .and_then(Value::as_str)
        == Some("max_output_tokens")
        && let Some(output) = body.get("output").and_then(Value::as_array)
    {
        for item in output {
            if item.get("type").and_then(Value::as_str) == Some("function_call") {
                calls.push(TruncatedCall {
                    call_id: non_empty(&item["call_id"]).unwrap_or_default(),
                    name: non_empty(&item["name"]).unwrap_or_default(),
                });
            }
        }
    }
    if body
        .pointer("/candidates/0/finishReason")
        .and_then(Value::as_str)
        == Some("MAX_TOKENS")
        && let Some(parts) = body.pointer("/candidates/0/content/parts").and_then(Value::as_array)
    {
        for (index, part) in parts.iter().enumerate() {
            if let Some(name) = non_empty(&part["functionCall"]["name"]) {
                calls.push(TruncatedCall {
                    call_id: format!("truncated-{index}"),
                    name,
                });
            }
        }
    }
    (!calls.is_empty()).then_some(calls)
}

/// Best-effort `(input_tokens, output_tokens)` from a response body we could not parse
/// into a normal response, so the ceiling still counts against the session budget.
pub fn usage_from_body(body: &Value) -> (u64, u64) {
    let usage = body.get("usage");
    let pick = |keys: &[&str]| -> u64 {
        keys.iter().find_map(|k| usage.and_then(|u| u.get(k)).and_then(Value::as_u64))
            .unwrap_or(0)
    };
    (
        pick(&["prompt_tokens", "input_tokens"]),
        pick(&["completion_tokens", "output_tokens"]),
    )
}
