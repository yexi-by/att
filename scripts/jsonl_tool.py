"""Stateless validator and scaffold generator for ATT 2.0 JSONL files."""

from __future__ import annotations

import argparse
import contextlib
import json
import signal
import sys
import tempfile
from collections.abc import Sequence
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Literal, NoReturn, cast

type ValidationMode = Literal["input", "output"]
type JsonDict = dict[str, Any]

EXIT_SUCCESS = 0
EXIT_FATAL = 1
EXIT_VALIDATION = 2
EXIT_CANCELLED = 130

GROUP_KINDS: tuple[str, ...] = (
    "dialogue",
    "narration",
    "choice",
    "scrolling",
    "ui",
    "database",
    "system",
    "plugin",
    "script",
    "other",
)
GROUP_KIND_SET: frozenset[str] = frozenset(GROUP_KINDS)

UNIT_ROLES: tuple[str, ...] = (
    "speaker",
    "body",
    "choice",
    "prompt",
    "title",
    "name",
    "nickname",
    "profile",
    "description",
    "message",
    "term",
    "label",
    "text",
)
UNIT_ROLE_SET: frozenset[str] = frozenset(UNIT_ROLES)

UNIT_STATUSES: tuple[str, ...] = (
    "pending",
    "translated",
    "patched",
    "rejected",
    "skipped",
)
UNIT_STATUS_SET: frozenset[str] = frozenset(UNIT_STATUSES)

_ALLOWED_GROUP_KEYS: frozenset[str] = frozenset(
    {"scope", "scope_title", "group_id", "kind", "context_note", "metadata", "units"}
)
_REQUIRED_GROUP_KEYS: frozenset[str] = frozenset({"scope", "group_id", "kind", "units"})

_ALLOWED_INPUT_UNIT_KEYS: frozenset[str] = frozenset({"unit_id", "role", "text", "meta"})
_REQUIRED_INPUT_UNIT_KEYS: frozenset[str] = frozenset({"unit_id", "role", "text"})

_ALLOWED_OUTPUT_UNIT_KEYS: frozenset[str] = frozenset(
    {"unit_id", "role", "text", "meta", "translation", "status", "review_flags"}
)
_REQUIRED_OUTPUT_UNIT_KEYS: frozenset[str] = frozenset(
    {"unit_id", "role", "text", "translation", "status", "review_flags"}
)


class CliError(Exception):
    """Structured CLI error mapped to an explicit exit code."""

    def __init__(
        self,
        exit_code: int,
        code: str,
        message: str,
        *,
        details: JsonDict | None = None,
    ) -> None:
        super().__init__(message)
        self.exit_code = exit_code
        self.code = code
        self.message = message
        self.details = details


@dataclass(frozen=True, slots=True)
class ValidationIssue:
    line: int
    path: str
    code: str
    message: str


@dataclass(frozen=True, slots=True)
class ValidationReport:
    input_path: str
    mode: ValidationMode
    valid: bool
    line_count: int
    group_count: int
    unit_count: int
    issues: tuple[ValidationIssue, ...]


class _JsonAwareArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:
        raise CliError(EXIT_VALIDATION, "cli_validation_error", message)


def _reject_json_constant(constant: str) -> NoReturn:
    raise ValueError(f"Non-standard JSON constant `{constant}` is forbidden")


def _parse_json_line(raw_line: str) -> Any:
    return json.loads(raw_line, parse_constant=_reject_json_constant)


def _split_jsonl_lines(text: str) -> list[str]:
    if not text or not text.strip():
        return []
    if text.endswith("\r\n"):
        trimmed = text[:-2]
    elif text.endswith("\n"):
        trimmed = text[:-1]
    else:
        trimmed = text
    return [line.removesuffix("\r") for line in trimmed.split("\n")]


