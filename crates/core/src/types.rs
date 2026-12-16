use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! define_id {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4().to_string())
            }

            pub fn from_string(s: impl Into<String>) -> Self {
                Self(s.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

define_id!(SessionId);
define_id!(AgentId);
define_id!(EventId);
define_id!(TaskId);
define_id!(ToolCallId);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExecutorKind {
    Native,
    Acp { adapter: String },
    GenericCli { command: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutorKindTag {
    Native,
    Acp,
    GenericCli,
}

impl ExecutorKind {
    pub fn tag(&self) -> ExecutorKindTag {
        match self {
            Self::Native => ExecutorKindTag::Native,
            Self::Acp { .. } => ExecutorKindTag::Acp,
            Self::GenericCli { .. } => ExecutorKindTag::GenericCli,
        }
    }
}

impl fmt::Display for ExecutorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Native => f.write_str("native"),
            Self::Acp { adapter } => write!(f, "acp:{adapter}"),
            Self::GenericCli { command } => write!(f, "cli:{command}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tier", rename_all = "snake_case")]
pub enum Durability {
    Substrate,
    Capability,
    Scaffold {
        introduced_at: String,
        expires_at: String,
        rationale: String,
    },
}

impl Durability {
    pub fn is_scaffold(&self) -> bool {
        matches!(self, Self::Scaffold { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    pub durability: Durability,
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookStage {
    BeforeAgent,
    BeforeModel,
    WrapModelCall,
    AfterModel,
    WrapToolCall,
    PreCompact,
    OnStop,
    AfterAgent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Zero,
    Minimal,
    Low,
    Medium,
    High,
    Max,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl TokenUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    pub fn total(&self) -> u64 {
        self.total_tokens()
    }

    /// Cache-discounted token count used for budget-limit accounting (`BudgetUsage`):
    /// `uncached_input + cached_input / 10 + output_tokens`.
    ///
    /// When `cached_tokens == 0`, equals [`Self::total_tokens`]. When prompt caching hits at high
    /// rates (e.g. 95%+ KV-cache reuse across long multi-stage sessions), cached input tokens are
    /// weighted at 10% so high-cache-hit fast models are not prematurely stopped by `max_tokens`.
    pub fn effective_budget_tokens(&self) -> u64 {
        let cached = self.cached_tokens.min(self.input_tokens);
        let uncached_input = self.input_tokens.saturating_sub(cached);
        uncached_input
            .saturating_add(cached / 10)
            .saturating_add(self.output_tokens)
    }

    pub fn accumulate(&mut self, other: &TokenUsage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(other.cached_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(other.cache_creation_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetLimits {
    pub max_steps: usize,
    pub max_tokens: u64,
    pub max_wall_secs: u64,
}

impl Default for BudgetLimits {
    fn default() -> Self {
        Self {
            max_steps: 64,
            max_tokens: 500_000,
            max_wall_secs: 600,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetUsage {
    pub steps: usize,
    pub total_tokens: u64,
    pub elapsed_secs: u64,
}

/// Pure-Rust deterministic 64-bit FNV-1a hex digest.
pub fn fnv1a_hex(bytes: &[u8]) -> String {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_uniqueness_and_serde_transparent() {
        let s1 = SessionId::new();
        let s2 = SessionId::new();
        assert_ne!(s1, s2);
        let json = serde_json::to_string(&s1).unwrap();
        assert_eq!(json, format!("\"{}\"", s1.as_str()));
        let round: SessionId = serde_json::from_str(&json).unwrap();
        assert_eq!(round, s1);

        let a = AgentId::from_string("agent-1");
        let e = EventId::from("evt-1");
        let t = TaskId::new();
        let c = ToolCallId::new();
        assert_eq!(a.as_ref(), "agent-1");
        assert_eq!(e.to_string(), "evt-1");
        assert_ne!(t.as_str(), c.as_str());
    }

    #[test]
    fn durability_scaffold_serde_and_flag() {
        let sub = Durability::Substrate;
        let cap = Durability::Capability;
        let scaf = Durability::Scaffold {
            introduced_at: "2026-11-26".to_owned(),
            expires_at: "2027-02-24".to_owned(),
            rationale: "Temporary checklist".to_owned(),
        };

        assert!(!sub.is_scaffold());
        assert!(!cap.is_scaffold());
        assert!(scaf.is_scaffold());

        for tier in [&sub, &cap, &scaf] {
            let s = serde_json::to_string(tier).unwrap();
            let decoded: Durability = serde_json::from_str(&s).unwrap();
            assert_eq!(&decoded, tier);
        }
    }

    #[test]
    fn token_usage_accumulate_saturating() {
        let mut a = TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            cached_tokens: 20,
            cache_creation_tokens: 10,
            reasoning_tokens: 5,
        };
        let b = TokenUsage {
            input_tokens: u64::MAX,
            output_tokens: 25,
            cached_tokens: 30,
            cache_creation_tokens: 40,
            reasoning_tokens: 15,
        };

        assert_eq!(a.total_tokens(), 150);
        assert_eq!(a.total(), 150);
        assert_eq!(a.effective_budget_tokens(), 80 + 2 + 50);

        let no_cache = TokenUsage {
            input_tokens: 100_000,
            output_tokens: 2_000,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        };
        assert_eq!(no_cache.effective_budget_tokens(), no_cache.total_tokens());

        let high_cache = TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 5_000,
            cached_tokens: 960_000,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
        };
        assert_eq!(high_cache.total_tokens(), 1_005_000);
        assert_eq!(high_cache.effective_budget_tokens(), 40_000 + 96_000 + 5_000);

        a.accumulate(&b);
        assert_eq!(a.input_tokens, u64::MAX);
        assert_eq!(a.output_tokens, 75);
        assert_eq!(a.cached_tokens, 50);
        assert_eq!(a.cache_creation_tokens, 50);
        assert_eq!(a.reasoning_tokens, 20);
    }

    #[test]
    fn executor_kind_tag_and_fnv1a_deterministic() {
        assert_eq!(ExecutorKind::Native.tag(), ExecutorKindTag::Native);
        assert_eq!(
            ExecutorKind::Acp {
                adapter: "pi".to_owned()
            }
            .tag(),
            ExecutorKindTag::Acp
        );
        assert_eq!(
            ExecutorKind::GenericCli {
                command: "echo".to_owned()
            }
            .tag(),
            ExecutorKindTag::GenericCli
        );
        assert_eq!(fnv1a_hex(b"qioqio"), fnv1a_hex(b"qioqio"));
        assert_ne!(fnv1a_hex(b"qioqio"), fnv1a_hex(b"harness"));
    }
}
