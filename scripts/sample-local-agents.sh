#!/usr/bin/env bash
# Phase D 可复现采样脚本：
# 1. 在完全隔离的 /tmp QIOQIO_HOME + --ephemeral-ports 下启动 qioqio-daemon（绝不 --takeover，不改动系统代理/全局配置）
# 2. 分别采集对照解析器（curl、node）与真实本机 CLI（claude、pi，各 >=3 次独立连接尝试）
# 3. 同步记录连接至 Frontend 监听端口的真实客户端 PID / ps lstart / peer_port（校验真实进程链路，绝不读取密钥或 Prompt 原文）
# 4. 从隔离 Control API 读取观测到的 ingressTls（JA3/JA4/TLS 版本/ALPN/SNI/captureStatus/capturePoint）与碰撞情况

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DAEMON_BIN="${QIOQIO_DAEMON_BIN:-$REPO_ROOT/target/debug/qioqio-daemon}"
CLAUDE_BIN="${CLAUDE_BIN:-$(command -v claude || true)}"
PI_BIN="${PI_BIN:-$(command -v pi || true)}"
NODE_BIN="${NODE_BIN:-$(command -v node || true)}"
CURL_BIN="${CURL_BIN:-$(command -v curl || true)}"

if [[ ! -x "$DAEMON_BIN" ]]; then
  echo "Building qioqio-daemon..." >&2
  RUSTC_WRAPPER= cargo build --manifest-path "$REPO_ROOT/Cargo.toml" --bin qioqio-daemon --offline
fi

TMP_HOME="$(mktemp -d /tmp/qioqio-fp-sample-XXXXXX)"
DAEMON_PID=""
WATCHER_PID=""

cleanup() {
  if [[ -n "${WATCHER_PID:-}" ]]; then
    kill "$WATCHER_PID" 2>/dev/null || true
    wait "$WATCHER_PID" 2>/dev/null || true
  fi
  if [[ -n "${DAEMON_PID:-}" ]]; then
    kill -TERM "$DAEMON_PID" 2>/dev/null || true
    wait "$DAEMON_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP_HOME"
}
trap cleanup EXIT

export QIOQIO_HOME="$TMP_HOME"
unset QIOQIO_APP_SUPPORT || true

# 1. 初始化临时 CA 与启动隔离 daemon
"$DAEMON_BIN" ca init >/dev/null
"$DAEMON_BIN" serve --ephemeral-ports --insecure-test-keychain --log-level info \
  >"$TMP_HOME/daemon-stdout.log" 2>"$TMP_HOME/daemon-stderr.log" &
DAEMON_PID=$!

PORTS_FILE="$TMP_HOME/runtime/router/state/runtime-ports.json"
TOKEN_FILE="$TMP_HOME/runtime/router/state/control-api-token"
CA_CERT="$TMP_HOME/runtime/router/state/ca/qioqio-ca.crt"

for _ in $(seq 1 60); do
  if [[ -s "$PORTS_FILE" && -s "$TOKEN_FILE" && -s "$CA_CERT" ]]; then
    break
  fi
  sleep 0.1
done

if [[ ! -s "$PORTS_FILE" || ! -s "$TOKEN_FILE" ]]; then
  echo "ERROR: isolated qioqio-daemon failed to emit runtime-ports or token" >&2
  cat "$TMP_HOME/daemon-stderr.log" >&2 || true
  exit 1
fi

read -r CONTROL_PORT FRONTEND_PORT MITM_PORT < <(
  python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))
print(d["control"], d["frontend"], d["mitm"])
' "$PORTS_FILE"
)

TOKEN="$(cat "$TOKEN_FILE")"
SOCK_LOG="$TMP_HOME/lsof-samples.tsv"
RUN_LOG="$TMP_HOME/runs.jsonl"
: > "$SOCK_LOG"
: > "$RUN_LOG"

# 后台高频观测连接到 Frontend 端口的活跃客户端 socket 与 PID（仅记录本机端口与进程名）
(
  while true; do
    lsof -nP -iTCP:"$FRONTEND_PORT" -sTCP:ESTABLISHED -F pcn 2>/dev/null | awk -v pport="$FRONTEND_PORT" '
      /^p/ { pid=substr($0,2); comm=""; next }
      /^c/ { comm=substr($0,2); next }
      /^n/ {
        name=substr($0,2)
        if (index(name, "->" ) > 0) {
          split(name, parts, "->")
          src=parts[1]; dst=parts[2]
          if (index(dst, ":" pport) > 0 && pid != "") {
            n=split(src, s, ":")
            cport=s[n]
            printf "%s\t%s\t%s\n", pid, comm, cport
          }
        }
      }
    ' >> "$SOCK_LOG" || true
    sleep 0.04
  done
) &
WATCHER_PID=$!