def _validate_unit(
    unit: Any,
    *,
    line_number: int,
    unit_index: int,
    mode: ValidationMode,
    seen_unit_ids: set[str],
) -> list[ValidationIssue]:
    issues: list[ValidationIssue] = []
    prefix = f"units[{unit_index}]"
    if not isinstance(unit, dict):
        issues.append(
            ValidationIssue(
                line=line_number,
                path=prefix,
                code="invalid_unit_type",
                message="Each unit entry must be a JSON object",
            )
        )
        return issues

    unit_obj = cast(JsonDict, unit)
    allowed = _ALLOWED_OUTPUT_UNIT_KEYS if mode == "output" else _ALLOWED_INPUT_UNIT_KEYS
    required = _REQUIRED_OUTPUT_UNIT_KEYS if mode == "output" else _REQUIRED_INPUT_UNIT_KEYS

    for key in sorted(unit_obj):
        if key not in allowed:
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path=f"{prefix}.{key}",
                    code="unknown_property",
                    message=f"Unknown unit property `{key}` (additionalProperties is false)",
                )
            )

    for key in sorted(required):
        if key not in unit_obj:
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path=f"{prefix}.{key}",
                    code="missing_required_property",
                    message=f"Missing required unit property `{key}`",
                )
            )

    unit_id = unit_obj.get("unit_id")
    if "unit_id" in unit_obj:
        if not isinstance(unit_id, str) or not unit_id.strip():
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path=f"{prefix}.unit_id",
                    code="invalid_unit_id",
                    message="`unit_id` must be a non-empty non-whitespace string",
                )
            )
        elif unit_id in seen_unit_ids:
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path=f"{prefix}.unit_id",
                    code="duplicate_unit_id",
                    message=f"Duplicate `unit_id` `{unit_id}` within group",
                )
            )
        else:
            seen_unit_ids.add(unit_id)

    if "role" in unit_obj:
        role = unit_obj["role"]
        if not isinstance(role, str) or role not in UNIT_ROLE_SET:
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path=f"{prefix}.role",
                    code="invalid_unit_role",
                    message=f"`role` must be one of: {', '.join(UNIT_ROLES)}",
                )
            )

    if "text" in unit_obj and not isinstance(unit_obj["text"], str):
        issues.append(
            ValidationIssue(
                line=line_number,
                path=f"{prefix}.text",
                code="invalid_text_type",
                message="`text` must be a string",
            )
        )

    if "meta" in unit_obj and not isinstance(unit_obj["meta"], dict):
        issues.append(
            ValidationIssue(
                line=line_number,
                path=f"{prefix}.meta",
                code="invalid_meta_type",
                message="`meta` must be a JSON object",
            )
        )

    if mode == "output":
        if "translation" in unit_obj and not isinstance(unit_obj["translation"], str):
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path=f"{prefix}.translation",
                    code="invalid_translation_type",
                    message="`translation` must be a string",
                )
            )
        if "status" in unit_obj:
            status = unit_obj["status"]
            if not isinstance(status, str) or status not in UNIT_STATUS_SET:
                issues.append(
                    ValidationIssue(
                        line=line_number,
                        path=f"{prefix}.status",
                        code="invalid_unit_status",
                        message=f"`status` must be one of: {', '.join(UNIT_STATUSES)}",
                    )
                )
        if "review_flags" in unit_obj:
            raw_flags = unit_obj["review_flags"]
            if not isinstance(raw_flags, list):
                issues.append(
                    ValidationIssue(
                        line=line_number,
                        path=f"{prefix}.review_flags",
                        code="invalid_review_flags",
                        message="`review_flags` must be an array of strings",
                    )
                )
            else:
                flags = cast(list[Any], raw_flags)
                if not all(isinstance(item, str) for item in flags):
                    issues.append(
                        ValidationIssue(
                            line=line_number,
                            path=f"{prefix}.review_flags",
                            code="invalid_review_flags",
                            message="`review_flags` must be an array of strings",
                        )
                    )

    return issues


