//! Read-only `~/.ssh/config` host discovery for Desktop native SSH quick-connect.
//!
//! Security invariant: NEVER reads private keys or passwords; only parses non-wildcard `Host`
//! aliases and display metadata (`HostName`, `User`, `Port`, `ProxyJump`) from the user's own
//! OpenSSH client configuration file.

use std::collections::HashSet;
use std::path::PathBuf;

/// A concrete `Host` alias discovered from `~/.ssh/config`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshConfigHostEntry {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub proxy_jump: Option<String>,
}

impl SshConfigHostEntry {
    /// Formats a default `ssh://` URI targeting this alias's remote home directory.
    #[must_use]
    pub fn default_ssh_uri(&self) -> String {
        format!("ssh://{}/~", self.alias)
    }

    /// Concise secondary summary for UI badges (e.g. `alice@10.0.0.5:2222`).
    #[must_use]
    pub fn display_detail(&self) -> String {
        let host = self.hostname.as_deref().unwrap_or(self.alias.as_str());
        let base = match self.user.as_deref() {
            Some(u) if !u.is_empty() => format!("{u}@{host}"),
            _ => host.to_owned(),
        };
        match self.port {
            Some(p) if p != 22 => format!("{base}:{p}"),
            _ => base,
        }
    }
}

/// Discovers concrete SSH host aliases from the current user's `~/.ssh/config`.
#[must_use]
pub fn discover_ssh_config_hosts() -> Vec<SshConfigHostEntry> {
    let Some(path) = default_ssh_config_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_ssh_config_str(&raw)
}

fn default_ssh_config_path() -> Option<PathBuf> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()?;
    let trimmed = home.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed).join(".ssh").join("config"))
}

/// Parses OpenSSH client config text into concrete, non-wildcard [`SshConfigHostEntry`] records.
#[must_use]
pub fn parse_ssh_config_str(raw: &str) -> Vec<SshConfigHostEntry> {
    let mut entries: Vec<SshConfigHostEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut active_indices: Vec<usize> = Vec::new();

    for raw_line in raw.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((key_raw, val_raw)) = split_ssh_kv(line) else {
            continue;
        };
        let key = key_raw.to_ascii_lowercase();
        let val = val_raw.trim().trim_matches('"').trim();
        if val.is_empty() {
            continue;
        }

        match key.as_str() {
            "host" => {
                active_indices.clear();
                for token in val.split_whitespace() {
                    if token.contains('*')
                        || token.contains('?')
                        || token.starts_with('!')
                        || token.starts_with('-')
                    {
                        continue;
                    }
                    if seen.insert(token.to_owned()) {
                        let idx = entries.len();
                        entries.push(SshConfigHostEntry {
                            alias: token.to_owned(),
                            hostname: None,
                            user: None,
                            port: None,
                            proxy_jump: None,
                        });
                        active_indices.push(idx);
                    }
                }
            }
            "match" => {
                active_indices.clear();
            }
            "hostname" => {
                for &idx in &active_indices {
                    if entries[idx].hostname.is_none() {
                        entries[idx].hostname = Some(val.to_owned());
                    }
                }
            }
            "user" => {
                for &idx in &active_indices {
                    if entries[idx].user.is_none() {
                        entries[idx].user = Some(val.to_owned());
                    }
                }
            }
            "port" => {
                if let Ok(port) = val.parse::<u16>() {
                    for &idx in &active_indices {
                        if entries[idx].port.is_none() {
                            entries[idx].port = Some(port);
                        }
                    }
                }
            }
            "proxyjump" => {
                for &idx in &active_indices {
                    if entries[idx].proxy_jump.is_none() {
                        entries[idx].proxy_jump = Some(val.to_owned());
                    }
                }
            }
            _ => {}
        }
    }

    entries
}

fn split_ssh_kv(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.splitn(2, |c: char| c.is_whitespace() || c == '=');
    let key = parts.next()?.trim();
    let rest = parts.next()?.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
    if key.is_empty() || rest.is_empty() {
        return None;
    }
    Some((key, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_concrete_hosts_and_skips_wildcards() {
        let cfg = r#"
# Global defaults
Host *
    ServerAliveInterval 60

Host gpu-box dev-linux
    HostName 10.0.1.42
    User hunter
    Port 2222
    ProxyJump bastion

Host win-workstation
    HostName=192.168.1.90
    User=Administrator
"#;
        let hosts = parse_ssh_config_str(cfg);
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].alias, "gpu-box");
        assert_eq!(hosts[0].display_detail(), "hunter@10.0.1.42:2222");
        assert_eq!(hosts[0].default_ssh_uri(), "ssh://gpu-box/~");
        assert_eq!(hosts[0].proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(hosts[1].alias, "dev-linux");
        assert_eq!(hosts[2].alias, "win-workstation");
        assert_eq!(hosts[2].display_detail(), "Administrator@192.168.1.90");
    }
}
