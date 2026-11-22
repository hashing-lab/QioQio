# Third-party notices

This MVP interoperates with and, in the feasibility analysis, reuses design
knowledge from the following MIT-licensed projects:

## mitmproxy

- https://github.com/mitmproxy/mitmproxy
- Copyright (c) 2013, Aldo Cortesi and contributors
- MIT License (see the upstream `LICENSE`)

## mitmproxy_rs / mitmproxy-macos

- https://github.com/mitmproxy/mitmproxy_rs
- Copyright (c) 2022, Fabio Valentini and Maximilian Hils
- MIT License (see the upstream `LICENSE`)

## Official prebuilt Redirector

The Homebrew Cask / upstream mitmproxy distribution contains
`Mitmproxy Redirector.app` and the
`org.mitmproxy.macos-redirector.network-extension` System Extension.  Those
binaries are signed and notarized by the mitmproxy project
(Team ID `S8XHQB96PW`).  This repository does not re-sign, modify, or claim
ownership of those binaries.  Redistribution of unmodified binaries must
preserve the upstream MIT notice and must not imply endorsement.

## OpenAI Codex (research reference only)

Codex source was inspected to understand the Responses API/SSE/WebSocket
protocol.  No Codex source is copied into this MVP.  See
https://github.com/openai/codex for its license.