def validate_jsonl_text(
    text: str,
    *,
    input_label: str,
    mode: ValidationMode = "input",
) -> ValidationReport:
    """Validate raw JSONL text against ATT 2.0 Spec §4.3 & IR constraints."""

    issues: list[ValidationIssue] = []
    if text.startswith("\ufeff"):
        issues.append(
            ValidationIssue(
                line=1,
                path="$",
                code="utf8_bom_forbidden",
                message="UTF-8 BOM is not permitted; file must be strict UTF-8 without BOM",
            )
        )
        return ValidationReport(
            input_path=input_label,
            mode=mode,
            valid=False,
            line_count=0,
            group_count=0,
            unit_count=0,
            issues=tuple(issues),
        )

    lines = _split_jsonl_lines(text)
    if not lines:
        issues.append(
            ValidationIssue(
                line=1,
                path="$",
                code="empty_file",
                message="JSONL file must contain at least one group record",
            )
        )
        return ValidationReport(
            input_path=input_label,
            mode=mode,
            valid=False,
            line_count=0,
            group_count=0,
            unit_count=0,
            issues=tuple(issues),
        )

    seen_groups: set[tuple[str, str]] = set()
    group_count = 0
    unit_count = 0

    for line_number, raw_line in enumerate(lines, start=1):
        if not raw_line.strip():
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path="$",
                    code="blank_line",
                    message="Blank lines are not permitted inside JSONL files",
                )
            )
            continue

        try:
            parsed = _parse_json_line(raw_line)
        except ValueError as err:
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path="$",
                    code="invalid_json",
                    message=f"Invalid JSON on line {line_number}: {err}",
                )
            )
            continue

        if not isinstance(parsed, dict):
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path="$",
                    code="invalid_group_type",
                    message="Each JSONL line must be a JSON object",
                )
            )
            continue

        group_obj = cast(JsonDict, parsed)
        group_count += 1

        for key in sorted(group_obj):
            if key not in _ALLOWED_GROUP_KEYS:
                issues.append(
                    ValidationIssue(
                        line=line_number,
                        path=key,
                        code="unknown_property",
                        message=f"Unknown group property `{key}` (additionalProperties is false)",
                    )
                )

        for key in sorted(_REQUIRED_GROUP_KEYS):
            if key not in group_obj:
                issues.append(
                    ValidationIssue(
                        line=line_number,
                        path=key,
                        code="missing_required_property",
                        message=f"Missing required group property `{key}`",
                    )
                )

        scope_val = group_obj.get("scope")
        group_id_val = group_obj.get("group_id")

        if "scope" in group_obj and (not isinstance(scope_val, str) or not scope_val.strip()):
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path="scope",
                    code="invalid_scope",
                    message="`scope` must be a non-empty non-whitespace string",
                )
            )

        if "group_id" in group_obj and (not isinstance(group_id_val, str) or not group_id_val.strip()):
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path="group_id",
                    code="invalid_group_id",
                    message="`group_id` must be a non-empty non-whitespace string",
                )
            )

        if (
            isinstance(scope_val, str)
            and scope_val.strip()
            and isinstance(group_id_val, str)
            and group_id_val.strip()
        ):
            pair = (scope_val, group_id_val)
            if pair in seen_groups:
                issues.append(
                    ValidationIssue(
                        line=line_number,
                        path="group_id",
                        code="duplicate_group_id",
                        message=f"Duplicate `(scope, group_id)` pair ({scope_val!r}, {group_id_val!r})",
                    )
                )
            else:
                seen_groups.add(pair)

        if "scope_title" in group_obj and not isinstance(group_obj["scope_title"], str):
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path="scope_title",
                    code="invalid_scope_title",
                    message="`scope_title` must be a string",
                )
            )

        if "context_note" in group_obj and not isinstance(group_obj["context_note"], str):
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path="context_note",
                    code="invalid_context_note",
                    message="`context_note` must be a string",
                )
            )

        if "metadata" in group_obj and not isinstance(group_obj["metadata"], dict):
            issues.append(
                ValidationIssue(
                    line=line_number,
                    path="metadata",
                    code="invalid_metadata",
                    message="`metadata` must be a JSON object",
                )
            )

        if "kind" in group_obj:
            kind_val = group_obj["kind"]
            if not isinstance(kind_val, str) or kind_val not in GROUP_KIND_SET:
                issues.append(
                    ValidationIssue(
                        line=line_number,
                        path="kind",
                        code="invalid_group_kind",
                        message=f"`kind` must be one of: {', '.join(GROUP_KINDS)}",
                    )
                )

        if "units" in group_obj:
            raw_units = group_obj["units"]
            if not isinstance(raw_units, list):
                issues.append(
                    ValidationIssue(
                        line=line_number,
                        path="units",
                        code="invalid_units",
                        message="`units` must be a non-empty array",
                    )
                )
            else:
                units_val = cast(list[Any], raw_units)
                if len(units_val) < 1:
                    issues.append(
                        ValidationIssue(
                            line=line_number,
                            path="units",
                            code="invalid_units",
                            message="`units` must be a non-empty array",
                        )
                    )
                else:
                    seen_unit_ids: set[str] = set()
                    for unit_index, unit in enumerate(units_val):
                        unit_count += 1
                        issues.extend(
                            _validate_unit(
                                unit,
                                line_number=line_number,
                                unit_index=unit_index,
                                mode=mode,
                                seen_unit_ids=seen_unit_ids,
                            )
                        )

    return ValidationReport(
        input_path=input_label,
        mode=mode,
        valid=not issues,
        line_count=len(lines),
        group_count=group_count,
        unit_count=unit_count,
        issues=tuple(issues),
    )


