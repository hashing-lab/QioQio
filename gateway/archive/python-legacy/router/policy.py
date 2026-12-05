"""Bypass and routing policy with explicit precedence.

Precedence (highest first), evaluated by the single canonical
:class:`PolicyEvaluator` for both the pre-TLS (CONNECT) and the post-TLS
(request) phase:

  1. global bypass host                     -> bypass   (pre-TLS hard gate)
  2. application bypass (bypass_all)        -> bypass
  3. endpoint bypass (host [+ path])        -> bypass
  4. unknown endpoint                       -> passthrough
  5. application bypass_llm (known only)    -> bypass
  6. unsupported adapter / subprotocol/body -> passthrough (request phase)
  7. ordered rules (custom by order, agent, default last)
  8. default rule                           -> keep (first contact default)

Application identity is advisory: an unknown application still reaches the
gateway for a known endpoint.  Only a positively identified application with a
bypass policy can bypass.

Canonical vocabulary (docs/implementation/00-api-contract.md §1.5/§2):

* ``route``       enter gateway, rewrite model/provider per rule (opt-in only)
* ``keep``        enter gateway, parse + record model/usage, never rewrite
* ``passthrough`` stays on the QioQio control chain, connection metadata only,
                  no TLS termination / parsing / rewriting
* ``bypass``      entry-layer bypass (raw tunnel); never appears in ordinary
                  request logs
* ``inherit``     UI selection state only; resolves to the default rule

``BypassPolicy.pre_tls`` / ``BypassPolicy.request`` keep their legacy
``Decision`` API (frontend.py is unchanged) but are now thin legacy views over
the canonical evaluator, so there is exactly one decision implementation.
The legacy words ``bypass_llm`` / ``bypass_all`` stay readable for migration
but new writes use the canonical vocabulary.
"""

from __future__ import annotations

import fnmatch
import hashlib
import json
import os
import re
import threading
import time
from dataclasses import dataclass, field, replace
from pathlib import Path
from typing import Any, Iterable

from router.config import (
    atomic_write_json,
    policy_file,
    policy_overrides_file,
    read_json,
    state_path,
)
from router.endpoints import EndpointMatch

POLICIES = ("inherit", "bypass_llm", "bypass_all")

# Identity sources that prove the traffic arrived through an env-controlled
# launch session (console launch / CLI wrapper).  Only these can realize an
# application-level bypass: QioQio decides whether to inject proxy variables
# at all (ARCH §5; stage-6 task D).
LAUNCH_SOURCES = ("console_launch", "cli_wrapper")

# Canonical five-strategy vocabulary (contract §1.5).  ``inherit`` is a UI
# selection state and never a stored data-plane decision.
CANONICAL_KINDS = ("inherit", "route", "keep", "passthrough", "bypass")
CANONICAL_DECISIONS = ("route", "keep", "passthrough", "bypass")

BYPASS_UNAVAILABLE_REASON = "application_bypass_unavailable_on_ingress"
BYPASS_UNAVAILABLE_NOTE = (
    "application-level bypass is only realizable through an env-controlled "
    "ingress (console launch / CLI wrapper session); a system-proxy or "
    "network-extension ingress cannot exempt a single process - use "
    "passthrough or an endpoint/host bypass instead"
)


def application_bypass_available(app: "AppIdentity | None") -> bool:
    """True when an application-level ``bypass`` can actually leave QioQio.

    A system proxy or network extension captures the connection before any
    per-process exemption could apply, so the honest outcome is ``passthrough``
    (connection metadata, raw tunnel) instead of a claimed bypass (ARCH §5;
    stage-6 task D).  A launch-session identity proves QioQio controls the
    child environment, so not injecting proxy variables realizes the bypass.
    """
    return bool(
        app is not None and app.source in LAUNCH_SOURCES and app.launch_session_id
    )

# Legacy -> canonical mapping (contract §1.5 migration table).
LEGACY_TO_CANONICAL = {
    "inherit": "inherit",
    "bypass_llm": "bypass",
    "bypass_all": "bypass",
}
# canonical -> legacy view (kept for legacy Decision consumers / overrides).
CANONICAL_TO_LEGACY = {
    "inherit": "inherit",
    "route": "inherit",
    "keep": "inherit",
    "passthrough": "inherit",
    "bypass": "bypass_all",
}


def rules_file() -> Path:
    """Ordered routing rules (single source shared by UI and data plane)."""
    return Path(os.environ.get("AGENT_ROUTER_RULES", state_path("rules.json")))


@dataclass(frozen=True)
class AppIdentity:
    name: str = "unknown"
    executable: str = ""
    bundle_id: str = ""
    signing_identifier: str = ""
    pid: int | None = None
    process_start_time: float | None = None
    launch_session_id: str = ""
    source: str = "unknown"  # console_launch | cli_wrapper | network_extension | socket_attribution | manual | unknown
    confidence: str = "unknown"  # authoritative | best_effort | unknown
    # Interpreter-run script (python3 agent.py / node server.js): the script
    # path, not the interpreter binary, is the stable agent identity
    # (stage-6 task B: multi-script interpreters must not merge).
    script_path: str = ""

    @property
    def stable_key(self) -> str:
        # A launch-session agent (console launch or CLI wrapper) is identified
        # by its launch declaration even when the executable is a generic
        # interpreter (python3, node).
        if self.source in LAUNCH_SOURCES and self.launch_session_id:
            return f"launch:{self.executable}:{self.name}"
        if self.script_path:
            # The script is the agent; the interpreter's signing/bundle
            # identifiers belong to the interpreter and would merge unrelated
            # scripts (python3 a.py vs python3 b.py) into one agent.
            return "exec:" + self.script_path
        if self.signing_identifier:
            return "signing:" + self.signing_identifier
        if self.bundle_id:
            return "bundle:" + self.bundle_id
        if self.executable:
            return "exec:" + self.executable
        if self.launch_session_id:
            return "launch:" + self.launch_session_id
        if self.pid is not None:
            return f"pid:{self.pid}:{self.process_start_time or 0}"
        return "unknown"

    def to_dict(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "executablePath": self.executable,
            "bundleId": self.bundle_id or None,
            "signingIdentifier": self.signing_identifier or None,
            "pid": self.pid,
            "processStartTime": self.process_start_time,
            "launchSessionId": self.launch_session_id or None,
            "source": self.source,
            "confidence": self.confidence,
            "scriptPath": self.script_path or None,
        }


@dataclass(frozen=True)
class ApplicationRule:
    policy: str
    signing_identifier: str = ""
    bundle_id: str = ""
    executable: str = ""

    def matches(self, app: AppIdentity) -> bool:
        if self.signing_identifier:
            return bool(app.signing_identifier) and app.signing_identifier == self.signing_identifier
        if self.bundle_id:
            return bool(app.bundle_id) and app.bundle_id == self.bundle_id
        if self.executable:
            if not app.executable:
                return False
            if any(ch in self.executable for ch in "*?["):
                return fnmatch.fnmatchcase(app.executable, self.executable)
            return app.executable == self.executable
        return False


