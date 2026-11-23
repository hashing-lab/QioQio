//! 持久化请求日志与正文磁盘存储（5 GiB 默认上限 + 1/5 旧历史自动淘汰）。
//!
//! 磁盘目录布局（`<home>/runtime/router/store`，目录 0700、文件 0600）：
//! - `meta/records.jsonl`：轻量元数据索引行（不含正文与 dev，包含 blob/media 引用）；
//! - `bodies/<h0..2>/<sha256>.gz`：gzip 压缩与内容寻址去重的文本正文 / 骨架 / dev；
//! - `chunks/<h0..2>/<sha256>.gz`：多轮 LLM 对话拆块（`messages`/`input`/`tools`/`system`）CAS 存储；
//! - `media/<h0..2>/<sha256>.<ext>`：从 JSON 内联 Base64 剥离的独立大文件附件（允许优先淘汰/单独清空）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use qioqio_contract::{
    BodyStorageMeta, DEFAULT_LOG_STORAGE_LIMIT_MB, MediaRef, RequestLog, RequestLogDev,
    StorageClearResult, StorageStats,
};
use serde::{Deserialize, Serialize};

use crate::events::{events_disk_bytes, now_unix_ms, prune_rotated_events};
use crate::media_strip::{
    ChunkedBody, DEFAULT_MIN_BASE64_STRIP_CHARS, DEFAULT_MIN_CHUNK_BYTES, deconstruct_llm_chunks,
    reconstruct_llm_chunks, sha256_hex, strip_inline_media,
};
use crate::paths::write_private_atomic;

const MS_PER_DAY: u64 = 86_400_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlobRef {
    #[serde(default)]
    sha256: String,
    raw_bytes: u64,
    stored_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    evicted: bool,
    #[serde(default)]
    binary_omitted: bool,
    #[serde(default)]
    chunked: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    chunk_hashes: Vec<String>,
}

impl BlobRef {
    fn is_live(&self) -> bool {
        !self.evicted && !self.binary_omitted && !self.sha256.is_empty()
    }

    fn to_body_meta(&self) -> BodyStorageMeta {
        BodyStorageMeta {
            raw_bytes: self.raw_bytes,
            stored_bytes: self.stored_bytes,
            content_type: self.content_type.clone(),
            truncated: self.truncated,
            evicted: self.evicted,
            binary_omitted: self.binary_omitted,
        }
    }
}

/// 写入磁盘存储的单条请求附加标志。
#[derive(Debug, Clone, Default)]
pub struct RecordBodyFlags {
    pub request_content_type: Option<String>,
    pub response_content_type: Option<String>,
    pub request_truncated: bool,
    pub response_truncated: bool,
    pub request_binary_omitted: bool,
    pub response_binary_omitted: bool,
    pub bytes_to_upstream: u64,
    pub bytes_to_client: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedEntry {
    seq: u64,
    log: RequestLog,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    req_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resp_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dev_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    media_refs: Vec<MediaRef>,
}

#[derive(Debug, Clone)]
struct MediaEntry {
    ref_count: u32,
    disk_bytes: u64,
    mime: String,
    compressed: bool,
    rel_path: PathBuf,
}

/// 持久化请求日志与外置压缩存储引擎。
#[derive(Debug)]
pub struct DiskLogStore {
    store_dir: PathBuf,
    logs_dir: PathBuf,
    meta_file: PathBuf,
    limit_bytes: u64,
    retention_days: u32,
    next_seq: u64,
    entries: VecDeque<PersistedEntry>,
    body_refs: HashMap<String, (u32, u64)>,
    chunk_refs: HashMap<String, (u32, u64)>,
    media_index: HashMap<String, MediaEntry>,
    meta_bytes: u64,
    text_bodies_bytes: u64,
    media_bytes: u64,
}

impl DiskLogStore {
    /// 打开或初始化持久化存储（启动时自动清理孤儿文件、过期记录并执行配额对齐）。
    pub fn open(
        store_dir: PathBuf,
        logs_dir: PathBuf,
        limit_mb: u32,
        retention_days: u32,
    ) -> std::io::Result<Self> {
        let limit_bytes = u64::from(limit_mb.max(1)) * 1024 * 1024;
        Self::open_with_limit_bytes(store_dir, logs_dir, limit_bytes, retention_days)
    }

    /// 以精确字节上限打开（供小配额与 1/5 淘汰测试使用）。
    pub fn open_with_limit_bytes(
        store_dir: PathBuf,
        logs_dir: PathBuf,
        limit_bytes: u64,
        retention_days: u32,
    ) -> std::io::Result<Self> {
        ensure_store_dirs(&store_dir)?;
        let meta_file = store_dir.join("meta").join("records.jsonl");
        let mut store = Self {
            store_dir,
            logs_dir,
            meta_file,
            limit_bytes: limit_bytes.max(1),
            retention_days,
            next_seq: 1,
            entries: VecDeque::new(),
            body_refs: HashMap::new(),
            chunk_refs: HashMap::new(),
            media_index: HashMap::new(),
            meta_bytes: 0,
            text_bodies_bytes: 0,
            media_bytes: 0,
        };
        store.load_existing();
        Ok(store)
    }

    /// 默认 5 GiB 常量导出（便于调用方与测试检查）。
    #[must_use]
    pub fn default_limit_bytes() -> u64 {
        u64::from(DEFAULT_LOG_STORAGE_LIMIT_MB) * 1024 * 1024
    }

    /// 下一个可用序号（供 `RequestStore` 在重启后无缝延续 `req-<n>` 编号）。
    #[must_use]
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// 当前总磁盘占用（元数据 + 文本正文/分块 + 媒体附件 + 事件日志）。
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.meta_bytes
            .saturating_add(self.text_bodies_bytes)
            .saturating_add(self.media_bytes)
            .saturating_add(events_disk_bytes(&self.logs_dir))
    }

