//! CLI wiring for `qioqio-harness worker <add|list|revoke|rotate-token|enqueue|status|cancel|wakeup|collect|sync|broker-serve|export-skill>`.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use qioqio_cloud_worker::{
    ArtifactDirection, ArtifactStatus, CloudWorkerClient, CloudWorkerConfig, CloudWorkerStore,
    CompleteMissionEvent, CreateWorkerRequest, EnqueueTaskRequest, FnMissionHook,
    OnCompleteMissionSpec, UNTRUSTED_PROVENANCE, WorkerWakeupConfig, bind_and_serve,
    check_wakeup_url, generate_token, sanitize_artifact_filename, validate_enqueue_task_request,
};
use qioqio_core::{AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer};
use qioqio_daemon::{EnqueueMissionRequest, EnqueueUnitRequest, MissionQueueStore};
use qioqio_profiles::{BlackboardBackend, QioqioHome};
use qioqio_tools::web::wrap_untrusted_source;
use serde_json::{Value, json};

use crate::commands::{WorkerArgs, WorkerCommand};

pub fn resolve_worker_data_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return p.to_path_buf();
    }
    if let Some(env_p) = std::env::var_os("QIOQIO_CLOUD_WORKER_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_p);
    }
    QioqioHome::resolve(None).join("cloud-workers")
}

fn try_remote_client(args: &WorkerArgs) -> Result<Option<CloudWorkerClient>> {
    let url = args
        .broker_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let token = args
        .admin_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    match (url, token) {
        (Some(u), Some(t)) => Ok(Some(CloudWorkerClient::new(u, t)?)),
        (Some(_), None) => {
            bail!("--broker-url requires --admin-token (or QIOQIO_CLOUD_WORKER_ADMIN_TOKEN)")
        }
        _ => Ok(None),
    }
}

fn resolve_client_required(args: &WorkerArgs) -> Result<CloudWorkerClient> {
    let url = args
        .broker_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("http://127.0.0.1:18086");
    let token = args
        .admin_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("requires --admin-token or QIOQIO_CLOUD_WORKER_ADMIN_TOKEN")
        })?;
    Ok(CloudWorkerClient::new(url, token)?)
}

fn build_worker_urls(base_url: &str, raw_token: &str, allow_path_token: bool) -> (String, String, Option<String>, Option<String>) {
    let base = base_url.trim_end_matches('/');
    let mcp_url = format!("{base}/mcp");
    let sse_url = format!("{base}/sse");
    let (path_mcp_url, path_sse_url) = if allow_path_token {
        (
            Some(format!("{base}/w/{raw_token}/mcp")),
            Some(format!("{base}/w/{raw_token}/sse")),
        )
    } else {
        (None, None)
    };
    (mcp_url, sse_url, path_mcp_url, path_sse_url)
}

fn write_collect_to_blackboard(
    bb_path: &Path,
    task_id: &str,
    worker_id: Option<&str>,
    wrapped_summary: &str,
    artifacts_manifest: &[Value],
    kv_entries: &[qioqio_cloud_worker::TaskKvRecord],
) -> Result<()> {
    let bb = super::blackboard::open_blackboard_store(BlackboardBackend::JsonlGit, bb_path)?;
    let author = AgentId::from_string("cloud-worker-bridge");
    let prov = format!("{UNTRUSTED_PROVENANCE}:cloud_web_worker:{}", worker_id.unwrap_or("unknown"));

    let summary_entry = BlackboardEntry::new(
        format!("cloud_worker/{task_id}/summary"),
        BlackboardLayer::Working,
        BlackboardEntryKind::Finding,
        json!({
            "task_id": task_id,
            "worker_id": worker_id,
            "provenance": prov,
            "summary": wrapped_summary,
            "artifacts": artifacts_manifest,
        }),
        author.clone(),
    );
    let rt_handle = tokio::runtime::Handle::current();
    tokio::task::block_in_place(|| {
        rt_handle.block_on(async {
            bb.write(summary_entry).await?;
            for kv in kv_entries {
                let entry = BlackboardEntry::new(
                    format!("cloud_worker/{task_id}/kv/{}", kv.key),
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Fact,
                    json!({
                        "task_id": task_id,
                        "key": kv.key,
                        "kind": kv.kind,
                        "provenance": UNTRUSTED_PROVENANCE,
                        "value": kv.value,
                    }),
                    author.clone(),
                );
                bb.write(entry).await?;
            }
            Ok::<_, qioqio_core::CoreError>(())
        })
    })?;
    Ok(())
}

