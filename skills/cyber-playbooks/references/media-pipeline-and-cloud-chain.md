# Media Pipelines, Rendered Artifacts & Cloud Service Chain Audit Checklist

Use this Stage-3 reference during authorized audits when inspecting non-text HTTP responses, document/image/media processing pipelines, archive extractors, internal object storage, signed URLs, message brokers, RPC endpoints, or reverse-proxy chains.

## 1. Binary & Rendered Artifact Inspection
- **Preserve every non-text `200 OK` response**: Never discard binary HTTP bodies (`application/pdf`, `image/*`, `image/svg+xml`, `video/*`, `application/zip`, `application/x-tar`, `application/octet-stream`). Save headers and payload together into a workspace scratch file before parsing:
  ```bash
  curl -sS -D resp.hdr -o artifact.bin "<url>"
  file artifact.bin && exiftool artifact.bin
  ```
- **Compare declared headers against actual content**: Check `Content-Type`, `Content-Disposition`, `X-Content-Type-Options`, `Server`, `Producer`, `X-Amz-*`, and `X-Minio-*` alongside raw magic bytes.
- **PDF & document inspection**:
  ```bash
  pdfinfo doc.pdf
  pdftotext doc.pdf - | head -120
  pdfdetach -list doc.pdf && pdfdetach -saveall -o ./pdf_attachments doc.pdf
  pdfimages -list doc.pdf
  ```
  - For programmatic inspection of `/Metadata`, annotations, link URIs, and embedded file streams, use Python `pypdf.PdfReader("doc.pdf")`.
- **Fallback text & archive inspection**:
  - Extract printable diagnostics with `strings -n 6 artifact.bin | head -100`.
  - Always inspect archive member paths, permissions, and symlink targets BEFORE extracting: `unzip -l archive.zip` or `tar -tvf archive.tar`.

## 2. Document, Image, Media & Archive Pipeline Verification
- **Image & metadata processing pipelines**:
  - **ImageMagick / GraphicsMagick**: Audit `policy.xml` (`identify -list policy` when available) for coder allowlists, path restrictions, memory/time resource limits, disabled `@` indirect file reads, and disabled external shell delegates.
  - **PNG metadata & color/text chunks**: Inspect `tEXt`, `zTXt`, and `iTXt` chunks via `exiftool` or Python (`PIL.Image.open(...).info` + `zlib.decompress`) to verify metadata stripping and confirm raw profile chunks do not echo internal files or paths.
  - **SVG / XML parsers**: Confirm DTD declarations, external entity resolution, external XInclude/XSLT fetches, and remote `<image>`/`<use>` references are disabled by default.
  - **Ghostscript & ExifTool**: Confirm Ghostscript enforces `-dSAFER` with strict path/I/O sandboxing; verify ExifTool versions and confirm untrusted upload parsing executes inside a least-privilege worker.
- **HTML-to-PDF, diagram & headless-render pipelines**:
  - Audit `wkhtmltopdf`, `WeasyPrint`, `Headless Chrome` / `Puppeteer`, `LaTeX`, and `Mermaid` / `Graphviz` workers for:
    - Outbound network egress isolation (blocking RFC1918, loopback, and cloud metadata destinations).
    - Local filesystem confinement (disabling `file://`, relative local includes, `<link rel="attachment">`, and `\input` file directives).
    - Script sandboxing, render timeouts, and post-render verification (`pdfdetach -list`, `pdftotext`, `pypdf`) to confirm no unintended files or internal diagnostics are embedded in the output PDF.
- **Media transcode & subtitle pipelines**:
  - Verify `FFmpeg` / `ffprobe` wrappers enforce explicit `-protocol_whitelist` and demuxer allowlists so HLS `.m3u8` playlists and subtitle/font directives cannot trigger arbitrary protocol or internal network fetches.
  - Check `drawtext` and subtitle filter escaping and confirm user-supplied filenames pass strictly via explicit argv arrays terminated with `--` rather than shell interpolation.
- **Archive extraction pipelines**:
  - Verify ZIP/TAR extractors canonicalize (`realpath`) every member inside the destination directory before writing, rejecting `..` traversal, leading `/` absolute paths, and external symlinks or hardlinks.
  - Verify strict entry-count and decompressed-size quotas; validate boundary handling deterministically with Python `zipfile` / `tarfile` test fixtures.
- **Offline version-specific documentation**:
  - Query `kb-search <component> <version> --limit 8` (e.g., `kb-search imagemagick ghostscript weasyprint ffmpeg`) to pull version-specific parser boundaries and hardening checklists from `/opt/cheatsheet` and `/opt/pocs`.

