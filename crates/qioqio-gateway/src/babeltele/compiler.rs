//! Deterministic BabelTele (BT-Spec v1.0) omnilingual compiler and Hard Anchor Lock.
//!
//! Only processes natural-language prose segments; skips code blocks, structured JSON,
//! credentials, already-BabelTele text, and any segment that fails the fail-closed
//! Hard Anchor verification or achieves no token savings.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

/// Compiler implementation version (part of cache key).
pub const COMPILER_VERSION: &str = "bt-rust-v1";
/// Compression rule/prompt version (part of cache key).
pub const COMPRESSION_PROMPT_VERSION: &str = "bt-rule-v1";
/// Compressor model version (deterministic rule compiler; part of cache key).
pub const COMPRESSOR_MODEL_VERSION: &str = "deterministic-v1";
/// Compression boundary/policy version (part of cache key).
pub const POLICY_VERSION: &str = "bt-policy-v1";

/// Detected natural surface language for `@out=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserLanguage {
    ZhCn,
    EnUs,
}

impl UserLanguage {
    #[must_use]
    pub fn as_tag(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
        }
    }
}

/// Static reason code explaining why a segment or request was skipped.
///
/// NOTE: None of these codes contain banned FlowRecord substrings
/// (`prompt`, `authorization`, `cookie`, `apiKey`, `body`, `system`, `messages`, `token`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkipReason {
    EmptyOrTrivial,
    AlreadyBabelTele,
    CodeOrSource,
    StructuredOutput,
    CredentialDetected,
    LatestUserTurn,
    RoleProtected,
    ToolSchemaOrCall,
    ToolResultBlock,
    ThinkingProtected,
    NonTextContent,
    CacheBoundary,
    HardAnchorFailed,
    NoSavings,
    SpilledLargePayload,
    UnsupportedAdapter,
}

impl SkipReason {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::EmptyOrTrivial => "empty_or_trivial",
            Self::AlreadyBabelTele => "already_babeltele",
            Self::CodeOrSource => "code_or_source",
            Self::StructuredOutput => "structured_output",
            Self::CredentialDetected => "credential_detected",
            Self::LatestUserTurn => "latest_user_turn",
            Self::RoleProtected => "role_protected",
            Self::ToolSchemaOrCall => "tool_schema_or_call",
            Self::ToolResultBlock => "tool_result_block",
            Self::ThinkingProtected => "thinking_protected",
            Self::NonTextContent => "non_text_content",
            Self::CacheBoundary => "cache_boundary",
            Self::HardAnchorFailed => "hard_anchor_failed",
            Self::NoSavings => "no_savings",
            Self::SpilledLargePayload => "spilled_large_payload",
            Self::UnsupportedAdapter => "unsupported_adapter",
        }
    }
}

/// Outcome of compiling a single text segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileOutcome {
    Compressed,
    Skipped(SkipReason),
    FallbackHardAnchor,
}

/// Hard-anchor item extracted from source text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HardAnchor {
    pub raw: String,
    pub alt: Option<String>,
}

/// Audit result of verifying that all hard anchors, negations, and key conditions survive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HardAnchorAudit {
    pub passed: bool,
    pub total_anchors: u32,
    pub preserved_anchors: u32,
    pub missing_anchors: Vec<String>,
    pub negation_preserved: bool,
    pub condition_preserved: bool,
}

/// Compilation output for one text segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileResult {
    pub text: String,
    pub outcome: CompileOutcome,
    pub original_tokens: u64,
    pub output_tokens: u64,
    pub audit: HardAnchorAudit,
    pub user_language: UserLanguage,
}