@dataclass(frozen=True)
class EndpointBypass:
    host: str
    paths: tuple[str, ...] = ()

    def host_matches(self, host: str) -> bool:
        return fnmatch.fnmatchcase(host.lower().rstrip("."), self.host.lower())

    def path_matches(self, path: str) -> bool:
        if not self.paths:
            return True
        clean = path.split("?", 1)[0] or "/"
        return any(fnmatch.fnmatchcase(clean, pattern) for pattern in self.paths)


@dataclass(frozen=True)
class Decision:
    action: str  # gateway | passthrough
    reason: str
    phase: str  # pre_tls | request
    endpoint_id: str = ""
    app_policy: str = "inherit"
    request_modified: bool = False
    detail: str = ""

    @property
    def to_gateway(self) -> bool:
        return self.action == "gateway"

    def to_dict(self) -> dict[str, Any]:
        return {
            "decision": self.action,
            "reason": self.reason,
            "phase": self.phase,
            "endpoint_id": self.endpoint_id,
            "application_policy": self.app_policy,
            "request_modified": self.request_modified,
            "detail": self.detail,
        }


# -- canonical rule model (contract §1.6) ------------------------------------


@dataclass(frozen=True)
class RuleAction:
    """Data-plane action of a rule; ``inherit`` never stored here."""

    kind: str  # route | keep | passthrough | bypass
    model: str = ""
    provider: str = ""
    fallback_provider: str = ""

    def __post_init__(self) -> None:
        if self.kind not in CANONICAL_DECISIONS:
            raise ValueError(f"rule action kind must be one of {CANONICAL_DECISIONS}")
        if self.kind == "route" and not self.model:
            raise ValueError("route action needs a target model")

    def to_dict(self) -> dict[str, Any]:
        data: dict[str, Any] = {"kind": self.kind}
        if self.model:
            data["model"] = self.model
        if self.provider:
            data["provider"] = self.provider
        if self.fallback_provider:
            data["fallbackProvider"] = self.fallback_provider
        return data

    @classmethod
    def from_dict(cls, raw: Any) -> "RuleAction":
        if isinstance(raw, str):
            raw = {"kind": raw}
        if not isinstance(raw, dict):
            raise ValueError("rule action must be an object")
        return cls(
            kind=str(raw.get("kind") or ""),
            model=str(raw.get("model") or ""),
            provider=str(raw.get("provider") or ""),
            fallback_provider=str(raw.get("fallbackProvider") or ""),
        )


@dataclass(frozen=True)
class RuleMatch:
    """All non-empty fields must match (fnmatch globs, case-insensitive)."""

    app: str = ""  # stableKey glob
    endpoint: str = ""  # endpoint id glob
    model: str = ""  # original model glob (request phase only)
    process: str = ""  # executable basename / app name glob

    @property
    def is_empty(self) -> bool:
        return not (self.app or self.endpoint or self.model or self.process)

    def to_dict(self) -> dict[str, Any]:
        return {
            "app": self.app,
            "endpoint": self.endpoint,
            "model": self.model,
            "process": self.process,
        }

    @classmethod
    def from_dict(cls, raw: Any) -> "RuleMatch":
        if not isinstance(raw, dict):
            return cls()
        return cls(
            app=str(raw.get("app") or ""),
            endpoint=str(raw.get("endpoint") or ""),
            model=str(raw.get("model") or ""),
            process=str(raw.get("process") or ""),
        )


@dataclass(frozen=True)
class RoutingRule:
    id: str
    name: str
    origin: str  # agent | custom | default
    match: RuleMatch
    action: RuleAction
    enabled: bool = True
    order: int = 0  # explicit order; 0 = append when added via the store
    updated_at: float | None = None

    def __post_init__(self) -> None:
        if self.origin not in ("agent", "custom", "default"):
            raise ValueError("rule origin must be agent|custom|default")

    def matches(
        self,
        app: AppIdentity,
        endpoint_id: str,
        original_model: str,
        phase: str,
    ) -> tuple[bool, str]:
        m = self.match
        if m.app and not _glob_matches(m.app, app.stable_key) and not _glob_matches(m.app, app.name):
            return False, f"app {app.stable_key!r} !~ {m.app!r}"
        if m.endpoint and not (endpoint_id and _glob_matches(m.endpoint, endpoint_id)):
            return False, f"endpoint {endpoint_id!r} !~ {m.endpoint!r}"
        if m.model:
            if phase != "request":
                return False, "model matchers decide after TLS only"
            if not (original_model and _glob_matches(m.model, original_model)):
                return False, f"model {original_model!r} !~ {m.model!r}"
        if m.process:
            base = os.path.basename(app.executable or "")
            if not (
                (base and _glob_matches(m.process, base))
                or (app.name and _glob_matches(m.process, app.name))
            ):
                return False, f"process {base or app.name!r} !~ {m.process!r}"
        return True, "all matchers matched"

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "name": self.name,
            "enabled": self.enabled,
            "origin": self.origin,
            "order": self.order,
            "match": self.match.to_dict(),
            "action": self.action.to_dict(),
            # Contract §1.6 carries the field; this MVP has no hit counter, so
            # it reports the honest zero rather than being absent.
            "hits24h": 0,
            "updatedAt": self.updated_at,
        }

    @classmethod
    def from_dict(cls, raw: Any) -> "RoutingRule":
        if not isinstance(raw, dict):
            raise ValueError("rule must be an object")
        rule_id = str(raw.get("id") or "").strip()
        if not rule_id or not re.fullmatch(r"[A-Za-z0-9._:-]{1,120}", rule_id):
            raise ValueError("rule id must match [A-Za-z0-9._:-]{1,120}")
        origin = str(raw.get("origin") or "custom")
        return cls(
            id=rule_id,
            name=str(raw.get("name") or rule_id)[:120],
            origin=origin,
            match=RuleMatch.from_dict(raw.get("match")),
            action=RuleAction.from_dict(raw.get("action")),
            enabled=bool(raw.get("enabled", True)),
            order=int(raw.get("order") or 0),
            updated_at=float(raw["updatedAt"]) if raw.get("updatedAt") is not None else None,
        )


@dataclass(frozen=True)
class PolicyTraceEntry:
    rule_id: str
    name: str
    matched: bool
    note: str

    def to_dict(self) -> dict[str, Any]:
        return {"ruleId": self.rule_id, "name": self.name, "matched": self.matched, "note": self.note}


