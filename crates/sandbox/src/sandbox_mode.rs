//! Sandbox enforcement modes for the default-on `m06_sandbox_isolation` policy.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Three-tier sandbox posture resolved from profile config and CLI flags.
///
/// - [`SandboxMode::Guard`] (default): the denylist-only guard posture — reads, ordinary
///   writes and network are allowed by default (no toolchain allowlist to misconfigure),
///   and only a narrow high-risk denylist (credential stores, persistence injection
///   points, system dirs, cloud metadata) is enforced via app-layer HITL escalation plus
///   an OS-level deny-write override. Interactive sessions have zero hard blocks.
/// - [`SandboxMode::StrictUntrusted`]: the historical fail-closed posture — no network,
///   whole-tree read confinement, hard denial instead of HITL escalation.
/// - [`SandboxMode::Off`]: `m06` enforcement is inert (app-layer guards only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    #[default]
    #[serde(alias = "workspace_write")]
    Guard,
    StrictUntrusted,
    Off,
}

impl SandboxMode {
    /// Parses user-facing aliases: `guard` (default), `strict`, `off`. Legacy
    /// `workspace_write` aliases keep parsing to [`SandboxMode::Guard`] so older
    /// profiles and scripts stay valid.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "guard" | "denylist" | "denylist-only" | "denylist_only" | "workspace_write"
            | "workspace-write" | "ws" | "write" | "normal" => Some(Self::Guard),
            "strict_untrusted" | "strict-untrusted" | "strict" | "untrusted" => {
                Some(Self::StrictUntrusted)
            }
            "off" | "disabled" | "none" => Some(Self::Off),
            _ => None,
        }
    }

    /// Short HUD badge label (emoji prefix included, locale-independent).
    pub fn badge(&self, backend_supported: bool) -> String {
        match self {
            Self::Guard => {
                if backend_supported {
                    "🛡 guard".to_owned()
                } else {
                    "🛡 app-only".to_owned()
                }
            }
            Self::StrictUntrusted => "🔒 strict".to_owned(),
            Self::Off => "⚠ sandbox:off".to_owned(),
        }
    }
}

impl fmt::Display for SandboxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Guard => f.write_str("guard"),
            Self::StrictUntrusted => f.write_str("strict_untrusted"),
            Self::Off => f.write_str("off"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_is_default_and_legacy_aliases_resolve() {
        assert_eq!(SandboxMode::default(), SandboxMode::Guard);
        assert_eq!(SandboxMode::parse("guard"), Some(SandboxMode::Guard));
        assert_eq!(SandboxMode::parse(" ws "), Some(SandboxMode::Guard));
        assert_eq!(
            SandboxMode::parse("workspace_write"),
            Some(SandboxMode::Guard),
            "legacy profiles keep working"
        );
        assert_eq!(SandboxMode::parse("strict"), Some(SandboxMode::StrictUntrusted));
        assert_eq!(SandboxMode::parse("off"), Some(SandboxMode::Off));
        assert_eq!(SandboxMode::parse("bogus"), None);
        assert_eq!(
            serde_json::from_str::<SandboxMode>("\"workspace_write\"").unwrap(),
            SandboxMode::Guard
        );
        assert_eq!(
            serde_json::from_str::<SandboxMode>("\"guard\"").unwrap(),
            SandboxMode::Guard
        );
        assert_eq!(
            serde_json::to_string(&SandboxMode::Guard).unwrap(),
            "\"guard\""
        );
    }

    #[test]
    fn hud_badges_match_guard_spec() {
        assert_eq!(SandboxMode::Guard.badge(true), "🛡 guard");
        assert_eq!(SandboxMode::Guard.badge(false), "🛡 app-only");
        assert_eq!(SandboxMode::StrictUntrusted.badge(true), "🔒 strict");
        assert_eq!(SandboxMode::Off.badge(true), "⚠ sandbox:off");
        assert_eq!(SandboxMode::Guard.to_string(), "guard");
    }
}
