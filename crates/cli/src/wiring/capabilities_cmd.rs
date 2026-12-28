//! CLI command executors for `qioqio-harness skill ...` and `qioqio-harness mcp ...`.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use qioqio_adapters::probe_mcp_server;
use qioqio_profiles::capabilities::{
    CapabilityScope, CapabilitySourceKind, ConflictPolicy, McpSecretEntry, McpServerRecord,
    McpTransportKind, SkillUpdateStatus, apply_skill_update, check_skill_update,
    copy_external_mcp_to_qioqio, copy_external_skill_to_qioqio, create_blank_skill,
    delete_mcp_secrets, delete_mcp_server, delete_owned_skill, discover_all_mcp_servers,
    discover_all_skills, get_mcp_secrets_summary, import_local_skills, import_mcp_json_candidates,
    import_zip_skills, install_remote_skills, is_project_mcp_trusted, parse_mcp_json_preview,
    preview_local_skill_source, preview_remote_skill_source, preview_zip_skill_source,
    read_skill_markdown, resolve_qioqio_home, resolve_runtime_mcp_configs,
    revoke_project_mcp_trust, set_mcp_enabled, set_mcp_secrets, set_skill_enabled,
    trust_project_mcp, upsert_mcp_server,
};
use serde_json::{Value, json};

use crate::commands::{
    CliCapScope, CliCapScopeFilter, CliMcpTransport, McpArgs, McpSecretSubcommand, McpSubcommand,
    SkillArgs, SkillSubcommand,
};

fn to_scope(s: CliCapScope) -> CapabilityScope {
    match s {
        CliCapScope::Global => CapabilityScope::Global,
        CliCapScope::Project => CapabilityScope::Project,
    }
}

fn to_conflict(overwrite: bool, rename: bool) -> ConflictPolicy {
    if overwrite {
        ConflictPolicy::Overwrite
    } else if rename {
        ConflictPolicy::Rename
    } else {
        ConflictPolicy::Skip
    }
}

fn resolve_workdir(opt: Option<PathBuf>) -> Option<PathBuf> {
    opt.or_else(|| std::env::current_dir().ok())
}

fn matches_scope_filter(kind: &CapabilitySourceKind, filter: CliCapScopeFilter) -> bool {
    match filter {
        CliCapScopeFilter::All => true,
        CliCapScopeFilter::Global => matches!(kind, CapabilitySourceKind::QioQioGlobal),
        CliCapScopeFilter::Project => matches!(
            kind,
            CapabilitySourceKind::QioQioProject | CapabilitySourceKind::WorkspaceOther
        ),
        CliCapScopeFilter::External => matches!(kind, CapabilitySourceKind::ExternalReadOnly),
    }
}

fn looks_like_remote_source(raw: &str) -> bool {
    let t = raw.trim();
    if t.starts_with("https://") || t.starts_with("http://") {
        return true;
    }
    if Path::new(t).exists() {
        return false;
    }
    // GitHub `owner/repo` shorthand when not an existing local path.
    !t.starts_with('/') && !t.starts_with('.') && t.contains('/')
}

