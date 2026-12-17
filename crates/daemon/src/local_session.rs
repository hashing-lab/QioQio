//! Stdio protocol between the native Desktop client and a local Harness session owner.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalWorkMode {
    #[default]
    Act,
    Plan,
    Auto,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum LocalSessionAction {
    Turn { prompt: String },
    SwitchScenario { scenario: String },
    ReadBlackboard,
    WriteBlackboard { key: String, value: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalSessionStart {
    pub work_mode: LocalWorkMode,
    #[serde(default)]
    pub previous_scenario: Option<String>,
    #[serde(flatten)]
    pub action: LocalSessionAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum LocalSessionInput {
    MessageChild {
        session_id: String,
        request_id: String,
        message: String,
    },
    #[serde(rename = "steer")]
    Steer {
        prompt: String,
    },
    Resolve {
        request_id: String,
        choice: Option<usize>,
    },
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalApproval {
    pub id: String,
    pub high_risk: bool,
    pub tool: Option<String>,
    pub question: String,
    pub target: Option<String>,
    pub options: Vec<String>,
    pub default_choice: Option<usize>,
    pub allow_once_choice: Option<usize>,
}

impl LocalApproval {
    pub fn allow_session_choice(&self) -> Option<usize> {
        self.options.iter().position(|option| option.starts_with("2) Allow "))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalBlackboardEntry {
    pub key: String,
    pub owner: String,
    pub status: String,
    pub kind: qioqio_core::BlackboardEntryKind,
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSessionStatus {
    pub scenario: String,
    pub scenario_locked_by_user: bool,
    pub work_mode: LocalWorkMode,
    pub enabled_modules: Vec<String>,
    pub context_used_tokens: u64,
    pub context_window_tokens: u64,
    #[serde(default)]
    pub context_breakdown: Vec<String>,
    pub prefix_guard_epochs: Vec<u64>,
    pub frontier_covered: usize,
    pub frontier_total: usize,
    pub facts_count: usize,
    pub findings_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LocalSessionOutput {
    LocalChild {
        call_id: String,
        session_id: String,
        writable: bool,
    },
    LocalChildActivity {
        session_id: String,
        tool: String,
        failed: bool,
    },
    LocalChildReceipt {
        session_id: String,
        request_id: String,
        delivery: ChildDelivery,
    },
    LocalApproval {
        approval: LocalApproval,
    },
    LocalStatus {
        status: LocalSessionStatus,
    },
    LocalBlackboard {
        entries: Vec<LocalBlackboardEntry>,
    },
    LocalBlackboardMutation {
        key: String,
        kind: Option<qioqio_core::BlackboardEntryKind>,
        op: qioqio_core::BlackboardOp,
    },
    LocalNotice {
        message: String,
    },
    LocalDone,
}

/// Queue acceptance and consumption by the child engine are different events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildDelivery {
    Queued,
    Received,
    Unavailable,
    ReadOnly,
    Rejected,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steer_input_roundtrips_compact_wire_json() {
        let input = LocalSessionInput::Steer {
            prompt: "Focus on primary RFC specs and skip blog recaps".to_owned(),
        };
        let encoded = serde_json::to_string(&input).expect("serialize steer");
        assert!(encoded.contains(r#""action":"steer""#), "encoded={encoded}");
        assert!(
            encoded.contains(r#""prompt":"Focus on primary RFC specs and skip blog recaps""#),
            "encoded={encoded}"
        );
        let decoded: LocalSessionInput = serde_json::from_str(&encoded).expect("deserialize steer");
        assert_eq!(decoded, input);
    }
}