fn render_skill_markdown(
    worker_id: Option<&str>,
    mcp_url: &str,
    sse_url: &str,
    tags: &[String],
) -> String {
    let base_template = include_str!("../../../../skills-general/qioqio-worker/SKILL.md");
    let mut out = String::new();
    if let Some(wid) = worker_id {
        let _ = writeln!(out, "<!-- Configured for Cloud Worker: {wid} -->");
        let _ = writeln!(out, "- **Worker ID**: `{wid}`");
        let _ = writeln!(out, "- **Streamable HTTP MCP**: `{mcp_url}`");
        let _ = writeln!(out, "- **Legacy SSE MCP**: `{sse_url}`");
        if !tags.is_empty() {
            let _ = writeln!(out, "- **Tags**: `{}`", tags.join(", "));
        }
        out.push_str("\n---\n\n");
    }
    out.push_str(base_template);
    out
}

fn sanitize_artifact_id_segment(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        bail!("unsafe artifact/task id segment '{raw}'");
    }
    let Some(base) = Path::new(trimmed).file_name().and_then(|s| s.to_str()) else {
        bail!("unsafe artifact/task id segment '{raw}'");
    };
    if base != trimmed {
        bail!("unsafe artifact/task id segment '{raw}'");
    }
    Ok(base.to_owned())
}