static RE_INLINE_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`([^`\n]{1,120})`").expect("inline code regex"));
static RE_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s,，。；;)\x22'`<>]+").expect("url regex"));
static RE_IP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^0-9.])(\d{1,3}(?:\.\d{1,3}){3}(?::\d{2,5})?)").expect("ip regex"));
static RE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:[A-Za-z]:[\\/]|[.~]?/)?[A-Za-z0-9_.-]+(?:[\\/][A-Za-z0-9_.-]+)+|[A-Za-z0-9_-]+\.(?:rs|py|ts|tsx|js|jsx|go|java|json|ya?ml|toml|md|sh|sql|html|css)",
    )
    .expect("path regex")
});
static RE_SEMVER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"v?\d+\.\d+(?:\.\d+)*(?:-[A-Za-z0-9.]+)?").expect("semver regex"));
static RE_NUM_UNIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d+(?:\.\d+)?)\s*(ms|毫秒|秒钟|秒数|秒|s|min|分钟|小时|h|kb|mb|gb|tb|px|%|tok|ms\b)")
        .expect("num unit regex")
});
static RE_CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:sk-ant-[A-Za-z0-9_-]{12,}|sk-[A-Za-z0-9_-]{16,}|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|AIza[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9-]{12,}|eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}|-----BEGIN [A-Z ]*PRIVATE KEY-----|(?i)(?:bearer\s+[A-Za-z0-9._~+/=-]{12,}|(?:api[_-]?key|secret|password|access[_-]?token)\s*[:=]\s*\S{8,}))",
    )
    .expect("credential regex")
});
static RE_TRIVIAL_CHAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?iu)^(?:(?:你好(?:呀|啊|吗)?|您好|嗨|哈喽|早上好|下午好|晚上好|在吗|hi|hello|hey)[，,。！!？?\s]*)*(?:(?:请问(?:一下)?\s*)?(?:你是谁|你叫什么(?:名字)?|你能(?:帮我)?做什么|你有什么功能|介绍一下你自己|测试一下|who are you|what can you do))?[？?！!。，,\s]*$",
    )
    .expect("trivial chat regex")
});
static RE_BT_SECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(?:\s*)#(?:Intent|Plan|Stack|Files|DiagFix|Next)\b").expect("bt section regex")
});
static RE_NEGATION_SRC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:!ban:|!禁止:|!=|不允许|不得|禁止|严禁|切勿|绝不能|不要|不能|不可|别用|不引入|不使用|别引入|没有|缺失|无效|无抖动|不覆盖|(?-u:\b)(?:never|do\s+not|don't|must\s+not|not\s+allowed|disallow(?:ed)?|forbid(?:den)?|prohibit(?:ed)?|without|no\s+[A-Za-z0-9_-]+|missing|invalid)(?-u:\b))",
    )
    .expect("negation src regex")
});
static RE_NEGATION_DST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:!ban:|!禁止:|!=|!(?:[A-Za-z_])|不允许|不得|禁止|严禁|不要|不能|不可|没有|缺失|无效|(?-u:\b)(?:never|not|no|without|forbid|missing|invalid|disallow)(?-u:\b))",
    )
    .expect("negation dst regex")
});
static RE_CONDITION_SRC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:只有|仅允许|仅限|如果|若|超过|上限|优先|否则|(?-u:\b)(?:only|if|when|exceed(?:s)?|max(?:imum)?|cap(?:ped)?|prefer|unless|otherwise)(?-u:\b))",
    )
    .expect("condition src regex")
});
static RE_CONDITION_DST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:only:|only\b|\?|=>|<=|>=|>|<|else|prio|prefer|max|cap|仅|只有|如果|若|超过|上限|优先|否则|\bif\b)",
    )
    .expect("condition dst regex")
});

static CN_FILLERS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"^(?:(?:你好(?:呀|啊|吗)?|您好|嗨|哈喽|早上好|下午好|晚上好|在吗|收到|好的|明白|了解|没问题|当然可以|老哥|兄弟|大佬|亲)[，,。！!、\s]*)+").unwrap(),
        Regex::new(r"(?:请问一下|我想问一下|我想让你帮我|我想让你|能不能帮我|能不能|可不可以帮我|可不可以|麻烦你?(?:帮我)?|劳驾(?:帮我)?|拜托(?:你)?(?:帮我)?|请帮我|(?:请|求)?帮我(?:一下|看下|去)?|给我(?:一下)?|这里再确认一下|再次确认一下|我们已经确认过|之前沟通中已经确认|我们前面讨论并确认了)[，,：:、\s]*").unwrap(),
        Regex::new(r"[，,。！!、~～\s]*(?:非常感谢|万分感谢|太感谢了|谢谢(?:你|啦|啊|哈)?|感激不尽|辛苦了|如有需要请随时告诉我)[，,。！!、~～\s]*$").unwrap(),
        Regex::new(r"(?:呃+|嗯+|那个啥|就是说|怎么说呢|其实吧|说白了就是)[，,、\s]*").unwrap(),
    ]
});

static EN_FILLERS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?iu)^(?:(?:hi|hello|hey|sure|understood|got\s+it|certainly|of\s+course)(?:\s+(?:there|buddy|friend|team|everyone))?[,!.: \t]*)+").unwrap(),
        Regex::new(r"(?iu)\b(?:could\s+you\s+(?:please\s+|kindly\s+)?|would\s+you\s+(?:please\s+|kindly\s+)?|can\s+you\s+(?:please\s+)?|please\s+(?:kindly\s+)?|i\s+would\s+(?:really\s+)?appreciate\s+it\s+if\s+you\s+could\s+|i\s+need\s+you\s+to\s+|i\s+want\s+you\s+to\s+|to\s+confirm\s+again[,:\s]*|as\s+we\s+agreed\s+earlier[,:\s]*|let\s+me\s+summarize\s+(?:our\s+)?(?:requirements|constraints)[,:\s]*)(?:help\s+me\s+(?:to\s+)?)?").unwrap(),
        Regex::new(r"(?iu)[,\s]*(?:thank\s+you\s+so\s+much|thanks\s+a\s+lot|many\s+thanks|thanks\s+in\s+advance|thank\s+you|thanks|let\s+me\s+know\s+if\s+you\s+need\s+anything\s+else)[.!~\s]*$").unwrap(),
    ]
});