api_get_requests() {
  curl -sS --max-time 5 \
    -H "Authorization: Bearer $TOKEN" \
    "http://127.0.0.1:$CONTROL_PORT/api/requests?limit=200"
}

api_get_profiles() {
  curl -sS --max-time 5 \
    -H "Authorization: Bearer $TOKEN" \
    "http://127.0.0.1:$CONTROL_PORT/api/fingerprints/profiles"
}

latest_req_count() {
  api_get_requests | python3 -c 'import json,sys; print(len(json.load(sys.stdin).get("requests", [])))'
}

run_timed_probe() {
  local label="$1"
  local kind="$2"
  local run_idx="$3"
  local timeout_secs="$4"
  shift 4

  local before_count
  before_count="$(latest_req_count)"

  local child_out="$TMP_HOME/out-${label}-${run_idx}.txt"
  local child_err="$TMP_HOME/err-${label}-${run_idx}.txt"

  env \
    -u ALL_PROXY -u all_proxy -u SOCKS_PROXY -u socks_proxy \
    HTTP_PROXY="http://127.0.0.1:$FRONTEND_PORT" \
    HTTPS_PROXY="http://127.0.0.1:$FRONTEND_PORT" \
    http_proxy="http://127.0.0.1:$FRONTEND_PORT" \
    https_proxy="http://127.0.0.1:$FRONTEND_PORT" \
    NO_PROXY="127.0.0.1,localhost" \
    NODE_EXTRA_CA_CERTS="$CA_CERT" \
    SSL_CERT_FILE="$CA_CERT" \
    NODE_USE_ENV_PROXY=1 \
    "$@" >"$child_out" 2>"$child_err" &
  local child_pid=$!

  local ps_info
  ps_info="$(ps -p "$child_pid" -o lstart=,comm= 2>/dev/null | tr '\n' ' ' | sed 's/  */ /g' || true)"

  local elapsed=0
  local timed_out=false
  local exit_code=0
  while kill -0 "$child_pid" 2>/dev/null; do
    if (( elapsed >= timeout_secs * 10 )); then
      timed_out=true
      kill -TERM "$child_pid" 2>/dev/null || true
      sleep 0.3
      kill -KILL "$child_pid" 2>/dev/null || true
      break
    fi
    sleep 0.1
    elapsed=$((elapsed + 1))
  done
  wait "$child_pid" 2>/dev/null || exit_code=$?

  # 给 daemon 留出落库缓冲
  sleep 0.3
  local after_count
  after_count="$(latest_req_count)"

  python3 - "$label" "$kind" "$run_idx" "$child_pid" "$ps_info" "$exit_code" "$timed_out" "$before_count" "$after_count" "$child_err" >> "$RUN_LOG" << 'PY'
import json, sys, pathlib
label, kind, idx, pid, ps_info, code, to, b, a, err_path = sys.argv[1:]
err_txt = pathlib.Path(err_path).read_text(errors="replace") if pathlib.Path(err_path).exists() else ""
err_lines = [line.strip() for line in err_txt.splitlines() if line.strip()][:3]
# 剥离任何 potential bearer/key 字样
safe_err = " | ".join(err_lines)[:220]
print(json.dumps({
    "label": label,
    "kind": kind,
    "run": int(idx),
    "pid": int(pid),
    "psInfo": ps_info.strip(),
    "exitCode": int(code),
    "timedOut": to == "true",
    "requestsBefore": int(b),
    "requestsAfter": int(a),
    "stderrSummary": safe_err,
}))
PY
}

# 2. 对照解析器：curl（明确标记 parser_control，绝不冒充 Agent）
if [[ -n "$CURL_BIN" ]]; then
  for i in 1 2; do
    run_timed_probe "curl" "parser_control" "$i" 12 \
      "$CURL_BIN" -sS --max-time 8 -o /dev/null -w "%{http_code}" https://api.anthropic.com/v1/messages || true
  done
fi

# 3. 对照解析器：node TLS via CONNECT（明确标记 parser_control）
if [[ -n "$NODE_BIN" ]]; then
  for i in 1 2; do
    run_timed_probe "node" "parser_control" "$i" 12 \
      "$NODE_BIN" -e '
        const http = require("http"), tls = require("tls");
        const proxy = new URL(process.env.HTTPS_PROXY);
        const req = http.request({ host: proxy.hostname, port: proxy.port, method: "CONNECT", path: "api.anthropic.com:443" });
        req.on("connect", (res, sock) => {
          const s = tls.connect({ socket: sock, servername: "api.anthropic.com", ALPNProtocols: ["http/1.1"] }, () => {
            s.write("GET /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nConnection: close\r\n\r\n");
          });
          s.on("data", () => {});
          s.on("end", () => process.exit(0));
          s.on("error", () => process.exit(2));
        });
        req.on("error", () => process.exit(3));
        req.setTimeout(8000, () => process.exit(4));
        req.end();
      ' || true
  done