    /// 内存元数据条目数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 只读遍历当前全部元数据条目（从旧到新）。
    pub fn iter_metadata(&self) -> impl DoubleEndedIterator<Item = (u64, &RequestLog)> {
        self.entries.iter().map(|e| (e.seq, &e.log))
    }

    /// 更新保留天数与磁盘上限（MiB）；若新上限低于当前占用，立即触发 1/5 淘汰。
    pub fn update_limits(&mut self, limit_mb: u32, retention_days: u32) {
        self.limit_bytes = u64::from(limit_mb.max(1)) * 1024 * 1024;
        self.retention_days = retention_days;
        self.expire_old();
        if self.total_bytes() > self.limit_bytes {
            self.enforce_quota();
        }
    }

    /// 显式按字节修改上限（测试用）。
    pub fn set_limit_bytes(&mut self, limit_bytes: u64) {
        self.limit_bytes = limit_bytes.max(1);
        if self.total_bytes() > self.limit_bytes {
            self.enforce_quota();
        }
    }

    /// 写入一条完整请求日志（剥离 Base64 媒体 + 分块去重 + gzip 落盘 + 配额检查）。
    pub fn store_record(&mut self, seq: u64, mut full_log: RequestLog, flags: RecordBodyFlags) {
        self.next_seq = self.next_seq.max(seq.saturating_add(1));
        if full_log.id.is_empty() {
            full_log.id = format!("req-{seq}");
        }

        let req_raw = full_log.request_body.take();
        let resp_raw = full_log.response_body.take();
        let dev_raw = full_log.dev.take();
        // 元数据行绝对不含大字段。
        let meta_log = full_log.without_payload();

        let mut media_refs = Vec::new();
        let req_cleaned = req_raw.map(|text| {
            let stripped = strip_inline_media(&text, "request", DEFAULT_MIN_BASE64_STRIP_CHARS);
            for item in stripped.media {
                let mref = self.store_media_item(item);
                media_refs.push(mref);
            }
            stripped.cleaned_text
        });
        let resp_cleaned = resp_raw.map(|text| {
            let stripped = strip_inline_media(&text, "response", DEFAULT_MIN_BASE64_STRIP_CHARS);
            for item in stripped.media {
                let mref = self.store_media_item(item);
                media_refs.push(mref);
            }
            stripped.cleaned_text
        });

        let req_blob = if let Some(text) = req_cleaned {
            Some(self.store_text_body(
                &text,
                flags.request_content_type,
                flags.request_truncated,
                false,
            ))
        } else if flags.request_binary_omitted {
            Some(BlobRef {
                sha256: String::new(),
                raw_bytes: flags.bytes_to_upstream,
                stored_bytes: 0,
                content_type: flags.request_content_type,
                truncated: false,
                evicted: false,
                binary_omitted: true,
                chunked: false,
                chunk_hashes: Vec::new(),
            })
        } else {
            None
        };

        let resp_blob = if let Some(text) = resp_cleaned {
            Some(self.store_text_body(
                &text,
                flags.response_content_type,
                flags.response_truncated,
                false,
            ))
        } else if flags.response_binary_omitted {
            Some(BlobRef {
                sha256: String::new(),
                raw_bytes: flags.bytes_to_client,
                stored_bytes: 0,
                content_type: flags.response_content_type,
                truncated: false,
                evicted: false,
                binary_omitted: true,
                chunked: false,
                chunk_hashes: Vec::new(),
            })
        } else {
            None
        };

        let dev_blob = dev_raw.and_then(|dev| self.store_dev_blob(&dev));

        let entry = PersistedEntry {
            seq,
            log: meta_log,
            req_blob,
            resp_blob,
            dev_blob,
            media_refs,
        };
        self.append_entry_line(&entry);
        self.entries.push_back(entry);

        if self.total_bytes() > self.limit_bytes {
            self.enforce_quota();
        }
    }

    /// 按 seq 读取单条完整详情（解压正文 + 还原多轮分块 + 挂载存储元数据）。
    #[must_use]
    pub fn hydrate_detail(&self, seq: u64) -> Option<RequestLog> {
        let idx = self.entries.binary_search_by_key(&seq, |e| e.seq).ok()?;
        let entry = self.entries.get(idx)?;
        let mut log = entry.log.clone();

        if let Some(rb) = &entry.req_blob {
            log.request_body_meta = Some(rb.to_body_meta());
            if rb.is_live() {
                log.request_body = self.load_text_blob(rb);
            }
        }
        if let Some(rb) = &entry.resp_blob {
            log.response_body_meta = Some(rb.to_body_meta());
            if rb.is_live() {
                log.response_body = self.load_text_blob(rb);
            }
        }
        if let Some(db) = &entry.dev_blob
            && db.is_live()
            && let Some(raw) = self.read_body_bytes(&db.sha256)
            && let Ok(dev) = serde_json::from_slice::<RequestLogDev>(&raw)
        {
            log.dev = Some(dev);
        }
        log.media_refs = entry.media_refs.clone();
        Some(log)
    }

    /// 读取独立存储的媒体附件原始字节（带 SHA-256 合法性校验，防路径穿越）。
    #[must_use]
    pub fn read_media(&self, sha256: &str) -> Option<(String, Vec<u8>)> {
        if !is_valid_sha256_hex(sha256) {
            return None;
        }
        let info = self.media_index.get(sha256)?;
        let full = self.store_dir.join(&info.rel_path);
        let raw_file = std::fs::read(full).ok()?;
        let bytes = if info.compressed {
            gunzip_bytes(&raw_file)?
        } else {
            raw_file
        };
        Some((info.mime.clone(), bytes))
    }

