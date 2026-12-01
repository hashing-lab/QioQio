//! Bridge-side paste capsule pool: the controller twin of
//! [`crate::ui_core::ComposerCore`]'s folding pills.
//!
//! Protocol frontends fold large pastes locally and register the capsule
//! here ([`UiAction::RegisterPaste`](crate::ui_core::UiAction::RegisterPaste));
//! on submit the pool losslessly expands every referenced label back to its
//! raw payload — refusing (via the caller's guard) when an anchor is
//! ambiguous or overlapping rather than guessing.

/// One folded paste capsule registered by the frontend.
struct PasteCapsule {
    display: String,
    raw_text: String,
}

/// The bridge's registered capsules, maintaining the same display-uniqueness
/// invariant as the composer's pill list.
#[derive(Default)]
pub(crate) struct PastePool {
    capsules: Vec<PasteCapsule>,
}

impl PastePool {
    /// Registers (or idempotently re-registers) a capsule: a re-folded label
    /// replaces the stale entry instead of stacking a second anchor.
    pub(crate) fn register(&mut self, label: String, raw_text: String) {
        self.capsules.retain(|c| c.display != label);
        self.capsules.push(PasteCapsule { display: label, raw_text });
    }

    /// Capsule labels referenced (in pool order) by `raw`.
    pub(crate) fn matched_labels(&self, raw: &str) -> Vec<String> {
        self.capsules
            .iter()
            .filter(|c| raw.contains(&c.display))
            .map(|c| c.display.clone())
            .collect()
    }

    /// True when two pool labels anchor overlapping spans in `raw` (e.g.
    /// nested `L` / `L #2` forms): splicing both would corrupt the payload.
    pub(crate) fn anchors_overlap(&self, raw: &str) -> bool {
        let mut spans: Vec<(usize, usize)> = self
            .capsules
            .iter()
            .filter_map(|c| raw.find(&c.display).map(|pos| (pos, pos + c.display.len())))
            .collect();
        spans.sort_unstable();
        spans.windows(2).any(|w| w[0].1 > w[1].0)
    }

    /// Expands every referenced label back to its raw payload, splicing from
    /// the end so earlier offsets stay valid.
    pub(crate) fn expand(&self, raw: &str) -> String {
        if self.capsules.is_empty() {
            return raw.to_owned();
        }
        let mut text = raw.to_owned();
        let mut anchors: Vec<(usize, usize, String)> = self
            .capsules
            .iter()
            .filter_map(|c| {
                text.find(&c.display).map(|pos| (pos, c.display.len(), c.raw_text.clone()))
            })
            .collect();
        anchors.sort_by_key(|(pos, _, _)| std::cmp::Reverse(*pos));
        for (pos, len, payload) in anchors {
            text.replace_range(pos..pos + len, &payload);
        }
        text
    }

    /// Consumes the capsules whose labels `used` references (mirrors the
    /// composer's submit-time `pills.clear()`): later messages must not
    /// re-expand them, and freed labels stay unique.
    pub(crate) fn consume(&mut self, used: &[String]) {
        self.capsules.retain(|c| !used.contains(&c.display));
    }
}
