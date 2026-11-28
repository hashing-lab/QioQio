use std::collections::BTreeMap;

use regex::Regex;

use super::types::ReviewArtifact;

pub struct AnonymizedCandidate {
    pub candidate_label: String,
    pub candidate_key: String,
    pub task_prompt: String,
    pub submission_text: String,
    pub evidence_excerpts: Vec<String>,
}

pub struct Anonymizer;

impl Anonymizer {
    const COMMON_TOKENS: &'static [&'static str] = &[
        "claude",
        "anthropic",
        "openai",
        "gpt-4",
        "gpt-5",
        "codex",
        "gemini",
        "deepseek",
        "pi-agent",
        "pi-acp",
        "opencode",
    ];

    fn candidate_label(idx: usize) -> String {
        if idx < 26 {
            let letter = char::from(b'A' + u8::try_from(idx).unwrap_or(0));
            format!("Candidate {letter}")
        } else {
            format!("Candidate {}", idx + 1)
        }
    }

    fn redact_text(
        raw: &str,
        author_id: Option<&str>,
        author_model: Option<&str>,
        extra_tokens: &[String],
        redact_common: bool,
    ) -> String {
        let mut out = raw.to_owned();

        let mut author_terms: Vec<String> = Vec::new();
        if let Some(a) = author_id
            && !a.trim().is_empty()
        {
            author_terms.push(a.trim().to_owned());
        }
        for term in &author_terms {
            if let Ok(re) = Regex::new(&format!("(?i){}", regex::escape(term))) {
                out = re.replace_all(&out, "[REDACTED_AUTHOR]").into_owned();
            }
        }

        let mut model_terms: Vec<String> = Vec::new();
        if let Some(m) = author_model
            && !m.trim().is_empty()
        {
            model_terms.push(m.trim().to_owned());
        }
        for tok in extra_tokens {
            if !tok.trim().is_empty() {
                model_terms.push(tok.trim().to_owned());
            }
        }
        if redact_common {
            for tok in Self::COMMON_TOKENS {
                model_terms.push((*tok).to_owned());
            }
        }
        model_terms.sort_by_key(|t| std::cmp::Reverse(t.len()));
        model_terms.dedup();

        for term in &model_terms {
            if let Ok(re) = Regex::new(&format!("(?i){}", regex::escape(term))) {
                out = re.replace_all(&out, "[REDACTED_MODEL]").into_owned();
            }
        }
        out
    }

    pub fn anonymize(
        artifacts: &[ReviewArtifact],
        extra_identifiers: &[String],
        redact_common: bool,
    ) -> (Vec<AnonymizedCandidate>, BTreeMap<String, String>) {
        let mut out = Vec::with_capacity(artifacts.len());
        let mut label_to_key = BTreeMap::new();

        for (idx, art) in artifacts.iter().enumerate() {
            let label = Self::candidate_label(idx);
            label_to_key.insert(label.clone(), art.candidate_key.clone());

            let clean_prompt = Self::redact_text(
                &art.task_prompt,
                art.author_id.as_deref(),
                art.author_model.as_deref(),
                extra_identifiers,
                redact_common,
            );
            let clean_sub = Self::redact_text(
                &art.submission_text,
                art.author_id.as_deref(),
                art.author_model.as_deref(),
                extra_identifiers,
                redact_common,
            );
            let clean_ev = art
                .evidence_excerpts
                .iter()
                .map(|ev| {
                    Self::redact_text(
                        ev,
                        art.author_id.as_deref(),
                        art.author_model.as_deref(),
                        extra_identifiers,
                        redact_common,
                    )
                })
                .collect();

            out.push(AnonymizedCandidate {
                candidate_label: label,
                candidate_key: art.candidate_key.clone(),
                task_prompt: clean_prompt,
                submission_text: clean_sub,
                evidence_excerpts: clean_ev,
            });
        }

        (out, label_to_key)
    }
}
