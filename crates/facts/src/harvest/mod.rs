//! Read-only harvesting from `M14` (`blackboard.db` + `events.jsonl`) and legacy local knowledge
//! sources (`experience_cards.jsonl` and Markdown notes).

pub mod legacy;
pub mod m14;

pub use legacy::{
    LegacyImportReport, import_experience_cards_jsonl, import_markdown_note,
};
pub use m14::{M14HarvestOptions, M14HarvestReport, harvest_from_m14_blackboard};
