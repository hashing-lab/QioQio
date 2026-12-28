//! Shell completion script generator for `qioqio-harness completion <bash|zsh|fish>`.

use crate::commands::CompletionShell;

const SUBCOMMANDS: &[(&str, &str)] = &[
    ("chat", "Start an interactive multi-turn chat session"),
    ("run", "Execute a non-interactive task"),
    ("review", "Run prioritized code review on uncommitted changes, branch, or commit"),
    ("resume", "Resume a previous interactive session by id/title or --last"),
    ("fork", "Fork a previous interactive session into an independent sibling session"),
    ("sessions", "Manage saved sessions (list, rename, archive, unarchive, delete)"),
    ("setup", "Run the 5-step onboarding & credential setup wizard"),
    ("doctor", "Diagnose sandbox, network proxy, provider credentials, and adapters"),
    ("completion", "Generate shell completion scripts (bash, zsh, fish)"),
    ("recommend", "Recommend a 4-D task diagnostic profile, topology, and sandbox"),
    ("replay", "Replay events from an event log JSONL"),
    ("tree", "Inspect or roll back the tree head pointer on an event log"),
    ("agents", "List active executors, sandbox config, and plugins"),
    ("bb", "Interact with the shared blackboard"),
    ("bb-mcp", "Serve the shared blackboard over MCP stdio"),
    ("harness-mcp", "Serve live harness control tools over MCP stdio"),
    ("eval", "Run an offline evaluation suite and Deletion Test ablation"),
    ("compact", "Compact a persisted session context log cleanly"),
    ("daemon", "Start a persistent background session daemon"),
    ("attach", "Attach to a running daemon session"),
    ("curate", "Scan .agents/skills/ and reversibly archive stale skills"),
    ("skill", "Manage local, imported, and remote SKILL.md playbooks"),
    ("mcp", "Manage Global and Project MCP servers, secrets, trust, and probes"),
];

const COMMON_FLAGS: &[&str] = &[
    "--profile",
    "--model-profile",
    "--profile-overlay",
    "--workdir",
    "--model",
    "--provider",
    "--sandbox",
    "--no-sandbox",
    "--ui",
    "--prompt",
    "--resume",
    "--last",
    "--base",
    "--commit",
    "--uncommitted",
    "--json",
    "--untrusted-repo",
    "--help",
    "--version",
];

/// Renders a shell completion script for `qioqio-harness` targeting `shell`.
pub fn generate_completion_script(shell: CompletionShell) -> String {
    match shell {
        CompletionShell::Bash => generate_bash(),
        CompletionShell::Zsh => generate_zsh(),
        CompletionShell::Fish => generate_fish(),
    }
}

fn generate_bash() -> String {
    let cmds = SUBCOMMANDS
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(" ");
    let flags = COMMON_FLAGS.join(" ");
    format!(
        r#"# bash completion for qioqio-harness
_qioqio_harness_completions() {{
    local cur prev words cword
    cur="${{COMP_WORDS[COMP_CWORD]}}"
    prev="${{COMP_WORDS[COMP_CWORD-1]}}"

    if [[ ${{COMP_CWORD}} -eq 1 ]]; then
        COMPREPLY=( $(compgen -W "{cmds} {flags}" -- "$cur") )
        return 0
    fi

    case "$prev" in
        --profile)
            COMPREPLY=( $(compgen -W "minimal software-dev code-audit cyber general-collab-proposal" -- "$cur") )
            return 0
            ;;
        --ui)
            COMPREPLY=( $(compgen -W "auto tui plain" -- "$cur") )
            return 0
            ;;
        --sandbox)
            COMPREPLY=( $(compgen -W "local git_worktree docker" -- "$cur") )
            return 0
            ;;
        sessions)
            COMPREPLY=( $(compgen -W "list rename archive unarchive delete" -- "$cur") )
            return 0
            ;;
        skill)
            COMPREPLY=( $(compgen -W "list add new copy show enable disable remove check-updates update" -- "$cur") )
            return 0
            ;;
        mcp)
            COMPREPLY=( $(compgen -W "list add import copy enable disable remove secret test trust" -- "$cur") )
            return 0
            ;;
        completion)
            COMPREPLY=( $(compgen -W "bash zsh fish" -- "$cur") )
            return 0
            ;;
    esac

    if [[ "$cur" == -* ]]; then
        COMPREPLY=( $(compgen -W "{flags}" -- "$cur") )
    else
        COMPREPLY=( $(compgen -f -- "$cur") )
    fi
}}

complete -F _qioqio_harness_completions qioqio-harness
"#
    )
}

fn generate_zsh() -> String {
    let mut cmd_lines = String::new();
    for (name, desc) in SUBCOMMANDS {
        cmd_lines.push_str(&format!("        '{name}:{desc}'\n"));
    }
    format!(
        r#"#compdef qioqio-harness

_qioqio_harness() {{
    local -a commands
    commands=(
{cmd_lines}    )

    _arguments -C \
        '1:command:->cmds' \
        '*::arg:->args'

    case "$state" in
        cmds)
            _describe -t commands 'qioqio-harness commands' commands
            ;;
        args)
            case "$words[1]" in
                sessions)
                    local -a subcmds
                    subcmds=('list:List saved sessions' 'rename:Rename a session' 'archive:Archive a session' 'unarchive:Unarchive a session' 'delete:Delete a session')
                    _describe -t commands 'sessions subcommands' subcmds
                    ;;
                completion)
                    _values 'shell' bash zsh fish
                    ;;
                *)
                    _files
                    ;;
            esac
            ;;
    esac
}}

compdef _qioqio_harness qioqio-harness
"#
    )
}

fn generate_fish() -> String {
    let mut out = String::from("# fish completion for qioqio-harness\n");
    for (name, desc) in SUBCOMMANDS {
        out.push_str(&format!(
            "complete -c qioqio-harness -n '__fish_use_subcommand' -a '{name}' -d '{desc}'\n"
        ));
    }
    out.push_str("complete -c qioqio-harness -n '__fish_seen_subcommand_from sessions' -a 'list rename archive unarchive delete'\n");
    out.push_str("complete -c qioqio-harness -n '__fish_seen_subcommand_from completion' -a 'bash zsh fish'\n");
    out.push_str("complete -c qioqio-harness -l profile -xa 'minimal software-dev code-audit cyber general-collab-proposal'\n");
    out.push_str("complete -c qioqio-harness -l ui -xa 'auto tui plain'\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_bash_zsh_and_fish_completions() {
        let bash = generate_completion_script(CompletionShell::Bash);
        assert!(bash.contains("complete -F _qioqio_harness_completions qioqio-harness"));
        assert!(bash.contains("review"));
        assert!(bash.contains("sessions"));

        let zsh = generate_completion_script(CompletionShell::Zsh);
        assert!(zsh.contains("#compdef qioqio-harness"));
        assert!(zsh.contains("doctor"));

        let fish = generate_completion_script(CompletionShell::Fish);
        assert!(fish.contains("complete -c qioqio-harness"));
        assert!(fish.contains("fork"));
    }
}