static REWRITES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        // Negations & prohibitions
        (Regex::new(r"(?:千万不要|绝对不要|严禁使用|严禁|禁止使用|禁止|切勿|绝不能|不允许|不得|不要使用|不要用|不能用|别用|不使用|不引入|不使用任何)").unwrap(), "!ban:"),
        (Regex::new(r"(?iu)\b(?:strictly\s+|absolutely\s+)?(?:do\s+not|don't|must\s+not|never|not\s+allowed\s+to|disallow(?:ed)?|forbid(?:den)?|prohibit(?:ed)?)\s+(?:use|using|add|adding|introduce|introducing|retry|retrying)?\s*").unwrap(), "!ban:"),
        (Regex::new(r"(?iu)\bwithout\s+(?:any\s+)?").unwrap(), "!ban:"),
        (Regex::new(r"(?iu)\bno\s+(random\s+jitter|jitter|3rd[- ]party|third[- ]party|external)").unwrap(), "!ban:$1"),
        // Exclusivity & conditionals
        (Regex::new(r"(?:只有|仅允许|仅限|只允许)").unwrap(), "only:"),
        (Regex::new(r"(?iu)\bonly\s+(?:allow(?:ed)?\s+(?:to\s+)?|the\s+following\s+)?").unwrap(), "only:"),
        (Regex::new(r"(?:如果出现|如果存在|如果发生|如果遇到|如果|若是|当存在)").unwrap(), "?"),
        (Regex::new(r"(?iu)\b(?:if|when)\s+(?:there\s+is\s+|a\s+|an\s+|the\s+)?").unwrap(), "?"),
        (Regex::new(r"(?:否则|不然)").unwrap(), "else=>"),
        (Regex::new(r"(?iu)\botherwise\b").unwrap(), "else=>"),
        (Regex::new(r"(?:那么就?|则(?:需要|必须|应当|直接)?|然后(?:再)?|最后(?:再)?)").unwrap(), "=>"),
        (Regex::new(r"(?:优先使用(?:它)?|优先采用)").unwrap(), "prio"),
        (Regex::new(r"(?iu)\bprefer(?:ably)?\s+(?:use\s+|using\s+)?").unwrap(), "prio "),
        (Regex::new(r"(?:缺失或无效|不存在或无效|无效或缺失)").unwrap(), "missing|invalid"),
        (Regex::new(r"(?:限制为|截断为|上限为|封顶为|不超过|最多为?)").unwrap(), "<="),
        (Regex::new(r"(?:最大退避(?:时间)?(?:为|是)?|最大间隔(?:为|是)?)").unwrap(), "max_backoff="),
        (Regex::new(r"(?:默认指数退避(?:从)?|指数退避(?:从)?)").unwrap(), "exp_backoff "),
        (Regex::new(r"(?:后续依次为|之后依次为|接下来依次为)").unwrap(), "next="),
        (Regex::new(r"(?:以此类推)").unwrap(), ".."),
        (Regex::new(r"(?:大于等于|不少于|不低于|至少为?)").unwrap(), ">="),
        (Regex::new(r"(?:小于等于|不高于)").unwrap(), "<="),
        (Regex::new(r"(?:超过)").unwrap(), ">"),
        (Regex::new(r"(?:不等于)").unwrap(), "!="),
        // Domain shorthand & connectors
        (Regex::new(r"(?:第三方(?:依赖库?|库|包|组件))").unwrap(), "3rd_party_deps"),
        (Regex::new(r"(?iu)\b(?:third[- ]party|external)\s+(?:dependencies|libraries|libs|packages|crates)\b").unwrap(), "3rd_party_deps"),
        (Regex::new(r"(?:随机\s*Jitter|随机抖动|抖动)").unwrap(), "jitter"),
        (Regex::new(r"(?:可重试(?:的)?状态码|重试状态码)").unwrap(), "retry_status"),
        (Regex::new(r"(?:状态码)").unwrap(), "status"),
        (Regex::new(r"(?:单元测试(?:用例)?)").unwrap(), "utest"),
        (Regex::new(r"(?iu)\bunit\s+tests?(?:\s+cases?)?\b").unwrap(), "utest"),
        (Regex::new(r"(?:只用标准库|仅使用标准库|纯标准库)").unwrap(), "+stdlib_only"),
        (Regex::new(r"(?iu)\bexponential\s+backoff\b").unwrap(), "exp_backoff"),
        (Regex::new(r"(?:可以重试|允许重试|属于可重试)").unwrap(), "retryable"),
        (Regex::new(r"(?:重试)").unwrap(), "retry"),
        (Regex::new(r"\s*(?:毫秒)").unwrap(), "ms"),
        (Regex::new(r"\s*(?:秒数|秒钟|秒)").unwrap(), "s"),
        (Regex::new(r"(?:并且(?:还要|需要)?|同时(?:还要|需要)?|而且(?:还要)?|以及)").unwrap(), "&"),
        (Regex::new(r"(?:或者|或是)").unwrap(), "|"),
        (Regex::new(r"(?:开始)").unwrap(), "start"),
        (Regex::new(r"(?:在当前(?:工作区|目录|项目)(?:下|中|里)?)").unwrap(), "@cwd "),
        (Regex::new(r"(?iu)\bin\s+the\s+current\s+(?:workspace|directory|project)\b").unwrap(), "@cwd "),
        (Regex::new(r"(?iu)\b(?:a|an|the)\b\s+").unwrap(), ""),
        (Regex::new(r"(?iu)\bin\s+order\s+to\b").unwrap(), "to"),
    ]
});

