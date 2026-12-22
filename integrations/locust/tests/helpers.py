"""Spec schema validation helpers shared by the tests."""

from __future__ import annotations

import json
from functools import cache
from pathlib import Path
from typing import Any

from jsonschema import Draft202012Validator, FormatChecker

FIXTURES = Path(__file__).parent / "fixtures"
SCHEMAS = FIXTURES / "spec" / "schemas"


@cache
def schema_validator(contract: str) -> Draft202012Validator:
    """Validator for a vendored spec schema, e.g. ``ingest/0`` or ``run-context/1.0``."""
    schema = json.loads((SCHEMAS / f"{contract}.schema.json").read_text(encoding="utf-8"))
    checker = FormatChecker()
    if "date-time" not in checker.checkers:
        raise RuntimeError(
            f"jsonschema cannot check date-time formats ({contract}): install jsonschema[format-nongpl], "
            "which the test extra declares"
        )
    return Draft202012Validator(schema, format_checker=checker)


def schema_errors(contract: str, doc: Any) -> list[str]:
    errors = sorted(schema_validator(contract).iter_errors(doc), key=lambda e: list(e.path))
    return [f"{list(e.path)}: {e.message}" for e in errors]


def assert_valid(contract: str, doc: Any) -> None:
    errors = schema_errors(contract, doc)
    assert not errors, f"{contract}: " + "; ".join(errors)


def assert_ingest_lines(lines: list[str]) -> list[dict[str, Any]]:
    """Validates NDJSON lines as one perfsage.ingest/0 document and returns the parsed objects."""
    out: list[dict[str, Any]] = []
    for i, line in enumerate(lines):
        assert line, f"line {i + 1} is blank"
        doc = json.loads(line)
        if "schema" in doc:
            assert i == 0, f"header on line {i + 1}"
        errors = schema_errors("ingest/0", doc)
        assert not errors, f"line {i + 1}: " + "; ".join(errors)
        out.append(doc)
    return out
