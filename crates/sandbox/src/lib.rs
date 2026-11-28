//! 3-layer workspace sandbox providers (`LocalProcessProvider`, `GitWorktreeProvider`,
//! `DockerProvider`), cross-platform OS native sandbox (`os_sandbox`), local scoped
//! network proxy (`net_proxy`), and forkable snapshot interfaces (`SnapshotCapable`).

pub mod docker;
pub mod error;
pub mod local;
pub mod net_proxy;
pub mod net_proxy_guard;
pub mod os_sandbox;
pub mod snapshot;
pub mod worktree;

pub use qioqio_core::{SandboxKind, SandboxProvider, SnapshotCapable, WorktreeMergeQueue};

pub use docker::{
    DockerConfig, DockerMount, DockerNetworkPolicy, DockerProvider, build_docker_exec_args,
    build_docker_rm_args, build_docker_run_args, validate_docker_args,
};
pub use error::{SandboxError, SandboxResult};
pub use local::LocalProcessProvider;
pub use net_proxy::{
    BlockedNetEvent, HARNESS_POLICY_BLOCK_NOTE, HARNESS_POLICY_BLOCK_PREFIX, ScopedNetProxy,
    ScopedNetProxyConfig, ScopedNetworkPolicy, cidr_allowed, domain_allowed,
    is_cloud_metadata_host, is_cloud_metadata_ip,
};
pub use os_sandbox::{
    LocalSandboxConfig, OsNetworkMode, SandboxPolicyInputs, SandboxedPtyOutput,
    StreamingExecOutcome, ensure_os_sandbox_supported, run_confined_streaming,
    run_local_sandboxed_pty, run_sandboxed_exec,
};
pub use snapshot::{
    FirecrackerSnapshotConfig, FirecrackerSnapshotStub, NoopSnapshotProvider,
    OverlayFsSnapshotConfig, OverlayFsSnapshotStub, WorktreeSnapshotProvider,
};
pub use worktree::GitWorktreeProvider;
