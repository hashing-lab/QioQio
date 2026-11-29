#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }
}

fn detect_line_ending(content: &str) -> LineEnding {
    let total_lf = content.bytes().filter(|&b| b == b'\n').count();
    if total_lf == 0 {
        return LineEnding::Lf;
    }
    let crlf = content.matches("\r\n").count();
    let lf_only = total_lf.saturating_sub(crlf);
    if crlf > 0 && crlf >= lf_only {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

pub(crate) fn split_logical_lines(content: &str) -> (Vec<String>, bool, LineEnding) {
    if content.is_empty() {
        return (Vec::new(), false, LineEnding::Lf);
    }
    let line_ending = detect_line_ending(content);
    let trailing_newline = content.ends_with('\n');
    let body = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(content);
    let lines = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect();
    (lines, trailing_newline, line_ending)
}

pub(crate) fn join_logical_lines(
    lines: &[String],
    trailing_newline: bool,
    line_ending: LineEnding,
) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let sep = line_ending.as_str();
    let mut out = lines.join(sep);
    if trailing_newline {
        out.push_str(sep);
    }
    out
}
