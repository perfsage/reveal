from __future__ import annotations

import gzip
import json
import math
from pathlib import Path
from types import SimpleNamespace

import pytest
import zstandard

from helpers import assert_ingest_lines
from reveal_locust.ingest import (
    EMPTY_LABEL,
    IngestRecord,
    IngestWriter,
    encode_header,
    encode_record,
    record_from_locust,
)


def test_minimal_record_has_only_required_fields() -> None:
    line = encode_record(IngestRecord(t=1_700_000_000_123, e=12, l="GET /", s=True))
    assert line == '{"t":1700000000123,"e":12,"l":"GET /","s":true}'
    assert_ingest_lines([line])


def test_full_record_writes_every_optional_field() -> None:
    rec = IngestRecord(
        t=1, e=2, l="checkout", s=False, c="500", m="boom", b=10, sb=20, u=5, tid="u-1", g="w1", lat=1, con=0
    )
    doc = json.loads(encode_record(rec))
    assert doc == {
        "t": 1, "e": 2, "l": "checkout", "s": False, "c": "500", "m": "boom", "b": 10, "sb": 20,
        "u": 5, "tid": "u-1", "g": "w1", "lat": 1, "con": 0,
    }  # fmt: skip
    assert_ingest_lines([encode_record(rec)])


def test_message_is_dropped_on_success_and_empty_label_is_replaced() -> None:
    doc = json.loads(encode_record(IngestRecord(t=1, e=1, l="", s=True, m="ignored", c="")))
    assert doc == {"t": 1, "e": 1, "l": EMPTY_LABEL, "s": True}


def test_strings_are_escaped_and_non_ascii_kept() -> None:
    line = encode_record(IngestRecord(t=1, e=1, l='a "b"\n\u2028é', s=True))
    assert "\n" not in line
    assert json.loads(line)["l"] == 'a "b"\n\u2028é'


def test_header_carries_run_context() -> None:
    run = {"schema": "perfsage.run-context/1.0", "run_id": "01J", "project": "p"}
    header = encode_header(run)
    assert json.loads(header) == {"schema": "perfsage.ingest/0", "run": run}
    assert_ingest_lines([header, encode_record(IngestRecord(t=1, e=1, l="x", s=True))])
    assert json.loads(encode_header(None)) == {"schema": "perfsage.ingest/0"}


def test_record_from_locust_uses_start_time_and_status_code() -> None:
    rec = record_from_locust(
        name="/cart",
        response_time=12.6,
        response_length=321,
        response=SimpleNamespace(status_code=201),
        exception=None,
        start_time=1_700_000_000.1239,
        users=7,
        generator=None,
        now=lambda: 0.0,
    )
    assert rec == IngestRecord(t=1_700_000_000_123, e=13, l="/cart", s=True, c="201", b=321, u=7)


def test_record_from_locust_failure_without_start_time() -> None:
    rec = record_from_locust(
        name="/pay",
        response_time=250.0,
        response_length=0,
        response=SimpleNamespace(status_code=0),
        exception=ConnectionError("refused"),
        start_time=None,
        users=3,
        generator="w-1",
        now=lambda: 1000.0,
    )
    assert rec.t == 999_750
    assert rec.s is False
    assert rec.c is None
    assert rec.m == "ConnectionError: refused"
    assert rec.g == "w-1"
    assert rec.b is None


def test_record_from_locust_rejects_non_finite_response_time() -> None:
    with pytest.raises(ValueError, match=r"response_time=nan for request '/x'"):
        record_from_locust(
            name="/x", response_time=math.nan, response_length=0, response=None, exception=None,
            start_time=1.0, users=0, generator=None,
        )  # fmt: skip


@pytest.mark.parametrize("suffix", [".ndjson", ".ndjson.gz", ".ndjson.zst"])
def test_writer_produces_valid_files_in_every_compression(tmp_path: Path, suffix: str) -> None:
    path = tmp_path / f"out{suffix}"
    run = {"schema": "perfsage.run-context/1.0", "run_id": "01J", "project": "p"}
    with IngestWriter(path, run) as w:
        for i in range(3):
            w.write(IngestRecord(t=i, e=i, l=f"l{i}", s=True))
    raw = path.read_bytes()
    if suffix.endswith(".gz"):
        raw = gzip.decompress(raw)
    elif suffix.endswith(".zst"):
        raw = zstandard.ZstdDecompressor().stream_reader(raw).read()
    lines = raw.decode("utf-8").splitlines()
    docs = assert_ingest_lines(lines)
    assert docs[0]["run"]["run_id"] == "01J"
    assert [d["l"] for d in docs[1:]] == ["l0", "l1", "l2"]
    assert raw.endswith(b"\n")


def test_writer_rejects_unknown_suffix(tmp_path: Path) -> None:
    with pytest.raises(ValueError, match=r"out\.csv.*\.ndjson, \.ndjson\.gz or \.ndjson\.zst"):
        IngestWriter(tmp_path / "out.csv", None)


def test_writer_refuses_writes_after_close(tmp_path: Path) -> None:
    w = IngestWriter(tmp_path / "x.ndjson", None)
    w.close()
    w.close()
    with pytest.raises(RuntimeError, match=r"x\.ndjson.*closed"):
        w.write(IngestRecord(t=1, e=1, l="x", s=True))
