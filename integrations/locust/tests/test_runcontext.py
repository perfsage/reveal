from __future__ import annotations

import hashlib
import re
from datetime import datetime, timezone
from pathlib import Path

import pytest

from helpers import assert_valid, schema_errors
from reveal_locust.runcontext import (
    CiInfo,
    LocustSettings,
    RunOptions,
    build_run_context,
    detect_ci,
    plan_hash,
    rfc3339,
    ulid,
)

START = datetime(2026, 12, 23, 10, 0, 0, 250_000, tzinfo=timezone.utc)


def settings(**overrides: object) -> LocustSettings:
    base: dict[str, object] = {
        "locust_version": "2.48.0",
        "host": "http://127.0.0.1:8089",
        "users": 50,
        "spawn_rate": 5.0,
        "run_time_s": 600,
        "shape_class": None,
        "shape_uses_common_options": False,
        "user_classes": ["WebsiteUser"],
        "plan_hash": "sha256:" + "a" * 64,
        "generator_hosts": [{"id": "box", "cpus": 8, "os": "Linux"}],
    }
    base.update(overrides)
    return LocustSettings(**base)  # type: ignore[arg-type]


def test_ulid_is_26_crockford_chars_and_time_ordered() -> None:
    a, b = ulid(1_700_000_000_000), ulid(1_700_000_000_001)
    assert re.fullmatch(r"[0-9A-HJKMNP-TV-Z]{26}", a)
    assert a[:10] < b[:10]
    assert ulid()[:10] > a[:10]


def test_rfc3339_omits_zero_milliseconds() -> None:
    assert rfc3339(START) == "2026-12-23T10:00:00.250Z"
    assert rfc3339(START.replace(microsecond=0)) == "2026-12-23T10:00:00Z"


def test_plan_hash_covers_names_and_contents(tmp_path: Path) -> None:
    a = tmp_path / "a.py"
    b = tmp_path / "b.py"
    a.write_text("x = 1\n")
    b.write_text("y = 2\n")
    h = plan_hash([str(b), str(a)])
    assert h is not None and re.fullmatch(r"sha256:[0-9a-f]{64}", h)
    assert h == plan_hash([str(a), str(b)])
    b.write_text("y = 3\n")
    assert h != plan_hash([str(a), str(b)])
    assert plan_hash([]) is None
    expected = hashlib.sha256()
    for p in (a,):
        expected.update(p.name.encode() + b"\0" + p.read_bytes() + b"\0")
    assert plan_hash([str(a)]) == "sha256:" + expected.hexdigest()


def test_plan_hash_fails_loudly_for_missing_file(tmp_path: Path) -> None:
    with pytest.raises(FileNotFoundError, match=r"locustfile .*missing\.py"):
        plan_hash([str(tmp_path / "missing.py")])


def test_closed_model_run_context_is_valid_and_complete() -> None:
    ci = CiInfo("github", pipeline_id="42", url="https://ci/42", branch="main", pr="7", git_sha="abc", build="9")
    opts = RunOptions(project="shop", scenario="browse", environment="staging", release="1.4.2", tags={"team": "perf"})
    doc = build_run_context("01RUN", settings(), opts, START, ci)
    assert_valid("run-context/1.0", doc)
    assert doc["schema"] == "perfsage.run-context/1.0"
    assert doc["run_id"] == "01RUN"
    assert doc["project"] == "shop"
    assert doc["scenario"] == "browse"
    assert doc["environment"] == {"name": "staging"}
    assert doc["release"] == {"version": "1.4.2", "git_sha": "abc", "build": "9", "source": "flag"}
    assert doc["sut"] == {"base_urls": ["http://127.0.0.1:8089"]}
    assert doc["generator"] == {
        "tool": "locust",
        "tool_version": "2.48.0",
        "plan_hash": "sha256:" + "a" * 64,
        "hosts": [{"id": "box", "cpus": 8, "os": "Linux"}],
    }
    assert doc["load_profile"] == {
        "declared_model": "closed",
        "executor": "locust",
        "target_users": 50,
        "ramp_up_s": 10,
        "steady_s": 590,
        "spawn_rate": 5,
        "run_time_s": 600,
        "user_classes": ["WebsiteUser"],
    }
    assert doc["ci"] == {"provider": "github", "pipeline_id": "42", "url": "https://ci/42", "branch": "main", "pr": "7"}
    assert doc["window"] == {"start": "2026-12-23T10:00:00.250Z"}
    assert doc["tags"] == {"team": "perf"}
    assert doc["field_sources"] == {
        "scenario": "flag",
        "environment.name": "flag",
        "release.version": "flag",
        "release.git_sha": "ci",
        "window.start": "derived",
    }