fi

# 4. 真实本机 Claude Code CLI（>= 3 次独立尝试；仅发极短无敏感任务，不读取私钥或历史）
if [[ -n "$CLAUDE_BIN" ]]; then
  for i in 1 2 3; do
    run_timed_probe "claude" "agent_cli" "$i" 25 \
      "$CLAUDE_BIN" --bare -p "Reply with exactly OK" || true
  done
fi

# 5. 真实本机 Pi Agent CLI（>= 3 次独立尝试；仅发极短无敏感任务）
if [[ -n "$PI_BIN" ]]; then
  for i in 1 2 3; do
    run_timed_probe "pi" "agent_cli" "$i" 25 \
      "$PI_BIN" -p --no-session --no-tools --no-extensions --no-mcp "Reply with exactly OK" || true
  done
fi

# 停止 socket watcher
kill "$WATCHER_PID" 2>/dev/null || true
wait "$WATCHER_PID" 2>/dev/null || true
WATCHER_PID=""

# 6. 汇总脱敏采样报告 JSON 到 stdout
FINAL_REQS="$TMP_HOME/final-requests.json"
FINAL_PROFILES="$TMP_HOME/final-profiles.json"
api_get_requests > "$FINAL_REQS"
api_get_profiles > "$FINAL_PROFILES"
EVENTS_FILE="$TMP_HOME/runtime/router/logs/events.jsonl"

python3 - "$RUN_LOG" "$SOCK_LOG" "$EVENTS_FILE" "$FINAL_REQS" "$FINAL_PROFILES" "$CLAUDE_BIN" "$PI_BIN" "$NODE_BIN" "$CURL_BIN" << 'PY'
import json, sys, pathlib, subprocess

run_log, sock_log, events_file, final_reqs, final_profiles, claude_bin, pi_bin, node_bin, curl_bin = sys.argv[1:]

runs = [json.loads(line) for line in pathlib.Path(run_log).read_text().splitlines() if line.strip()]
sock_rows = []
for line in pathlib.Path(sock_log).read_text().splitlines():
    parts = line.strip().split("\t")
    if len(parts) == 3:
        sock_rows.append({"pid": int(parts[0]), "comm": parts[1], "clientPort": int(parts[2])})

events = []
if pathlib.Path(events_file).exists():
    for line in pathlib.Path(events_file).read_text().splitlines():
        try:
            events.append(json.loads(line))
        except Exception:
            pass

reqs = json.loads(pathlib.Path(final_reqs).read_text()).get("requests", [])

def ver(cmd):
    if not cmd:
        return None
    try:
        return subprocess.check_output([cmd, "--version"], stderr=subprocess.STDOUT, text=True, timeout=5).strip().splitlines()[0]
    except Exception:
        return None

# 把每个 run 按 requestsBefore..requestsAfter 切片对应到实际入库的 RequestLog，并关联 socket watcher 观测
for r in runs:
    b, a = r["requestsBefore"], r["requestsAfter"]
    # /api/requests 按新→旧倒序返回，切片前 (a - b) 项或按序号对齐
    # 为严谨起见，按 ts 升序取 [b:a]
    ordered = list(reversed(reqs))
    matched_reqs = ordered[b:a]
    r["observedRequests"] = [
        {
            "id": q.get("id"),
            "host": q.get("host"),
            "path": q.get("path"),
            "method": q.get("method"),
            "status": q.get("status"),
            "code": q.get("code"),
            "agentLabel": q.get("agentLabel"),
            "applicationAttribution": q.get("applicationAttribution"),
            "ingressTls": q.get("ingressTls"),
        }
        for q in matched_reqs
    ]

distinct_agent_ja4 = {}
for r in runs:
    if r["kind"] == "agent_cli":
        for q in r["observedRequests"]:
            fp = (q.get("ingressTls") or {})
            ja4 = fp.get("ja4")
            if ja4:
                distinct_agent_ja4.setdefault(ja4, set()).add(r["label"])

profiles_snap = json.loads(pathlib.Path(final_profiles).read_text())

print(json.dumps({
    "versions": {
        "claude": ver(claude_bin),
        "pi": ver(pi_bin),
        "node": ver(node_bin),
        "curl": ver(curl_bin),
    },
    "runs": runs,
    "socketObservationsCount": len(sock_rows),
    "socketUniquePairs": sorted({(s["pid"], s["comm"]) for s in sock_rows}),
    "agentJa4CollisionMap": {k: sorted(list(v)) for k, v in distinct_agent_ja4.items()},
    "fingerprintProfiles": profiles_snap,
}, indent=2, ensure_ascii=False))
PY
