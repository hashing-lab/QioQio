use std::collections::BTreeSet;
use std::path::Path;

use globset::{Glob, GlobSet, GlobSetBuilder};

pub const AI_IGNORE_FILES: &[&str] = &[
    ".aiignore",
    ".claudeignore",
    ".cursorignore",
    ".aiderignore",
];

#[derive(Clone, Debug)]
struct AiIgnoreRule {
    negated: bool,
    matcher: GlobSet,
}

#[derive(Clone, Debug, Default)]
pub struct AiIgnoreRules {
    rules: Vec<AiIgnoreRule>,
}

impl AiIgnoreRules {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn load_from_roots(roots: &[&Path]) -> Self {
        let mut combined = Self::default();
        let mut seen_canon = BTreeSet::new();
        for root in roots {
            let Ok(canon_root) = std::fs::canonicalize(root) else {
                continue;
            };
            for filename in AI_IGNORE_FILES {
                let candidate = root.join(filename);
                let Ok(canon_file) = std::fs::canonicalize(&candidate) else {
                    continue;
                };
                if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
                    continue;
                }
                if !seen_canon.insert(canon_file.clone()) {
                    continue;
                }
                if let Ok(raw) = std::fs::read_to_string(&canon_file) {
                    combined.extend_from_str(&raw);
                }
            }
        }
        combined
    }

    pub fn parse(raw: &str) -> Self {
        let mut rules = Self::default();
        rules.extend_from_str(raw);
        rules
    }

    pub fn extend_from_str(&mut self, raw: &str) {
        for raw_line in raw.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (negated, mut pat) = if let Some(rest) = trimmed.strip_prefix('!') {
                (true, rest.trim().to_owned())
            } else if let Some(rest) = trimmed.strip_prefix(r"\#") {
                (false, format!("#{rest}"))
            } else if let Some(rest) = trimmed.strip_prefix(r"\!") {
                (false, format!("!{rest}"))
            } else {
                (false, trimmed.to_owned())
            };

            pat = pat.replace('\\', "/");
            while let Some(stripped) = pat.strip_prefix("./") {
                pat = stripped.to_owned();
            }
            let anchored = pat.starts_with('/');
            while let Some(stripped) = pat.strip_prefix('/') {
                pat = stripped.to_owned();
            }
            let dir_only = pat.ends_with('/');
            let core = pat.trim_end_matches('/').trim();
            if core.is_empty() {
                continue;
            }

            let mut candidates = Vec::new();
            let has_slash = core.contains('/');
            if anchored || has_slash {
                candidates.push(core.to_owned());
                candidates.push(format!("{core}/**"));
                if !anchored && dir_only {
                    candidates.push(format!("**/{core}"));
                    candidates.push(format!("**/{core}/**"));
                }
            } else {
                candidates.push(core.to_owned());
                candidates.push(format!("{core}/**"));
                candidates.push(format!("**/{core}"));
                candidates.push(format!("**/{core}/**"));
            }

            let mut gsb = GlobSetBuilder::new();
            for c in candidates {
                if let Ok(g) = Glob::new(&c) {
                    gsb.add(g);
                }
            }
            if let Ok(matcher) = gsb.build() {
                self.rules.push(AiIgnoreRule { negated, matcher });
            }
        }
    }

    pub fn is_ignored(&self, rel_path: &Path) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let norm = rel_path
            .to_string_lossy()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_owned();
        if norm.is_empty() {
            return false;
        }
        let mut ignored = false;
        for rule in &self.rules {
            if rule.matcher.is_match(&norm) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

pub fn default_sensitive_file_globs() -> Vec<String> {
    [
        // The AI-ignore boundary files are operator policy, not model-writable state.
        "**/.aiignore",
        "**/.claudeignore",
        "**/.cursorignore",
        "**/.aiderignore",
        "**/.env",
        "**/.env.*",
        "**/*.pem",
        "**/*.key",
        "**/*.p12",
        "**/*.pfx",
        "**/id_rsa",
        "**/id_rsa.*",
        "**/id_ed25519",
        "**/id_ed25519.*",
        "**/id_ecdsa*",
        "**/.ssh/**",
        "**/.aws/credentials",
        "**/.netrc",
        "**/.npmrc",
        "**/.pypirc",
        "**/credentials.json",
        "**/secrets.json",
        "**/secrets.yaml",
        "**/secrets.yml",
        "**/secrets.toml",
        "**/secrets.env",
        "/etc/shadow",
        "/etc/sudoers",
        "/var/run/docker.sock",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub fn build_sensitive_globset(patterns: &[String]) -> GlobSet {
    let mut gsb = GlobSetBuilder::new();
    for pat in patterns.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if let Some(rest) = pat.strip_prefix("~/")
            && let Ok(g) = Glob::new(&format!("**/{rest}"))
        {
            gsb.add(g);
        }
        if let Ok(g) = Glob::new(pat) {
            gsb.add(g);
        }
        if !pat.contains('/')
            && !pat.starts_with("**/")
            && let Ok(g) = Glob::new(&format!("**/{pat}"))
        {
            gsb.add(g);
        }
    }
    gsb.build().unwrap_or_else(|_| GlobSet::empty())
}