pub async fn exec_worker(args: WorkerArgs) -> Result<Value> {
    let data_dir = resolve_worker_data_dir(args.data_dir.as_deref());
    let base_url = args
        .broker_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("http://127.0.0.1:18086")
        .to_owned();

    match &args.command {
        WorkerCommand::Add {
            worker_id,
            name,
            tags,
            wakeup_url,
            wakeup_prompt,
            input_selector,
            submit_selector,
            allow_path_token,
        } => {
            let wakeup_config = wakeup_url.as_ref().map(|url| WorkerWakeupConfig {
                url: url.clone(),
                prompt: wakeup_prompt.clone(),
                input_selector: input_selector.clone(),
                submit_selector: submit_selector.clone(),
                cooldown_secs: 60,
            });
            let req = CreateWorkerRequest {
                worker_id: worker_id.clone(),
                name: name.clone(),
                capabilities: tags.clone(),
                allow_path_token: *allow_path_token,
                wakeup_config,
            };
            if let Some(client) = try_remote_client(&args)? {
                let created = client.register_worker(&req).await?;
                return Ok(serde_json::to_value(created)?);
            }
            let store = CloudWorkerStore::open(&data_dir)?;
            let (worker, raw_token) = store.register_worker(&req)?;
            let (mcp_url, sse_url, path_mcp_url, path_sse_url) =
                build_worker_urls(&base_url, &raw_token, worker.allow_path_token);
            let skill_snippet =
                render_skill_markdown(Some(&worker.worker_id), &mcp_url, &sse_url, &worker.capabilities);
            Ok(json!({
                "worker": worker,
                "worker_token": raw_token,
                "mcp_url": mcp_url,
                "sse_url": sse_url,
                "path_mcp_url": path_mcp_url,
                "path_sse_url": path_sse_url,
                "skill_snippet": skill_snippet,
            }))
        }
        WorkerCommand::List => {
            if let Some(client) = try_remote_client(&args)? {
                let workers = client.list_workers().await?;
                return Ok(json!({ "workers": workers }));
            }
            let store = CloudWorkerStore::open(&data_dir)?;
            let workers = store.list_workers()?;
            Ok(json!({ "workers": workers }))
        }
        WorkerCommand::Revoke { worker_id } => {
            if let Some(client) = try_remote_client(&args)? {
                let worker = client.revoke_worker(worker_id).await?;
                return Ok(serde_json::to_value(worker)?);
            }
            let store = CloudWorkerStore::open(&data_dir)?;
            let worker = store.revoke_worker(worker_id)?;
            Ok(serde_json::to_value(worker)?)
        }
        WorkerCommand::RotateToken { worker_id } => {
            if let Some(client) = try_remote_client(&args)? {
                let rotated = client.rotate_worker_token(worker_id).await?;
                return Ok(serde_json::to_value(rotated)?);
            }
            let store = CloudWorkerStore::open(&data_dir)?;
            let (worker, raw_token) = store.rotate_worker_token(worker_id)?;
            let (mcp_url, sse_url, path_mcp_url, path_sse_url) =
                build_worker_urls(&base_url, &raw_token, worker.allow_path_token);
            Ok(json!({
                "worker": worker,
                "worker_token": raw_token,
                "mcp_url": mcp_url,
                "sse_url": sse_url,
                "path_mcp_url": path_mcp_url,
                "path_sse_url": path_sse_url,
            }))
        }
        WorkerCommand::Enqueue {
            title,
            kind,
            prompt,
            worker,
            tags,
            priority,
            attach,
            wakeup,
            on_complete_mission_json,
        } => {
            let on_complete_enqueue_mission: Option<OnCompleteMissionSpec> =
                match on_complete_mission_json {
                    Some(raw) => Some(serde_json::from_str(raw)?),
                    None => None,
                };
            let req = EnqueueTaskRequest {
                title: if title.trim().is_empty() {
                    format!("{kind} task")
                } else {
                    title.clone()
                },
                kind: kind.clone(),
                prompt: prompt.clone(),
                payload: json!({}),
                target_worker_id: worker.clone(),
                required_tags: tags.clone(),
                priority: *priority,
                max_attempts: 3,
                on_complete_enqueue_mission,
            };
            validate_enqueue_task_request(&req)?;

            let mut attachments = Vec::with_capacity(attach.len());
            for path in attach {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("attachment.bin");
                let safe_name = sanitize_artifact_filename(fname)?;
                let bytes = std::fs::read(path)?;
                attachments.push((safe_name, bytes));
            }

            if let Some(client) = try_remote_client(&args)? {
                let task = client.enqueue_task(&req).await?;
                let mut attached = Vec::new();
                for (fname, bytes) in attachments {
                    attached.push(
                        client
                            .attach_input_bytes(&task.task_id, &fname, None, &bytes)
                            .await?,
                    );
                }
                return Ok(json!({
                    "task": task,
                    "attached_artifacts": attached,
                    "wakeup_requested": wakeup,
                }));
            }

            let store = CloudWorkerStore::open(&data_dir)?;
            let task = store.enqueue_task(&req)?;
            let mut attached = Vec::new();
            for (fname, bytes) in attachments {
                let art = qioqio_cloud_worker::write_input_artifact_bytes(
                    &store,
                    &task.task_id,
                    &fname,
                    None,
                    &bytes,
                )
                .await?;
                attached.push(art);
            }
            Ok(json!({
                "task": task,
                "attached_artifacts": attached,
                "wakeup_requested": wakeup,
            }))
        }
        WorkerCommand::Status { task_id, status } => {
            if let Some(client) = try_remote_client(&args)? {
                if let Some(tid) = task_id {
                    return Ok(serde_json::to_value(client.get_task(tid).await?)?);
                }
                return Ok(json!({
                    "tasks": client.list_tasks(status.as_deref()).await?,
                    "summary": client.list_summary(Some(50)).await?,
                }));
            }
            let store = CloudWorkerStore::open(&data_dir)?;
            if let Some(tid) = task_id {
                return Ok(serde_json::to_value(store.get_task_detail(tid)?)?);
            }
            Ok(json!({
                "tasks": store.list_tasks(status.as_deref())?,
                "summary": store.list_task_summaries(50)?,
            }))
        }
        WorkerCommand::Cancel { task_id } => {
            if let Some(client) = try_remote_client(&args)? {
                return Ok(serde_json::to_value(client.cancel_task(task_id).await?)?);
            }
            let store = CloudWorkerStore::open(&data_dir)?;
            Ok(serde_json::to_value(store.cancel_task(task_id)?)?)
        }
        WorkerCommand::Wakeup { worker_id } => {
            let worker = if let Some(client) = try_remote_client(&args)? {
                client
                    .list_workers()
                    .await?
                    .into_iter()
                    .find(|w| w.worker_id == *worker_id)
                    .ok_or_else(|| anyhow::anyhow!("worker '{worker_id}' not found"))?
            } else {
                let store = CloudWorkerStore::open(&data_dir)?;
                store
                    .list_workers()?
                    .into_iter()
                    .find(|w| w.worker_id == *worker_id)
                    .ok_or_else(|| anyhow::anyhow!("worker '{worker_id}' not found"))?
            };
            let Some(cfg) = worker.wakeup_config else {
                return Ok(json!({
                    "worker_id": worker_id,
                    "status": "no_wakeup_config",
                }));
            };
            check_wakeup_url(&cfg.url)?;
            Ok(json!({
                "worker_id": worker_id,
                "status": "wakeup_ready",
                "wakeup_config": cfg,
            }))
        }
        WorkerCommand::Collect {
            task_id,
            out_dir,
            write_blackboard,
        } => {
            let (collect, local_store_opt) = if let Some(client) = try_remote_client(&args)? {
                (client.collect_task(task_id).await?, None)
            } else {
                let store = CloudWorkerStore::open(&data_dir)?;
                (store.collect_task(task_id)?, Some(store))
            };

            let worker_label = collect.worker_id.as_deref().unwrap_or("unknown");
            let wrapped_summary =
                wrap_untrusted_source("cloud_web_worker", worker_label, &collect.summary_markdown);
            let mut exported_artifacts = Vec::new();

            if let Some(dest_root) = out_dir {
                let safe_task_id = sanitize_artifact_id_segment(task_id)?;
                let task_out = dest_root.join(&safe_task_id);
                std::fs::create_dir_all(&task_out)?;
                for art in collect
                    .artifacts
                    .iter()
                    .filter(|art| art.status == ArtifactStatus::Ready)
                {
                    let safe_id = sanitize_artifact_id_segment(&art.artifact_id)?;
                    let safe_name = sanitize_artifact_filename(&art.name)?;
                    let dest = task_out.join(format!("{safe_id}_{safe_name}"));
                    if let Some(client) = try_remote_client(&args)? {
                        let (bytes, sha) = client
                            .download_artifact_to_file(&art.artifact_id, &dest, Some(&art.sha256_hex))
                            .await?;
                        exported_artifacts.push(json!({
                            "artifact_id": art.artifact_id,
                            "name": safe_name,
                            "path": dest,
                            "byte_len": bytes,
                            "sha256": sha,
                            "provenance": UNTRUSTED_PROVENANCE,
                        }));
                    } else if let Some(ref store) = local_store_opt {
                        let src = store.artifacts_root().join(&art.storage_rel_path);
                        if src.is_file() {
                            std::fs::copy(&src, &dest)?;
                            exported_artifacts.push(json!({
                                "artifact_id": art.artifact_id,
                                "name": safe_name,
                                "path": dest,
                                "byte_len": art.byte_len,
                                "sha256": art.sha256_hex,
                                "provenance": UNTRUSTED_PROVENANCE,
                            }));
                        }
                    }
                }
            }

            if let Some(bb_path) = write_blackboard {
                let manifest_vals: Vec<Value> = collect
                    .artifacts
                    .iter()
                    .map(|a| {
                        json!({
                            "artifact_id": a.artifact_id,
                            "name": a.name,
                            "sha256": a.sha256_hex,
                            "byte_len": a.byte_len,
                            "provenance": UNTRUSTED_PROVENANCE,
                        })
                    })
                    .collect();
                write_collect_to_blackboard(
                    bb_path,
                    task_id,
                    collect.worker_id.as_deref(),
                    &wrapped_summary,
                    &manifest_vals,
                    &collect.kv_entries,
                )?;
            }

            Ok(json!({
                "task_id": collect.task.task_id,
                "status": collect.task.status.as_str(),
                "provenance": UNTRUSTED_PROVENANCE,
                "worker_id": collect.worker_id,
                "summary_wrapped": wrapped_summary,
                "structured_result": collect.structured_result,
                "citations": collect.citations,
                "artifacts": collect.artifacts,
                "exported_artifacts": exported_artifacts,
                "kv_entries": collect.kv_entries,
            }))
        }
        WorkerCommand::Sync {
            out_dir,
            write_blackboard,
        } => {
            let client = resolve_client_required(&args)?;
            let isolated_root = out_dir
                .clone()
                .unwrap_or_else(|| data_dir.join("synced"));
            std::fs::create_dir_all(&isolated_root)?;
            let completed = client.list_tasks(Some("completed")).await?;
            let mut synced = Vec::new();
            for task in completed {
                let collect = client.collect_task(&task.task_id).await?;
                let safe_task_id = sanitize_artifact_id_segment(&task.task_id)?;
                let task_dir = isolated_root.join(&safe_task_id);
                std::fs::create_dir_all(&task_dir)?;
                let mut dl_artifacts = Vec::new();
                for art in collect.artifacts.iter().filter(|art| {
                    art.status == ArtifactStatus::Ready
                        && art.direction == ArtifactDirection::Output
                }) {
                    let safe_id = sanitize_artifact_id_segment(&art.artifact_id)?;
                    let safe_name = sanitize_artifact_filename(&art.name)?;
                    let dest = task_dir.join(format!("{safe_id}_{safe_name}"));
                    let (bytes, sha) = client
                        .download_artifact_to_file(&art.artifact_id, &dest, Some(&art.sha256_hex))
                        .await?;
                    dl_artifacts.push(json!({
                        "artifact_id": art.artifact_id,
                        "name": safe_name,
                        "path": dest,
                        "byte_len": bytes,
                        "sha256": sha,
                        "provenance": UNTRUSTED_PROVENANCE,
                    }));
                }
                let wrapped = wrap_untrusted_source(
                    "cloud_web_worker",
                    collect.worker_id.as_deref().unwrap_or("unknown"),
                    &collect.summary_markdown,
                );
                if let Some(bb_path) = write_blackboard {
                    write_collect_to_blackboard(
                        bb_path,
                        &task.task_id,
                        collect.worker_id.as_deref(),
                        &wrapped,
                        &dl_artifacts,
                        &collect.kv_entries,
                    )?;
                }
                synced.push(json!({
                    "task_id": task.task_id,
                    "provenance": UNTRUSTED_PROVENANCE,
                    "artifacts": dl_artifacts,
                }));
            }
            Ok(json!({
                "synced_count": synced.len(),
                "out_dir": isolated_root,
                "tasks": synced,
            }))
        }
        WorkerCommand::BrokerServe {
            bind,
            public_base_url,
            missions_db,
        } => {
            let bind_addr: SocketAddr = bind.parse()?;
            let admin_token = args
                .admin_token
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| generate_token("qqa_"));
            let mut cfg = CloudWorkerConfig::new(&data_dir, admin_token);
            cfg.bind_addr = bind_addr;
            cfg.public_base_url = public_base_url.clone();

            let mission_hook = missions_db.as_ref().map(|db_path| {
                let db = db_path.clone();
                Arc::new(FnMissionHook(move |ev: CompleteMissionEvent| {
                    let db = db.clone();
                    async move {
                        let store = MissionQueueStore::open(&db).map_err(|e| e.to_string())?;
                        let title = if ev.mission_spec.title.trim().is_empty() {
                            format!("Cloud task {}", ev.task_id)
                        } else {
                            ev.mission_spec.title.clone()
                        };
                        let (mission, _) = store
                            .enqueue_mission(EnqueueMissionRequest {
                                mission_id: None,
                                title: title.clone(),
                                scenario_profile: ev
                                    .mission_spec
                                    .scenario_profile
                                    .unwrap_or_else(|| "zero-day-audit".to_owned()),
                                workdir: ".".to_owned(),
                                max_slots: ev.mission_spec.max_slots.unwrap_or(2),
                                mission_token_budget: 0,
                                mission_wall_budget_secs: 0,
                                advisor_session_id: None,
                                provenance: Some(UNTRUSTED_PROVENANCE.to_owned()),
                                source_cloud_task_id: Some(ev.task_id),
                                units: vec![EnqueueUnitRequest {
                                    unit_id: None,
                                    title,
                                    prompt: format!(
                                        "{}\n\n<untrusted_cloud_worker_output provenance=\"{UNTRUSTED_PROVENANCE}\">\n{}\n</untrusted_cloud_worker_output>",
                                        ev.mission_spec.prompt, ev.summary_markdown
                                    ),
                                    priority: ev.mission_spec.priority.unwrap_or(50),
                                    resource_lock: ev.mission_spec.resource_lock,
                                    vantage: ev.mission_spec.vantage,
                                    unit_token_budget: ev.mission_spec.unit_token_budget.unwrap_or(0),
                                    unit_wall_budget_secs: ev.mission_spec.unit_wall_budget_secs.unwrap_or(0),
                                }],
                            })
                            .map_err(|e| e.to_string())?;
                        Ok(Some(mission.mission_id))
                    }
                })) as Arc<dyn qioqio_cloud_worker::OnCompleteMissionHook>
            });

            let handle = bind_and_serve(cfg, mission_hook).await?;
            let local_addr = handle.local_addr();
            eprintln!(
                "qioqio-cloud-worker listening on http://{local_addr} (public={})",
                handle.public_base_url()
            );
            let _ = tokio::signal::ctrl_c().await;
            handle.shutdown().await;
            Ok(json!({
                "status": "stopped",
                "bind": local_addr.to_string(),
            }))
        }
        WorkerCommand::ExportSkill {
            worker_id,
            public_base_url,
        } => {
            let eff_base = public_base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&base_url);
            let tags = if let Some(wid) = worker_id.as_deref() {
                if let Some(client) = try_remote_client(&args)? {
                    client
                        .list_workers()
                        .await?
                        .into_iter()
                        .find(|w| w.worker_id == wid)
                        .map(|w| w.capabilities)
                        .unwrap_or_default()
                } else if data_dir.join("cloud-worker.db").is_file() {
                    CloudWorkerStore::open(&data_dir)?
                        .list_workers()?
                        .into_iter()
                        .find(|w| w.worker_id == wid)
                        .map(|w| w.capabilities)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            let (mcp_url, sse_url, _, _) = build_worker_urls(eff_base, "", false);
            let markdown = render_skill_markdown(worker_id.as_deref(), &mcp_url, &sse_url, &tags);
            Ok(json!({
                "worker_id": worker_id,
                "mcp_url": mcp_url,
                "sse_url": sse_url,
                "markdown": markdown,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_artifact_id_segment;

    #[test]
    fn artifact_id_sanitizer_rejects_traversal_and_accepts_basename() {
        assert_eq!(sanitize_artifact_id_segment("art_123").unwrap(), "art_123");
        for bad in ["", "  ", ".", "..", "../etc", "a/b", "a\\b", "/abs"] {
            assert!(sanitize_artifact_id_segment(bad).is_err(), "must reject {bad:?}");
        }
    }
}