    /// 返回当前磁盘占用统计。
    #[must_use]
    pub fn stats(&self) -> StorageStats {
        let events_bytes = events_disk_bytes(&self.logs_dir);
        let total_bytes = self
            .meta_bytes
            .saturating_add(self.text_bodies_bytes)
            .saturating_add(self.media_bytes)
            .saturating_add(events_bytes);

        let mut text_body_count = 0u64;
        let mut evicted_body_count = 0u64;
        let mut media_count = 0u64;
        let mut evicted_media_count = 0u64;
        for entry in &self.entries {
            for b in [&entry.req_blob, &entry.resp_blob, &entry.dev_blob]
                .into_iter()
                .flatten()
            {
                if b.evicted {
                    evicted_body_count += 1;
                } else if b.is_live() {
                    text_body_count += 1;
                }
            }
            for m in &entry.media_refs {
                if m.evicted {
                    evicted_media_count += 1;
                } else {
                    media_count += 1;
                }
            }
        }

        StorageStats {
            limit_bytes: self.limit_bytes,
            total_bytes,
            meta_bytes: self.meta_bytes,
            text_bodies_bytes: self.text_bodies_bytes,
            media_bytes: self.media_bytes,
            events_bytes,
            request_count: self.entries.len() as u64,
            text_body_count,
            media_count,
            evicted_body_count,
            evicted_media_count,
        }
    }

    /// 仅清空独立媒体目录（`media/`）：完整保留所有请求/响应文本正文与元数据。
    pub fn clear_media(&mut self) -> StorageClearResult {
        let freed_bytes = self.media_bytes;
        let mut cleared_items = 0u64;
        for entry in &mut self.entries {
            for m in &mut entry.media_refs {
                if !m.evicted {
                    m.evicted = true;
                    m.stored_bytes = 0;
                    cleared_items += 1;
                }
            }
        }
        for info in self.media_index.values() {
            let _ = std::fs::remove_file(self.store_dir.join(&info.rel_path));
        }
        self.media_index.clear();
        self.media_bytes = 0;
        let _ = remove_all_files_under(&self.store_dir.join("media"));
        self.compact_meta();
        StorageClearResult {
            freed_bytes,
            cleared_items,
            stats: self.stats(),
        }
    }

    /// 清空全部正文与媒体附件（`bodies/` + `chunks/` + `media/`），保留请求元数据与 usage。
    pub fn clear_bodies(&mut self) -> StorageClearResult {
        let freed_bytes = self.text_bodies_bytes.saturating_add(self.media_bytes);
        let mut cleared_items = 0u64;
        for entry in &mut self.entries {
            for blob_opt in [
                &mut entry.req_blob,
                &mut entry.resp_blob,
                &mut entry.dev_blob,
            ] {
                if let Some(blob) = blob_opt
                    && blob.is_live()
                {
                    blob.sha256.clear();
                    blob.stored_bytes = 0;
                    blob.chunk_hashes.clear();
                    blob.chunked = false;
                    blob.evicted = true;
                    cleared_items += 1;
                }
            }
            for m in &mut entry.media_refs {
                if !m.evicted {
                    m.evicted = true;
                    m.stored_bytes = 0;
                    cleared_items += 1;
                }
            }
        }
        self.body_refs.clear();
        self.chunk_refs.clear();
        self.media_index.clear();
        self.text_bodies_bytes = 0;
        self.media_bytes = 0;
        let _ = remove_all_files_under(&self.store_dir.join("bodies"));
        let _ = remove_all_files_under(&self.store_dir.join("chunks"));
        let _ = remove_all_files_under(&self.store_dir.join("media"));
        self.compact_meta();
        StorageClearResult {
            freed_bytes,
            cleared_items,
            stats: self.stats(),
        }
    }

    /// 清空全部持久化日志与正文存储。
    pub fn clear_all(&mut self) -> StorageClearResult {
        let freed_bytes = self
            .meta_bytes
            .saturating_add(self.text_bodies_bytes)
            .saturating_add(self.media_bytes);
        let cleared_items = self.entries.len() as u64;
        self.entries.clear();
        self.body_refs.clear();
        self.chunk_refs.clear();
        self.media_index.clear();
        self.meta_bytes = 0;
        self.text_bodies_bytes = 0;
        self.media_bytes = 0;
        let _ = remove_all_files_under(&self.store_dir.join("bodies"));
        let _ = remove_all_files_under(&self.store_dir.join("chunks"));
        let _ = remove_all_files_under(&self.store_dir.join("media"));
        self.compact_meta();
        StorageClearResult {
            freed_bytes,
            cleared_items,
            stats: self.stats(),
        }
    }

    /// 清理超过 `retention_days` 天的历史记录。
    pub fn expire_old(&mut self) -> usize {
        if self.retention_days == 0 || self.entries.is_empty() {
            return 0;
        }
        let cutoff = now_unix_ms().saturating_sub(u64::from(self.retention_days) * MS_PER_DAY);
        let mut expired = 0usize;
        while let Some(front) = self.entries.front() {
            if front.log.ts >= cutoff {
                break;
            }
            let removed = self.entries.pop_front().expect("front exists");
            self.release_entry_refs(&removed);
            expired += 1;
        }
        if expired > 0 {
            self.compact_meta();
        }
        expired
    }

    // -- 内部实现 -------------------------------------------------------