/// Detect user's primary surface language (`zh-CN` vs `en-US`) while ignoring inline code and URLs.
#[must_use]
pub fn detect_user_language(raw_text: &str) -> UserLanguage {
    let without_code = RE_INLINE_CODE.replace_all(raw_text, " ");
    let prose = RE_URL.replace_all(&without_code, " ");
    let mut cjk_count = 0usize;
    let mut latin_count = 0usize;
    for ch in prose.chars() {
        if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            cjk_count += 1;
        } else if ch.is_ascii_alphabetic() {
            latin_count += 1;
        }
    }
    if cjk_count >= 2 {
        UserLanguage::ZhCn
    } else if cjk_count == 0 && latin_count >= 2 {
        UserLanguage::EnUs
    } else if cjk_count >= 1 && latin_count < 8 {
        UserLanguage::ZhCn
    } else if latin_count >= 2 {
        UserLanguage::EnUs
    } else {
        UserLanguage::ZhCn
    }
}

/// Fast deterministic BPE token estimator calibrated to `babeltele.ts` `estimateBabelTokens`.
/// Explicitly an estimate (labeled `UsageQuality::Estimated` when reported).
#[must_use]
pub fn estimate_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let bytes = text.as_bytes();
    let chars: Vec<char> = text.chars().collect();
    let mut tokens: f64 = 0.0;
    let mut i = 0usize;
    let _ = bytes;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ' ' || ch == '\t' || ch == '\n' || ch == '\r' {
            if ch == '\n' {
                tokens += 0.35;
            }
            i += 1;
            continue;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            let mut run = 0usize;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                run += 1;
                i += 1;
            }
            tokens += ((run as f64) / 4.2).ceil().max(1.0);
            continue;
        }
        if ch.is_ascii_graphic() {
            let mut op_run = 0usize;
            while i < chars.len()
                && chars[i].is_ascii_graphic()
                && !(chars[i].is_ascii_alphanumeric() || chars[i] == '_')
            {
                op_run += 1;
                i += 1;
            }
            tokens += ((op_run as f64) / 2.2).ceil().max(1.0);
            continue;
        }
        let code = ch as u32;
        if (0x4e00..=0x9fff).contains(&code)
            || (0x3000..=0x303f).contains(&code)
            || (0xff00..=0xffef).contains(&code)
        {
            tokens += 1.35;
        } else {
            tokens += 2.4;
        }
        i += 1;
    }
    (tokens.round() as u64).max(1)
}

/// Detect whether text already uses BabelTele shorthand/protocol tags.
#[must_use]
pub fn looks_like_babeltele(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("#BT")
        || trimmed.starts_with("#Task")
        || trimmed.starts_with("#Chat[")
        || trimmed.starts_with("#SubTask")
        || trimmed.starts_with("#SubReport")
        || trimmed.starts_with("[SMFT-T1]")
        || RE_BT_SECTION.is_match(trimmed)
}

/// Detect potential credentials / API keys / secrets that MUST NEVER be rewritten or cached.
#[must_use]
pub fn contains_credential(text: &str) -> bool {
    RE_CREDENTIAL.is_match(text)
}

