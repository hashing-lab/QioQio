//! Deterministic BabelTele (BT-Spec v1.0) omnilingual compiler and Hard Anchor Lock.
//!
//! Only processes natural-language prose segments; skips code blocks, structured JSON,
//! credentials, already-BabelTele text, and any segment that fails the fail-closed
//! Hard Anchor verification or achieves no token savings.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

/// Compiler implementation version (part of cache key).
pub const COMPILER_VERSION: &str = "bt-rust-v3";
/// Compression rule/prompt version (part of cache key).
pub const COMPRESSION_PROMPT_VERSION: &str = "bt-rule-v2";
/// Compressor model version (deterministic rule compiler; part of cache key).
pub const COMPRESSOR_MODEL_VERSION: &str = "deterministic-v1";
/// Compression boundary/policy version (part of cache key).
pub const POLICY_VERSION: &str = "bt-policy-v3";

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
    BelowLlmThreshold,
    CompressorFailed,
    CompressorTimeout,
    NoSafeNoteSlot,
    InsufficientNetSavings,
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
            Self::BelowLlmThreshold => "below_llm_threshold",
            Self::CompressorFailed => "compressor_failed",
            Self::CompressorTimeout => "compressor_timeout",
            Self::NoSafeNoteSlot => "no_safe_note_slot",
            Self::InsufficientNetSavings => "insufficient_net_savings",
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

static RE_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s,，。；;)\x22'`<>]+").expect("url regex"));
static RE_IP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^0-9.])(\d{1,3}(?:\.\d{1,3}){3}(?::\d{2,5})?)").expect("ip regex")
});
static RE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:[A-Za-z]:[\\/]|[.~]?/)?[A-Za-z0-9_.-]+(?:[\\/][A-Za-z0-9_.-]+)+|[A-Za-z0-9_-]+\.(?:rs|py|ts|tsx|js|jsx|go|java|json|ya?ml|toml|md|sh|sql|html|css)",
    )
    .expect("path regex")
});
static RE_SEMVER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"v?\d+\.\d+(?:\.\d+)*(?:-[A-Za-z0-9.]+)?").expect("semver regex"));
static RE_NUM_UNIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(\d+(?:\.\d+)?)\s*(ms|毫秒|秒钟|秒数|秒|s|min|分钟|小时|h|kb|mb|gb|tb|px|%|tok|ms\b)",
    )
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
    Regex::new(r"(?m)^(?:\s*)#(?:Intent|Plan|Stack|Files|DiagFix|Next)\b")
        .expect("bt section regex")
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
        r"(?i)(?:only:|only\b|\bif:|\belse:|=>|<=|>=|>|<|else|prio|prefer|max|cap|仅|只有|如果|若|超过|上限|优先|否则|\bif\b)",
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
        (Regex::new(r"(?:如果出现|如果存在|如果发生|如果遇到|如果|若是|当存在)").unwrap(), "if:"),
        (Regex::new(r"(?iu)\b(?:if|when)\s+(?:there\s+is\s+|a\s+|an\s+|the\s+)?").unwrap(), "if:"),
        (Regex::new(r"(?:否则|不然)").unwrap(), "else:"),
        (Regex::new(r"(?iu)\botherwise\b").unwrap(), "else:"),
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

