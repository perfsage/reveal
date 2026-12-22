"""Builds ``perfsage.run-context/1.0`` documents for Locust runs.

Absent values are omitted rather than written as ``null``. Secrets never enter the document.
Locust users form a closed workload by construction (each user waits for its response before the
next request), so ``load_profile.declared_model`` is ``closed``; it is taken from the tool's
execution model, never from observed throughput. Locust-specific values (``spawn_rate``,
``run_time_s``, ``shape_class``, ``user_classes``) are extra ``load_profile`` keys, which the
schema allows.
"""

from __future__ import annotations

import hashlib
import os
import secrets
import time
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCHEMA = "perfsage.run-context/1.0"
_CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"


def ulid(epoch_ms: int | None = None) -> str:
    """ULID: 48-bit millisecond timestamp and 80 random bits in Crockford base32 (the recommended ``run_id``)."""
    ms = int(time.time() * 1000) if epoch_ms is None else epoch_ms
    value = (ms << 80) | secrets.randbits(80)
    chars = []
    for _ in range(26):
        chars.append(_CROCKFORD[value & 31])
        value >>= 5
    return "".join(reversed(chars))


def rfc3339(t: datetime) -> str:
    """RFC 3339 UTC timestamp; milliseconds are written only when non-zero."""
    if t.tzinfo is None:
        raise ValueError(f"rfc3339 needs a timezone-aware datetime, got {t!r}")
    u = t.astimezone(timezone.utc)
    ms = u.microsecond // 1000
    base = u.strftime("%Y-%m-%dT%H:%M:%S")
    return f"{base}.{ms:03d}Z" if ms else f"{base}Z"


def plan_hash(paths: Sequence[str]) -> str | None:
    """``sha256:<hex>`` over the locustfiles' names and contents (order-independent); ``None`` without files."""
    files = sorted((Path(p) for p in paths), key=lambda p: (p.name, str(p)))
    if not files:
        return None
    h = hashlib.sha256()
    for p in files:
        try:
            content = p.read_bytes()
        except FileNotFoundError as e:
            raise FileNotFoundError(f"Cannot hash locustfile {p}: it does not exist") from e
        h.update(p.name.encode("utf-8") + b"\0" + content + b"\0")
    return "sha256:" + h.hexdigest()


@dataclass(frozen=True)
class CiInfo:
    provider: str
    pipeline_id: str | None = None
    url: str | None = None
    branch: str | None = None
    pr: str | None = None
    git_sha: str | None = None
    build: str | None = None


def _first(*values: str | None) -> str | None:
    for v in values:
        if v is not None and v.strip():
            return v
    return None


def detect_ci(env: Mapping[str, str]) -> CiInfo | None:
    """CI metadata from GitHub Actions, GitLab CI, Jenkins, Azure Pipelines, CircleCI or Buildkite variables."""
    g = env.get
    if (g("GITHUB_ACTIONS") or "").lower() == "true":
        run_id = g("GITHUB_RUN_ID")
        server, repo = g("GITHUB_SERVER_URL"), g("GITHUB_REPOSITORY")
        url = f"{server}/{repo}/actions/runs/{run_id}" if server and repo and run_id else None
        ref = g("GITHUB_REF") or ""
        pr = ref[len("refs/pull/") :].split("/", 1)[0] if ref.startswith("refs/pull/") else None
        return CiInfo("github", run_id, url, _first(g("GITHUB_HEAD_REF"), g("GITHUB_REF_NAME")), pr or None,
                      g("GITHUB_SHA"), g("GITHUB_RUN_NUMBER"))  # fmt: skip
    if "GITLAB_CI" in env:
        return CiInfo("gitlab", g("CI_PIPELINE_ID"), g("CI_PIPELINE_URL"),
                      _first(g("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME"), g("CI_COMMIT_REF_NAME")),
                      g("CI_MERGE_REQUEST_IID"), g("CI_COMMIT_SHA"), g("CI_PIPELINE_IID"))  # fmt: skip
    if "JENKINS_URL" in env:
        job, num = g("JOB_NAME"), g("BUILD_NUMBER")
        pipeline = f"{job}#{num}" if job and num else num
        return CiInfo("jenkins", pipeline, g("BUILD_URL"), _first(g("BRANCH_NAME"), g("GIT_BRANCH")),
                      g("CHANGE_ID"), g("GIT_COMMIT"), num)  # fmt: skip
    if (g("TF_BUILD") or "").lower() == "true":
        build_id, collection, project = g("BUILD_BUILDID"), g("SYSTEM_COLLECTIONURI"), g("SYSTEM_TEAMPROJECT")
        url = None
        if collection and project and build_id:
            url = f"{collection.rstrip('/')}/{project}/_build/results?buildId={build_id}"
        return CiInfo("azure", build_id, url, g("BUILD_SOURCEBRANCHNAME"),
                      g("SYSTEM_PULLREQUEST_PULLREQUESTNUMBER"), g("BUILD_SOURCEVERSION"),
                      g("BUILD_BUILDNUMBER"))  # fmt: skip
    if (g("CIRCLECI") or "").lower() == "true":
        return CiInfo("circleci", g("CIRCLE_WORKFLOW_ID"), g("CIRCLE_BUILD_URL"), g("CIRCLE_BRANCH"),
                      g("CIRCLE_PR_NUMBER"), g("CIRCLE_SHA1"), g("CIRCLE_BUILD_NUM"))  # fmt: skip
    if (g("BUILDKITE") or "").lower() == "true":
        pr = g("BUILDKITE_PULL_REQUEST")
        return CiInfo("buildkite", g("BUILDKITE_BUILD_ID"), g("BUILDKITE_BUILD_URL"), g("BUILDKITE_BRANCH"),
                      None if pr in (None, "", "false") else pr, g("BUILDKITE_COMMIT"),
                      g("BUILDKITE_BUILD_NUMBER"))  # fmt: skip
    return None