@dataclass(frozen=True)
class PolicyDecision:
    """Canonical, single-source evaluator output (contract §2).

    ``decision`` is what the data plane does; ``strategy`` records what the
    user asked for (a ``bypass`` strategy may only be realizable as a raw
    tunnel on some ingresses — the trace explains the gap).
    """

    decision: str  # route | keep | passthrough | bypass
    strategy: str  # route | keep | passthrough | bypass | inherit
    reason: str
    phase: str  # pre_tls | request
    selected_rule_id: str = ""
    rule_name: str = ""
    endpoint_id: str = ""
    adapter: str = ""
    original_model: str = ""
    actual_model: str = ""
    provider: str = ""
    fallback_provider: str = ""
    fallback: dict[str, str] | None = None
    request_modified: bool = False
    app_policy_legacy: str = "inherit"
    detail: str = ""

    trace: tuple[PolicyTraceEntry, ...] = ()

    @property
    def to_gateway(self) -> bool:
        return self.decision in ("route", "keep")

    def legacy_view(self) -> "Decision":
        """Map to the legacy ``Decision`` shape without changing behaviour.

        route/keep both enter the gateway (legacy action ``gateway``);
        passthrough/bypass both raw-tunnel (legacy action ``passthrough``).
        Legacy reason strings are preserved for the pre-existing behaviours so
        older consumers (frontend logs, tests) stay byte-compatible.
        """
        reason = self.reason
        if self.to_gateway and self.selected_rule_id in ("", "default"):
            reason = "known_endpoint"
        return Decision(
            action="gateway" if self.to_gateway else "passthrough",
            reason=reason,
            phase=self.phase,
            endpoint_id=self.endpoint_id,
            app_policy=self.app_policy_legacy,
            request_modified=self.request_modified,
            detail=self.detail,
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "decision": self.decision,
            "strategy": {"kind": self.strategy},
            "reason": self.reason,
            "phase": self.phase,
            "endpointId": self.endpoint_id or None,
            "adapter": self.adapter or None,
            "selectedRuleId": self.selected_rule_id or None,
            "ruleName": self.rule_name or None,
            "originalModel": self.original_model or None,
            "actualModel": self.actual_model or None,
            "provider": self.provider or None,
            "fallbackProvider": self.fallback_provider or None,
            "fallback": self.fallback,
            "requestModified": self.request_modified,
            "appPolicyLegacy": self.app_policy_legacy,
            "detail": self.detail,
            "trace": [entry.to_dict() for entry in self.trace],
        }


@dataclass(frozen=True)
class FrozenPolicy:
    """Rule snapshot frozen at request start; later edits never apply to it."""

    rules: tuple[RoutingRule, ...]  # ordered, default rule last
    default_action: RuleAction
    frozen_at: float

    def to_dict(self) -> dict[str, Any]:
        return {
            "frozenAt": self.frozen_at,
            "defaultAction": self.default_action.to_dict(),
            "rules": [rule.to_dict() for rule in self.rules],
        }


def _glob_matches(pattern: str, value: str) -> bool:
    """fnmatch glob with literal fallback; empty value never matches."""
    if not pattern:
        return False
    if not value:
        return False
    if any(ch in pattern for ch in "*?["):
        return fnmatch.fnmatchcase(value.lower(), pattern.lower())
    return value.lower() == pattern.lower()