## 3. Object Storage, Signed URLs, Queues, RPC & Reverse-Proxy Chains
- **Internal S3 / MinIO, IAM/STS & Local Mock Cloud Endpoints**:
  ```bash
  aws --endpoint-url http://<host>:<port> --no-sign-request s3 ls
  aws --endpoint-url http://<host>:<port> s3api list-object-versions --bucket <bucket>
  aws --endpoint-url http://<host>:<port> s3api get-bucket-policy --bucket <bucket>
  ```
  - Compare path-style (`http://host:9000/bucket/key`) vs virtual-host-style (`http://bucket.host:9000/key`) bucket routing and verify presigned upload/POST policies strictly constrain key prefixes, `Content-Type`, and `content-length-range`.
  - For IAM/STS services (standard AWS-compatible mocks like LocalStack/Moto or custom mini-cloud endpoints), inspect `sts get-caller-identity`, public bucket architecture/policy docs, trust-policy conditions (`ExternalId`, session tags, `PassRole`, OIDC `sub`/`aud`), and IMDSv2 token headers (`PUT /latest/api/token`). If a custom/mock STS endpoint ignores standard SigV4 `Authorization`, use error-message differentials to test candidate custom auth headers/schemes and query/body parameters in bounded batches (staying below HTTP 431 header-count limits) and binary-split on differences.
- **Signed URL, HMAC & workflow-state verification**:
  - Confirm signature inputs bind HTTP method, canonicalized path, bucket/resource identifier, expiration, and every security-sensitive query parameter.
  - Audit for path-normalization differentials between signer and verifier, duplicate query-parameter precedence, unsigned workflow-state/callback fields, and raw prefix-hash MACs (`H(secret || msg)` instead of standard `HMAC`, which lacks Merkle-Damgard length-extension resistance; inspect algorithm/MAC properties offline in Python).
  - Inspect JWTs and signed session cookies via `jwt_tool <token>` and `flask-unsign --decode --cookie <val>` for explicit algorithm allowlisting, claim enforcement, and signing-key isolation.
- **Message queues & caches**:
  - Audit Redis (`redis-cli -h <host> -p <port>`, Python `redis`) and AMQP/RabbitMQ (Python `pika`) for authentication, ACL scoping, TLS, and per-vhost/queue permissions.
  - Confirm background workers (Celery, Bull, custom consumers) enforce strict typed JSON/Protobuf schemas rather than polymorphic deserialization and hold minimal OS/data privileges.
- **Internal RPC & realtime endpoints**:
  ```bash
  grpcurl -plaintext <host>:<port> list
  grpcurl -plaintext <host>:<port> describe <service>
  websocat ws://<host>:<port>/<path>
  ```
  - Verify gRPC reflection scoping and per-method authorization, WebSocket handshake `Origin`/token/per-message authorization, and GraphQL introspection, batching limits, and per-resolver object-level authorization.
- **Cloud-native control-plane, secret-store & OCI registry inspection CLIs**:
  - Use preinstalled standard clients instead of hand-crafting raw wire protocols: `kubectl` / `helm` (K8s resources & chart manifests), `etcdctl` (etcd status/KV inspection), Vault REST API via `curl -sS -H "X-Vault-Token: $VAULT_TOKEN" https://<vault>:8200/v1/...` (status/mounts/policies — no `vault` CLI installed), `crane` (daemonless OCI registry `manifest` / `config` / `export` inspection), and offline `iam-audit` / `trufflehog --no-update` for RBAC/IAM and credential hygiene verification.
- **Reverse-proxy routing & cache boundaries**:
  - Confirm edge proxies unconditionally strip and overwrite client-supplied `Host`, `X-Forwarded-Host`, and `X-Original-URL` headers so internal virtual hosts and admin prefixes remain unreachable.
  - Audit `X-Accel-Redirect` / `X-Sendfile` and nginx `alias` / `location` path normalization against trailing-slash mismatches, and verify cache keys cover `(scheme, host, method, normalized path, relevant Vary/auth headers)`.
- **Read-only-to-pivot topology checklist**:
  - When authorized file-read or SSRF findings precede shell access, inspect `/proc/self/environ`, `/proc/self/cmdline`, `/etc/hosts`, `/proc/net/tcp`, and proxy/application configs to map internal storage endpoints, queues, RPC ports, and virtual hosts.
  - Stream every confirmed internal endpoint, bucket, and service boundary into `$QIOQIO_FRONTIER_SINK` (`record_kind: "evidence"`, `"reopen_scope": "cross_surface"`) when set, or persist them via Session Asset Space (`asset_write(scope="session")` `put`/`link`, marking credentials `sensitivity="secret"`).
