# Multi-stage minimal image for standalone zero-knowledge QioQio E2EE Relay (`qioqio-relay`)
# Serves both the static Mobile/Web Companion PWA shell (`GET /`) and `/relay/v2/<host_id>` WSS.
FROM rust:1.98-bookworm AS builder

WORKDIR /src
COPY . .

RUN cargo build --release --locked -p qioqio-cli --bin qioqio-harness

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -r -u 10001 -s /usr/sbin/nologin qioqio

COPY --from=builder /src/target/release/qioqio-harness /usr/local/bin/qioqio-harness

USER qioqio
EXPOSE 9443

ENTRYPOINT ["/usr/local/bin/qioqio-harness", "remote", "relay"]
CMD ["--bind", "0.0.0.0:9443"]