    fn store_media_item(&mut self, item: crate::media_strip::ExtractedMedia) -> MediaRef {
        let raw_bytes = item.raw_bytes.len() as u64;
        if let Some(existing) = self.media_index.get_mut(&item.sha256) {
            existing.ref_count += 1;
            return MediaRef {
                sha256: item.sha256,
                side: item.side,
                mime: item.mime,
                raw_bytes,
                stored_bytes: existing.disk_bytes,
                evicted: false,
            };
        }
        let compressed = is_compressible_mime(&item.mime);
        let ext = if compressed { "gz" } else { "bin" };
        let rel_path = PathBuf::from("media")
            .join(&item.sha256[..2])
            .join(format!("{}.{ext}", item.sha256));
        let full_path = self.store_dir.join(&rel_path);
        let disk_bytes = if let Ok(meta) = std::fs::metadata(&full_path) {
            meta.len()
        } else {
            let payload = if compressed {
                gzip_bytes(&item.raw_bytes)
            } else {
                item.raw_bytes
            };
            let len = payload.len() as u64;
            let _ = write_private_blob(&full_path, &payload);
            len
        };
        self.media_bytes = self.media_bytes.saturating_add(disk_bytes);
        self.media_index.insert(
            item.sha256.clone(),
            MediaEntry {
                ref_count: 1,
                disk_bytes,
                mime: item.mime.clone(),
                compressed,
                rel_path,
            },
        );
        MediaRef {
            sha256: item.sha256,
            side: item.side,
            mime: item.mime,
            raw_bytes,
            stored_bytes: disk_bytes,
            evicted: false,
        }
    }

    fn store_text_body(
        &mut self,
        text: &str,
        content_type: Option<String>,
        truncated: bool,
        binary_omitted: bool,
    ) -> BlobRef {
        let raw_bytes = text.len() as u64;
        if let Some(ChunkedBody { skeleton, chunks }) =
            deconstruct_llm_chunks(text, DEFAULT_MIN_CHUNK_BYTES)
        {
            let mut chunk_hashes = Vec::with_capacity(chunks.len());
            let mut seen_chunks = HashSet::new();
            let mut chunk_disk_sum = 0u64;
            for (ch_hash, ch_raw) in chunks {
                if seen_chunks.insert(ch_hash.clone()) {
                    let ch_disk = self.store_cas_gz("chunks", &ch_hash, &ch_raw, true);
                    chunk_disk_sum = chunk_disk_sum.saturating_add(ch_disk);
                    chunk_hashes.push(ch_hash);
                }
            }
            let skel_hash = sha256_hex(skeleton.as_bytes());
            let skel_disk = self.store_cas_gz("bodies", &skel_hash, skeleton.as_bytes(), false);
            return BlobRef {
                sha256: skel_hash,
                raw_bytes,
                stored_bytes: skel_disk.saturating_add(chunk_disk_sum),
                content_type,
                truncated,
                evicted: false,
                binary_omitted,
                chunked: true,
                chunk_hashes,
            };
        }

        let hash = sha256_hex(text.as_bytes());
        let disk_bytes = self.store_cas_gz("bodies", &hash, text.as_bytes(), false);
        BlobRef {
            sha256: hash,
            raw_bytes,
            stored_bytes: disk_bytes,
            content_type,
            truncated,
            evicted: false,
            binary_omitted,
            chunked: false,
            chunk_hashes: Vec::new(),
        }
    }

    fn store_dev_blob(&mut self, dev: &RequestLogDev) -> Option<BlobRef> {
        let raw = serde_json::to_vec(dev).ok()?;
        let raw_bytes = raw.len() as u64;
        let hash = sha256_hex(&raw);
        let disk_bytes = self.store_cas_gz("bodies", &hash, &raw, false);
        Some(BlobRef {
            sha256: hash,
            raw_bytes,
            stored_bytes: disk_bytes,
            content_type: Some("application/json".to_string()),
            truncated: false,
            evicted: false,
            binary_omitted: false,
            chunked: false,
            chunk_hashes: Vec::new(),
        })
    }

    fn store_cas_gz(&mut self, subdir: &str, sha256: &str, raw: &[u8], is_chunk: bool) -> u64 {
        let map = if is_chunk {
            &mut self.chunk_refs
        } else {
            &mut self.body_refs
        };
        if let Some((count, disk_bytes)) = map.get_mut(sha256) {
            *count += 1;
            return *disk_bytes;
        }
        let path = self
            .store_dir
            .join(subdir)
            .join(&sha256[..2])
            .join(format!("{sha256}.gz"));
        let disk_bytes = if let Ok(meta) = std::fs::metadata(&path) {
            meta.len()
        } else {
            let compressed = gzip_bytes(raw);
            let len = compressed.len() as u64;
            let _ = write_private_blob(&path, &compressed);
            len
        };
        self.text_bodies_bytes = self.text_bodies_bytes.saturating_add(disk_bytes);
        map.insert(sha256.to_string(), (1, disk_bytes));
        disk_bytes
    }

    fn load_text_blob(&self, blob: &BlobRef) -> Option<String> {
        let raw = self.read_body_bytes(&blob.sha256)?;
        let text = String::from_utf8(raw).ok()?;
        if !blob.chunked {
            return Some(text);
        }
        Some(reconstruct_llm_chunks(&text, |hash| {
            self.read_chunk_bytes(hash)
        }))
    }

    fn read_body_bytes(&self, sha256: &str) -> Option<Vec<u8>> {
        if !is_valid_sha256_hex(sha256) {
            return None;
        }
        let path = self
            .store_dir
            .join("bodies")
            .join(&sha256[..2])
            .join(format!("{sha256}.gz"));
        let gz = std::fs::read(path).ok()?;
        gunzip_bytes(&gz)
    }

    fn read_chunk_bytes(&self, sha256: &str) -> Option<Vec<u8>> {
        if !is_valid_sha256_hex(sha256) {
            return None;
        }
        let path = self
            .store_dir
            .join("chunks")
            .join(&sha256[..2])
            .join(format!("{sha256}.gz"));
        let gz = std::fs::read(path).ok()?;
        gunzip_bytes(&gz)
    }

