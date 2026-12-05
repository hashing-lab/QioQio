-- Initial schema for qioqio-desktop local mock & workspace persistence (rusqlite + WAL)

CREATE TABLE IF NOT EXISTS projects (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    root_path TEXT NOT NULL,
    default_branch TEXT NOT NULL,
    git_remote TEXT NOT NULL,
    collapsed INTEGER NOT NULL DEFAULT 0,
    sort_order INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS threads (
    id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL,
    title TEXT NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0,
    status_json TEXT NOT NULL,
    work_mode_json TEXT NOT NULL,
    workspace_strategy_json TEXT NOT NULL,
    model_id TEXT NOT NULL,
    reasoning_effort_json TEXT NOT NULL,
    context_used_tokens INTEGER NOT NULL DEFAULT 0,
    context_limit_tokens INTEGER NOT NULL DEFAULT 200000,
    diff_added INTEGER NOT NULL DEFAULT 0,
    diff_removed INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    unread INTEGER NOT NULL DEFAULT 0,
    sort_order INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS timeline_items (
    id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_timeline_thread_pos
    ON timeline_items(thread_id, position);

CREATE TABLE IF NOT EXISTS diff_files (
    id TEXT PRIMARY KEY NOT NULL,
    thread_id TEXT NOT NULL,
    file_path TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_diff_files_thread
    ON diff_files(thread_id);

CREATE TABLE IF NOT EXISTS query_audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp TEXT NOT NULL,
    operation TEXT NOT NULL,
    detail TEXT NOT NULL
);