def validate_jsonl_file(path: Path, *, mode: ValidationMode = "input") -> ValidationReport:
    """Read a JSONL file from disk and validate it."""

    if not path.exists():
        raise CliError(EXIT_FATAL, "input_not_found", f"Input file does not exist: {path}")
    if not path.is_file():
        raise CliError(EXIT_FATAL, "input_not_file", f"Input path is not a regular file: {path}")
    try:
        raw_bytes = path.read_bytes()
    except OSError as err:
        raise CliError(EXIT_FATAL, "io_read_error", f"Failed to read `{path}`: {err}") from err
    try:
        text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as err:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_utf8",
            f"Input file `{path}` is not valid UTF-8: {err}",
        ) from err
    return validate_jsonl_text(text, input_label=str(path), mode=mode)


def build_scaffold_records(*, scope: str, kind: str) -> list[JsonDict]:
    """Generate Spec §4.3 compliant input JSONL group objects for the given kind."""

    if not scope.strip():
        raise CliError(
            EXIT_VALIDATION,
            "invalid_scope",
            "`--scope` must be a non-empty non-whitespace string",
        )
    if kind not in GROUP_KIND_SET:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_group_kind",
            f"`--kind` must be one of: {', '.join(GROUP_KINDS)}",
        )

    if kind == "dialogue":
        return [
            {
                "scope": scope,
                "scope_title": "Chapter 01",
                "group_id": "dialogue-001",
                "kind": "dialogue",
                "context_note": "Character conversation example",
                "units": [
                    {"unit_id": "speaker", "role": "speaker", "text": "アリス"},
                    {
                        "unit_id": "body",
                        "role": "body",
                        "text": "こんにちは。\n一緒に行きませんか\uff1f",
                    },
                ],
            }
        ]
    if kind == "choice":
        return [
            {
                "scope": scope,
                "group_id": "choice-001",
                "kind": "choice",
                "units": [
                    {"unit_id": "prompt", "role": "prompt", "text": "一緒に行きますか\uff1f"},
                    {"unit_id": "c0", "role": "choice", "text": "はい"},
                    {"unit_id": "c1", "role": "choice", "text": "いいえ"},
                ],
            }
        ]
    if kind == "database":
        return [
            {
                "scope": scope,
                "group_id": "item-001",
                "kind": "database",
                "units": [
                    {"unit_id": "name", "role": "name", "text": "ポーション"},
                    {"unit_id": "desc", "role": "description", "text": "HPを少し回復する薬。"},
                ],
            }
        ]
    if kind == "system":
        return [
            {
                "scope": scope,
                "group_id": "system-001",
                "kind": "system",
                "units": [
                    {"unit_id": "title", "role": "title", "text": "新しい冒険"},
                    {"unit_id": "term_hp", "role": "term", "text": "体力"},
                ],
            }
        ]
    if kind == "ui":
        return [
            {
                "scope": scope,
                "group_id": "ui-001",
                "kind": "ui",
                "units": [
                    {"unit_id": "btn_save", "role": "label", "text": "セーブ"},
                    {"unit_id": "btn_load", "role": "label", "text": "ロード"},
                ],
            }
        ]
    if kind in {"narration", "scrolling"}:
        return [
            {
                "scope": scope,
                "group_id": f"{kind}-001",
                "kind": kind,
                "units": [
                    {
                        "unit_id": "body",
                        "role": "body",
                        "text": "静かな夜が更けていく。",
                    }
                ],
            }
        ]
    if kind == "plugin":
        return [
            {
                "scope": scope,
                "group_id": "plugin-001",
                "kind": "plugin",
                "units": [{"unit_id": "msg", "role": "message", "text": "新しいクエストを受注しました。"}],
            }
        ]
    return [
        {
            "scope": scope,
            "group_id": f"{kind}-001",
            "kind": kind,
            "units": [{"unit_id": "u0", "role": "text", "text": "サンプルテキスト"}],
        }
    ]


