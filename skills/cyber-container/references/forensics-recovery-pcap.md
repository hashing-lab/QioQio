# Forensics, Protocol Analysis & Data Recovery Handbook

Format: **Signal / Feature** -> `Standard Commands / Libraries` -> **Common Blind Spots**

## 1. Network Protocol & Packet Capture Analysis
1. **TCP / HTTP streams** (multi-segment payloads or non-standard ports):
   - `tshark -r f.pcap -q -z conv,tcp`, `tshark -r f.pcap -q -z follow,tcp,raw,<N>`, `tshark --export-objects http,out/`, `scapy`.
   - **Blind spots**: Undeduplicated retransmissions or out-of-order segments; undecoded `chunked` / `gzip` bodies; non-standard ports need `-d tcp.port==<port>,http` to force HTTP dissection.
2. **USB HID captures** (interrupt transfers `usb.transfer_type==0x01`; keyboard 8B, mouse 3–4B):
   - `tshark -r f.pcap -Y usb.capdata -T fields -e usb.capdata` (newer tshark field: `usbhid.data`).
   - **Blind spots**: `byte[0]` holds modifier keys (Shift/Ctrl); map scan codes via HID Usage Table; mouse deltas are signed integers that must be accumulated; split interleaved devices first by `usb.device_address`.
3. **DNS / ICMP custom payloads** (long high-entropy subdomains, heavy TXT queries, abnormal ICMP data lengths):
   - `tshark -r f.pcap -T fields -e dns.qry.name` / `-e data.data`.
   - **Blind spots**: Requests and replies duplicate payloads — deduplicate by direction/transaction ID; reassemble in `icmp.seq` or query order; test base32/base64/hex; DNS is case-insensitive so case may be altered.
4. **TLS keylog decryption** (`SSLKEYLOGFILE` available):
   - `tshark -r f.pcap -o tls.keylog_file:keys.log -Y http`.
   - **Blind spots**: Capture must include the full handshake matching `client_random`; TLS 1.3 requires full `*_TRAFFIC_SECRET_0` entries; RSA key exchange uses server private key (`tls.keys_list`), not keylog; verify HTTP/2 and QUIC dissectors are enabled.

## 2. File Formats & Artifact Recovery
1. **PNG** (IHDR CRC mismatch or truncated image):
   - `pngcheck -v`, Python `zlib.crc32` brute-force over width/height.
   - **Blind spots**: CRC covers `type + data` ONLY (excludes the 4-byte length field); cross-check dimensions from decompressed `IDAT` length `= h * (w * bpp + 1)`; inspect trailing bytes after `IEND`.
2. **Audio** (audible noise, high-frequency anomalies, or channel mismatch):
   - `sox f.wav -n spectrogram`, Python `numpy`/`scipy` channel diff and LSB extraction.
   - **Blind spots**: Subtract left/right channels to isolate differential payloads; check SSTV / DTMF / Morse; modified sample-rate headers stretch/skew spectrograms.
3. **PDF / Office / ZIP** (parse errors or size-vs-content discrepancy):
   - `qpdf --check`, `pdfinfo`, `pdfdetach -list`, `pypdf`, `olevba`, `zipinfo -v`, `7z l -slt`.
   - **Blind spots**: PDF incremental updates leave multiple `%%EOF` revisions; ZIP pseudo-encryption mismatches bit 0 of flags between local file header and central directory; OOXML Office files (`.docx`/`.xlsx`/`.pptx`) are standard ZIP archives that unpack directly.
4. **Linux ext4 / raw image carving**:
   - Inspect read-only copies; carve signatures and embedded streams via `foremost`, `binwalk3`, `strings`, and Python `struct`/`mmap` parsers (never mutate the original image).
   - **Blind spots**: ext4 zeroes extent trees on delete, often requiring signature carving; SSD TRIM destroys unallocated blocks; verify partition offsets before carving.
5. **Git history recovery** (reset commits or deleted branches):
   - `git reflog`, `git fsck --lost-found --unreachable`, `git cat-file -p <oid>`.
   - **Blind spots**: Also inspect `git stash list`, `ORIG_HEAD`, and `.git/packed-refs`; `git gc --prune` may purge unreachable objects.
6. **Container / OCI image layers** (files removed in later layers or leaked build metadata):
   - `crane manifest <ref>`, `crane config <ref>`, `crane export <ref> - | tar -tvf -`, or unpack saved OCI tarballs with `tar -xf`.
   - **Blind spots**: Upper-layer deletions only create `.wh.` whiteout markers — original files remain intact in lower-layer tarballs; `ENV` and build args persist in the image config JSON.
7. **SQLite databases & WAL recovery**:
   - Inspect `-wal` and `-shm` sidecar files on a read-only copy BEFORE opening read-write (which checkpoints and discards unmerged frames), check `sqlite_master` + `PRAGMA freelist_count`, and scan raw pages/freelist bytes for deleted rows.