/// Executes `qioqio-harness skill <subcommand>` and returns structured JSON output.
pub async fn exec_skill_cli(args: SkillArgs) -> Result<Value> {
    let qhome = resolve_qioqio_home();
    let workdir = resolve_workdir(args.workdir);

    match args.op {
        SkillSubcommand::List { scope } => {
            let skills: Vec<_> = discover_all_skills(&qhome, workdir.as_deref())
                .into_iter()
                .filter(|s| matches_scope_filter(&s.source_kind, scope))
                .collect();
            Ok(json!({
                "action": "skill_list",
                "count": skills.len(),
                "skills": skills,
            }))
        }
        SkillSubcommand::Add {
            source,
            scope,
            skills,
            all,
            preview,
            overwrite,
            rename,
        } => {
            let cap_scope = to_scope(scope);
            let conflict = to_conflict(overwrite, rename);
            let target_root = match cap_scope {
                CapabilityScope::Global => Some(qhome.join("skills")),
                CapabilityScope::Project => workdir.as_ref().map(|w| w.join(".qioqio/skills")),
            };
            let selected = if all || skills.is_empty() {
                None
            } else {
                Some(skills.as_slice())
            };

            if looks_like_remote_source(&source) {
                let remote_preview =
                    preview_remote_skill_source(&source, target_root.as_deref()).await?;
                if preview {
                    return Ok(json!({
                        "action": "skill_preview",
                        "source": source,
                        "candidates": remote_preview.candidates,
                    }));
                }
                if remote_preview.candidates.len() > 1 && selected.is_none() && !all {
                    let names: Vec<_> = remote_preview
                        .candidates
                        .iter()
                        .map(|c| c.slug.as_str())
                        .collect();
                    bail!(
                        "remote source contains {} skills ({}); pass --skill <slug> or --all (or --preview)",
                        names.len(),
                        names.join(", ")
                    );
                }
                let report = install_remote_skills(
                    &remote_preview,
                    selected,
                    &qhome,
                    workdir.as_deref(),
                    cap_scope,
                    conflict,
                )?;
                return Ok(json!({ "action": "skill_add", "report": report }));
            }

            let local_path = PathBuf::from(&source);
            let is_zip = local_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("zip"));

            if is_zip {
                let cands = preview_zip_skill_source(&local_path, target_root.as_deref())?;
                if preview {
                    return Ok(json!({
                        "action": "skill_preview",
                        "source": source,
                        "candidates": cands,
                    }));
                }
                if cands.len() > 1 && selected.is_none() && !all {
                    let names: Vec<_> = cands.iter().map(|c| c.slug.as_str()).collect();
                    bail!(
                        "zip archive contains {} skills ({}); pass --skill <slug> or --all (or --preview)",
                        names.len(),
                        names.join(", ")
                    );
                }
                let report = import_zip_skills(
                    &local_path,
                    selected,
                    &qhome,
                    workdir.as_deref(),
                    cap_scope,
                    conflict,
                )?;
                Ok(json!({ "action": "skill_add", "report": report }))
            } else {
                let cands = preview_local_skill_source(&local_path, target_root.as_deref())?;
                if preview {
                    return Ok(json!({
                        "action": "skill_preview",
                        "source": source,
                        "candidates": cands,
                    }));
                }
                if cands.len() > 1 && selected.is_none() && !all {
                    let names: Vec<_> = cands.iter().map(|c| c.slug.as_str()).collect();
                    bail!(
                        "directory contains {} skills ({}); pass --skill <slug> or --all (or --preview)",
                        names.len(),
                        names.join(", ")
                    );
                }
                let report = import_local_skills(
                    &local_path,
                    selected,
                    &qhome,
                    workdir.as_deref(),
                    cap_scope,
                    conflict,
                )?;
                Ok(json!({ "action": "skill_add", "report": report }))
            }
        }
        SkillSubcommand::New {
            slug,
            name,
            description,
            body,
            scope,
            overwrite,
        } => {
            let entry = create_blank_skill(
                &qhome,
                workdir.as_deref(),
                to_scope(scope),
                &slug,
                name.as_deref(),
                &description,
                body.as_deref(),
                if overwrite {
                    ConflictPolicy::Overwrite
                } else {
                    ConflictPolicy::Skip
                },
            )?;
            Ok(json!({ "action": "skill_new", "skill": entry }))
        }
        SkillSubcommand::Copy {
            name,
            scope,
            overwrite,
            rename,
        } => {
            let all_skills = discover_all_skills(&qhome, workdir.as_deref());
            let source = all_skills
                .iter()
                .find(|s| s.read_only && (s.name == name || s.slug == name))
                .or_else(|| all_skills.iter().find(|s| s.name == name || s.slug == name))
                .ok_or_else(|| anyhow::anyhow!("skill '{name}' not found"))?;
            let copied = copy_external_skill_to_qioqio(
                &qhome,
                workdir.as_deref(),
                &source.dir,
                to_scope(scope),
                to_conflict(overwrite, rename),
            )?;
            Ok(json!({ "action": "skill_copy", "skill": copied }))
        }
        SkillSubcommand::Show { name } => {
            let all_skills = discover_all_skills(&qhome, workdir.as_deref());
            let entry = all_skills
                .into_iter()
                .find(|s| s.name == name || s.slug == name)
                .ok_or_else(|| anyhow::anyhow!("skill '{name}' not found"))?;
            let markdown = read_skill_markdown(&entry.path)?;
            Ok(json!({
                "action": "skill_show",
                "skill": entry,
                "markdown": markdown,
            }))
        }
        SkillSubcommand::Enable { name, scope } => {
            set_skill_enabled(&qhome, workdir.as_deref(), to_scope(scope), &name, true)?;
            Ok(json!({
                "action": "skill_enable",
                "name": name,
                "scope": to_scope(scope).as_str(),
                "enabled": true,
            }))
        }
        SkillSubcommand::Disable { name, scope } => {
            set_skill_enabled(&qhome, workdir.as_deref(), to_scope(scope), &name, false)?;
            Ok(json!({
                "action": "skill_disable",
                "name": name,
                "scope": to_scope(scope).as_str(),
                "enabled": false,
            }))
        }
        SkillSubcommand::Remove { slug, scope } => {
            delete_owned_skill(&qhome, workdir.as_deref(), to_scope(scope), &slug)?;
            Ok(json!({
                "action": "skill_remove",
                "slug": slug,
                "scope": to_scope(scope).as_str(),
                "removed": true,
            }))
        }
        SkillSubcommand::CheckUpdates => {
            let all_skills = discover_all_skills(&qhome, workdir.as_deref());
            let mut results = Vec::new();
            for sk in all_skills.into_iter().filter(|s| !s.read_only && s.upstream.is_some()) {
                let status = check_skill_update(&sk).await;
                results.push(json!({
                    "slug": sk.slug,
                    "name": sk.name,
                    "scope": sk.scope,
                    "update": status,
                }));
            }
            Ok(json!({
                "action": "skill_check_updates",
                "checked": results.len(),
                "results": results,
            }))
        }
        SkillSubcommand::Update { slug, all } => {
            if !all && slug.is_none() {
                bail!("pass a skill <slug> or --all");
            }
            let candidates: Vec<_> = discover_all_skills(&qhome, workdir.as_deref())
                .into_iter()
                .filter(|s| {
                    !s.read_only
                        && s.upstream.is_some()
                        && (all || slug.as_deref() == Some(s.slug.as_str()) || slug.as_deref() == Some(s.name.as_str()))
                })
                .collect();
            let mut updated = Vec::new();
            let mut up_to_date = Vec::new();
            let mut errors = Vec::new();
            for sk in candidates {
                match check_skill_update(&sk).await {
                    SkillUpdateStatus::UpdateAvailable {
                        remote_hash,
                        remote_version,
                        remote_markdown,
                        ..
                    } => {
                        match apply_skill_update(
                            &qhome,
                            workdir.as_deref(),
                            &sk,
                            &remote_markdown,
                            &remote_hash,
                            remote_version.as_deref(),
                        ) {
                            Ok(path) => updated.push(json!({
                                "slug": sk.slug,
                                "path": path,
                                "version": remote_version,
                            })),
                            Err(err) => errors.push(json!({
                                "slug": sk.slug,
                                "error": err.to_string(),
                            })),
                        }
                    }
                    SkillUpdateStatus::UpToDate { .. } => up_to_date.push(sk.slug),
                    SkillUpdateStatus::Untracked => {}
                    SkillUpdateStatus::Error { message } => {
                        errors.push(json!({ "slug": sk.slug, "error": message }));
                    }
                }
            }
            Ok(json!({
                "action": "skill_update",
                "updated": updated,
                "upToDate": up_to_date,
                "errors": errors,
            }))
        }
    }
}