class OrderedRuleStore:
    """Persistent, ordered rule set (``rules.json``), hot-reloadable.

    The store holds ``custom`` and ``agent`` rules with explicit ``order``
    values.  The default rule (origin ``default``) is not stored in the list;
    it is synthesized last from ``defaultAction`` so it is always evaluated
    finally (ARCH §6).  Requests freeze a snapshot (:meth:`freeze`) at start;
    later edits only affect new requests.
    """

    VERSION = 1

    def __init__(self, path: str | Path | None = None, data: dict[str, Any] | None = None):
        self.path = Path(path) if path else rules_file()
        self._lock = threading.RLock()
        self._mtime_ns: int | None = None
        self._rules: list[RoutingRule] = []
        self._default_action = RuleAction(kind="keep")
        self._static = data is not None
        if data is not None:
            self._apply(data)
        else:
            self.reload(force=True)

    # -- persistence ------------------------------------------------------

    def _apply(self, data: dict[str, Any]) -> None:
        if not isinstance(data, dict):
            data = {}
        rules: list[RoutingRule] = []
        seen: set[str] = set()
        for item in data.get("rules") or []:
            if not isinstance(item, dict):
                continue
            rule = RoutingRule.from_dict(item)
            if rule.origin == "default":
                continue  # default is synthesized, never stored
            if rule.id in seen:
                raise ValueError(f"duplicate rule id: {rule.id}")
            seen.add(rule.id)
            rules.append(rule)
        rules.sort(key=lambda rule: (rule.order, rule.id))
        try:
            default_action = RuleAction.from_dict(data.get("defaultAction"))
        except ValueError:
            default_action = RuleAction(kind="keep")
        with self._lock:
            self._rules = rules
            self._default_action = default_action

    def reload(self, force: bool = False) -> bool:
        try:
            mtime = self.path.stat().st_mtime_ns
        except OSError:
            if force:
                with self._lock:
                    self._rules = []
                    self._default_action = RuleAction(kind="keep")
                self._mtime_ns = None
            return False
        if not force and self._mtime_ns == mtime:
            return False
        data = read_json(self.path, {}) or {}
        self._apply(data)
        self._mtime_ns = mtime
        return True

    def reload_if_changed(self) -> None:
        if not self._static:
            self.reload()

    def _document(self) -> dict[str, Any]:
        with self._lock:
            return {
                "version": self.VERSION,
                "defaultAction": self._default_action.to_dict(),
                "rules": [rule.to_dict() for rule in self._rules],
            }

    def save(self) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        atomic_write_json(self.path, self._document())
        self._mtime_ns = self.path.stat().st_mtime_ns

    # -- queries ----------------------------------------------------------

    def ordered_rules(self) -> tuple[RoutingRule, ...]:
        """Custom/agent rules sorted by order (default rule not included)."""
        self.reload_if_changed()
        with self._lock:
            return tuple(self._rules)

    def default_action(self) -> RuleAction:
        self.reload_if_changed()
        with self._lock:
            return self._default_action

    def rule(self, rule_id: str) -> RoutingRule | None:
        for rule in self.ordered_rules():
            if rule.id == rule_id:
                return rule
        return None

    def agent_rule(self, stable_key: str) -> RoutingRule | None:
        return self.rule(self.agent_rule_id(stable_key))

    @staticmethod
    def agent_rule_id(stable_key: str) -> str:
        digest = hashlib.sha1(stable_key.encode("utf-8")).hexdigest()[:12]
        return f"agent:{digest}"

    # -- mutations (each persists atomically) ------------------------------

    def add_rule(self, rule: RoutingRule) -> RoutingRule:
        with self._lock:
            self.reload_if_changed()
            if any(item.id == rule.id for item in self._rules):
                raise ValueError(f"rule id already exists: {rule.id}")
            next_order = max((item.order for item in self._rules), default=0) + 10
            rule = RoutingRule(
                id=rule.id,
                name=rule.name,
                origin=rule.origin,
                match=rule.match,
                action=rule.action,
                enabled=rule.enabled,
                order=rule.order if rule.order > 0 else next_order,
                updated_at=time.time(),
            )
            self._rules.append(rule)
            self._rules.sort(key=lambda item: (item.order, item.id))
            if not self._static:
                self.save()
            return rule

    def update_rule(self, rule_id: str, patch: dict[str, Any]) -> RoutingRule | None:
        """Patch name/match/action/enabled. ``inherit`` on an agent rule deletes it."""
        with self._lock:
            self.reload_if_changed()
            index = next((i for i, item in enumerate(self._rules) if item.id == rule_id), None)
            if index is None:
                return None
            existing = self._rules[index]
            action_patch = patch.get("action")
            if isinstance(action_patch, dict) and str(action_patch.get("kind")) == "inherit":
                if existing.origin == "agent":
                    return self.delete_rule(rule_id)
                raise ValueError("inherit is a UI state; delete the rule instead")
            new_action = RuleAction.from_dict(action_patch) if action_patch else existing.action
            new_match = RuleMatch.from_dict(patch["match"]) if "match" in patch else existing.match
            enabled = bool(patch["enabled"]) if "enabled" in patch else existing.enabled
            name = str(patch.get("name") or existing.name)[:120]
            updated = RoutingRule(
                id=existing.id,
                name=name,
                origin=existing.origin,
                match=new_match,
                action=new_action,
                enabled=enabled,
                order=existing.order,
                updated_at=time.time(),
            )
            self._rules[index] = updated
            if not self._static:
                self.save()
            return updated

    def delete_rule(self, rule_id: str) -> RoutingRule | None:
        with self._lock:
            self.reload_if_changed()
            remaining = [item for item in self._rules if item.id != rule_id]
            removed = next((item for item in self._rules if item.id == rule_id), None)
            if removed is not None:
                self._rules = remaining
                if not self._static:
                    self.save()
            return removed

    def reorder(self, ids: list[str]) -> tuple[RoutingRule, ...]:
        with self._lock:
            self.reload_if_changed()
            known = {item.id: item for item in self._rules}
            unknown = [rid for rid in ids if rid not in known]
            if unknown:
                raise ValueError(f"unknown rule ids: {unknown}")
            missing = [item.id for item in self._rules if item.id not in set(ids)]
            full_order = list(ids) + missing
            by_id = dict(known)
            reordered: list[RoutingRule] = []
            for position, rid in enumerate(full_order):
                item = by_id[rid]
                reordered.append(
                    RoutingRule(
                        id=item.id,
                        name=item.name,
                        origin=item.origin,
                        match=item.match,
                        action=item.action,
                        enabled=item.enabled,
                        order=(position + 1) * 10,
                        updated_at=item.updated_at,
                    )
                )
            self._rules = reordered
            if not self._static:
                self.save()
            return tuple(reordered)

    def set_default_action(self, action: RuleAction) -> None:
        with self._lock:
            self._default_action = action
            if not self._static:
                self.save()

    def upsert_agent_rule(self, stable_key: str, action: RuleAction) -> RoutingRule:
        """Homepage quick strategy: one ``origin=agent`` rule per application."""
        rule_id = self.agent_rule_id(stable_key)
        with self._lock:
            self.reload_if_changed()
            self._rules = [item for item in self._rules if item.id != rule_id]
            rule = RoutingRule(
                id=rule_id,
                name=f"agent:{stable_key}"[:120],
                origin="agent",
                match=RuleMatch(app=stable_key),
                action=action,
                enabled=True,
                order=10,
                updated_at=time.time(),
            )
            self._rules.append(rule)
            self._rules.sort(key=lambda item: (item.order, item.id))
            if not self._static:
                self.save()
            return rule

    def delete_agent_rule(self, stable_key: str) -> RoutingRule | None:
        return self.delete_rule(self.agent_rule_id(stable_key))

    # -- snapshot / freeze -------------------------------------------------

    def snapshot_rules(self) -> tuple[dict[str, Any], ...]:
        return tuple(rule.to_dict() for rule in self.ordered_rules())

    def freeze(self) -> FrozenPolicy:
        """Frozen rule snapshot for one request (contract §1.6; ARCH §6)."""
        self.reload_if_changed()
        with self._lock:
            rules = tuple(self._rules)
            default = self._default_action
        synth = RoutingRule(
            id="default",
            name="Default (keep unless configured)",
            origin="default",
            match=RuleMatch(),
            action=default,
            enabled=True,
            order=10**9,
        )
        return FrozenPolicy(rules=rules + (synth,), default_action=default, frozen_at=time.time())


def _validate_rule_primary_key(stable_key: str) -> None:
    """Reject diagnostic fallback keys as persistent rule keys (stage-6 task B).

    ``pid:<pid>:<start>`` changes on PID reuse and ``unknown`` groups every
    unidentified source; policies must key on launch/signing/bundle/exec
    identities.  Unknown sources stay Unknown until the user converts them
    into a real agent (contract §3.3).
    """
    key = str(stable_key or "")
    if not key or key == "unknown" or key.startswith("pid:"):
        raise ValueError(
            "pid:/unknown stable keys are diagnostic fallbacks, not persistent "
            "rule keys; convert the unknown source into an agent first"
        )


def _parse_app_rule(raw: dict[str, Any]) -> ApplicationRule:
    policy = str(raw.get("policy") or "inherit")
    if policy not in POLICIES:
        policy = "inherit"
    return ApplicationRule(
        policy=policy,
        signing_identifier=str(raw.get("signing_identifier") or ""),
        bundle_id=str(raw.get("bundle_id") or ""),
        executable=str(raw.get("executable") or ""),
    )


