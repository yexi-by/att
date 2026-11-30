"""Unit tests for scripts/jsonl_tool.py."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, cast
from unittest.mock import patch

import jsonl_tool
import pytest


def _run_cli(argv: list[str], capsys: pytest.CaptureFixture[str]) -> tuple[int, dict[str, Any]]:
    code = jsonl_tool.main(argv)
    captured = capsys.readouterr()
    payload = json.loads(captured.out)
    assert isinstance(payload, dict)
    return code, cast(dict[str, Any], payload)


def test_validate_input_all_enums_and_optional_fields(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    lines: list[str] = []
    for idx, kind in enumerate(jsonl_tool.GROUP_KINDS):
        units: list[dict[str, Any]] = []
        if idx == 0:
            for r_idx, role in enumerate(jsonl_tool.UNIT_ROLES):
                units.append(
                    {"unit_id": f"u_{r_idx}", "role": role, "text": f"text_{r_idx}", "meta": {"i": r_idx}}
                )
        else:
            units.append({"unit_id": "u0", "role": "text", "text": "hello"})
        lines.append(
            json.dumps(
                {
                    "scope": f"scene-{idx}.ks",
                    "scope_title": f"Scene {idx}",
                    "group_id": f"grp-{idx}",
                    "kind": kind,
                    "context_note": "ctx",
                    "metadata": {"chapter": idx},
                    "units": units,
                },
                ensure_ascii=False,
            )
        )
    target = tmp_path / "valid_input.jsonl"
    target.write_text("\n".join(lines) + "\n", encoding="utf-8")

    code, payload = _run_cli(["validate", "--input", str(target), "--mode", "input", "--json"], capsys)
    assert code == 0
    assert payload["ok"] is True
    assert payload["exit_code"] == 0
    assert payload["data"]["group_count"] == len(jsonl_tool.GROUP_KINDS)
    assert payload["data"]["unit_count"] == len(jsonl_tool.UNIT_ROLES) + len(jsonl_tool.GROUP_KINDS) - 1


def test_validate_output_all_statuses(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    units = [
        {
            "unit_id": f"u_{idx}",
            "role": "body",
            "text": "原文",
            "translation": "译文",
            "status": status,
            "review_flags": ["source_residual"] if status == "translated" else [],
            "meta": {"line": idx},
        }
        for idx, status in enumerate(jsonl_tool.UNIT_STATUSES)
    ]
    target = tmp_path / "valid_output.jsonl"
    target.write_text(
        json.dumps(
            {
                "scope": "chapter-01.ks",
                "group_id": "g0",
                "kind": "dialogue",
                "units": units,
            },
            ensure_ascii=False,
        )
        + "\n",
        encoding="utf-8",
    )

    code, payload = _run_cli(["validate", "--input", str(target), "--mode", "output", "--json"], capsys)
    assert code == 0
    assert payload["ok"] is True


@pytest.mark.parametrize(
    ("mode", "content", "expected_code"),
    [
        ("input", "", "empty_file"),
        ("input", "   \n", "empty_file"),
        (
            "input",
            "\ufeff"
            + json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u", "role": "body", "text": "x"}],
                }
            ),
            "utf8_bom_forbidden",
        ),
        (
            "input",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g1",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u", "role": "body", "text": "x"}],
                }
            )
            + "\n\n"
            + json.dumps(
                {
                    "scope": "s",
                    "group_id": "g2",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u", "role": "body", "text": "y"}],
                }
            ),
            "blank_line",
        ),
        (
            "input",
            '{"scope":"s","group_id":"g","kind":"dialogue","metadata":{"x":NaN},"units":[{"unit_id":"u","role":"body","text":"x"}]}',
            "invalid_json",
        ),
        (
            "input",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "extra": 1,
                    "units": [{"unit_id": "u", "role": "body", "text": "x"}],
                }
            ),
            "unknown_property",
        ),
        (
            "input",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u", "role": "body", "text": "x", "translation": "bad"}],
                }
            ),
            "unknown_property",
        ),
        (
            "input",
            json.dumps(
                {
                    "scope": "   ",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u", "role": "body", "text": "x"}],
                }
            ),
            "invalid_scope",
        ),
        (
            "input",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "bad_kind",
                    "units": [{"unit_id": "u", "role": "body", "text": "x"}],
                }
            ),
            "invalid_group_kind",
        ),
        (
            "input",
            json.dumps({"scope": "s", "group_id": "g", "kind": "dialogue", "units": []}),
            "invalid_units",
        ),
        (
            "input",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u", "role": "bad_role", "text": "x"}],
                }
            ),
            "invalid_unit_role",
        ),
        (
            "input",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [
                        {"unit_id": "u", "role": "body", "text": "x"},
                        {"unit_id": "u", "role": "speaker", "text": "y"},
                    ],
                }
            ),
            "duplicate_unit_id",
        ),
        (
            "input",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u", "role": "body", "text": "x"}],
                }
            )
            + "\n"
            + json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u2", "role": "body", "text": "y"}],
                }
            ),
            "duplicate_group_id",
        ),
        (
            "input",
            json.dumps({"id": "legacy-1x", "kind": "dialogue", "units": [{"id": "speaker", "text": "old"}]}),
            "unknown_property",
        ),
        (
            "output",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [{"unit_id": "u", "role": "body", "text": "x"}],
                }
            ),
            "missing_required_property",
        ),
        (
            "output",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [
                        {
                            "unit_id": "u",
                            "role": "body",
                            "text": "x",
                            "translation": "t",
                            "status": "bogus",
                            "review_flags": [],
                        }
                    ],
                }
            ),
            "invalid_unit_status",
        ),
        (
            "output",
            json.dumps(
                {
                    "scope": "s",
                    "group_id": "g",
                    "kind": "dialogue",
                    "units": [
                        {
                            "unit_id": "u",
                            "role": "body",
                            "text": "x",
                            "translation": "t",
                            "status": "translated",
                            "review_flags": [123],
                        }
                    ],
                }
            ),
            "invalid_review_flags",
        ),
    ],
)
def test_validate_rejects_invalid_jsonl(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    mode: jsonl_tool.ValidationMode,
    content: str,
    expected_code: str,
) -> None:
    target = tmp_path / "bad.jsonl"
    target.write_bytes(content.encode("utf-8"))
    code, payload = _run_cli(["validate", "--input", str(target), "--mode", mode, "--json"], capsys)
    assert code == 2
    assert payload["ok"] is False
    assert payload["exit_code"] == 2
    issues = payload["data"]["issues"]
    assert any(issue["code"] == expected_code for issue in issues)


def test_validate_missing_file_returns_fatal_json(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    missing = tmp_path / "does_not_exist.jsonl"
    code, payload = _run_cli(["validate", "--input", str(missing), "--json"], capsys)
    assert code == 1
    assert payload["ok"] is False
    assert payload["exit_code"] == 1
    assert payload["error"]["code"] == "input_not_found"


@pytest.mark.parametrize("kind", jsonl_tool.GROUP_KINDS)
def test_scaffold_roundtrip_all_kinds(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    kind: str,
) -> None:
    out_file = tmp_path / "nested" / f"{kind}.jsonl"
    code, payload = _run_cli(
        ["scaffold", "--out", str(out_file), "--scope", "[kimochi] ch01.ks", "--kind", kind, "--json"],
        capsys,
    )
    assert code == 0
    assert payload["ok"] is True
    assert out_file.is_file()

    val_code, val_payload = _run_cli(
        ["validate", "--input", str(out_file), "--mode", "input", "--json"],
        capsys,
    )
    assert val_code == 0
    assert val_payload["data"]["valid"] is True


def test_cli_validation_error_and_sigint_emit_json(capsys: pytest.CaptureFixture[str]) -> None:
    code, payload = _run_cli(["validate", "--unknown-flag", "--json"], capsys)
    assert code == 2
    assert payload["ok"] is False
    assert payload["exit_code"] == 2
    assert payload["error"]["code"] == "cli_validation_error"

    with patch.object(jsonl_tool, "validate_jsonl_file", side_effect=KeyboardInterrupt):
        sig_code, sig_payload = _run_cli(["validate", "--input", "x.jsonl", "--json"], capsys)
    assert sig_code == 130
    assert sig_payload["ok"] is False
    assert sig_payload["exit_code"] == 130
    assert sig_payload["error"]["code"] == "cancelled"


@pytest.mark.parametrize("sep", ["\u2028", "\u2029", "\x85"])
def test_validate_accepts_unicode_line_separators_in_json_strings(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    sep: str,
) -> None:
    target = tmp_path / "unicode_sep.jsonl"
    raw = (
        '{"scope":"s","group_id":"g","kind":"dialogue",'
        f'"units":[{{"unit_id":"u1","role":"body","text":"a{sep}b"}}]'
        "}\n"
    )
    target.write_bytes(raw.encode("utf-8"))
    code, payload = _run_cli(["validate", "--input", str(target), "--mode", "input", "--json"], capsys)
    assert code == 0
    assert payload["ok"] is True
    assert payload["data"]["valid"] is True
    assert payload["data"]["line_count"] == 1
    assert payload["data"]["unit_count"] == 1


@pytest.mark.parametrize("ending", ["\n\n", "\r\n\r\n", "\n\r\n", "\r\n\n"])
def test_validate_trailing_blank_line_not_double_counted(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    ending: str,
) -> None:
    line = json.dumps(
        {
            "scope": "s",
            "group_id": "g",
            "kind": "dialogue",
            "units": [{"unit_id": "u1", "role": "body", "text": "hello"}],
        }
    )
    target = tmp_path / "trailing_blank.jsonl"
    target.write_bytes((line + ending).encode("utf-8"))

    code, payload = _run_cli(["validate", "--input", str(target), "--mode", "input", "--json"], capsys)
    assert code == 2
    assert payload["data"]["line_count"] == 2
    issues = payload["data"]["issues"]
    assert len(issues) == 1
    assert issues[0]["line"] == 2
    assert issues[0]["path"] == "$"
    assert issues[0]["code"] == "blank_line"


def test_validate_multiple_trailing_blank_lines_exact_count(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    line = json.dumps(
        {
            "scope": "s",
            "group_id": "g",
            "kind": "dialogue",
            "units": [{"unit_id": "u1", "role": "body", "text": "hello"}],
        }
    )
    target = tmp_path / "two_trailing_blanks.jsonl"
    target.write_bytes((line + "\n\n\n").encode("utf-8"))

    code, payload = _run_cli(["validate", "--input", str(target), "--mode", "input", "--json"], capsys)
    assert code == 2
    assert payload["data"]["line_count"] == 3
    issues = payload["data"]["issues"]
    assert [(i["line"], i["code"]) for i in issues] == [(2, "blank_line"), (3, "blank_line")]


def test_atomic_write_text_cleans_tmp_on_replace_error(tmp_path: Path) -> None:
    target = tmp_path / "out.jsonl"
    with (
        patch.object(Path, "replace", side_effect=OSError("locked")),
        pytest.raises(jsonl_tool.CliError) as exc_info,
    ):
        jsonl_tool.write_scaffold_file(out_path=target, scope="s", kind="dialogue")
    assert exc_info.value.code == "io_write_error"
    assert list(tmp_path.iterdir()) == []
