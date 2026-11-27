//! 3-layer workspace sandbox providers (`LocalProcessProvider`, `GitWorktreeProvider`,
//! `DockerProvider`) and forkable snapshot interfaces (`SnapshotCapable`).

pub mod docker;
pub mod error;
pub mod local;
pub mod snapshot;
pub mod worktree;

pub use qioqio_core::{SandboxKind, SandboxProvider, SnapshotCapable, WorktreeMergeQueue};

pub use docker::{
    DockerConfig, DockerMount, DockerNetworkPolicy, DockerProvider, build_docker_exec_args,
    build_docker_rm_args, build_docker_run_args, validate_docker_args,
};
pub use error::{SandboxError, SandboxResult};
pub use local::LocalProcessProvider;
pub use snapshot::{
    FirecrackerSnapshotConfig, FirecrackerSnapshotStub, NoopSnapshotProvider,
    OverlayFsSnapshotConfig, OverlayFsSnapshotStub, WorktreeSnapshotProvider,
};
pub use worktree::GitWorktreeProvider;