class PolicyEvaluator:
    """The single canonical policy evaluator (contract §2).

    One implementation produces one decision for both the pre-TLS (CONNECT)
    and the post-TLS (request) phase.  ``BypassPolicy.pre_tls/request`` are
    legacy views over this evaluator; the control API ``/api/rules/dry-run``
    uses it directly; the mitmproxy addon uses it for request decisions.
    Nothing else may derive final decisions (ARCH §6).

    Evaluation order (mirrors the verified MVP precedence, extended with
    ordered rules where the legacy "gateway" branch used to be):

      1. pre-TLS hard bypass gate: global bypass host
      2. application bypass (bypass_all provenance)
      3. endpoint host bypass (host-only at pre-TLS; host+path at request)
      4. unknown endpoint -> passthrough
      5. application bypass_llm (known endpoints only)
      6. unsupported adapter / pre-detected incompatibility -> passthrough
      7. ordered rules (custom by order, agent rules, model matchers request
         phase only)
      8. default rule -> keep (first contact default; ARCH §9)
    """

    def __init__(
        self,
        policy: "BypassPolicy",
        rules: OrderedRuleStore | None = None,
        registry: Any | None = None,
        providers: Any | None = None,
    ):
        self.policy = policy
        self.rules = rules
        self.registry = registry
        self.providers = providers

    # -- helpers ----------------------------------------------------------

    def freeze(self) -> FrozenPolicy:
        if self.rules is not None:
            return self.rules.freeze()
        return FrozenPolicy(rules=(), default_action=RuleAction(kind="keep"), frozen_at=time.time())

    def _default_action(self, frozen: FrozenPolicy | None) -> RuleAction:
        if frozen is not None:
            return frozen.default_action
        if self.rules is not None:
            return self.rules.default_action()
        return RuleAction(kind="keep")

    def _resolve_route(self, action: RuleAction, decision: PolicyDecision) -> PolicyDecision:
        """Route-time provider fallback (never retries an in-flight request).

        If the configured provider is disabled/down and a fallback provider is
        configured and healthy, the route uses the fallback and records
        ``fallback``.  With no usable provider and no fallback, the decision
        degrades to ``keep`` (observe, do not rewrite) — never a silent
        failure or an unsafe retry.
        """
        if self.providers is None:
            return decision
        resolve = getattr(self.providers, "resolve_route", None)
        if not callable(resolve):
            return decision
        target = resolve(action)
        if target is None:
            return replace(
                decision,
                decision="keep",
                actual_model=decision.original_model,
                provider="",
                request_modified=False,
                detail="provider_unavailable_no_fallback_degraded_to_keep",
            )
        return replace(
            decision,
            provider=target.provider,
            fallback_provider=action.fallback_provider if target.fallback else "",
            fallback=target.fallback,
            detail=target.note,
        )

    # -- canonical evaluation ----------------------------------------------

    def evaluate(
        self,
        *,
        app: AppIdentity,
        host: str,
        port: int,
        phase: str,
        endpoint_rule: Any | None = None,
        match: EndpointMatch | None = None,
        method: str = "",
        path: str = "",
        websocket: bool = False,
        original_model: str = "",
        unsupported: str = "",
        ingress_mode: str = "system_proxy",
        frozen: FrozenPolicy | None = None,
    ) -> PolicyDecision:
        if phase not in ("pre_tls", "request"):
            raise ValueError("phase must be pre_tls|request")
        trace: list[PolicyTraceEntry] = []
        legacy_policy = self.policy.application_policy(app)
        app_strategy = self.policy.application_strategy(app)
        endpoint_id = (getattr(match, "endpoint_id", "") or getattr(endpoint_rule, "id", "") or "")
        adapter = str(getattr(match, "adapter", "") or "")
        normalized_host = host.lower().rstrip(".")

        def hard_gate(
            rule_id: str, name: str, decision: str, reason: str, note: str
        ) -> PolicyDecision:
            trace.append(PolicyTraceEntry(rule_id, name, True, note))
            return PolicyDecision(
                decision=decision,
                strategy="bypass",
                reason=reason,
                phase=phase,
                endpoint_id=endpoint_id,
                adapter=adapter,
                original_model=original_model,
                actual_model="" if decision in ("passthrough", "bypass") else original_model,
                request_modified=False,
                app_policy_legacy=legacy_policy,
                detail=f"source=pre_tls_hard_gate; ingress={ingress_mode}; {note}",
                trace=tuple(trace),
            )

        # 1. global bypass host (pre-TLS hard gate, ARCH §6)
        if self.policy.global_bypass(normalized_host):
            return hard_gate(
                "pre-tls:global-bypass",
                "Global bypass host",
                "bypass",
                "global_bypass",
                f"host {normalized_host} matches global bypass; raw tunnel, no MITM",
            )
        # 2. application bypass (bypass_all provenance: full app bypass).
        # Only realizable through an env-controlled launch session (ARCH §5);
        # otherwise degrade to passthrough and say so (stage-6 task D).
        if app_strategy == "bypass" and legacy_policy == "bypass_all":
            if application_bypass_available(app):
                return hard_gate(
                    f"app:{app.stable_key}",
                    "Application bypass",
                    "bypass",
                    "application_bypass_all",
                    "application bypass: entry layer raw tunnel; launch-session environment controlled by QioQio",
                )
            trace.append(
                PolicyTraceEntry(
                    f"app:{app.stable_key}",
                    "Application bypass (unavailable)",
                    True,
                    f"bypass_all requested but not realizable on this ingress: {BYPASS_UNAVAILABLE_NOTE}",
                )
            )
            return PolicyDecision(
                decision="passthrough",
                strategy="bypass",
                reason=BYPASS_UNAVAILABLE_REASON,
                phase=phase,
                endpoint_id=endpoint_id,
                adapter=adapter,
                original_model=original_model,
                actual_model="",
                request_modified=False,
                app_policy_legacy=legacy_policy,
                detail=f"source=application_bypass; ingress={ingress_mode}; degraded to passthrough",
                trace=tuple(trace),
            )
        # 3. endpoint bypass (host-only pre-TLS; host+path at request phase)
        if phase == "pre_tls":
            bypass = self.policy.endpoint_bypass_host(normalized_host)
            if bypass is not None and not bypass.paths:
                return hard_gate(
                    "endpoint-bypass",
                    "Endpoint bypass",
                    "bypass",
                    "endpoint_bypass",
                    f"host {normalized_host} matches endpoint bypass; raw tunnel, no MITM",
                )
        else:
            bypass = self.policy.endpoint_bypass_request(normalized_host, path or "/")
            if bypass is not None:
                return hard_gate(
                    "endpoint-bypass",
                    "Endpoint bypass",
                    "bypass",
                    "endpoint_bypass",
                    f"host+path matches endpoint bypass; generic HTTP forwarding keeps original semantics",
                )
        # 4. unknown endpoint -> passthrough
        known = match if phase == "request" else endpoint_rule
        if known is None:
            trace.append(
                PolicyTraceEntry(
                    "endpoint-registry",
                    "Endpoint registry",
                    False,
                    f"no enabled endpoint route for {normalized_host}",
                )
            )
            return PolicyDecision(
                decision="passthrough",
                strategy="inherit",
                reason="unknown_endpoint",
                phase=phase,
                original_model=original_model,
                request_modified=False,
                app_policy_legacy=legacy_policy,
                detail=f"ingress={ingress_mode}",
                trace=tuple(trace),
            )
        # 5. application bypass_llm on known endpoints (restricted legacy form)
        if app_strategy == "bypass" and legacy_policy == "bypass_llm":
            if application_bypass_available(app):
                trace.append(PolicyTraceEntry(f"app:{app.stable_key}", "Application bypass (llm)", True,
                                             "bypass_llm override: known LLM endpoint bypassed"))
                return PolicyDecision(
                    decision="bypass",
                    strategy="bypass",
                    reason="application_bypass_llm",
                    phase=phase,
                    endpoint_id=endpoint_id,
                    adapter=adapter,
                    original_model=original_model,
                    request_modified=False,
                    app_policy_legacy=legacy_policy,
                    detail="legacy bypass_llm mapped to canonical bypass (known endpoints only)",
                    trace=tuple(trace),
                )
            trace.append(
                PolicyTraceEntry(
                    f"app:{app.stable_key}",
                    "Application bypass (llm, unavailable)",
                    True,
                    f"bypass_llm requested but not realizable on this ingress: {BYPASS_UNAVAILABLE_NOTE}",
                )
            )
            return PolicyDecision(
                decision="passthrough",
                strategy="bypass",
                reason="application_bypass_llm_unavailable_on_ingress",
                phase=phase,
                endpoint_id=endpoint_id,
                adapter=adapter,
                original_model=original_model,
                request_modified=False,
                app_policy_legacy=legacy_policy,
                detail="legacy bypass_llm degraded to passthrough on this ingress",
                trace=tuple(trace),
            )
        # 6. unsupported adapter / pre-detected incompatibility
        if unsupported:
            return PolicyDecision(
                decision="passthrough",
                strategy="inherit",
                reason=unsupported,
                phase=phase,
                endpoint_id=endpoint_id,
                adapter=adapter,
                original_model=original_model,
                request_modified=False,
                app_policy_legacy=legacy_policy,
                detail="safe passthrough preserves original request semantics",
                trace=tuple(trace),
            )
        if phase == "request" and match is not None and not match.supported_by_gateway:
            return PolicyDecision(
                decision="passthrough",
                strategy="inherit",
                reason="unsupported_adapter",
                phase=phase,
                endpoint_id=endpoint_id,
                adapter=adapter,
                original_model=original_model,
                request_modified=False,
                app_policy_legacy=legacy_policy,
                detail=f"adapter {adapter!r} has no implemented gateway support",
                trace=tuple(trace),
            )

        # 7. ordered rules, then 8. default rule.  The trace records every
        # rule's outcome (contract §1.10 trace: 每条规则是否匹配及原因).
        rules = frozen.rules if frozen is not None else self._live_rules()
        matched_rule: RoutingRule | None = None
        for rule in rules:
            if matched_rule is not None:
                trace.append(
                    PolicyTraceEntry(rule.id, rule.name, False, "not evaluated (higher-priority rule matched)")
                )
                continue
            if rule.origin == "default":
                if matched_rule is None:
                    continue  # evaluated after the loop
                trace.append(
                    PolicyTraceEntry(rule.id, rule.name, False, "not evaluated (higher-priority rule matched)")
                )
                continue
            if not rule.enabled:
                trace.append(PolicyTraceEntry(rule.id, rule.name, False, "rule disabled"))
                continue
            matched, note = rule.matches(app, endpoint_id, original_model, phase)
            trace.append(
                PolicyTraceEntry(rule.id, rule.name, matched, note if not matched else f"matched: {note}")
            )
            if matched:
                matched_rule = rule
        if matched_rule is not None:
            rule = matched_rule
            decision_kind = rule.action.kind
            modified = decision_kind == "route"
            decision = PolicyDecision(
                decision=decision_kind,
                strategy=decision_kind,
                reason=f"rule:{rule.id}",
                phase=phase,
                selected_rule_id=rule.id,
                rule_name=rule.name,
                endpoint_id=endpoint_id,
                adapter=adapter,
                original_model=original_model,
                actual_model=rule.action.model if decision_kind == "route" else original_model,
                provider=rule.action.provider,
                fallback_provider=rule.action.fallback_provider,
                request_modified=modified,
                app_policy_legacy=legacy_policy,
                detail=f"origin={rule.origin}; order={rule.order}",
                trace=tuple(trace),
            )
            if decision_kind == "route":
                decision = self._resolve_route(rule.action, decision)
            if (
                decision_kind == "bypass"
                and rule.match.app
                and not application_bypass_available(app)
            ):
                # An app-targeting bypass rule on a non-launch ingress degrades
                # to passthrough for the same reason as the override layer
                # (ARCH §5): the app cannot leave QioQio, only stop being
                # parsed/rewritten.
                decision = replace(
                    decision,
                    decision="passthrough",
                    detail=(
                        f"origin={rule.origin}; order={rule.order}; "
                        f"app-level bypass degraded to passthrough: {BYPASS_UNAVAILABLE_NOTE}"
                    ),
                )
            return decision
        # default rule
        default = self._default_action(frozen)
        decision_kind = default.kind
        modified = decision_kind == "route"
        trace.append(
            PolicyTraceEntry(
                "default",
                "Default rule",
                True,
                f"no rule matched; default {decision_kind} (first contact default: keep)",
            )
        )
        decision = PolicyDecision(
            decision=decision_kind,
            strategy=decision_kind,
            reason="known_endpoint",
            phase=phase,
            selected_rule_id="default",
            rule_name="Default rule",
            endpoint_id=endpoint_id,
            adapter=adapter,
            original_model=original_model,
            actual_model=default.model if decision_kind == "route" else original_model,
            provider=default.provider,
            fallback_provider=default.fallback_provider,
            request_modified=modified,
            app_policy_legacy=legacy_policy,
            detail=f"default rule (freeze={'yes' if frozen is not None else 'no'})",
            trace=tuple(trace),
        )
        if decision_kind == "route":
            decision = self._resolve_route(default, decision)
        return decision

    def _live_rules(self) -> tuple[RoutingRule, ...]:
        if self.rules is None:
            return ()
        return self.rules.freeze().rules

    # -- dry-run (contract §3.7; no side effects) ---------------------------

    def dry_run(
        self,
        registry: Any,
        *,
        host: str,
        port: int,
        app: AppIdentity | None = None,
        path: str = "",
        method: str = "POST",
        websocket: bool = False,
        ingress_mode: str = "system_proxy",
        original_model: str = "",
    ) -> dict[str, Any]:
        """Evaluate the same input through both phases with one evaluator."""
        app = app or AppIdentity()
        normalized = host.lower().rstrip(".")
        pre_tls = self.evaluate(
            app=app,
            host=normalized,
            port=port,
            phase="pre_tls",
            endpoint_rule=registry.host_match(normalized, port) if registry else None,
            ingress_mode=ingress_mode,
        )
        match = None
        if registry and path:
            match = registry.match(normalized, port, method, path, websocket=websocket)
        request_phase = self.evaluate(
            app=app,
            host=normalized,
            port=port,
            phase="request",
            match=match,
            method=method,
            path=path,
            websocket=websocket,
            original_model=original_model,
            ingress_mode=ingress_mode,
        )
        primary = request_phase if path else pre_tls
        return {
            **primary.to_dict(),
            "phases": {"pre_tls": pre_tls.to_dict(), "request": request_phase.to_dict()},
        }