/// Detect fenced code blocks, raw JSON payloads, or multi-line source code snippets.
#[must_use]
pub fn is_code_or_structured(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.contains("```") {
        return true;
    }
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
    {
        return true;
    }
    let mut code_lines = 0usize;
    for line in trimmed.lines() {
        let l = line.trim_start();
        let looks_like_code = l.starts_with("pub fn ")
            || l.starts_with("fn ")
            || l.starts_with("pub struct ")
            || l.starts_with("struct ")
            || l.starts_with("enum ")
            || l.starts_with("impl ")
            || l.starts_with("def ")
            || l.starts_with("async def ")
            || l.starts_with("class ")
            || l.starts_with("import ")
            || l.starts_with("export ")
            || l.starts_with("function ")
            || l.starts_with("#include ")
            || l.starts_with("package ")
            || ((l.starts_with("let ") || l.starts_with("const ") || l.starts_with("return "))
                && (l.ends_with(';') || l.ends_with('{')));
        if looks_like_code {
            code_lines += 1;
            if code_lines >= 2 {
                return true;
            }
        }
    }
    false
}

/// Extract ASCII identifiers / numeric anchors using true ASCII word boundaries
/// (immune to Rust `regex` Unicode `\b` matching between CJK and ASCII).
fn extract_ascii_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_ascii_alphanumeric() || ch == '_' {
            let start = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric()
                    || chars[i] == '_'
                    || (chars[i] == '-'
                        && i + 1 < chars.len()
                        && chars[i + 1].is_ascii_alphanumeric()))
            {
                i += 1;
            }
            let tok: String = chars[start..i].iter().collect();
            // Include `()` call suffix if immediately present.
            if i + 1 < chars.len() && chars[i] == '(' && chars[i + 1] == ')' {
                out.push(format!("{tok}()"));
                i += 2;
            } else {
                out.push(tok);
            }
        } else {
            i += 1;
        }
    }
    out
}

fn is_significant_identifier(tok: &str) -> bool {
    if tok.ends_with("()") {
        return true;
    }
    if tok.contains('_') && tok.len() >= 3 {
        return true;
    }
    if tok.contains('-') && tok.chars().any(|c| c.is_ascii_uppercase()) {
        return true;
    }
    let upper_count = tok.chars().filter(|c| c.is_ascii_uppercase()).count();
    let has_lower = tok.chars().any(|c| c.is_ascii_lowercase());
    let all_upper_or_digit = tok
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    let starts_lower_camel = tok
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase())
        && upper_count >= 1;
    // Mixed-case identifier (camelCase / multi-word PascalCase) or all-caps protocol constant (>=2 chars),
    // avoiding false positives on ordinary TitleCase prose words ("Could", "Thanks").
    (upper_count >= 2 && has_lower && tok.len() >= 3)
        || starts_lower_camel
        || (all_upper_or_digit && upper_count >= 1 && tok.len() >= 2)
}

fn is_numeric_token(tok: &str) -> bool {
    let trimmed = tok.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit())
}

/// Extract Tier-1 hard anchors that must survive compression verbatim (or with exact unit synonym).
#[must_use]
pub fn extract_hard_anchors(source: &str) -> Vec<HardAnchor> {
    let mut seen = HashSet::new();
    let mut anchors = Vec::new();
    let mut push = |raw: String, alt: Option<String>| {
        let key = raw.trim().to_string();
        if key.is_empty() {
            return;
        }
        if seen.insert(key.clone()) {
            anchors.push(HardAnchor { raw: key, alt });
        }
    };

    for cap in RE_INLINE_CODE.captures_iter(source) {
        if let Some(m) = cap.get(1) {
            push(m.as_str().trim().to_string(), None);
        }
    }
    for m in RE_URL.find_iter(source) {
        push(m.as_str().to_string(), None);
    }
    for cap in RE_IP.captures_iter(source) {
        if let Some(m) = cap.get(1) {
            push(m.as_str().to_string(), None);
        }
    }
    for m in RE_PATH.find_iter(source) {
        push(m.as_str().to_string(), None);
    }
    for m in RE_SEMVER.find_iter(source) {
        push(m.as_str().to_string(), None);
    }
    for cap in RE_NUM_UNIT.captures_iter(source) {
        let num = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let unit = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let exact = cap.get(0).map(|m| m.as_str()).unwrap_or("").to_string();
        let alt = match unit {
            "秒" | "秒钟" | "秒数" => Some(format!("{num}s")),
            "毫秒" => Some(format!("{num}ms")),
            "分钟" => Some(format!("{num}min")),
            "小时" => Some(format!("{num}h")),
            _ => None,
        };
        push(exact, alt);
    }
    for tok in extract_ascii_tokens(source) {
        if is_significant_identifier(&tok) || is_numeric_token(&tok) {
            push(tok, None);
        }
    }
    anchors
}