/// Detect user's primary surface language (`zh-CN` vs `en-US`) while ignoring inline/fenced code and URLs.
#[must_use]
pub fn detect_user_language(raw_text: &str) -> UserLanguage {
    let without_fences = mask_spans_with_spaces(raw_text, &find_fenced_code_spans(raw_text));
    let without_code =
        mask_spans_with_spaces(&without_fences, &find_inline_code_spans(&without_fences));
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

fn mask_spans_with_spaces(text: &str, spans: &[(usize, usize)]) -> String {
    if spans.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for &(start, end) in spans {
        if start >= cursor && end <= text.len() {
            out.push_str(&text[cursor..start]);
            out.push(' ');
            cursor = end;
        }
    }
    if cursor < text.len() {
        out.push_str(&text[cursor..]);
    }
    out
}

fn strip_fence_line_prefix(line: &str) -> &str {
    let mut s = line;
    loop {
        s = s.trim_start_matches([' ', '\t']);
        if let Some(after) = s.strip_prefix('>') {
            s = after;
        } else {
            return s;
        }
    }
}

fn parse_fence_run(line: &str) -> Option<(u8, usize, &str)> {
    let s = strip_fence_line_prefix(line);
    let first = *s.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let run_len = s.bytes().take_while(|&b| b == first).count();
    if run_len < 3 {
        return None;
    }
    Some((first, run_len, &s[run_len..]))
}

/// Find CommonMark §4.5 fenced code block byte spans `(start, end)`.
///
/// Supports backtick (```` ``` ````+) and tilde (`~~~`+) fences of arbitrary length >= 3,
/// nested fences (e.g. 4-backtick outer wrapping inner 3-backtick blocks), optional indentation
/// or blockquote prefixes, CRLF/LF line endings, and unclosed trailing fences (extending to EOF).
#[must_use]
pub fn find_fenced_code_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut open: Option<(usize, u8, usize)> = None;
    let mut line_start = 0usize;

    while line_start < bytes.len() {
        let mut line_end = line_start;
        while line_end < bytes.len() && bytes[line_end] != b'\n' {
            line_end += 1;
        }
        let next_start = if line_end < bytes.len() {
            line_end + 1
        } else {
            line_end
        };
        let content_end = if line_end > line_start && bytes[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };
        let line = &text[line_start..content_end];

        if let Some((open_start, open_char, open_len)) = open {
            if let Some((close_char, close_len, rest)) = parse_fence_run(line)
                && close_char == open_char
                && close_len >= open_len
                && rest.trim().is_empty()
            {
                spans.push((open_start, content_end));
                open = None;
            }
        } else if let Some((fence_char, fence_len, info)) = parse_fence_run(line) {
            let valid_info = fence_char == b'~' || !info.contains('`');
            if valid_info {
                open = Some((line_start, fence_char, fence_len));
            }
        }

        line_start = next_start;
    }

    if let Some((open_start, _, _)) = open {
        spans.push((open_start, text.len()));
    }
    spans
}

/// Find CommonMark §6.1 backtick inline code spans `(start, end)` within paragraphs.
///
/// Supports arbitrary matching backtick lengths (`` `a` ``, `` ``a `b` c`` ``) and arbitrary length,
/// without crossing paragraph boundaries (`\n\n` / `\r\n\r\n`).
#[must_use]
pub fn find_inline_code_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let open_run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
        let mut j = i + open_run;
        let mut matched_end = None;

        while j < bytes.len() {
            if bytes[j] == b'\n' {
                let is_blank = (j + 1 < bytes.len() && bytes[j + 1] == b'\n')
                    || (j + 2 < bytes.len() && bytes[j + 1] == b'\r' && bytes[j + 2] == b'\n');
                if is_blank {
                    break;
                }
            }
            if bytes[j] != b'`' {
                j += 1;
                continue;
            }
            let close_run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
            if close_run == open_run {
                matched_end = Some(j + close_run);
                break;
            }
            j += close_run;
        }

        if let Some(end) = matched_end {
            spans.push((i, end));
            i = end;
        } else {
            i += open_run;
        }
    }
    spans
}

fn strip_backtick_delimiters(slice: &str) -> &str {
    let open = slice.bytes().take_while(|&b| b == b'`').count();
    let close = slice.bytes().rev().take_while(|&b| b == b'`').count();
    if open > 0 && close >= open && slice.len() >= open * 2 {
        slice[open..slice.len() - open].trim()
    } else {
        slice.trim()
    }
}