def test_load_test_shape_replaces_user_count_and_spawn_rate() -> None:
    doc = build_run_context(
        "01RUN", settings(shape_class="StagesShape", run_time_s=None), RunOptions(project="shop"), START, None
    )
    assert_valid("run-context/1.0", doc)
    lp = doc["load_profile"]
    assert lp == {
        "declared_model": "closed",
        "executor": "locust:LoadTestShape",
        "shape_class": "StagesShape",
        "user_classes": ["WebsiteUser"],
    }
    assert "ci" not in doc and "release" not in doc and "tags" not in doc


def test_shape_with_common_options_keeps_them() -> None:
    doc = build_run_context(
        "01RUN",
        settings(shape_class="S", shape_uses_common_options=True, run_time_s=None),
        RunOptions(project="p"),
        START,
        None,
    )
    assert doc["load_profile"]["target_users"] == 50
    assert doc["load_profile"]["spawn_rate"] == 5
    assert "steady_s" not in doc["load_profile"]


def test_ci_only_release_and_k8s_target() -> None:
    ci = CiInfo(provider="gitlab", git_sha="deadbeef")
    opts = RunOptions(project="p", namespace="shop", k8s_context="kind", workloads=["deploy/api"])
    doc = build_run_context("01RUN", settings(host=None, users=None, spawn_rate=None), opts, START, ci)
    assert_valid("run-context/1.0", doc)
    assert_valid("loadtest-start/0", doc)
    assert doc["release"] == {"git_sha": "deadbeef", "source": "ci"}
    assert doc["sut"] == {"k8s": {"context": "kind", "namespace": "shop", "workloads": ["deploy/api"]}}
    assert doc["ci"] == {"provider": "gitlab"}
    assert doc["load_profile"] == {"declared_model": "closed", "executor": "locust", "run_time_s": 600,
                                   "user_classes": ["WebsiteUser"]}  # fmt: skip


def test_without_namespace_the_document_is_not_a_signalpilot_start() -> None:
    doc = build_run_context("01RUN", settings(), RunOptions(project="p"), START, None)
    assert schema_errors("loadtest-start/0", doc)


def test_run_context_requires_project_and_run_id() -> None:
    with pytest.raises(ValueError, match=r"run_id='', project='shop'"):
        build_run_context("", settings(), RunOptions(project="shop"), START, None)
    with pytest.raises(ValueError, match=r"project=' '"):
        build_run_context("01", settings(), RunOptions(project=" "), START, None)


def test_detect_github_actions_pull_request() -> None:
    env = {
        "GITHUB_ACTIONS": "true",
        "GITHUB_RUN_ID": "99",
        "GITHUB_SERVER_URL": "https://github.com",
        "GITHUB_REPOSITORY": "perfsage/reveal",
        "GITHUB_REF": "refs/pull/12/merge",
        "GITHUB_HEAD_REF": "feat/x",
        "GITHUB_REF_NAME": "12/merge",
        "GITHUB_SHA": "abc",
        "GITHUB_RUN_NUMBER": "5",
    }
    assert detect_ci(env) == CiInfo(
        provider="github",
        pipeline_id="99",
        url="https://github.com/perfsage/reveal/actions/runs/99",
        branch="feat/x",
        pr="12",
        git_sha="abc",
        build="5",
    )


@pytest.mark.parametrize(
    ("env", "provider", "pipeline", "branch", "pr"),
    [
        ({"GITLAB_CI": "true", "CI_PIPELINE_ID": "1", "CI_COMMIT_REF_NAME": "main"}, "gitlab", "1", "main", None),
        (
            {"JENKINS_URL": "x", "JOB_NAME": "perf", "BUILD_NUMBER": "3", "CHANGE_ID": "8"},
            "jenkins",
            "perf#3",
            None,
            "8",
        ),
        ({"TF_BUILD": "True", "BUILD_BUILDID": "4", "BUILD_SOURCEBRANCHNAME": "dev"}, "azure", "4", "dev", None),
        ({"CIRCLECI": "true", "CIRCLE_WORKFLOW_ID": "w", "CIRCLE_BRANCH": "b"}, "circleci", "w", "b", None),
        (
            {"BUILDKITE": "true", "BUILDKITE_BUILD_ID": "k", "BUILDKITE_PULL_REQUEST": "false"},
            "buildkite",
            "k",
            None,
            None,
        ),
    ],
)
def test_detect_other_ci_providers(
    env: dict[str, str], provider: str, pipeline: str, branch: str | None, pr: str | None
) -> None:
    ci = detect_ci(env)
    assert ci is not None
    assert (ci.provider, ci.pipeline_id, ci.branch, ci.pr) == (provider, pipeline, branch, pr)


def test_no_ci_detected() -> None:
    assert detect_ci({"HOME": "/root"}) is None