/// Verify that all extracted hard anchors, negation polarity, and key conditional bounds survive.
#[must_use]
pub fn verify_hard_anchors(source: &str, compiled: &str) -> HardAnchorAudit {
    let anchors = extract_hard_anchors(source);
    let mut preserved = 0u32;
    let mut missing = Vec::new();

    for anchor in &anchors {
        let ok = compiled.contains(&anchor.raw)
            || anchor
                .alt
                .as_ref()
                .is_some_and(|alt| compiled.contains(alt));
        if ok {
            preserved += 1;
        } else {
            missing.push(anchor.raw.clone());
        }
    }

    let src_has_neg = RE_NEGATION_SRC.is_match(source);
    let dst_has_neg = RE_NEGATION_DST.is_match(compiled);
    let negation_preserved = if src_has_neg {
        dst_has_neg
    } else {
        !compiled.contains("!ban:")
    };

    let src_has_cond = RE_CONDITION_SRC.is_match(source);
    let dst_has_cond = RE_CONDITION_DST.is_match(compiled);
    let condition_preserved = !src_has_cond || dst_has_cond;

    let passed = missing.is_empty() && negation_preserved && condition_preserved;

    HardAnchorAudit {
        passed,
        total_anchors: anchors.len() as u32,
        preserved_anchors: preserved,
        missing_anchors: missing,
        negation_preserved,
        condition_preserved,
    }
}

fn normalize_clause_key(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '，' | '。' | '；' | ',' | '.' | ';' | '|' | '、'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Deduplicate repeated lines/sentences within a segment while keeping first occurrence order.
fn deduplicate_intra_segment_clauses(text: &str) -> String {
    let mut seen = HashSet::new();
    let mut kept_lines = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut kept_sentences = Vec::new();
        for part in trimmed.split_inclusive(&['。', '！', '？', ';', '；'][..]) {
            let clean = part.trim();
            if clean.is_empty() {
                continue;
            }
            let key = normalize_clause_key(clean);
            if key.chars().count() >= 8 && !seen.insert(key) {
                continue;
            }
            kept_sentences.push(clean);
        }
        if !kept_sentences.is_empty() {
            kept_lines.push(kept_sentences.join(" "));
        }
    }
    if kept_lines.is_empty() {
        text.trim().to_string()
    } else {
        kept_lines.join("\n")
    }
}

/// Compile a single eligible natural-language text segment into BabelTele shorthand.
///
/// Fail-closed: if the segment is unsafe, unsupported, fails Hard Anchor Lock, or does not
/// actually reduce estimated tokens, returns the exact original `raw` string untouched.
#[must_use]
pub fn compile_segment(raw: &str) -> CompileResult {
    let trimmed = raw.trim();
    let user_language = detect_user_language(trimmed);
    let original_tokens = estimate_tokens(raw);

    let skip = |reason: SkipReason| CompileResult {
        text: raw.to_string(),
        outcome: CompileOutcome::Skipped(reason),
        original_tokens,
        output_tokens: original_tokens,
        audit: HardAnchorAudit {
            passed: true,
            total_anchors: 0,
            preserved_anchors: 0,
            missing_anchors: Vec::new(),
            negation_preserved: true,
            condition_preserved: true,
        },
        user_language,
    };

    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || RE_TRIVIAL_CHAT.is_match(trimmed)
        || trimmed.chars().count() < 12
    {
        return skip(SkipReason::EmptyOrTrivial);
    }
    if looks_like_babeltele(trimmed) {
        return skip(SkipReason::AlreadyBabelTele);
    }
    if contains_credential(trimmed) {
        return skip(SkipReason::CredentialDetected);
    }
    if is_code_or_structured(trimmed) {
        return skip(SkipReason::CodeOrSource);
    }

    // 1. Protect inline code spans & URLs before any rule rewriting.
    let mut protected: Vec<String> = Vec::new();
    let mut working = RE_INLINE_CODE
        .replace_all(trimmed, |caps: &regex::Captures<'_>| {
            let idx = protected.len();
            protected.push(caps[0].to_string());
            format!("__BTCODE_{idx}__")
        })
        .into_owned();
    working = RE_URL
        .replace_all(&working, |caps: &regex::Captures<'_>| {
            let idx = protected.len();
            protected.push(caps[0].to_string());
            format!("__BTCODE_{idx}__")
        })
        .into_owned();

    // 2. Intra-segment deduplication of repeated sentences/lines.
    working = deduplicate_intra_segment_clauses(&working);

    // 3. Strip CN/EN conversational fillers.
    for re in CN_FILLERS.iter() {
        working = re.replace_all(&working, "").into_owned();
    }
    for re in EN_FILLERS.iter() {
        working = re.replace_all(&working, "").into_owned();
    }

    // 4. Apply omnilingual semantic collapse rules.
    for (re, repl) in REWRITES.iter() {
        working = re.replace_all(&working, *repl).into_owned();
    }

    // 5. Collapse Chinese structural particles & verbose punctuation.
    static RE_CN_PARTICLES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:的|地|得|了|把|将|个|项|份|一下)").unwrap());
    static RE_COMMA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[，、；,]+").unwrap());
    static RE_PERIOD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[。！？\n]+").unwrap());
    static RE_SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]{2,}").unwrap());
    static RE_PIPE_TRIM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\s*[;|]\s*){2,}").unwrap());
    static RE_OP_SPACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s*(=>|<=|>=|!=|&)\s*").unwrap());
    static RE_EDGE_PUNCT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[;|,\s]+|[;|,\s]+$").unwrap());

    working = RE_CN_PARTICLES.replace_all(&working, "").into_owned();
    working = working.replace('（', "(").replace('）', ")");
    working = RE_COMMA.replace_all(&working, ";").into_owned();
    working = RE_PERIOD.replace_all(&working, "|").into_owned();
    working = RE_OP_SPACE.replace_all(&working, "$1").into_owned();
    working = RE_PIPE_TRIM.replace_all(&working, "|").into_owned();
    working = RE_SPACES.replace_all(&working, " ").into_owned();
    working = RE_EDGE_PUNCT.replace_all(&working, "").into_owned();

    // 6. Restore protected inline code spans / URLs verbatim.
    for (idx, literal) in protected.iter().enumerate() {
        let placeholder = format!("__BTCODE_{idx}__");
        working = working.replace(&placeholder, literal);
    }

    if working.trim().is_empty() {
        return skip(SkipReason::NoSavings);
    }

    let candidate = format!("#BT {}", working.trim());
    let audit = verify_hard_anchors(trimmed, &candidate);
    if !audit.passed {
        return CompileResult {
            text: raw.to_string(),
            outcome: CompileOutcome::FallbackHardAnchor,
            original_tokens,
            output_tokens: original_tokens,
            audit,
            user_language,
        };
    }

    let output_tokens = estimate_tokens(&candidate);
    if output_tokens >= original_tokens {
        return CompileResult {
            text: raw.to_string(),
            outcome: CompileOutcome::Skipped(SkipReason::NoSavings),
            original_tokens,
            output_tokens: original_tokens,
            audit,
            user_language,
        };
    }

    CompileResult {
        text: candidate,
        outcome: CompileOutcome::Compressed,
        original_tokens,
        output_tokens,
        audit,
        user_language,
    }
}

