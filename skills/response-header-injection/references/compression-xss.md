# Compression-Driven XSS Past HTML Escaping (Content-Encoding)

Appendix to `response-header-injection` §9. Target situation: you can inject a response header, and a body value you control is correctly escaped (`htmlspecialchars` or equivalent encodes `<`, `>`, `"`, `'`, `&`) — yet the response lands in a HTML-rendering context. Inject `Content-Encoding: gzip|deflate|br` and the browser decompresses the body **before** parsing it; escaping was applied to the compressed bytes, and a compressed stream need not contain a single `0x3C`.

Browsers: Chrome, Safari, Firefox (decoder leniency specifics below are Chrome's, from `net/filter/`).

## 1. Chrome Decoder Leniency (exploitation surface)
| Decoder | Quirks that matter |
|---|---|
| Gzip | Never checks the CRC or length in the footer; ignores everything after the stream ends (server's trailing HTML is discarded). Accepts a stream cut off mid-way if what's present decodes cleanly. |
| Brotli | Ignores trailing data; no magic bytes, no checksum. |
| Deflate | Tries zlib format first; if the header doesn't look like zlib it **falls back to raw deflate** — this is what makes prefixed bodies exploitable. |
| Any | An unknown encoding anywhere in the list switches decoding off entirely (A/B debugging aid). |

## 2. Path A — Brotli, reflection at the START of the body
When your input is the first thing in the body, encode the payload as brotli while searching the format's free choices (window size, Huffman code shapes, distance parameters, …) until **no forbidden byte** (`<`, `>`, `"`, `'`, `&`) appears in the compressed stream. A small Python encoder doing this search finds e.g. a 43-byte stream for `<script>alert(1)</script>` on the second attempt:

```
%13%18%00p%04%14U%F4%7B%E5k%D0O%E4%FA%83A%C7%80%1D%85%CB%A8%2A%B0_%BE%BF%F7%EF%E3%F3%FE%EF%9A%1E~%BE%BF%F7%EF%E3%03
```

Inject `Content-Encoding: br`, reflect that through the escaping, and Chrome decodes it back to the script; trailing server HTML is ignored.

**Hard constraints:**
- The stream must start the body. A leading `<` is fatal to brotli (first byte decodes as a metadata block with a reserved bit set).
- PHP ≥ 8.1 `htmlspecialchars` defaults to `ENT_SUBSTITUTE`: bytes above `0x7F` become U+FFFD and destroy the stream. The brotli path needs an escaper that leaves high bytes alone (raw output contexts, some template engines, JSON exports).

## 3. Path B — Deflate, escaped JSON with a fixed server prefix
The realistic target: `Content-Type` defaults to `text/html`, body is `{"data":"<escaped reflection>"}`. The server's prefix is not wasted — it becomes part of the raw-deflate stream:

1. **Prefix takeover**: `{"` is not a zlib header, so Chrome falls back to raw deflate and decodes the server's own bytes as compressed data. The first byte `{` happens to start a *final, fixed-Huffman* deflate block; the rest of `{"data":"` decodes as junk and stops mid-copy-instruction. Your input supplies the remaining bits and continues the server's stream.
2. **The charset constraint**: every byte you send must survive the escaper — `0x00–0x7F` except the five escaped characters. Control characters pass untouched (this matters). In fixed Huffman, every ASCII char is exactly 8 bits, so in a run of consecutive literals, bit 7 of every output byte comes from the same bit of every code — it must be 0 in all of them. Consequence: `alert` is writable at only one bit alignment, and at that alignment `(` and digits are impossible; an attribute name containing `r` can never be followed by `=` — ruling out both `onerror=` and `src=`.
3. **Alignment-shifting gadgets** (vary the payload until the compression fits):
   - Bytes above `0x9F` are 9-bit codes — each shifts alignment by one bit. Harmless as junk attribute names inside a tag (`<img ¥ src …>`), in free text, and inside JS comments.
   - Non-ASCII JavaScript whitespace: page served as UTF-8, JS treats U+00A0 and U+2028 as whitespace (two/three 9-bit codes each) — shift alignment between JS tokens, even inside an unquoted event handler.
   - Template literal line continuation: backslash + U+2028 inside a template literal is removed from the string, so `` alert`\<U+2028>1` `` still alerts `1`.
   - Copy instructions: deflate can copy earlier output. First write a "dictionary" of useful chunks into harmless free text (`onerror`, `r=x`, `lert`, …), then copy them into the payload exactly where literals can't go.
   - `<img src onerror>`: an empty `src` still fires the error event — no `src=x` needed, dodging the `=` alignment problem.
4. **Search, don't hand-craft**: write a bounded explorer over those choices tracking bit alignment; it learns the page's prefix by reflecting a marker, completes the server's unfinished copy instruction, and verifies the whole body exactly the way Chrome decodes it. Reference output for the page above was a 90-byte `x` value that `htmlspecialchars` leaves completely unchanged, decoding to junk + dictionary + `<img src onerror=alert(1) …>`; the server's closing `"}` decodes harmlessly and the never-terminated stream means Chrome never reaches a checksum.

**Never hand-simulate the bit math** — script the encoder/verifier and run it (repo iron rule: execute a short Python script instead of reasoning through bit alignments).

## 4. Content-Type Interplay
- If the response already has a `Content-Type`, one injected line usually suffices (Chrome joins all values comma-separated and uses the last parseable one):
  - After the server's line: `Content-Type: text/html` wins outright.
  - Before the server's line: `Content-Type: text/html;x="` — the unclosed quote swallows the server's later value into a parameter, type stays `text/html`.
- Already-HTML-but-escaped page: inject a charset such as `ISO-2022-JP`; the charset carries over to the server's matching value and can be used to break the escaping itself.

## 5. Prefix Feasibility Table (deflate path)
Exploitability depends absurdly on the exact prefix bytes:
- **Worked in research**: `{"data":"`, `{"q":"?`, `["`, `callback({"q":"`, `Result:`.
- **Not exploitable**: `{\n` (pretty-printed — newline decodes as end-of-block and Chrome reads the checksum out of the server's own text); `{"data": "` (space after colon — prefix ends in a copy that always points too far back).

So: enumerate the exact prefix bytes first (reflect a unique marker, read the raw body), then check the first bytes decode as a viable final fixed-Huffman block before investing in the encoder search.

## 6. Verification Workflow
1. Force HTTP/1.1; confirm the escaped reflection byte-for-byte (`curl --http1.1 -i`, hex-dump the body region around your marker).
2. Confirm which escape function is in play: send `0x80–0xFF` bytes — if they come back as U+FFFD (`EF BF BD`), the escaper substitutes and Path A (brotli, high-byte-heavy) is dead; Path B still uses only `0x00–0x7F`.
3. Build the stream offline (Python `brotli`/`zlib` with raw wbits, plus the free-choice search); verify locally by decoding prefix+payload exactly as Chrome would, BEFORE sending.
4. Deliver: inject `Content-Encoding` header + payload; verify in the target browser that decoding fires the payload (and that trailing server data is ignored).
5. Capture raw request/response + browser console/screenshot as evidence.

## 7. Tools
PortSwigger ships a repo with the encoders/search used in the research and a lab PoC — prefer adapting those over reimplementing the bit-level search from scratch. Keep any local encoder scripts in the engagement workspace scratch dir, not in `skills/`.
