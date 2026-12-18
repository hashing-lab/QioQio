//! Pluggable `fact push` / `fact pull` handlers supporting Git repositories (`GitRemoteSync`)
//! and generic HTTP/OpenFact Hub endpoints (`HttpRemoteSync` via `reqwest`).

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use qioqio_facts::{
    CompositeRedactor, DefaultPackRedactor, ExportOptions, FactStore, GitRemoteSync, ImportOptions,
    PackFormat, RemoteSync, RemoteTarget, export_pack, import_pack,
};
use qioqio_plugins::m10_safety_guard::Redactor;
use serde_json::{Value, json};

use crate::commands::{FactPullArgs, FactPushArgs};

fn infer_mode(explicit: Option<&str>, endpoint: &str) -> &'static str {
    if let Some(m) = explicit {
        match m.trim().to_ascii_lowercase().as_str() {
            "http" | "https" | "s3" => return "http",
            "git" => return "git",
            _ => {}
        }
    }
    let low = endpoint.trim().to_ascii_lowercase();
    if (low.starts_with("http://") || low.starts_with("https://")) && !low.ends_with(".git") {
        "http"
    } else {
        "git"
    }
}

fn read_bearer_token(token_env: Option<&str>) -> Result<Option<String>> {
    let Some(var) = token_env.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let val = std::env::var(var).map_err(|_| {
        anyhow::anyhow!("token environment variable '{var}' is not set")
    })?;
    let trimmed = val.trim().to_owned();
    if trimmed.is_empty() {
        bail!("token environment variable '{var}' is empty");
    }
    Ok(Some(trimmed))
}

pub async fn exec_fact_push(store: &FactStore, args: FactPushArgs) -> Result<Value> {
    let mode = infer_mode(args.mode.as_deref(), &args.target);
    let m10 = Redactor::new(&[]);
    let redactor = CompositeRedactor {
        base: DefaultPackRedactor::strict(),
        extra: move |s: &str| m10.redact_str_sync(s),
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "qioqio_fact_push_{}_{}",
        std::process::id(),
        qioqio_core::SessionId::new()
    ));
    std::fs::create_dir_all(&tmp_dir)?;

    let (format, stage_path) = if mode == "http" {
        (PackFormat::Archive, tmp_dir.join("upload.ofpack.tar.gz"))
    } else {
        (PackFormat::Dir, tmp_dir.join("pack_dir"))
    };

    let export_rep = export_pack(
        store,
        &stage_path,
        &ExportOptions {
            vaults: args.vaults,
            format,
            since: args.since,
            include_internal: args.include_internal,
            include_private: args.include_private,
            include_staged: false,
            dry_run: args.dry_run,
            publisher: args.publisher,
            include_summary_md: true,
        },
        &redactor,
    )?;

    if args.dry_run {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Ok(json!({
            "mode": mode,
            "target": args.target,
            "dry_run": true,
            "export": export_rep,
        }));
    }

    let receipt = if mode == "git" {
        let sync = GitRemoteSync {
            push_to_remote: !args.no_git_push,
            remote_name: args.git_remote,
            branch: args.git_branch,
        };
        let target = RemoteTarget {
            name: "git".to_owned(),
            endpoint: args.target.clone(),
            namespace: Some(args.namespace.clone()),
        };
        let rec = sync.push_pack(&stage_path, &target).await?;
        serde_json::to_value(rec)?
    } else {
        let token = read_bearer_token(args.token_env.as_deref())?;
        let bytes = std::fs::read(&stage_path)?;
        let client = reqwest::Client::new();
        let mut req = client
            .put(&args.target)
            .header("Content-Type", "application/gzip")
            .header("X-OpenFact-Bundle-Id", &export_rep.manifest.bundle_id)
            .header("X-OpenFact-Schema", &export_rep.manifest.pack_schema_version)
            .body(bytes.clone());
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let _ = std::fs::remove_dir_all(&tmp_dir);
            bail!("HTTP push to '{}' failed with {}: {}", args.target, status, body);
        }
        json!({
            "remote": "http",
            "bundle_id": export_rep.manifest.bundle_id,
            "uploaded_bytes": bytes.len(),
            "remote_ref": args.target,
            "http_status": status.as_u16(),
        })
    };

    let _ = std::fs::remove_dir_all(&tmp_dir);
    Ok(json!({
        "mode": mode,
        "export": export_rep,
        "receipt": receipt,
    }))
}

pub async fn exec_fact_pull(store: &FactStore, args: FactPullArgs) -> Result<Value> {
    let mode = infer_mode(args.mode.as_deref(), &args.source);
    let tmp_dir = std::env::temp_dir().join(format!(
        "qioqio_fact_pull_{}_{}",
        std::process::id(),
        qioqio_core::SessionId::new()
    ));
    std::fs::create_dir_all(&tmp_dir)?;

    let (pack_local_path, pull_receipt): (PathBuf, Value) = if mode == "git" {
        let out_pack = tmp_dir.join("pulled_pack");
        let sync = GitRemoteSync {
            push_to_remote: !args.no_git_pull,
            remote_name: "origin".to_owned(),
            branch: None,
        };
        let target = RemoteTarget {
            name: "git".to_owned(),
            endpoint: args.source.clone(),
            namespace: Some(args.namespace.clone()),
        };
        let rec = sync.pull_pack(&target, None, &out_pack).await?;
        (out_pack, serde_json::to_value(rec)?)
    } else {
        let token = read_bearer_token(args.token_env.as_deref())?;
        let client = reqwest::Client::new();
        let mut req = client.get(&args.source);
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let _ = std::fs::remove_dir_all(&tmp_dir);
            bail!("HTTP pull from '{}' failed with {}: {}", args.source, status, body);
        }
        let bytes = resp.bytes().await?;
        let archive_path = tmp_dir.join("pulled.ofpack.tar.gz");
        std::fs::write(&archive_path, &bytes)?;
        let rec = json!({
            "remote": "http",
            "downloaded_bytes": bytes.len(),
            "source": args.source,
        });
        (archive_path, rec)
    };

    let imp = import_pack(
        store,
        Path::new(&pack_local_path),
        &ImportOptions {
            target_vault: args.target_vault,
            dry_run: args.dry_run,
        },
    )?;

    let _ = std::fs::remove_dir_all(&tmp_dir);
    Ok(json!({
        "mode": mode,
        "pull": pull_receipt,
        "import": imp,
    }))
}