fn parse_kv_pairs(pairs: &[String]) -> (Vec<String>, BTreeMap<String, String>) {
    let mut keys = Vec::new();
    let mut map = BTreeMap::new();
    for raw in pairs {
        if let Some((k, v)) = raw.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                keys.push(key.to_owned());
                map.insert(key.to_owned(), v.to_owned());
            }
        } else {
            let key = raw.trim();
            if !key.is_empty() {
                keys.push(key.to_owned());
            }
        }
    }
    (keys, map)
}

/// Executes `qioqio-harness mcp <subcommand>` and returns structured JSON output.
pub async fn exec_mcp_cli(args: McpArgs) -> Result<Value> {
    let qhome = resolve_qioqio_home();
    let workdir = resolve_workdir(args.workdir);

    match args.op {
        McpSubcommand::List { scope } => {
            let snap = discover_all_mcp_servers(&qhome, workdir.as_deref());
            let servers: Vec<_> = snap
                .servers
                .into_iter()
                .filter(|s| matches_scope_filter(&s.source_kind, scope))
                .collect();
            Ok(json!({
                "action": "mcp_list",
                "count": servers.len(),
                "projectTrust": snap.project_trust,
                "globalMcpPath": snap.global_mcp_path,
                "projectMcpPath": snap.project_mcp_path,
                "servers": servers,
            }))
        }
        McpSubcommand::Add {
            name,
            scope,
            transport,
            command,
            args: cmd_args,
            cwd,
            url,
            envs,
            headers,
            tool_prefix,
            deferred,
            target_agents,
            note,
            overwrite,
        } => {
            let cap_scope = to_scope(scope);
            if !overwrite {
                let snap = discover_all_mcp_servers(&qhome, workdir.as_deref());
                if snap
                    .servers
                    .iter()
                    .any(|s| s.scope == Some(cap_scope) && s.config.name == name)
                {
                    bail!(
                        "MCP server '{name}' already exists in {} scope (pass --overwrite to replace)",
                        cap_scope.as_str()
                    );
                }
            }
            let effective_transport = match transport {
                Some(CliMcpTransport::Stdio) => McpTransportKind::Stdio,
                Some(CliMcpTransport::StreamableHttp) => McpTransportKind::StreamableHttp,
                Some(CliMcpTransport::Sse) => McpTransportKind::Sse,
                None => {
                    if let Some(ref u) = url {
                        if u.to_ascii_lowercase().contains("/sse") {
                            McpTransportKind::Sse
                        } else {
                            McpTransportKind::StreamableHttp
                        }
                    } else {
                        McpTransportKind::Stdio
                    }
                }
            };
            let (env_keys, env_secrets) = parse_kv_pairs(&envs);
            let (header_keys, header_secrets) = parse_kv_pairs(&headers);
            let record = McpServerRecord {
                name: name.clone(),
                transport: effective_transport,
                command,
                args: cmd_args,
                cwd,
                url,
                env_keys,
                header_keys,
                tool_prefix,
                deferred,
                disabled: false,
                target_agents,
                note,
            };
            let secrets = if env_secrets.is_empty() && header_secrets.is_empty() {
                None
            } else {
                Some(McpSecretEntry {
                    env: env_secrets,
                    headers: header_secrets,
                })
            };
            let path = upsert_mcp_server(&qhome, workdir.as_deref(), cap_scope, record.clone(), secrets)?;
            Ok(json!({
                "action": "mcp_add",
                "scope": cap_scope.as_str(),
                "path": path,
                "server": record,
            }))
        }
        McpSubcommand::Import {
            source,
            scope,
            servers,
            all,
            preview,
            overwrite,
            rename,
        } => {
            let cap_scope = to_scope(scope);
            let raw = if source == "-" {
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .context("failed reading JSON from stdin")?;
                buf
            } else {
                std::fs::read_to_string(&source)
                    .with_context(|| format!("failed reading MCP JSON '{source}'"))?
            };
            let cands = parse_mcp_json_preview(&raw, &qhome, workdir.as_deref(), cap_scope)?;
            if preview {
                let safe_cands: Vec<_> = cands
                    .iter()
                    .map(|c| {
                        json!({
                            "name": c.record.name,
                            "transport": c.record.transport,
                            "endpoint": c.record.endpoint_display(),
                            "secretEnvKeys": c.secret_env.keys().collect::<Vec<_>>(),
                            "secretHeaderKeys": c.secret_headers.keys().collect::<Vec<_>>(),
                            "alreadyExists": c.already_exists,
                        })
                    })
                    .collect();
                return Ok(json!({
                    "action": "mcp_preview",
                    "candidates": safe_cands,
                }));
            }
            let selected = if all || servers.is_empty() {
                None
            } else {
                Some(servers.as_slice())
            };
            if cands.len() > 1 && selected.is_none() && !all {
                let names: Vec<_> = cands.iter().map(|c| c.record.name.as_str()).collect();
                bail!(
                    "JSON contains {} MCP servers ({}); pass --server <name> or --all (or --preview)",
                    names.len(),
                    names.join(", ")
                );
            }
            let report = import_mcp_json_candidates(
                &cands,
                selected,
                &qhome,
                workdir.as_deref(),
                cap_scope,
                to_conflict(overwrite, rename),
            )?;
            Ok(json!({ "action": "mcp_import", "report": report }))
        }
        McpSubcommand::Copy {
            name,
            scope,
            overwrite,
            rename,
        } => {
            let snap = discover_all_mcp_servers(&qhome, workdir.as_deref());
            let ext = snap
                .servers
                .iter()
                .find(|s| s.read_only && s.config.name == name)
                .or_else(|| snap.servers.iter().find(|s| s.config.name == name))
                .ok_or_else(|| anyhow::anyhow!("MCP server '{name}' not found"))?;
            let saved = copy_external_mcp_to_qioqio(
                &qhome,
                workdir.as_deref(),
                &ext.config,
                to_scope(scope),
                to_conflict(overwrite, rename),
            )?;
            Ok(json!({ "action": "mcp_copy", "server": saved }))
        }
        McpSubcommand::Enable { name, scope } => {
            set_mcp_enabled(&qhome, workdir.as_deref(), to_scope(scope), &name, true)?;
            Ok(json!({ "action": "mcp_enable", "name": name, "enabled": true }))
        }
        McpSubcommand::Disable { name, scope } => {
            set_mcp_enabled(&qhome, workdir.as_deref(), to_scope(scope), &name, false)?;
            Ok(json!({ "action": "mcp_disable", "name": name, "enabled": false }))
        }
        McpSubcommand::Remove { name, scope } => {
            let removed = delete_mcp_server(&qhome, workdir.as_deref(), to_scope(scope), &name)?;
            Ok(json!({ "action": "mcp_remove", "name": name, "removed": removed }))
        }
        McpSubcommand::Secret { op } => match op {
            McpSecretSubcommand::List { name, scope } => {
                let sum = get_mcp_secrets_summary(&qhome, workdir.as_deref(), to_scope(scope), &name);
                Ok(json!({ "action": "mcp_secret_list", "name": name, "summary": sum }))
            }
            McpSecretSubcommand::Set {
                name,
                scope,
                envs,
                headers,
            } => {
                let cap_scope = to_scope(scope);
                let (_, env_map) = parse_kv_pairs(&envs);
                let (_, hdr_map) = parse_kv_pairs(&headers);
                // Merge into existing resolved secrets for this server so unrelated keys stay intact.
                let mut merged = McpSecretEntry::default();
                let resolved = resolve_runtime_mcp_configs(&qhome, workdir.as_deref(), false, None);
                if let Some(existing) = resolved
                    .into_iter()
                    .find(|s| s.scope == cap_scope && s.record.name == name)
                {
                    merged.env = existing.env;
                    merged.headers = existing.headers;
                }
                merged.env.extend(env_map);
                merged.headers.extend(hdr_map);
                let sum = set_mcp_secrets(&qhome, workdir.as_deref(), cap_scope, &name, merged)?;
                Ok(json!({ "action": "mcp_secret_set", "name": name, "summary": sum }))
            }
            McpSecretSubcommand::Unset {
                name,
                scope,
                env_keys,
                header_keys,
                all,
            } => {
                let cap_scope = to_scope(scope);
                if all {
                    delete_mcp_secrets(&qhome, workdir.as_deref(), cap_scope, &name)?;
                    return Ok(json!({ "action": "mcp_secret_unset", "name": name, "cleared": true }));
                }
                let mut merged = McpSecretEntry::default();
                let resolved = resolve_runtime_mcp_configs(&qhome, workdir.as_deref(), false, None);
                if let Some(existing) = resolved
                    .into_iter()
                    .find(|s| s.scope == cap_scope && s.record.name == name)
                {
                    merged.env = existing.env;
                    merged.headers = existing.headers;
                }
                for k in &env_keys {
                    merged.env.remove(k.trim());
                }
                for k in &header_keys {
                    merged.headers.remove(k.trim());
                }
                let sum = set_mcp_secrets(&qhome, workdir.as_deref(), cap_scope, &name, merged)?;
                Ok(json!({ "action": "mcp_secret_unset", "name": name, "summary": sum }))
            }
        },
        McpSubcommand::Test { name, scope } => {
            let resolved = resolve_runtime_mcp_configs(&qhome, workdir.as_deref(), false, None);
            let target = resolved
                .into_iter()
                .find(|s| {
                    s.record.name == name
                        && scope.is_none_or(|sc| s.scope == to_scope(sc))
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "enabled & trusted MCP server '{name}' not found (check `qioqio-harness mcp list` or trust project `.mcp.json`)"
                    )
                })?;
            let cfg = super::mcp_loader::resolved_to_adapter_config(target)
                .ok_or_else(|| anyhow::anyhow!("MCP server '{name}' has incomplete transport config"))?;
            let probe = probe_mcp_server(cfg).await?;
            Ok(json!({ "action": "mcp_test", "probe": probe }))
        }
        McpSubcommand::Trust { status, revoke } => {
            let ws = workdir.ok_or_else(|| anyhow::anyhow!("workspace directory unavailable"))?;
            if status {
                let st = is_project_mcp_trusted(&qhome, &ws);
                return Ok(json!({ "action": "mcp_trust_status", "workdir": ws, "trust": st }));
            }
            if revoke {
                revoke_project_mcp_trust(&qhome, &ws)?;
                let st = is_project_mcp_trusted(&qhome, &ws);
                return Ok(json!({ "action": "mcp_trust_revoke", "workdir": ws, "trust": st }));
            }
            let st = trust_project_mcp(&qhome, &ws)?;
            Ok(json!({ "action": "mcp_trust", "workdir": ws, "trust": st }))
        }
    }
}