/// Build the compact Mode A system instruction instructing the upstream model to read `#BT`
/// historical shorthand and reply naturally in `lang`.
#[must_use]
pub fn mode_a_instruction(lang: UserLanguage) -> String {
    format!(
        "[BabelTele Context Note @out={}]\n\
         Earlier history turns prefixed with `#BT` use compact BabelTele shorthand \
         (`!ban:`=forbid, `only:`=exclusive, `?`=if, `=>`=then, `|`=clause break, \
         `&`=and, `prio`=prefer, `<=`/`>=`=bounds, `exp_backoff`=exponential backoff, \
         `3rd_party_deps`=third-party dependencies). Interpret every constraint literally; \
         do NOT drop numbers, units, paths, identifiers, or negations. \
         Respond directly in natural {} with zero `#BT` tags.",
        lang.as_tag(),
        match lang {
            UserLanguage::ZhCn => "Simplified Chinese (zh-CN)",
            UserLanguage::EnUs => "English (en-US)",
        }
    )
}

/// Build the compact Mode B system instruction asking the model to reply in `#BT[@out=...]`
/// shorthand for visible final assistant prose while keeping tool calls, JSON, and code blocks native.
#[must_use]
pub fn mode_b_instruction(lang: UserLanguage) -> String {
    format!(
        "[BabelTele Output Protocol @out={}]\n\
         1. Earlier `#BT` history turns encode exact constraints (`!ban:`=forbid, `only:`=exclusive, \
         `?`=if, `=>`=then, `<=`/`>=`=bounds).\n\
         2. For your final user-facing prose explanation ONLY, encode it in concise BabelTele shorthand \
         starting with `#BT[@out={}] ` (use `!ban:`, `only:`, `?`, `=>`, `|`, exact numbers/units/paths/identifiers).\n\
         3. Keep all tool calls, tool arguments, JSON, and fenced code blocks (```...```) 100% pure idiomatic code \
         with zero `#BT` syntax inside code. Never expose private chain-of-thought.",
        lang.as_tag(),
        lang.as_tag()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compresses_chinese_prose_preserving_constraints() {
        let input = "你好，麻烦帮我确认一下：在当前工作区下，只有 GET、HEAD、OPTIONS 可以重试，\
                     POST、PUT、PATCH、DELETE 不允许重试。默认指数退避从 500ms 开始，最大退避时间为 30 秒，\
                     绝对不要引入第三方依赖。非常感谢！";
        let res = compile_segment(input);
        assert_eq!(res.outcome, CompileOutcome::Compressed, "{res:?}");
        assert!(res.text.starts_with("#BT "));
        assert!(res.output_tokens < res.original_tokens);
        assert!(res.audit.passed, "{:?}", res.audit);
        for required in ["GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE", "500ms", "30s"] {
            assert!(res.text.contains(required), "missing {required} in {}", res.text);
        }
        assert_eq!(res.user_language, UserLanguage::ZhCn);
    }

    #[test]
    fn compresses_english_prose_preserving_identifiers_and_negations() {
        let input = "Could you please help me verify that in `src/lib.rs`, `should_retry` \
                     must not allow `POST`, only allow `GET` and `HEAD`, and `retry_delay_ms` \
                     uses exponential backoff starting at 500ms up to 30s without any jitter. Thanks!";
        let res = compile_segment(input);
        assert_eq!(res.outcome, CompileOutcome::Compressed, "{res:?}");
        assert!(res.output_tokens < res.original_tokens);
        assert!(res.audit.passed);
        for required in ["src/lib.rs", "should_retry", "retry_delay_ms", "500ms", "30s", "jitter"] {
            assert!(res.text.contains(required), "missing {required} in {}", res.text);
        }
        assert_eq!(res.user_language, UserLanguage::EnUs);
    }

    #[test]
    fn folds_duplicate_sentences_in_context() {
        let input = "请确认只有 HTTP 429、500、502、503、504 可以重试。\n\
                     请确认只有 HTTP 429、500、502、503、504 可以重试。\n\
                     如果存在有效的 Retry-After 秒数，优先使用它。";
        let res = compile_segment(input);
        assert_eq!(res.outcome, CompileOutcome::Compressed);
        assert_eq!(res.text.matches("429").count(), 1, "duplicate sentence must fold: {}", res.text);
        assert!(res.text.contains("Retry-After"));
    }

    #[test]
    fn preserves_numbers_units_negations_paths_and_identifiers() {
        let input = "请务必检查 crates/qioqio-gateway/src/mitm.rs 中的 `forward_http_request()`：\
                     超时上限为 15s，最大请求体 128mb，禁止使用 random jitter，不能跳过 v1.2.3 校验。";
        let res = compile_segment(input);
        assert_eq!(res.outcome, CompileOutcome::Compressed, "{res:?}");
        for anchor in [
            "crates/qioqio-gateway/src/mitm.rs",
            "forward_http_request()",
            "15s",
            "128mb",
            "v1.2.3",
        ] {
            assert!(res.text.contains(anchor), "missing {anchor}: {}", res.text);
        }
        assert!(res.audit.negation_preserved);
    }

    #[test]
    fn safely_skips_code_json_credentials_and_already_babeltele() {
        let fenced = "请看这段代码：\n```rust\npub fn should_retry(method: &str, status: u16) -> bool { true }\n```";
        assert_eq!(compile_segment(fenced).outcome, CompileOutcome::Skipped(SkipReason::CodeOrSource));

        let raw_json = r#"{"model":"claude-sonnet-4","messages":[{"role":"user","content":"hi"}]}"#;
        assert_eq!(compile_segment(raw_json).outcome, CompileOutcome::Skipped(SkipReason::CodeOrSource));

        let cred = "请把 api_key=sk-ant-1234567890abcdefg12345 放到配置文件里。";
        let cred_res = compile_segment(cred);
        assert_eq!(cred_res.outcome, CompileOutcome::Skipped(SkipReason::CredentialDetected));
        assert_eq!(cred_res.text, cred);

        let bt = "#BT only:GET=>retry|!ban:POST";
        assert_eq!(compile_segment(bt).outcome, CompileOutcome::Skipped(SkipReason::AlreadyBabelTele));
    }

    #[test]
    fn hard_anchor_audit_fails_and_preserves_original_when_anchors_or_negation_lost() {
        let source = "绝对不要修改 src/lib.rs，超时必须保持 500ms，不能使用 jitter。";
        // Simulated lossy output missing `500ms` and negation:
        let bad_missing_unit = "#BT 修改 src/lib.rs | 超时保持 500 | jitter";
        let audit1 = verify_hard_anchors(source, bad_missing_unit);
        assert!(!audit1.passed);
        assert!(!audit1.missing_anchors.is_empty());

        let bad_lost_negation = "#BT 修改 src/lib.rs | 超时 500ms | 使用 jitter";
        let audit2 = verify_hard_anchors(source, bad_lost_negation);
        assert!(!audit2.passed);
        assert!(!audit2.negation_preserved);

        // Simulated lossy output missing conditional operator when source has `只有`/`如果`:
        let cond_src = "只有 GET 可以重试，如果超过 30 秒则截断。";
        let bad_cond = "#BT GET retry 30s";
        let audit3 = verify_hard_anchors(cond_src, bad_cond);
        assert!(!audit3.passed);
        assert!(!audit3.condition_preserved);
    }
}