class BypassPolicy:
    def __init__(
        self,
        path: str | Path | None = None,
        overrides_path: str | Path | None = None,
        data: dict[str, Any] | None = None,
        rules: OrderedRuleStore | None = None,
    ):
        self.path = Path(path) if path else policy_file()
        self.overrides_path = Path(overrides_path) if overrides_path else policy_overrides_file()
        self._lock = threading.RLock()
        self._mtime_ns: int | None = None
        self._overrides_mtime_ns: int | None = None
        self._global_bypass: tuple[str, ...] = ()
        self._bypass_endpoints: tuple[EndpointBypass, ...] = ()
        self._applications: tuple[ApplicationRule, ...] = ()
        self._overrides: dict[str, str] = {}
        self._static = data is not None
        if data is not None:
            self._apply(data)
        else:
            self.reload(force=True)
        # Overrides are always loaded; they are the console-editable layer.
        self.reload_overrides(force=True)
        # Ordered canonical rules: static (in-memory) when this policy was
        # built from data, live file-backed otherwise.  All decisions —
        # including pre_tls/request below — run through the single canonical
        # PolicyEvaluator with this store.
        if rules is not None:
            self.rules_store = rules
        elif self._static:
            self.rules_store = OrderedRuleStore(data={"rules": []})
        else:
            self.rules_store = OrderedRuleStore()
        self._evaluator = PolicyEvaluator(self, rules=self.rules_store)

    def attach_providers(self, providers: Any) -> None:
        """Share a ProviderRegistry with the canonical evaluator (contract §4.2).

        The control plane (``ApiState``) constructs ``BypassPolicy`` before its
        ``ProviderRegistry``; attaching it here makes dry-run provider/fallback
        resolution identical to the data plane instead of silently skipping it.
        """

        self._evaluator.providers = providers

    def _apply(self, data: dict[str, Any]) -> None:
        if not isinstance(data, dict):
            data = {}
        with self._lock:
            self._global_bypass = tuple(
                str(item).lower().rstrip(".")
                for item in data.get("global_bypass_hosts") or []
                if item
            )
            self._bypass_endpoints = tuple(
                EndpointBypass(
                    host=str(item.get("host") or "").lower().rstrip("."),
                    paths=tuple(str(path) for path in item.get("paths") or []),
                )
                for item in data.get("bypass_endpoints") or []
                if isinstance(item, dict) and item.get("host")
            )
            self._applications = tuple(
                _parse_app_rule(item)
                for item in data.get("applications") or []
                if isinstance(item, dict)
            )

    def reload(self, force: bool = False) -> bool:
        try:
            mtime = self.path.stat().st_mtime_ns
        except OSError:
            if force:
                self._apply({})
                self._mtime_ns = None
            return False
        if not force and self._mtime_ns == mtime:
            return False
        try:
            data = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            if force:
                self._apply({})
            return False
        self._apply(data)
        self._mtime_ns = mtime
        return True

    def reload_overrides(self, force: bool = False) -> bool:
        try:
            mtime = self.overrides_path.stat().st_mtime_ns
        except OSError:
            if force:
                with self._lock:
                    self._overrides = {}
                    self._overrides_mtime_ns = None
            return False
        if not force and self._overrides_mtime_ns == mtime:
            return False
        data = read_json(self.overrides_path, {}) or {}
        with self._lock:
            self._overrides = {
                str(key): str(value)
                for key, value in data.items()
                if str(value) in POLICIES
            }
            self._overrides_mtime_ns = mtime
        return True

    def reload_if_changed(self) -> None:
        if not self._static:
            self.reload()
        self.reload_overrides()

    # -- matching --------------------------------------------------------

    def global_bypass(self, host: str) -> bool:
        normalized = host.lower().rstrip(".")
        return any(fnmatch.fnmatchcase(normalized, pattern) for pattern in self._global_bypass)

    def endpoint_bypass_host(self, host: str) -> EndpointBypass | None:
        for rule in self._bypass_endpoints:
            if rule.host_matches(host):
                return rule
        return None

    def endpoint_bypass_request(self, host: str, path: str) -> EndpointBypass | None:
        for rule in self._bypass_endpoints:
            if rule.host_matches(host) and rule.path_matches(path):
                return rule
        return None

    def application_policy(self, app: AppIdentity) -> str:
        self.reload_if_changed()
        with self._lock:
            override = self._overrides.get(app.stable_key)
            if override in POLICIES:
                return override
            for rule in self._applications:
                if rule.matches(app):
                    return rule.policy
        return "inherit"

    def set_application_policy(self, stable_key: str, policy: str) -> None:
        _validate_rule_primary_key(stable_key)
        if policy not in POLICIES:
            raise ValueError(f"policy must be one of {POLICIES}")
        with self._lock:
            data = read_json(self.overrides_path, {}) or {}
            if not isinstance(data, dict):
                data = {}
            data[stable_key] = policy
            self.overrides_path.parent.mkdir(parents=True, exist_ok=True)
            self.overrides_path.write_text(
                json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
                encoding="utf-8",
            )
            self._overrides = {str(k): str(v) for k, v in data.items() if str(v) in POLICIES}
            self._overrides_mtime_ns = self.overrides_path.stat().st_mtime_ns

    # -- canonical strategy layer (contract §1.5/§3.3) --------------------

    def application_strategy(self, app: AppIdentity | str) -> str:
        """Canonical strategy for an application (inherit|route|keep|...).

        Reads the legacy override layer (mapped) first, then the agent rule in
        the ordered rule store.  Writes go exclusively through
        :meth:`set_application_strategy`, which keeps the two layers from
        disagreeing.
        """
        if isinstance(app, AppIdentity):
            stable_key = app.stable_key
        else:
            stable_key = str(app)
        self.reload_if_changed()
        with self._lock:
            override = self._overrides.get(stable_key)
            if override in LEGACY_TO_CANONICAL:
                return LEGACY_TO_CANONICAL[override]
            for rule in self._applications:
                if rule.matches(app) if isinstance(app, AppIdentity) else False:
                    if rule.policy in LEGACY_TO_CANONICAL:
                        return LEGACY_TO_CANONICAL[rule.policy]
        if self.rules_store is not None:
            rule = self.rules_store.agent_rule(stable_key)
            if rule is not None and rule.enabled:
                return rule.action.kind
        return "inherit"

    def set_application_strategy(
        self,
        stable_key: str,
        strategy: dict[str, Any] | str,
    ) -> RoutingRule | None:
        """Homepage quick strategy: upsert/delete the ``origin=agent`` rule.

        ``inherit`` deletes the agent rule (ARCH §6); canonical kinds upsert
        it.  Any legacy override for the key is removed so both layers agree.
        """
        if isinstance(strategy, str):
            strategy = {"kind": strategy}
        if not isinstance(strategy, dict):
            raise ValueError("strategy must be an object or kind string")
        kind = str(strategy.get("kind") or "")
        if kind not in CANONICAL_KINDS:
            raise ValueError(f"strategy kind must be one of {CANONICAL_KINDS}")
        _validate_rule_primary_key(stable_key)
        with self._lock:
            self._remove_override(stable_key)
        if kind == "inherit":
            return self.rules_store.delete_agent_rule(stable_key)
        action = RuleAction(
            kind=kind,
            model=str(strategy.get("model") or ""),
            provider=str(strategy.get("provider") or ""),
            fallback_provider=str(strategy.get("fallbackProvider") or ""),
        )
        return self.rules_store.upsert_agent_rule(stable_key, action)

    def _remove_override(self, stable_key: str) -> None:
        data = read_json(self.overrides_path, {}) or {}
        if not isinstance(data, dict):
            data = {}
        if stable_key in data:
            data.pop(stable_key, None)
            self.overrides_path.parent.mkdir(parents=True, exist_ok=True)
            self.overrides_path.write_text(
                json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
                encoding="utf-8",
            )
        self._overrides = {str(k): str(v) for k, v in data.items() if str(v) in POLICIES}
        try:
            self._overrides_mtime_ns = self.overrides_path.stat().st_mtime_ns
        except OSError:
            self._overrides_mtime_ns = None

    # -- decisions (legacy views over the canonical evaluator) ------------

    def pre_tls(
        self,
        app: AppIdentity,
        host: str,
        port: int,
        endpoint_rule: Any | None,
    ) -> Decision:
        """Decision before TLS is terminated (CONNECT stage).

        Legacy ``Decision`` view of ``PolicyEvaluator.evaluate(phase="pre_tls")``.
        """

        return self._evaluator.evaluate(
            app=app,
            host=host,
            port=port,
            phase="pre_tls",
            endpoint_rule=endpoint_rule,
        ).legacy_view()

    def request(
        self,
        app: AppIdentity,
        match: EndpointMatch | None,
        host: str,
        path: str,
        method: str,
        websocket: bool = False,
        original_model: str = "",
        unsupported: str = "",
        ingress_mode: str = "system_proxy",
    ) -> Decision:
        """Decision after TLS termination, for a concrete HTTP/WS request.

        Legacy ``Decision`` view of ``PolicyEvaluator.evaluate(phase="request")``.
        """

        return self._evaluator.evaluate(
            app=app,
            host=host,
            port=int(getattr(match, "port", 0) or 0),
            phase="request",
            match=match,
            method=method,
            path=path,
            websocket=websocket,
            original_model=original_model,
            unsupported=unsupported,
            ingress_mode=ingress_mode,
        ).legacy_view()

    def snapshot(self) -> dict[str, Any]:
        self.reload_if_changed()
        with self._lock:
            return {
                "path": str(self.path),
                "global_bypass_hosts": list(self._global_bypass),
                "bypass_endpoints": [
                    {"host": rule.host, "paths": list(rule.paths)}
                    for rule in self._bypass_endpoints
                ],
                "applications": [
                    {
                        "policy": rule.policy,
                        "signing_identifier": rule.signing_identifier,
                        "bundle_id": rule.bundle_id,
                        "executable": rule.executable,
                    }
                    for rule in self._applications
                ],
                "overrides": dict(self._overrides),
            }

    # -- canonical bypass view (contract §1.8 / §3.6) ------------------------

    def bypass_snapshot(self) -> dict[str, Any]:
        """Canonical BypassSnapshot for the UI.

        Endpoint rows get deterministic ids derived from host+paths so the
        table keeps stable React keys across refreshes.  The app-scope list is
        the console-editable overrides layer (stable key → legacy policy);
        static ``applications`` pattern rules from policy.json are legacy
        shape and are not surfaced here (stage-6 migration note).
        """
        self.reload_if_changed()
        with self._lock:
            endpoints = []
            for rule in self._bypass_endpoints:
                digest = hashlib.sha1(
                    f"{rule.host}|{','.join(rule.paths)}".encode("utf-8")
                ).hexdigest()[:10]
                endpoints.append(
                    {
                        "id": f"bep-{digest}",
                        "scope": "endpoint",
                        "host": rule.host,
                        "paths": list(rule.paths) or None,
                        "policy": "bypass",
                        "enabled": True,
                    }
                )
            apps = []
            for stable_key, legacy in sorted(self._overrides.items()):
                apps.append(
                    {
                        "id": f"bapp-{hashlib.sha1(stable_key.encode('utf-8')).hexdigest()[:10]}",
                        "scope": "app",
                        "appStableKey": stable_key,
                        "policy": LEGACY_TO_CANONICAL.get(legacy, "bypass"),
                        "enabled": True,
                    }
                )
            return {
                "global": list(self._global_bypass),
                "endpoints": endpoints,
                "apps": apps,
            }

    def set_bypass_config(
        self,
        *,
        global_hosts: list[str],
        endpoint_rules: list[dict[str, Any]],
    ) -> None:
        """Full write of the global hosts + endpoint bypass list (§3.6 PUT).

        ``endpoint_rules`` rows carry {host, paths?, enabled?}; rows with
        ``enabled=false`` are removed (storage models presence as enabled).
        The whole document is written atomically to policy.json and reloaded.
        """
        cleaned_hosts: list[str] = []
        for host in global_hosts:
            host = str(host).strip().lower().rstrip(".")
            if host and host not in cleaned_hosts:
                cleaned_hosts.append(host)
        cleaned_endpoints: list[dict[str, Any]] = []
        for raw in endpoint_rules:
            if not isinstance(raw, dict):
                raise ValueError("endpoint bypass rule must be an object")
            if not bool(raw.get("enabled", True)):
                continue
            host = str(raw.get("host") or "").strip().lower().rstrip(".")
            if not host:
                raise ValueError("endpoint bypass rule needs a host")
            paths = [str(path) for path in raw.get("paths") or [] if path]
            cleaned_endpoints.append({"host": host, "paths": paths})
        document: dict[str, Any] = {}
        if not self._static:
            try:
                loaded = json.loads(self.path.read_text(encoding="utf-8"))
                if isinstance(loaded, dict):
                    document = loaded
            except (OSError, json.JSONDecodeError):
                document = {}
        document["global_bypass_hosts"] = cleaned_hosts
        document["bypass_endpoints"] = cleaned_endpoints
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.path.write_text(
            json.dumps(document, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        self.reload(force=True)


def default_policy() -> BypassPolicy:
    return BypassPolicy(data={})


def app_from_stable_key(stable_key: str, name: str = "unknown") -> AppIdentity:
    """Reconstruct a representative AppIdentity from a stable key (dry-run).

    Used by ``/api/rules/dry-run`` so a caller that only knows the stable key
    (the UI never sees live PIDs) still exercises the exact same matching code
    path as the data plane.
    """

    key = str(stable_key or "").strip()
    if key.startswith("signing:"):
        return AppIdentity(
            name=name,
            signing_identifier=key[len("signing:"):],
            source="socket_attribution",
            confidence="best_effort",
        )
    if key.startswith("bundle:"):
        return AppIdentity(
            name=name,
            bundle_id=key[len("bundle:"):],
            source="socket_attribution",
            confidence="best_effort",
        )
    if key.startswith("exec:"):
        return AppIdentity(
            name=name,
            executable=key[len("exec:"):],
            source="socket_attribution",
            confidence="best_effort",
        )
    if key.startswith("launch:"):
        _, executable, launch_name = (key.split(":", 2) + ["", ""])[:3]
        return AppIdentity(
            name=launch_name or name,
            executable=executable,
            launch_session_id=launch_name or name,
            source="console_launch",
            confidence="authoritative",
        )
    if key.startswith("pid:"):
        parts = key.split(":")
        pid = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else None
        start = float(parts[2]) if len(parts) > 2 and parts[2].replace(".", "").isdigit() else None
        return AppIdentity(name=name, pid=pid, process_start_time=start)
    return AppIdentity(name=name)