    fn append_entry_line(&mut self, entry: &PersistedEntry) {
        use std::os::unix::fs::OpenOptionsExt;
        let Ok(mut line) = serde_json::to_string(entry) else {
            return;
        };
        line.push('\n');
        let bytes = line.as_bytes();
        if let Some(parent) = self.meta_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.meta_file)
            && file.write_all(bytes).is_ok()
        {
            self.meta_bytes = self.meta_bytes.saturating_add(bytes.len() as u64);
        }
    }

    fn compact_meta(&mut self) {
        let mut buf = Vec::new();
        for entry in &self.entries {
            if serde_json::to_writer(&mut buf, entry).is_ok() {
                buf.push(b'\n');
            }
        }
        if write_private_atomic(&self.meta_file, &buf).is_ok() {
            self.meta_bytes = buf.len() as u64;
        }
    }

    /// 超过配额后按「优先淘汰独立媒体 → 再淘汰最旧 1/5 文本正文 → 最后淘汰最旧 1/5 元数据」
    /// 的分级策略将总占用降至上限的 4/5（即清空 1/5 的旧历史部分）。
    fn enforce_quota(&mut self) {
        let target_bytes = self.limit_bytes.saturating_mul(4) / 5;
        let events_bytes = events_disk_bytes(&self.logs_dir);
        let mut dirty_meta = false;

        // Tier 1：优先从最旧记录开始淘汰已剥离的 Base64 / 大文件媒体，保留所有文本与元数据。
        for entry in &mut self.entries {
            if self.meta_bytes + self.text_bodies_bytes + self.media_bytes + events_bytes
                <= target_bytes
            {
                break;
            }
            for mref in &mut entry.media_refs {
                if !mref.evicted {
                    mref.evicted = true;
                    mref.stored_bytes = 0;
                    decrement_media_ref(
                        &self.store_dir,
                        &mut self.media_index,
                        &mut self.media_bytes,
                        &mref.sha256,
                    );
                    dirty_meta = true;
                }
            }
        }

        // Tier 2：仍超标时，淘汰最旧 1/5 带有文本正文的记录的正文（元数据与 usage 保留）。
        if self.total_bytes() > target_bytes {
            let live_body_entries = self
                .entries
                .iter()
                .filter(|e| {
                    e.req_blob.as_ref().is_some_and(BlobRef::is_live)
                        || e.resp_blob.as_ref().is_some_and(BlobRef::is_live)
                        || e.dev_blob.as_ref().is_some_and(BlobRef::is_live)
                })
                .count();
            let min_evict = live_body_entries.div_ceil(5).max(1);
            let mut evicted_count = 0usize;
            for idx in 0..self.entries.len() {
                if evicted_count >= min_evict && self.total_bytes() <= target_bytes {
                    break;
                }
                let has_live = {
                    let e = &self.entries[idx];
                    e.req_blob.as_ref().is_some_and(BlobRef::is_live)
                        || e.resp_blob.as_ref().is_some_and(BlobRef::is_live)
                        || e.dev_blob.as_ref().is_some_and(BlobRef::is_live)
                };
                if !has_live {
                    continue;
                }
                let mut req_b = self.entries[idx].req_blob.take();
                let mut resp_b = self.entries[idx].resp_blob.take();
                let mut dev_b = self.entries[idx].dev_blob.take();
                for b in [&mut req_b, &mut resp_b, &mut dev_b].into_iter().flatten() {
                    if b.is_live() {
                        release_blob_refs(
                            &self.store_dir,
                            &mut self.body_refs,
                            &mut self.chunk_refs,
                            &mut self.text_bodies_bytes,
                            b,
                        );
                        b.sha256.clear();
                        b.stored_bytes = 0;
                        b.chunk_hashes.clear();
                        b.chunked = false;
                        b.evicted = true;
                    }
                }
                self.entries[idx].req_blob = req_b;
                self.entries[idx].resp_blob = resp_b;
                self.entries[idx].dev_blob = dev_b;
                evicted_count += 1;
                dirty_meta = true;
            }
        }

        // Tier 3：若仍超标，清理轮转事件日志备份并淘汰最旧 1/5 元数据行。
        if self.total_bytes() > target_bytes {
            let need = self.total_bytes().saturating_sub(target_bytes);
            let _ = prune_rotated_events(&self.logs_dir, need);
        }

        if self.total_bytes() > target_bytes && !self.entries.is_empty() {
            let avg_line = (self.meta_bytes / (self.entries.len() as u64)).max(128);
            let min_meta_evict = self.entries.len().div_ceil(5).max(1);
            let mut popped = 0usize;
            while let Some(front) = self.entries.front() {
                if popped >= min_meta_evict && self.total_bytes() <= target_bytes {
                    break;
                }
                let _ = front;
                let removed = self.entries.pop_front().expect("front exists");
                self.release_entry_refs(&removed);
                self.meta_bytes = self.meta_bytes.saturating_sub(avg_line);
                popped += 1;
                dirty_meta = true;
            }
        }

        if dirty_meta {
            self.compact_meta();
        }
        // compact 后精确核对：若 meta_bytes 估算偏小导致仍微超 target_bytes，补齐弹出。
        if self.total_bytes() > self.limit_bytes && !self.entries.is_empty() {
            let mut extra = false;
            while self.total_bytes() > target_bytes && !self.entries.is_empty() {
                let removed = self.entries.pop_front().expect("non-empty");
                self.release_entry_refs(&removed);
                self.meta_bytes = self.meta_bytes.saturating_sub(128);
                extra = true;
            }
            if extra {
                self.compact_meta();
            }
        }
    }

    fn release_entry_refs(&mut self, entry: &PersistedEntry) {
        for b in [&entry.req_blob, &entry.resp_blob, &entry.dev_blob]
            .into_iter()
            .flatten()
        {
            if b.is_live() {
                release_blob_refs(
                    &self.store_dir,
                    &mut self.body_refs,
                    &mut self.chunk_refs,
                    &mut self.text_bodies_bytes,
                    b,
                );
            }
        }
        for m in &entry.media_refs {
            if !m.evicted {
                decrement_media_ref(
                    &self.store_dir,
                    &mut self.media_index,
                    &mut self.media_bytes,
                    &m.sha256,
                );
            }
        }
    }

    fn load_existing(&mut self) {
        let Ok(file) = std::fs::File::open(&self.meta_file) else {
            self.remove_orphans();
            return;
        };
        let mut dirty = false;
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let Ok(text) = line else {
                dirty = true;
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<PersistedEntry>(trimmed) {
                Ok(mut entry) => {
                    self.next_seq = self.next_seq.max(entry.seq.saturating_add(1));
                    if self.reconcile_entry_files(&mut entry) {
                        dirty = true;
                    }
                    self.register_entry_refs(&entry);
                    self.entries.push_back(entry);
                }
                Err(_) => {
                    // 尾部半行崩溃残留直接跳过并触发重写对齐。
                    dirty = true;
                }
            }
        }
        self.meta_bytes = std::fs::metadata(&self.meta_file)
            .map(|m| m.len())
            .unwrap_or(0);

        if self.expire_old() > 0 {
            dirty = false; // expire_old 已 compact
        }
        if dirty {
            self.compact_meta();
        }
        self.remove_orphans();
        if self.total_bytes() > self.limit_bytes {
            self.enforce_quota();
        }
    }

    fn reconcile_entry_files(&self, entry: &mut PersistedEntry) -> bool {
        let mut changed = false;
        for blob_opt in [
            &mut entry.req_blob,
            &mut entry.resp_blob,
            &mut entry.dev_blob,
        ] {
            if let Some(b) = blob_opt
                && b.is_live()
            {
                let body_path = self
                    .store_dir
                    .join("bodies")
                    .join(&b.sha256[..2])
                    .join(format!("{}.gz", b.sha256));
                let chunks_ok = b.chunk_hashes.iter().all(|ch| {
                    is_valid_sha256_hex(ch)
                        && self
                            .store_dir
                            .join("chunks")
                            .join(&ch[..2])
                            .join(format!("{ch}.gz"))
                            .exists()
                });
                if !is_valid_sha256_hex(&b.sha256) || !body_path.exists() || !chunks_ok {
                    b.sha256.clear();
                    b.stored_bytes = 0;
                    b.chunk_hashes.clear();
                    b.chunked = false;
                    b.evicted = true;
                    changed = true;
                }
            }
        }
        for m in &mut entry.media_refs {
            if !m.evicted && self.find_media_rel_path(&m.sha256, &m.mime).is_none() {
                m.evicted = true;
                m.stored_bytes = 0;
                changed = true;
            }
        }
        changed
    }

    fn find_media_rel_path(&self, sha256: &str, mime: &str) -> Option<(PathBuf, bool, u64)> {
        if !is_valid_sha256_hex(sha256) {
            return None;
        }
        let pref = is_compressible_mime(mime);
        for (ext, comp) in if pref {
            [("gz", true), ("bin", false)]
        } else {
            [("bin", false), ("gz", true)]
        } {
            let rel = PathBuf::from("media")
                .join(&sha256[..2])
                .join(format!("{sha256}.{ext}"));
            let full = self.store_dir.join(&rel);
            if let Ok(meta) = std::fs::metadata(&full) {
                return Some((rel, comp, meta.len()));
            }
        }
        None
    }

    fn register_entry_refs(&mut self, entry: &PersistedEntry) {
        for b in [&entry.req_blob, &entry.resp_blob, &entry.dev_blob]
            .into_iter()
            .flatten()
        {
            if !b.is_live() {
                continue;
            }
            let body_path = self
                .store_dir
                .join("bodies")
                .join(&b.sha256[..2])
                .join(format!("{}.gz", b.sha256));
            register_cas_ref(
                &mut self.body_refs,
                &mut self.text_bodies_bytes,
                &b.sha256,
                &body_path,
            );
            for ch in &b.chunk_hashes {
                let ch_path = self
                    .store_dir
                    .join("chunks")
                    .join(&ch[..2])
                    .join(format!("{ch}.gz"));
                register_cas_ref(
                    &mut self.chunk_refs,
                    &mut self.text_bodies_bytes,
                    ch,
                    &ch_path,
                );
            }
        }
        for m in &entry.media_refs {
            if m.evicted {
                continue;
            }
            if let Some(existing) = self.media_index.get_mut(&m.sha256) {
                existing.ref_count += 1;
            } else if let Some((rel_path, compressed, disk_bytes)) =
                self.find_media_rel_path(&m.sha256, &m.mime)
            {
                self.media_bytes = self.media_bytes.saturating_add(disk_bytes);
                self.media_index.insert(
                    m.sha256.clone(),
                    MediaEntry {
                        ref_count: 1,
                        disk_bytes,
                        mime: m.mime.clone(),
                        compressed,
                        rel_path,
                    },
                );
            }
        }
    }

    fn remove_orphans(&self) {
        prune_orphan_subdir(&self.store_dir.join("bodies"), |name| {
            name.strip_suffix(".gz")
                .is_some_and(|h| self.body_refs.contains_key(h))
        });
        prune_orphan_subdir(&self.store_dir.join("chunks"), |name| {
            name.strip_suffix(".gz")
                .is_some_and(|h| self.chunk_refs.contains_key(h))
        });
        prune_orphan_subdir(&self.store_dir.join("media"), |name| {
            name.strip_suffix(".gz")
                .or_else(|| name.strip_suffix(".bin"))
                .is_some_and(|h| self.media_index.contains_key(h))
        });
    }
}

