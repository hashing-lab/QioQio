use super::*;

use super::socket_guard::reject_if_docker_sock_str;

#[derive(Clone, Debug)]
struct ProvisionedDockerState {
    container_work_dir: PathBuf,
    docker_binary: String,
}

/// Docker-backed sandbox provider that constructs validated `docker run` / `docker exec` / `docker rm`
/// invocations while strictly forbidding any host `docker.sock` exposure.
#[derive(Debug, Clone)]
pub struct DockerProvider {
    config: DockerConfig,
    default_timeout_ms: Option<u64>,
    default_max_output_bytes: Option<usize>,
    provisioned: Arc<RwLock<BTreeMap<String, ProvisionedDockerState>>>,
}

impl Default for DockerProvider {
    fn default() -> Self {
        Self::new(DockerConfig::default())
    }
}

impl DockerProvider {
    pub fn new(config: DockerConfig) -> Self {
        Self {
            config,
            default_timeout_ms: None,
            default_max_output_bytes: None,
            provisioned: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    pub fn config(&self) -> &DockerConfig {
        &self.config
    }

    pub fn with_default_timeout_ms(mut self, timeout_ms: Option<u64>) -> Self {
        self.default_timeout_ms = timeout_ms;
        self
    }

    pub fn with_default_max_output_bytes(mut self, max_bytes: Option<usize>) -> Self {
        self.default_max_output_bytes = max_bytes;
        self
    }
}

fn minimal_docker_host_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ["PATH", "HOME", "DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG"] {
        if let Ok(val) = std::env::var(key) {
            env.insert(key.to_owned(), val);
        }
    }
    env
}

#[async_trait]
impl SandboxProvider for DockerProvider {
    fn kind(&self) -> SandboxKind {
        SandboxKind::Docker
    }

    async fn provision(&self, spec: &SandboxSpec) -> CoreResult<SandboxHandle> {
        let id = Uuid::new_v4().simple().to_string();
        let container_name = format!("qioqio-{id}");
        let args = build_docker_run_args(spec, &self.config, &container_name)?;

        let host_env = minimal_docker_host_env();
        if let Some(docker_host) = host_env.get("DOCKER_HOST") {
            reject_if_docker_sock_str(docker_host, "host DOCKER_HOST")?;
        }

        let cwd = if spec.workspace_root.is_dir() {
            spec.workspace_root.clone()
        } else {
            std::env::current_dir()?
        };

        let out = run_command_with_limits(
            &self.config.docker_binary,
            &args,
            &cwd,
            &host_env,
            None,
            self.default_timeout_ms,
            self.default_max_output_bytes,
        )
        .await?;

        if out.timed_out || out.exit_code != 0 {
            return Err(CoreError::Sandbox(format!(
                "docker run failed (exit={}, timed_out={}): {}",
                out.exit_code, out.timed_out, out.stderr
            )));
        }

        let container_id = {
            let trimmed = out.stdout.trim();
            if trimmed.is_empty() {
                container_name
            } else {
                trimmed.to_owned()
            }
        };

        {
            let mut guard = self.provisioned.write().map_err(|_| {
                CoreError::InvalidState("DockerProvider state lock poisoned".to_owned())
            })?;
            guard.insert(
                id.clone(),
                ProvisionedDockerState {
                    container_work_dir: self.config.container_work_dir.clone(),
                    docker_binary: self.config.docker_binary.clone(),
                },
            );
        }

        let mut metadata = BTreeMap::new();
        metadata.insert(
            META_CONTAINER_WORK_DIR.to_owned(),
            json!(self.config.container_work_dir.to_string_lossy()),
        );
        metadata.insert(
            META_DOCKER_BINARY.to_owned(),
            json!(self.config.docker_binary),
        );
        metadata.insert(
            "qioqio.read_only_rootfs".to_owned(),
            json!(spec.read_only_rootfs),
        );

        Ok(SandboxHandle {
            id,
            kind: SandboxKind::Docker,
            workspace_root: spec.workspace_root.clone(),
            work_dir: self.config.container_work_dir.clone(),
            branch: None,
            container_id: Some(container_id),
            writable_paths: spec.writable_paths.clone(),
            denied_paths: spec.denied_paths.clone(),
            network_allowed: spec.network_allowed,
            metadata,
        })
    }

    async fn exec(&self, handle: &SandboxHandle, req: ExecRequest) -> CoreResult<ExecOutput> {
        let (container_work_dir, docker_binary) = {
            let guard = self.provisioned.read().map_err(|_| {
                CoreError::InvalidState("DockerProvider state lock poisoned".to_owned())
            })?;
            if let Some(state) = guard.get(&handle.id) {
                (state.container_work_dir.clone(), state.docker_binary.clone())
            } else {
                let wd = handle
                    .metadata
                    .get(META_CONTAINER_WORK_DIR)
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.config.container_work_dir.clone());
                let bin = handle
                    .metadata
                    .get(META_DOCKER_BINARY)
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| self.config.docker_binary.clone());
                (wd, bin)
            }
        };

        let args = build_docker_exec_args(handle, &req, &container_work_dir)?;
        let host_env = minimal_docker_host_env();
        let cwd = std::env::current_dir()?;
        let timeout_ms = req.timeout_ms.or(self.default_timeout_ms);
        let max_output_bytes = req.max_output_bytes.or(self.default_max_output_bytes);

        run_command_with_limits(
            &docker_binary,
            &args,
            &cwd,
            &host_env,
            req.stdin.as_deref(),
            timeout_ms,
            max_output_bytes,
        )
        .await
    }

    async fn teardown(&self, handle: &SandboxHandle) -> CoreResult<()> {
        if handle.kind != SandboxKind::Docker {
            return Err(CoreError::InvalidState(format!(
                "DockerProvider cannot teardown handle kind {:?}",
                handle.kind
            )));
        }

        let docker_binary = {
            let mut guard = self.provisioned.write().map_err(|_| {
                CoreError::InvalidState("DockerProvider state lock poisoned".to_owned())
            })?;
            guard
                .remove(&handle.id)
                .map(|s| s.docker_binary)
                .or_else(|| {
                    handle
                        .metadata
                        .get(META_DOCKER_BINARY)
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| self.config.docker_binary.clone())
        };

        if let Some(cid) = &handle.container_id {
            let args = build_docker_rm_args(cid)?;
            let host_env = minimal_docker_host_env();
            let cwd = std::env::current_dir()?;
            let _ = run_command_with_limits(
                &docker_binary,
                &args,
                &cwd,
                &host_env,
                None,
                self.default_timeout_ms,
                self.default_max_output_bytes,
            )
            .await;
        }
        Ok(())
    }
}
