#!/usr/bin/env python3
"""Deterministic offline desktop-stdio peer. Record each frame before acknowledging."""
import json
from pathlib import Path
import sys

def emit(kind, **fields):
    print(json.dumps({"type": kind, **fields}), flush=True)

assert json.loads(input())["action"] == "turn"
children = {
    "index": ("docs-index-741", "整理入门指南的目录和阅读顺序"),
    "terms": ("docs-terms-862", "核对术语表里的中英文名称"),
}
for call, (session, task) in children.items():
    emit("tool_call", call_id=call, name="spawn_subagent", arguments={"task": task})
    emit("local_child", call_id=call, session_id=session, writable=True)
    emit("subagent_progress", call_id=call, step=1)
emit("tool_call", call_id="readonly", name="spawn_subagent", arguments={"task":"比对附录里的版本号"})
emit("local_child", call_id="readonly", session_id="docs-appendix-904", writable=False)
emit("tool_call", call_id="legacy", name="spawn_subagent", arguments={"task":"核对旧版说明"})
emit("subagent_settled", call_id="legacy", failed=False)
emit("tool_result", call_id="legacy", name="spawn_subagent", output=json.dumps({"summary":"已核对旧版说明。"}))
for line in sys.stdin:
    frame = json.loads(line)
    if frame["action"] == "cancel":
        break
    assert frame["action"] == "message_child"
    call = next(k for k, (sid, _) in children.items() if sid == frame["session_id"])
    with Path(__file__).with_name("received.jsonl").open("a", encoding="utf8") as out:
        out.write(line)
    for state in ("queued", "received"):
        emit("local_child_receipt", request_id=frame["request_id"], session_id=frame["session_id"], delivery=state)
    emit("local_child_activity", session_id=frame["session_id"], tool="read", failed=False)
    emit("subagent_progress", call_id=call, step=2)
    if call == "terms":
        break  # Simulate unexpected EOF without an orderly settlement.