fn register_cas_ref(
    map: &mut HashMap<String, (u32, u64)>,
    total_bytes: &mut u64,
    sha256: &str,
    path: &Path,
) {
    if let Some((count, _)) = map.get_mut(sha256) {
        *count += 1;
    } else if let Ok(meta) = std::fs::metadata(path) {
        let len = meta.len();
        *total_bytes = total_bytes.saturating_add(len);
        map.insert(sha256.to_string(), (1, len));
    }
}

fn release_blob_refs(
    store_dir: &Path,
    body_refs: &mut HashMap<String, (u32, u64)>,
    chunk_refs: &mut HashMap<String, (u32, u64)>,
    text_bodies_bytes: &mut u64,
    blob: &BlobRef,
) {
    if is_valid_sha256_hex(&blob.sha256) {
        decrement_cas_ref(
            &store_dir.join("bodies"),
            body_refs,
            text_bodies_bytes,
            &blob.sha256,
        );
    }
    for ch in &blob.chunk_hashes {
        if is_valid_sha256_hex(ch) {
            decrement_cas_ref(&store_dir.join("chunks"), chunk_refs, text_bodies_bytes, ch);
        }
    }
}

fn decrement_cas_ref(
    subdir: &Path,
    map: &mut HashMap<String, (u32, u64)>,
    total_bytes: &mut u64,
    sha256: &str,
) {
    let remove = if let Some((count, _)) = map.get_mut(sha256) {
        *count = count.saturating_sub(1);
        *count == 0
    } else {
        false
    };
    if remove && let Some((_, disk_bytes)) = map.remove(sha256) {
        *total_bytes = total_bytes.saturating_sub(disk_bytes);
        let path = subdir.join(&sha256[..2]).join(format!("{sha256}.gz"));
        let _ = std::fs::remove_file(path);
    }
}