@dataclass(frozen=True)
class LocustSettings:
    """What Locust declares about the run, read from the environment at test start."""

    locust_version: str
    host: str | None
    users: int | None
    spawn_rate: float | None
    run_time_s: float | None
    shape_class: str | None
    shape_uses_common_options: bool
    user_classes: list[str]
    plan_hash: str | None
    generator_hosts: list[dict[str, Any]]


@dataclass(frozen=True)
class RunOptions:
    """Values the user supplies (command line or environment)."""

    project: str
    scenario: str | None = None
    environment: str | None = None
    release: str | None = None
    namespace: str | None = None
    k8s_context: str | None = None
    workloads: list[str] = field(default_factory=list)
    tags: dict[str, str] = field(default_factory=dict)


def _num(v: float) -> int | float:
    return int(v) if float(v).is_integer() and abs(v) < 1e15 else v


def _load_profile(s: LocustSettings) -> dict[str, Any]:
    lp: dict[str, Any] = {"declared_model": "closed"}
    common = s.shape_class is None or s.shape_uses_common_options
    lp["executor"] = "locust" if s.shape_class is None else "locust:LoadTestShape"
    if common and s.users is not None:
        lp["target_users"] = s.users
        if s.spawn_rate:
            ramp = s.users / s.spawn_rate
            lp["ramp_up_s"] = _num(round(ramp, 3))
            if s.run_time_s is not None and s.run_time_s >= ramp:
                lp["steady_s"] = _num(round(s.run_time_s - ramp, 3))
    if common and s.spawn_rate is not None:
        lp["spawn_rate"] = _num(s.spawn_rate)
    if s.run_time_s is not None:
        lp["run_time_s"] = _num(s.run_time_s)
    if s.shape_class is not None:
        lp["shape_class"] = s.shape_class
    if s.user_classes:
        lp["user_classes"] = list(s.user_classes)
    return lp


def build_run_context(
    run_id: str, s: LocustSettings, o: RunOptions, start: datetime, ci: CiInfo | None
) -> dict[str, Any]:
    if not run_id.strip() or not o.project.strip():
        raise ValueError(f"Run Context needs a run_id and a project, got run_id={run_id!r}, project={o.project!r}")
    doc: dict[str, Any] = {"schema": SCHEMA, "run_id": run_id, "project": o.project}
    sources: dict[str, str] = {}
    if o.scenario:
        doc["scenario"] = o.scenario
        sources["scenario"] = "flag"
    if o.release or (ci and (ci.git_sha or ci.build)):
        rel: dict[str, Any] = {}
        if o.release:
            rel["version"] = o.release
        if ci and ci.git_sha:
            rel["git_sha"] = ci.git_sha
        if ci and ci.build:
            rel["build"] = ci.build
        rel["source"] = "flag" if o.release else "ci"
        doc["release"] = rel
        if o.release:
            sources["release.version"] = "flag"
        if ci and ci.git_sha:
            sources["release.git_sha"] = "ci"
    if o.environment:
        doc["environment"] = {"name": o.environment}
        sources["environment.name"] = "flag"
    sut: dict[str, Any] = {}
    if s.host:
        sut["base_urls"] = [s.host]
    k8s: dict[str, Any] = {}
    if o.k8s_context:
        k8s["context"] = o.k8s_context
    if o.namespace:
        k8s["namespace"] = o.namespace
    if o.workloads:
        k8s["workloads"] = list(o.workloads)
    if k8s:
        sut["k8s"] = k8s
    if sut:
        doc["sut"] = sut
    gen: dict[str, Any] = {"tool": "locust", "tool_version": s.locust_version}
    if s.plan_hash:
        gen["plan_hash"] = s.plan_hash
    if s.generator_hosts:
        gen["hosts"] = [dict(h) for h in s.generator_hosts]
    doc["generator"] = gen
    doc["load_profile"] = _load_profile(s)
    if ci:
        c = {k: v for k, v in (("provider", ci.provider), ("pipeline_id", ci.pipeline_id), ("url", ci.url),
                               ("branch", ci.branch), ("pr", ci.pr)) if v}  # fmt: skip
        doc["ci"] = c
    doc["window"] = {"start": rfc3339(start)}
    sources["window.start"] = "derived"
    if o.tags:
        doc["tags"] = dict(o.tags)
    doc["field_sources"] = sources
    return doc


def local_host() -> dict[str, Any]:
    """This machine as a ``generator.hosts`` entry."""
    import platform
    import socket

    host: dict[str, Any] = {"id": socket.gethostname() or "localhost"}
    cpus = os.cpu_count()
    if cpus:
        host["cpus"] = cpus
    host["os"] = platform.system() or "unknown"
    return host