def _atomic_write_text(path: Path, content: str) -> None:
    if path.exists() and path.is_dir():
        raise CliError(EXIT_FATAL, "io_write_error", f"Target output path is a directory: {path}")
    tmp_path: Path | None = None
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        try:
            with tempfile.NamedTemporaryFile(
                mode="w",
                encoding="utf-8",
                newline="\n",
                dir=path.parent,
                prefix=f".{path.name}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                tmp_path = Path(handle.name)
                handle.write(content)
            tmp_path.replace(path)
        except BaseException:
            if tmp_path is not None:
                with contextlib.suppress(OSError):
                    tmp_path.unlink(missing_ok=True)
            raise
    except OSError as err:
        raise CliError(EXIT_FATAL, "io_write_error", f"Failed to write `{path}`: {err}") from err


def write_scaffold_file(*, out_path: Path, scope: str, kind: str) -> JsonDict:
    records = build_scaffold_records(scope=scope, kind=kind)
    payload = "\n".join(json.dumps(record, ensure_ascii=False) for record in records) + "\n"
    _atomic_write_text(out_path, payload)
    unit_total = sum(len(record["units"]) for record in records)
    return {
        "out": str(out_path),
        "scope": scope,
        "kind": kind,
        "groups": len(records),
        "units": unit_total,
    }


def _emit_json(
    *,
    ok: bool,
    command: str,
    exit_code: int,
    data: JsonDict,
    warnings: list[str] | None = None,
    error: JsonDict | None = None,
) -> None:
    envelope: JsonDict = {
        "ok": ok,
        "command": command,
        "exit_code": exit_code,
        "data": data,
        "warnings": warnings or [],
        "error": error,
    }
    sys.stdout.write(json.dumps(envelope, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def _detect_command_from_argv(argv: Sequence[str]) -> str:
    for token in argv:
        if token in {"validate", "scaffold"}:
            return token
    return "jsonl_tool"


def _build_parser() -> _JsonAwareArgumentParser:
    parser = _JsonAwareArgumentParser(
        prog="jsonl_tool.py",
        description="Stateless ATT 2.0 JSONL contract validator and scaffold generator.",
    )
    subparsers = parser.add_subparsers(dest="command", required=True, parser_class=_JsonAwareArgumentParser)

    validate_parser = subparsers.add_parser(
        "validate",
        help="Validate a JSONL file against ATT 2.0 Spec §4.3",
    )
    validate_parser.add_argument("--input", required=True, help="Path to the JSONL file to validate")
    validate_parser.add_argument(
        "--mode",
        choices=("input", "output"),
        default="input",
        help="Schema mode: `input` or `output` (default: input)",
    )
    validate_parser.add_argument("--json", action="store_true", help="Emit machine-readable JSON to stdout")

    scaffold_parser = subparsers.add_parser(
        "scaffold",
        help="Generate a valid ATT 2.0 input JSONL scaffold",
    )
    scaffold_parser.add_argument("--out", required=True, help="Destination JSONL file path")
    scaffold_parser.add_argument(
        "--scope",
        default="chapter-01.ks",
        help="Scope key (default: chapter-01.ks)",
    )
    scaffold_parser.add_argument(
        "--kind",
        default="dialogue",
        help=f"GroupKind ({', '.join(GROUP_KINDS)}; default: dialogue)",
    )
    scaffold_parser.add_argument("--json", action="store_true", help="Emit machine-readable JSON to stdout")

    return parser


def main(argv: Sequence[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    json_requested = "--json" in raw_argv
    command_hint = _detect_command_from_argv(raw_argv)

    def _handle_sigint(_signum: int, _frame: Any) -> NoReturn:
        raise KeyboardInterrupt

    previous_handler = signal.getsignal(signal.SIGINT)
    signal.signal(signal.SIGINT, _handle_sigint)
    try:
        parser = _build_parser()
        args = parser.parse_args(raw_argv)
        command = str(args.command)
        use_json = bool(args.json)

        if command == "validate":
            report = validate_jsonl_file(Path(args.input), mode=args.mode)
            data: JsonDict = {
                "input": report.input_path,
                "mode": report.mode,
                "valid": report.valid,
                "line_count": report.line_count,
                "group_count": report.group_count,
                "unit_count": report.unit_count,
                "issues": [asdict(issue) for issue in report.issues],
            }
            if report.valid:
                if use_json:
                    _emit_json(ok=True, command="validate", exit_code=EXIT_SUCCESS, data=data)
                else:
                    print(
                        f"OK: `{report.input_path}` ({report.mode}) — "
                        f"{report.group_count} group(s), {report.unit_count} unit(s)"
                    )
                return EXIT_SUCCESS

            first_issue = report.issues[0]
            err_msg = (
                f"{len(report.issues)} validation error(s); "
                f"first at line {first_issue.line}: {first_issue.message}"
            )
            if use_json:
                _emit_json(
                    ok=False,
                    command="validate",
                    exit_code=EXIT_VALIDATION,
                    data=data,
                    error={"code": "jsonl_validation_failed", "message": err_msg},
                )
            else:
                print(
                    f"INVALID: `{report.input_path}` ({len(report.issues)} issue(s))",
                    file=sys.stderr,
                )
                for issue in report.issues:
                    print(
                        f"  line {issue.line} [{issue.path}] ({issue.code}): {issue.message}",
                        file=sys.stderr,
                    )
            return EXIT_VALIDATION

        if command == "scaffold":
            summary = write_scaffold_file(out_path=Path(args.out), scope=args.scope, kind=args.kind)
            if use_json:
                _emit_json(ok=True, command="scaffold", exit_code=EXIT_SUCCESS, data=summary)
            else:
                print(
                    f"Generated `{summary['out']}` "
                    f"(scope={summary['scope']}, kind={summary['kind']}, "
                    f"groups={summary['groups']}, units={summary['units']})"
                )
            return EXIT_SUCCESS

        raise CliError(EXIT_VALIDATION, "unknown_command", f"Unsupported command: {command}")

    except KeyboardInterrupt:
        if json_requested:
            _emit_json(
                ok=False,
                command=command_hint,
                exit_code=EXIT_CANCELLED,
                data={},
                error={"code": "cancelled", "message": "Operation interrupted by SIGINT"},
            )
        else:
            print("Interrupted (SIGINT)", file=sys.stderr)
        return EXIT_CANCELLED

    except CliError as err:
        if json_requested:
            error_obj: JsonDict = {"code": err.code, "message": err.message}
            if err.details is not None:
                error_obj["details"] = err.details
            _emit_json(
                ok=False,
                command=command_hint,
                exit_code=err.exit_code,
                data={},
                error=error_obj,
            )
        else:
            print(f"Error [{err.code}]: {err.message}", file=sys.stderr)
        return err.exit_code

    except OSError as err:
        if json_requested:
            _emit_json(
                ok=False,
                command=command_hint,
                exit_code=EXIT_FATAL,
                data={},
                error={"code": "io_error", "message": str(err)},
            )
        else:
            print(f"Fatal IO error: {err}", file=sys.stderr)
        return EXIT_FATAL

    finally:
        signal.signal(signal.SIGINT, previous_handler)


if __name__ == "__main__":
    raise SystemExit(main())