fn is_short_prose_code_ref(inner: &str) -> bool {
    if inner.is_empty() || inner.contains('\n') || inner.chars().count() > 80 {
        return false;
    }
    if inner.contains(';')
        || (inner.contains('{') && inner.contains('}'))
        || inner.contains("=>")
        || looks_like_minified_or_single_line_code(inner)
    {
        return false;
    }
    !inner.contains(char::is_whitespace) || inner.split_whitespace().count() <= 2
}

fn is_json_object_or_array(text: &str) -> bool {
    ((text.starts_with('{') && text.ends_with('}'))
        || (text.starts_with('[') && text.ends_with(']')))
        && serde_json::from_str::<serde_json::Value>(text).is_ok()
}

fn is_jsonl_payload(text: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() < 2 {
        return false;
    }
    let json_lines = lines.iter().filter(|l| is_json_object_or_array(l)).count();
    json_lines >= 2 && json_lines * 5 >= lines.len() * 4
}

fn looks_like_html_or_xml(text: &str) -> bool {
    static RE_OPEN_TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"<(?:!DOCTYPE|\?xml|[A-Za-z][A-Za-z0-9:-]*)(?:\s[^<>]{0,120})?/?>").unwrap()
    });
    static RE_CLOSE_TAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"</[A-Za-z][A-Za-z0-9:-]*\s*>").unwrap());

    let trimmed = text.trim_start();
    if trimmed.starts_with("<!DOCTYPE") || trimmed.starts_with("<?xml") {
        return true;
    }
    let open_count = RE_OPEN_TAG.find_iter(text).count();
    let close_count = RE_CLOSE_TAG.find_iter(text).count();
    (open_count >= 1 && close_count >= 1) || open_count >= 3
}

fn looks_like_diff_or_stacktrace(text: &str) -> bool {
    static RE_HUNK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^@@\s+-\d+(?:,\d+)?\s+\+\d+(?:,\d+)?\s+@@").unwrap());
    static RE_JS_FRAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s*at\s+\S.*:\d+:\d+").unwrap());
    static RE_PY_FRAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?m)^\s*File\s+"[^"]+",\s+line\s+\d+"#).unwrap());
    static RE_RUST_FRAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^\s*\d+:\s+(?:0x[0-9a-fA-F]+|[A-Za-z0-9_:<>]+)").unwrap()
    });

    if RE_HUNK.is_match(text)
        || text.lines().any(|l| l.starts_with("diff --git "))
        || (text.lines().any(|l| l.starts_with("--- "))
            && text.lines().any(|l| l.starts_with("+++ ")))
        || text.contains("Traceback (most recent call last):")
        || text.contains("panicked at") && text.contains("stack backtrace:")
    {
        return true;
    }
    RE_JS_FRAME.find_iter(text).count() >= 2
        || RE_PY_FRAME.find_iter(text).count() >= 2
        || RE_RUST_FRAME.find_iter(text).count() >= 3
}

fn looks_like_css(text: &str) -> bool {
    static RE_CSS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[A-Za-z0-9_.*#:\[\],>+~-][A-Za-z0-9_.*#:\[\]\s,>+~-]{0,60}\{[^{}]*[A-Za-z-]+\s*:\s*[^;{}\n]+;").unwrap()
    });
    RE_CSS.is_match(text)
}

fn looks_like_sql(text: &str) -> bool {
    static RE_SQL_SELECT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bSELECT\s+(?:\*|[\w.`\x22,\s()]+?)\s+FROM\s+[A-Za-z_\x22`\[]").unwrap()
    });
    static RE_SQL_DML_DDL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:INSERT\s+INTO\s+[A-Za-z_\x22`\[]|UPDATE\s+[A-Za-z_\x22`\[]+\s+SET\s+|DELETE\s+FROM\s+[A-Za-z_\x22`\[]|(?:CREATE|ALTER|DROP)\s+(?:OR\s+REPLACE\s+)?(?:TABLE|INDEX|VIEW|FUNCTION|TRIGGER|DATABASE|SCHEMA)\s+[A-Za-z_\x22`\[]|WITH\s+[A-Za-z_]\w*\s+AS\s*\()").unwrap()
    });
    RE_SQL_SELECT.is_match(text) || RE_SQL_DML_DDL.is_match(text)
}