fn decrement_media_ref(
    store_dir: &Path,
    media_index: &mut HashMap<String, MediaEntry>,
    media_bytes: &mut u64,
    sha256: &str,
) {
    let remove = if let Some(entry) = media_index.get_mut(sha256) {
        entry.ref_count = entry.ref_count.saturating_sub(1);
        entry.ref_count == 0
    } else {
        false
    };
    if remove && let Some(entry) = media_index.remove(sha256) {
        *media_bytes = media_bytes.saturating_sub(entry.disk_bytes);
        let _ = std::fs::remove_file(store_dir.join(entry.rel_path));
    }
}

fn ensure_store_dirs(store_dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for dir in [
        store_dir.to_path_buf(),
        store_dir.join("meta"),
        store_dir.join("bodies"),
        store_dir.join("chunks"),
        store_dir.join("media"),
    ] {
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private_blob(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("blob path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::other("invalid blob name"))?;
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn remove_all_files_under(dir: &Path) -> std::io::Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let _ = std::fs::remove_dir_all(p);
        } else {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok(())
}

fn prune_orphan_subdir<F>(dir: &Path, keep: F)
where
    F: Fn(&str) -> bool,
{
    let Ok(shards) = std::fs::read_dir(dir) else {
        return;
    };
    for shard in shards.flatten() {
        let shard_path = shard.path();
        if !shard_path.is_dir() {
            let _ = std::fs::remove_file(shard_path);
            continue;
        }
        let Ok(files) = std::fs::read_dir(&shard_path) else {
            continue;
        };
        for file in files.flatten() {
            let name = file.file_name();
            if !keep(&name.to_string_lossy()) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
}

fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    if enc.write_all(raw).is_ok()
        && let Ok(done) = enc.finish()
    {
        return done;
    }
    raw.to_vec()
}

fn gunzip_bytes(gz: &[u8]) -> Option<Vec<u8>> {
    let mut dec = GzDecoder::new(gz);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).ok()?;
    Some(out)
}

fn is_compressible_mime(mime: &str) -> bool {
    let lower = mime.to_ascii_lowercase();
    lower.starts_with("text/")
        || lower == "image/svg+xml"
        || lower == "application/json"
        || lower == "application/xml"
        || lower.ends_with("+json")
        || lower.ends_with("+xml")
}

/// 校验 SHA-256 十六进制字符串格式（64 个小写/ASCII 十六进制字符）。
#[must_use]
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use qioqio_contract::{RequestStatus, RequestStrategy};

    fn temp_store(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "qioqio-storage-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let store_dir = root.join("store");
        let logs_dir = root.join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        (root, store_dir, logs_dir)
    }

    fn base_log(
        seq: u64,
        ts: u64,
        req_body: Option<String>,
        resp_body: Option<String>,
    ) -> RequestLog {
        RequestLog {
            id: format!("req-{seq}"),
            ts,
            end_at: Some(ts),
            agent_id: None,
            agent_label: "claude".into(),
            launch_session_id: None,
            endpoint_id: Some("ep-anthropic".into()),
            host: "api.anthropic.com".into(),
            path: "/v1/messages".into(),
            method: Some("POST".into()),
            original_model: Some("claude-sonnet-4".into()),
            actual_model: Some("claude-sonnet-4".into()),
            provider: "anthropic".into(),
            strategy: RequestStrategy::Keep,
            rule_id: None,
            rule_name: None,
            trace: vec![],
            status: RequestStatus::Ok,
            code: Some(200),
            latency: Some(100.0),
            ttft: Some(20.0),
            usage: None,
            bytes: Some(1024),
            error: None,
            fallback: None,
            request_modified: false,
            request_body: req_body,
            response_body: resp_body,
            dev: None,
            request_body_meta: None,
            response_body_meta: None,
            media_refs: vec![],
            babel_tele: None,
            ingress_tls: None,
            egress_tls_profile: None,
            application_attribution: None,
            affinity_info: None,
            retry_attempts: Vec::new(),
            middleware_trace: Vec::new(),
            upstream_path: None,
            upstream_epoch: None,
            protocol: Some("http".into()),
            streaming: Some(false),
            error_category: None,
            cost_estimate: None,
            session_id: None,
            session_source: None,
            routing_explanation: None,
            events: Vec::new(),
        }
    }

    fn make_png_payload(seed: u8, size: usize) -> Vec<u8> {
        let mut raw = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        for i in 0..size {
            raw.push((((i * 29 + usize::from(seed) * 17) ^ (i >> 3)) % 256) as u8);
        }
        raw
    }

    #[test]
    fn persists_across_restart_strips_base64_and_clears_media_preserving_text() {
        let (root, store_dir, logs_dir) = temp_store("persist-media");
        let png = make_png_payload(1, 6000);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let req_json = serde_json::json!({
            "model": "claude-sonnet-4",
            "system": "long system ".repeat(300),
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "修复这个布局问题"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}}
            ]}]
        })
        .to_string();

        {
            let mut store = DiskLogStore::open_with_limit_bytes(
                store_dir.clone(),
                logs_dir.clone(),
                64 * 1024 * 1024,
                7,
            )
            .unwrap();
            let now = now_unix_ms();
            store.store_record(
                1,
                base_log(1, now, Some(req_json.clone()), Some("{\"ok\":true}".into())),
                RecordBodyFlags::default(),
            );
            let detail = store.hydrate_detail(1).unwrap();
            assert_eq!(detail.media_refs.len(), 1);
            assert!(!detail.media_refs[0].evicted);
            assert_eq!(detail.media_refs[0].mime, "image/png");
            assert!(
                detail
                    .request_body
                    .as_deref()
                    .unwrap()
                    .contains("修复这个布局问题")
            );
            assert!(
                detail
                    .request_body
                    .as_deref()
                    .unwrap()
                    .contains("[qioqio:media sha256=")
            );

            let (mime, loaded_png) = store.read_media(&detail.media_refs[0].sha256).unwrap();
            assert_eq!(mime, "image/png");
            assert_eq!(loaded_png, png);
        }

        // 重启重新装载：数据与媒体均保留，且仅清理媒体时保留文本。
        let mut reopened = DiskLogStore::open_with_limit_bytes(
            store_dir.clone(),
            logs_dir.clone(),
            64 * 1024 * 1024,
            7,
        )
        .unwrap();
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened.next_seq(), 2);
        let detail = reopened.hydrate_detail(1).unwrap();
        assert!(
            detail
                .request_body
                .as_deref()
                .unwrap()
                .contains("修复这个布局问题")
        );
        assert_eq!(detail.response_body.as_deref(), Some("{\"ok\":true}"));

        let cleared = reopened.clear_media();
        assert_eq!(cleared.cleared_items, 1);
        assert_eq!(cleared.stats.media_bytes, 0);
        assert!(cleared.stats.text_bodies_bytes > 0);
        let after = reopened.hydrate_detail(1).unwrap();
        assert!(after.media_refs[0].evicted);
        assert!(
            after
                .request_body
                .as_deref()
                .unwrap()
                .contains("修复这个布局问题")
        );
        assert_eq!(after.response_body.as_deref(), Some("{\"ok\":true}"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quota_evicts_oldest_media_first_then_oldest_one_fifth_text_bodies() {
        let (root, store_dir, logs_dir) = temp_store("evict");
        // 上限 40 KiB，插入多条记录触发媒体淘汰与最旧 1/5 文本淘汰。
        let mut store =
            DiskLogStore::open_with_limit_bytes(store_dir, logs_dir, 40 * 1024, 7).unwrap();
        let now = now_unix_ms();

        for i in 1..=10u64 {
            let png = make_png_payload(i as u8, 8000);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
            let text_pad = format!("turn-{i} ");
            let mut msg = String::with_capacity(4000);
            for k in 0..500 {
                msg.push_str(&format!("{text_pad}word{k}_"));
            }
            let req_json = serde_json::json!({
                "model": "claude-sonnet-4",
                "messages": [{"role": "user", "content": [
                    {"type": "text", "text": msg},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}}
                ]}]
            })
            .to_string();
            store.store_record(
                i,
                base_log(i, now + i, Some(req_json), Some(format!("resp-{i}"))),
                RecordBodyFlags::default(),
            );
        }

        let stats = store.stats();
        assert!(
            stats.total_bytes <= 40 * 1024,
            "total_bytes={} must stay under limit={}",
            stats.total_bytes,
            40 * 1024
        );
        // 旧记录的媒体已被优先淘汰，而全部/最新元数据仍然保留。
        let oldest = store.hydrate_detail(1).unwrap();
        assert!(oldest.media_refs[0].evicted);
        let newest = store.hydrate_detail(store.next_seq() - 1).unwrap();
        assert!(newest.response_body.is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn retention_expires_old_entries() {
        let (root, store_dir, logs_dir) = temp_store("retention");
        let mut store =
            DiskLogStore::open_with_limit_bytes(store_dir, logs_dir, 1024 * 1024, 7).unwrap();
        let now = now_unix_ms();
        let old_ts = now.saturating_sub(10 * MS_PER_DAY);
        store.store_record(
            1,
            base_log(1, old_ts, Some("old".into()), None),
            RecordBodyFlags::default(),
        );
        store.store_record(
            2,
            base_log(2, now, Some("new".into()), None),
            RecordBodyFlags::default(),
        );
        assert_eq!(store.expire_old(), 1);
        assert_eq!(store.len(), 1);
        assert!(store.hydrate_detail(1).is_none());
        assert!(store.hydrate_detail(2).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }
}
