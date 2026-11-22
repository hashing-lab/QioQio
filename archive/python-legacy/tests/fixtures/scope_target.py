"""Target process used by scripts/test_curl_local.sh.

Run as a normal process, then start local capture for its PID.  It performs:
  1. DNS resolution (must keep working)
  2. a non-LLM HTTPS request (must pass through untouched)
  3. an LLM HTTPS request (must be captured and replaced)

Usage: python3 scope_target.py <project-ca.pem> <go-file>
"""

import http.client
import json
import os
import socket
import ssl
import sys
import time

ca_path, go_path = sys.argv[1], sys.argv[2]
for _ in range(400):
    if os.path.exists(go_path):
        break
    time.sleep(0.25)
else:
    print("TIMEOUT waiting for go", flush=True)
    raise SystemExit(2)

print("DNS", socket.getaddrinfo("api.anthropic.com", 443)[0][4], flush=True)

ctx = ssl.create_default_context()
conn = http.client.HTTPSConnection("example.com", 443, context=ctx, timeout=20)
conn.request("GET", "/")
response = conn.getresponse()
print("EXAMPLE_STATUS", response.status, flush=True)
response.read(64)
conn.close()

ctx = ssl.create_default_context(cafile=ca_path)
conn = http.client.HTTPSConnection("api.anthropic.com", 443, context=ctx, timeout=20)
body = json.dumps(
    {
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 16,
        "stream": False,
        "messages": [{"role": "user", "content": "hello scope test"}],
    }
)
conn.request(
    "POST",
    "/v1/messages",
    body=body,
    headers={
        "content-type": "application/json",
        "x-api-key": "dummy",
        "anthropic-version": "2023-06-01",
    },
)
response = conn.getresponse()
print("ANTHROPIC_STATUS", response.status, flush=True)
print("ANTHROPIC_BODY", response.read().decode("utf-8", "replace"), flush=True)
conn.close()