fn looks_like_shell_pipeline(text: &str) -> bool {
    static RE_SHELL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)(?:^#!/(?:usr/)?(?:local/)?bin/|^\$\s+[a-z]{2,}|\b(?:sudo|curl|wget|git|cargo|npm|pnpm|yarn|docker|kubectl|python3?|node|bash|zsh|sh|rg|grep|sed|awk|find|xargs|tar|chmod|chown|mkdir|rm|cp|mv|systemctl|brew|apt|pip|uv|make|cmake)\s+(?:-[A-Za-z0-9-]|[^\n]*(?:\|\s*[a-zA-Z]|&&|\|\||2>&1|>/dev/|\$\()))",
        )
        .unwrap()
    });
    RE_SHELL.is_match(text)
}

fn looks_like_structured_config(text: &str) -> bool {
    static RE_KV_COLON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?:-\s+)?[A-Za-z_][A-Za-z0-9_.-]{0,48}\s*:\s*(?:\S.*)?$").unwrap()
    });
    static RE_KV_EQ: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*[A-Za-z_][A-Za-z0-9_.-]{0,48}\s*=\s*\S.*$").unwrap());
    static RE_SECTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*\[[A-Za-z0-9_.-]+\]\s*$").unwrap());

    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() < 3 {
        return false;
    }
    let mut cfg_hits = 0usize;
    for line in &lines {
        if line.starts_with('#') || line.starts_with("//") || RE_SECTION.is_match(line) {
            cfg_hits += 1;
            continue;
        }
        if line.ends_with(['。', '！', '？']) {
            continue;
        }
        let is_url = line.starts_with("http:")
            || line.starts_with("https:")
            || line.starts_with("ws:")
            || line.starts_with("wss:")
            || line.starts_with("ftp:");
        if !is_url && (RE_KV_COLON.is_match(line) || RE_KV_EQ.is_match(line)) {
            cfg_hits += 1;
        }
    }
    cfg_hits >= 3 && cfg_hits * 5 >= lines.len() * 3
}

fn has_high_code_punctuation_density(text: &str) -> bool {
    let mut run_start: Option<usize> = None;
    let is_ascii_code_byte = |b: u8| b.is_ascii() && b != b'\n' && b != b'\r';

    let check_slice = |seg: &str| -> bool {
        let trimmed = seg.trim();
        if trimmed.len() < 24 {
            return false;
        }
        let non_ws: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        if non_ws.len() < 20 {
            return false;
        }
        // Exclude pure URLs.
        if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
            && !trimmed.contains(char::is_whitespace)
            && !trimmed.contains('{')
        {
            return false;
        }
        let punct = non_ws
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    '(' | ')'
                        | '{'
                        | '}'
                        | '['
                        | ']'
                        | ';'
                        | '='
                        | '<'
                        | '>'
                        | '+'
                        | '*'
                        | '&'
                        | '|'
                        | '!'
                )
            })
            .count();
        let ratio = punct as f64 / non_ws.len() as f64;
        if ratio < 0.20 {
            return false;
        }
        let families = [
            trimmed.contains('(') && trimmed.contains(')'),
            trimmed.contains('{') && trimmed.contains('}'),
            trimmed.contains('['),
            trimmed.contains(';'),
            trimmed.contains('='),
            trimmed.contains("=>") || trimmed.contains("->") || trimmed.contains("::"),
            trimmed.contains("&&") || trimmed.contains("||"),
        ]
        .into_iter()
        .filter(|&x| x)
        .count();
        families >= 3
    };

    for (idx, ch) in text.char_indices() {
        let ascii_code = ch.is_ascii() && is_ascii_code_byte(ch as u8);
        if ascii_code {
            if run_start.is_none() {
                run_start = Some(idx);
            }
        } else if let Some(start) = run_start.take()
            && check_slice(&text[start..idx])
        {
            return true;
        }
    }
    if let Some(start) = run_start
        && check_slice(&text[start..])
    {
        return true;
    }
    false
}

