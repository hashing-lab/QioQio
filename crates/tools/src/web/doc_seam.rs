//! Phase-Next seam (Milestone M5): pluggable asynchronous document parsing interface.
//!
//! Keeps M1 free of heavy native PDF/Office crates while providing a stable trait
//! contract for cloud/self-hosted parsing APIs (MinerU, LlamaParse, Jina Reader,
//! Unstructured) and browser-extension Web-AI document parsing adapters whose output
//! persists identically into `.qioqio/research/<session_id>/sources/*.md`.

use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::ToolsResult;

/// Source target for a document parsing request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocumentSource {
    RemoteUrl { url: String },
    LocalWorkspaceFile { path: PathBuf },
}

/// Request passed to a [`DocumentParseProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentParseRequest {
    pub source: DocumentSource,
    pub mime_type: Option<String>,
    pub max_pages: Option<usize>,
    pub extract_tables: bool,
}

/// Page anchor inside parsed Markdown output (1-based page and line index).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentPageAnchor {
    pub page: usize,
    pub start_line: usize,
}

/// Normalized Markdown document returned by a [`DocumentParseProvider`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDocumentMarkdown {
    pub title: String,
    pub markdown: String,
    pub page_count: Option<usize>,
    pub page_anchors: Vec<DocumentPageAnchor>,
    pub provider_id: String,
}

/// Pluggable async document parser interface reserved for M5 adapters.
#[async_trait]
pub trait DocumentParseProvider: Send + Sync {
    fn provider_id(&self) -> &'static str;

    async fn parse_document(
        &self,
        req: DocumentParseRequest,
    ) -> ToolsResult<ParsedDocumentMarkdown>;
}