/// Formats human-readable CLI text for `qioqio-harness skill` & `qioqio-harness mcp`.
pub fn format_capabilities_cli_text(val: &Value) -> String {
    let action = val.get("action").and_then(Value::as_str).unwrap_or("");
    match action {
        "skill_list" => {
            let Some(arr) = val.get("skills").and_then(Value::as_array) else {
                return "No skills found.".into();
            };
            if arr.is_empty() {
                return "No skills found.".into();
            }
            let mut lines = vec![format!("Skills ({}):", arr.len())];
            for item in arr {
                let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                let src = item.get("sourceLabel").and_then(Value::as_str).unwrap_or("");
                let enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let ro = item.get("readOnly").and_then(Value::as_bool).unwrap_or(false);
                let desc = item.get("description").and_then(Value::as_str).unwrap_or("");
                let state = if enabled { "enabled" } else { "disabled" };
                let rw = if ro { "read-only" } else { "managed" };
                lines.push(format!("  ${name}  [{src} | {rw} | {state}]  {desc}"));
            }
            lines.join("\n")
        }
        "skill_show" => {
            let md = val.get("markdown").and_then(Value::as_str).unwrap_or("");
            md.to_owned()
        }
        "mcp_list" => {
            let Some(arr) = val.get("servers").and_then(Value::as_array) else {
                return "No MCP servers configured.".into();
            };
            let mut lines = vec![format!("MCP Servers ({}):", arr.len())];
            if let Some(pt) = val.get("projectTrust")
                && !pt.is_null()
            {
                let st = pt.get("state").and_then(Value::as_str).unwrap_or("unknown");
                lines.push(format!("  Project .mcp.json trust: {st}"));
            }
            for item in arr {
                let cfg = item.get("config");
                let name = cfg.and_then(|c| c.get("name")).and_then(Value::as_str).unwrap_or("");
                let transport = cfg
                    .and_then(|c| c.get("transport"))
                    .and_then(Value::as_str)
                    .unwrap_or("stdio");
                let disabled = cfg
                    .and_then(|c| c.get("disabled"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let src = item.get("sourceLabel").and_then(Value::as_str).unwrap_or("");
                let state = if disabled { "disabled" } else { "enabled" };
                lines.push(format!("  {name}  [{src} | {transport} | {state}]"));
            }
            lines.join("\n")
        }
        "mcp_test" => {
            if let Some(probe) = val.get("probe") {
                let name = probe.get("serverName").and_then(Value::as_str).unwrap_or("");
                let ver = probe.get("serverVersion").and_then(Value::as_str).unwrap_or("");
                let ms = probe.get("latencyMs").and_then(Value::as_u64).unwrap_or(0);
                let tools = probe.get("tools").and_then(Value::as_array).map_or(0, Vec::len);
                let resources = probe.get("resources").and_then(Value::as_array).map_or(0, Vec::len);
                let prompts = probe.get("prompts").and_then(Value::as_array).map_or(0, Vec::len);
                let mut lines = vec![format!(
                    "Connected to {name} {ver} in {ms}ms ({tools} tools, {resources} resources, {prompts} prompts)"
                )];
                if let Some(arr) = probe.get("tools").and_then(Value::as_array) {
                    for t in arr {
                        let tn = t.get("name").and_then(Value::as_str).unwrap_or("");
                        let td = t.get("description").and_then(Value::as_str).unwrap_or("");
                        lines.push(format!("  - {tn}: {td}"));
                    }
                }
                return lines.join("\n");
            }
            serde_json::to_string_pretty(val).unwrap_or_default()
        }
        _ => serde_json::to_string_pretty(val).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use crate::commands::{Cli, Commands};

    #[test]
    fn clap_parses_skill_and_mcp_subcommands() {
        let cli_sk = Cli::try_parse_from([
            "qioqio-harness",
            "skill",
            "add",
            "anthropics/skills",
            "--scope",
            "project",
            "--all",
            "--overwrite",
            "--json",
        ])
        .expect("parse skill add");
        assert!(matches!(cli_sk.command, Some(Commands::Skill(_))));

        let cli_mcp = Cli::try_parse_from([
            "qioqio-harness",
            "mcp",
            "add",
            "github",
            "--command",
            "npx",
            "--arg=-y",
            "--arg=@modelcontextprotocol/server-github",
            "--env",
            "GITHUB_TOKEN=secret",
            "--target-agent",
            "claude-code",
            "--deferred",
            "--json",
        ])
        .expect("parse mcp add");
        assert!(matches!(cli_mcp.command, Some(Commands::Mcp(_))));

        let cli_test = Cli::try_parse_from(["qioqio-harness", "mcp", "test", "github", "--json"])
            .expect("parse mcp test");
        assert!(matches!(cli_test.command, Some(Commands::Mcp(_))));
    }
}