fn looks_like_minified_or_single_line_code(text: &str) -> bool {
    static RE_DECL_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(?:pub(?:\s*\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|func|function|def|class|struct|enum|trait|interface|impl)\s+[A-Za-z_][A-Za-z0-9_:<>,\s]*(?:\([^)]*\)[^{;\n]*[\{:]|\{)",
        )
        .unwrap()
    });
    static RE_IMPORT_STMT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)\b(?:import\s+(?:\{[^}]+\}|[*A-Za-z_][A-Za-z0-9_,\s]*)\s+from\s+['\x22]|from\s+[A-Za-z0-9_.]+\s+import\s+|export\s+(?:default|const|let|var|function|async|class|interface|type)\b|module\.exports\s*=|#include\s*[<'\x22])|\buse\s+[A-Za-z_][A-Za-z0-9_:{}*,\s]*;",
        )
        .unwrap()
    });
    static RE_CTRL_BRACE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:if|else\s+if|for|while|switch|catch|match)\s*\([^()\n]{1,120}\)\s*\{")
            .unwrap()
    });
    static RE_ARROW_OR_CLOSURE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:\([^()\n]{0,120}\)\s*=>\s*(?:\{|[A-Za-z0-9_(\[])|[A-Za-z_][A-Za-z0-9_]*\s*=>\s*\{|\|[A-Za-z_][A-Za-z0-9_,\s:*&]*\|\s*\{|\.(?:map|filter|reduce|forEach|flatMap|then|catch)\s*\([^()\n]*=>)").unwrap()
    });
    static RE_BRACED_BODY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\{[^{}]{0,400}(?:\breturn\b|;[^{}]{0,200}[A-Za-z0-9_)])[^{}]*\}").unwrap()
    });
    static RE_SEMI_CHAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Za-z_0-9)\]}]\s*;\s*[A-Za-z_{}(!]").unwrap());
    static RE_BINDING_SEMI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:let|const|var|mut|final|val)\s+[A-Za-z_][A-Za-z0-9_]*(?:\s*:\s*[^=;]+)?\s*=\s*[^;\n]+;").unwrap()
    });
    static RE_CHAINED_CALLS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"[A-Za-z_][A-Za-z0-9_]*\([^()\n]*\)(?:\.[A-Za-z_][A-Za-z0-9_:<>\s]*\([^()\n]*\)){2,}",
        )
        .unwrap()
    });
    static RE_PY_ONELINER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:\bdef\s+[A-Za-z_]\w*\s*\([^)]*\)\s*(?:->\s*[^:]+)?:\s*\S|\blambda\s+[A-Za-z_][A-Za-z0-9_,\s*]*:\s*\S|\[[^\[\]]+\s+for\s+[A-Za-z_][A-Za-z0-9_,\s]*\s+in\s+[^\[\]]+\])").unwrap()
    });

    if RE_DECL_BLOCK.is_match(text)
        || RE_IMPORT_STMT.is_match(text)
        || RE_CTRL_BRACE.is_match(text)
        || RE_ARROW_OR_CLOSURE.is_match(text)
        || RE_BRACED_BODY.is_match(text)
        || RE_BINDING_SEMI.is_match(text)
        || RE_CHAINED_CALLS.is_match(text)
        || RE_PY_ONELINER.is_match(text)
    {
        return true;
    }
    if text.matches(';').count() >= 2 && RE_SEMI_CHAIN.is_match(text) {
        return true;
    }
    has_high_code_punctuation_density(text)
}

fn looks_like_multiline_code(text: &str) -> bool {
    let mut code_lines = 0usize;
    let mut indented_code_lines = 0usize;
    for line in text.lines() {
        let is_indented = line.starts_with("    ") || line.starts_with('\t');
        let l = line.trim_start();
        if is_indented
            && !l.is_empty()
            && (l.contains('{')
                || l.contains('}')
                || l.ends_with(';')
                || l.contains("()")
                || l.contains("=>")
                || l.contains("->")
                || l.contains("::"))
        {
            indented_code_lines += 1;
            if indented_code_lines >= 2 {
                return true;
            }
        }
        let line_kw = l.starts_with("pub ")
            || l.starts_with("fn ")
            || l.starts_with("async fn ")
            || l.starts_with("unsafe fn ")
            || l.starts_with("struct ")
            || l.starts_with("enum ")
            || l.starts_with("impl ")
            || l.starts_with("trait ")
            || l.starts_with("mod ")
            || l.starts_with("use ")
            || l.starts_with("def ")
            || l.starts_with("async def ")
            || l.starts_with("class ")
            || l.starts_with("import ")
            || l.starts_with("from ")
            || l.starts_with("export ")
            || l.starts_with("function ")
            || l.starts_with("async function ")
            || l.starts_with("interface ")
            || l.starts_with("#include ")
            || l.starts_with("#define ")
            || l.starts_with("package ")
            || l.starts_with("func ")
            || l.starts_with("// ")
            || l.starts_with("/*")
            || ((l.starts_with("let ")
                || l.starts_with("const ")
                || l.starts_with("var ")
                || l.starts_with("return ")
                || l.starts_with("if ")
                || l.starts_with("for ")
                || l.starts_with("while ")
                || l.starts_with("switch ")
                || l.starts_with("match "))
                && (l.ends_with(';') || l.ends_with('{') || l.ends_with(':')));
        if line_kw {
            code_lines += 1;
            if code_lines >= 2 {
                return true;
            }
        }
    }
    false
}

/// Fail-closed detection for fenced code blocks, single-line/minified source code,
/// structured configs (JSON/JSONL/YAML/TOML/INI), HTML/XML/CSS, SQL, Shell, diffs, and stacktraces.
///
/// Short inline backtick references like `` `src/lib.rs` `` or `` `should_retry` `` in normal prose
/// do not falsely trigger skipping, while suspected bare or multi-statement code passes through untouched.
#[must_use]
pub fn is_code_or_structured(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if !find_fenced_code_spans(trimmed).is_empty()
        || trimmed.contains("```")
        || trimmed.contains("~~~")
    {
        return true;
    }
    if is_json_object_or_array(trimmed) || is_jsonl_payload(trimmed) {
        return true;
    }

    let inline_spans = find_inline_code_spans(trimmed);
    let mut short_prose_spans = Vec::new();
    for (s, e) in inline_spans {
        let inner = strip_backtick_delimiters(&trimmed[s..e]);
        if !is_short_prose_code_ref(inner) {
            return true;
        }
        short_prose_spans.push((s, e));
    }

    let stripped = mask_spans_with_spaces(trimmed, &short_prose_spans);
    looks_like_html_or_xml(&stripped)
        || looks_like_diff_or_stacktrace(&stripped)
        || looks_like_css(&stripped)
        || looks_like_sql(&stripped)
        || looks_like_shell_pipeline(&stripped)
        || looks_like_structured_config(&stripped)
        || looks_like_multiline_code(&stripped)
        || looks_like_minified_or_single_line_code(&stripped)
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
    let starts_lower_camel =
        tok.chars().next().is_some_and(|c| c.is_ascii_lowercase()) && upper_count >= 1;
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

    for (s, e) in find_inline_code_spans(source) {
        let inner = strip_backtick_delimiters(&source[s..e]);
        push(inner.to_string(), None);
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
        .filter(|c| {
            !c.is_whitespace() && !matches!(c, '，' | '。' | '；' | ',' | '.' | ';' | '|' | '、')
        })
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
    let inline_spans = find_inline_code_spans(trimmed);
    let mut working = if inline_spans.is_empty() {
        trimmed.to_string()
    } else {
        let mut out = String::with_capacity(trimmed.len());
        let mut cursor = 0usize;
        for (s, e) in inline_spans {
            if s >= cursor && e <= trimmed.len() {
                out.push_str(&trimmed[cursor..s]);
                let idx = protected.len();
                protected.push(trimmed[s..e].to_string());
                out.push_str(&format!("__BTCODE_{idx}__"));
                cursor = e;
            }
        }
        if cursor < trimmed.len() {
            out.push_str(&trimmed[cursor..]);
        }
        out
    };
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
    static RE_PIPE_TRIM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:\s*[;|]\s*){2,}").unwrap());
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
        "[#BT @out={}] #BT: !ban forbids, only excludes, if/else branches, => yields; keep numbers/IDs/paths; reply in {}.",
        lang.as_tag(),
        lang.as_tag()
    )
}

/// Build the compact Mode B system instruction asking the model to reply in `#BT[@out=...]`
/// shorthand for visible final assistant prose while keeping tool calls, JSON, and code blocks native.
#[must_use]
pub fn mode_b_instruction(lang: UserLanguage) -> String {
    format!(
        "[#BT @out={}] Read #BT (!ban/only/if/else/=>). Output prose as #BT[@out={}]; keep tools, JSON, ```code``` native.",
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
        for required in [
            "GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE", "500ms", "30s",
        ] {
            assert!(
                res.text.contains(required),
                "missing {required} in {}",
                res.text
            );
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
        for required in [
            "src/lib.rs",
            "should_retry",
            "retry_delay_ms",
            "500ms",
            "30s",
            "jitter",
        ] {
            assert!(
                res.text.contains(required),
                "missing {required} in {}",
                res.text
            );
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
        assert_eq!(
            res.text.matches("429").count(),
            1,
            "duplicate sentence must fold: {}",
            res.text
        );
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
        assert_eq!(
            compile_segment(fenced).outcome,
            CompileOutcome::Skipped(SkipReason::CodeOrSource)
        );

        let raw_json = r#"{"model":"claude-sonnet-4","messages":[{"role":"user","content":"hi"}]}"#;
        assert_eq!(
            compile_segment(raw_json).outcome,
            CompileOutcome::Skipped(SkipReason::CodeOrSource)
        );

        let cred = "请把 api_key=sk-ant-1234567890abcdefg12345 放到配置文件里。";
        let cred_res = compile_segment(cred);
        assert_eq!(
            cred_res.outcome,
            CompileOutcome::Skipped(SkipReason::CredentialDetected)
        );
        assert_eq!(cred_res.text, cred);

        let bt = "#BT only:GET=>retry|!ban:POST";
        assert_eq!(
            compile_segment(bt).outcome,
            CompileOutcome::Skipped(SkipReason::AlreadyBabelTele)
        );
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

    #[test]
    fn commonmark_fenced_and_inline_scanners_handle_nested_tilde_crlf_and_unclosed() {
        let nested = "前文\r\n````markdown\r\n```rust\r\nfn a() {}\r\n```\r\n````\r\n后文";
        let spans = find_fenced_code_spans(nested);
        assert_eq!(
            spans.len(),
            1,
            "nested 4-backtick block must stay single span: {spans:?}"
        );
        assert!(nested[spans[0].0..spans[0].1].contains("fn a() {}"));

        let tilde = "说明：\n  ~~~yaml\n  host: localhost\n  port: 8080\n  ~~~\n完成";
        let tspans = find_fenced_code_spans(tilde);
        assert_eq!(tspans.len(), 1);
        assert!(tilde[tspans[0].0..tspans[0].1].contains("port: 8080"));

        let unclosed = "前缀\n```ts\nconst x = 1;";
        let uspans = find_fenced_code_spans(unclosed);
        assert_eq!(uspans.len(), 1);
        assert_eq!(&unclosed[uspans[0].0..uspans[0].1], "```ts\nconst x = 1;");

        let dbl = "请保留 ``let a = `hello`;`` 以及 `short_ident`。";
        let ispans = find_inline_code_spans(dbl);
        assert_eq!(ispans.len(), 2);
        assert_eq!(&dbl[ispans[0].0..ispans[0].1], "``let a = `hello`;``");
        assert_eq!(&dbl[ispans[1].0..ispans[1].1], "`short_ident`");
    }

    #[test]
    fn suspected_code_and_single_line_minified_code_pass_through_untouched() {
        let code_like_inputs = [
            // Tilde fence
            "请看配置：\n~~~toml\nname = \"qioqio\"\nversion = \"0.1.0\"\n~~~",
            // Nested 4-backtick fence
            "````md\n```rust\npub fn x() {}\n```\n````",
            // Minified single-line JS / TS (including mixed Chinese intro)
            "帮我看下这行压缩代码问题在哪：function retryDelay(a,b){let d=500*(1<<a);return d>30000?30000:d;}",
            "const f=arr=>arr.filter(x=>x>0).map(x=>x*2).reduce((a,b)=>a+b,0);",
            "a=b.c(d,e);f&&g(h,i);return (a+b)*c;",
            // Minified single-line Rust & closures
            "pub fn should_retry(m:&str,s:u16)->bool{matches!(m,\"GET\"|\"HEAD\")&&matches!(s,429|500|503)}",
            "items.iter().filter(|x| **x > 0).map(|x| x * 2).collect::<Vec<_>>();",
            // Minified single-line CSS & HTML/XML
            ".btn-primary{display:flex;align-items:center;padding:8px 12px;color:#fff;}",
            "<div class=\"card\"><span>Hello</span><button onclick=\"submit()\">Go</button></div>",
            // Single-line SQL
            "请帮我检查这条 SQL：SELECT u.id, COUNT(o.id) FROM users u LEFT JOIN orders o ON u.id = o.user_id WHERE u.active = 1;",
            // Shell pipeline
            "cargo test --workspace --offline && cargo clippy --workspace --all-targets -- -D warnings",
            // Multi-line YAML / JSONL / diff / stacktrace / 4-space indented code
            "server:\n  host: 127.0.0.1\n  port: 8080\n  tls: true",
            "{\"id\":1,\"ok\":true}\n{\"id\":2,\"ok\":false}",
            "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@",
            "Traceback (most recent call last):\n  File \"app.py\", line 12, in <module>\n    run()",
            "示例：\n    let mut sum = 0;\n    sum += 1;",
            // Multi-statement code inside inline backticks
            "请保留 `{let x = 1; return x + 2;}` 这段单行代码。",
        ];

        for sample in code_like_inputs {
            assert!(
                is_code_or_structured(sample),
                "expected suspected code to be detected & skipped: {sample}"
            );
            let res = compile_segment(sample);
            assert_eq!(
                res.outcome,
                CompileOutcome::Skipped(SkipReason::CodeOrSource),
                "suspected code must pass through unmodified: {sample}"
            );
            assert_eq!(res.text, sample);
        }

        // Normal Chinese & English prose referencing short inline identifiers MUST still compress!
        let prose_cn = "你好，麻烦帮我确认一下：我们前面讨论并确认了 `src/lib.rs` 中的 `should_retry()`，只有 GET、HEAD 可以重试，超时限制为 500 毫秒，绝对不要使用随机抖动！";
        assert!(!is_code_or_structured(prose_cn));
        assert_eq!(
            compile_segment(prose_cn).outcome,
            CompileOutcome::Compressed
        );

        let prose_en = "Could you please verify in `src/lib.rs` that `should_retry` only allows GET and HEAD, never allows POST, and uses 500ms backoff up to 30s? Thanks!";
        assert!(!is_code_or_structured(prose_en));
        assert_eq!(
            compile_segment(prose_en).outcome,
            CompileOutcome::Compressed
        );
    }
}
