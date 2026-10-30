"""从 Survey 与 Rules manifest 独立重建 ATT Unit 投影。"""

from __future__ import annotations

import re
from collections import defaultdict
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import cast

from att_skill_tools import JsonValue, fail, read_json_object, validate_object_keys

from .rpg import actual_path
from .rpg_control_codes import PLAIN_TEXT, is_structural_blank
from .survey_identity import rule_key
from .survey_suggestions import requires_explicit_pattern


def read_rules_manifest(path: Path) -> list[dict[str, JsonValue]]:
    root = read_json_object(path, "rules-manifest.json")
    validate_object_keys(root, str(path), {"rules"})
    raw_rules = root.get("rules")
    if not isinstance(raw_rules, list):
        fail(str(path), "rules 不是 array", "使用同一次 survey finalize 生成的 rules-manifest.json")
    result: list[dict[str, JsonValue]] = []
    for number, raw in enumerate(raw_rules, start=1):
        if not isinstance(raw, dict):
            fail(str(path), f"第 {number} 项 Rules manifest 不是 object", "重新运行 survey finalize")
        item = dict(raw)
        validate_object_keys(
            item,
            f"{path} 第 {number} 项",
            {"rule_number", "rule", "candidate_ids", "locations", "expected_manual_ids", "targets"},
        )
        rule_number = item.get("rule_number")
        if not isinstance(rule_number, int) or isinstance(rule_number, bool) or rule_number != number:
            fail(str(path), f"第 {number} 项缺少连续自然 rule_number", "重新运行 survey finalize")
        for field in ("candidate_ids", "locations", "expected_manual_ids", "targets"):
            values = item.get(field)
            if (
                not isinstance(values, list)
                or any(not isinstance(value, str) or not value for value in values)
                or len(values) != len(set(cast(list[str], values)))
            ):
                fail(str(path), f"第 {number} 项 {field} 无效或重复", "重新运行 survey finalize")
        if not isinstance(item.get("rule"), dict) or not cast(list[JsonValue], item["candidate_ids"]):
            fail(str(path), f"第 {number} 项缺少 rule 或候选", "重新运行 survey finalize")
        result.append(item)
    return result


def _projection_row(
    manual_id: str,
    source_text: str,
    control_contract: Mapping[str, JsonValue],
    content_kind: str,
    location: Mapping[str, JsonValue],
    *,
    owner: str,
    rule_number: int | None = None,
) -> dict[str, JsonValue]:
    row: dict[str, JsonValue] = {
        "manual_id": manual_id,
        "source_text": source_text,
        "control_contract": dict(control_contract),
        "content_kind": content_kind,
        "source": cast(str, location["source"]),
        "candidate_id": cast(str, location["candidate_id"]),
        "owner": owner,
    }
    review_group_id = location.get("review_group_id")
    if isinstance(review_group_id, str):
        row["review_group_id"] = review_group_id
    if rule_number is not None:
        row["rule_number"] = rule_number
    return row


def project_builtin_units(
    locations: Sequence[Mapping[str, JsonValue]],
) -> list[dict[str, JsonValue]]:
    projection: list[dict[str, JsonValue]] = []
    for item in locations:
        if item.get("classification") != "builtin":
            continue
        manual_id = item.get("expected_manual_id")
        if not isinstance(manual_id, str):
            continue
        source_text = item.get("source_text")
        control_contract = item.get("control_contract")
        source = item.get("source")
        candidate_id = item.get("candidate_id")
        content_kind = item.get("content_kind")
        if (
            not isinstance(source_text, str)
            or not isinstance(control_contract, dict)
            or not isinstance(source, str)
            or not isinstance(candidate_id, str)
            or content_kind not in {"value", "lines"}
        ):
            fail("locations.jsonl", f"{manual_id} 缺少 Builtin 投影事实", "使用当前工具重新执行 scan")
        projection.append(
            _projection_row(
                manual_id,
                source_text,
                control_contract,
                cast(str, content_kind),
                item,
                owner="builtin",
            )
        )
    return projection


def _python_extract_pattern(pattern: str) -> re.Pattern[str]:
    candidate = re.sub(r"\(\?<([A-Za-z_][A-Za-z0-9_]*)>", r"(?P<\1>", pattern).replace(r"\z", r"\Z")
    try:
        return re.compile(candidate)
    except re.error as error:
        fail("rules-manifest.json", f"Rules pattern 无法由调查器投影：{error}", "重新运行 scan/finalize")


def _rule_control_contract(location: Mapping[str, JsonValue]) -> dict[str, JsonValue]:
    explicit = location.get("control_contract")
    return dict(explicit) if isinstance(explicit, dict) else PLAIN_TEXT.json()


def _rule_scope_index(
    locations_by_id: Mapping[str, Mapping[str, JsonValue]],
) -> dict[str, set[str]]:
    scopes: dict[str, set[str]] = defaultdict(set)
    for candidate_id, location in locations_by_id.items():
        if not isinstance(location.get("rule"), dict):
            continue
        source = cast(str, location["source"])
        physical_path = tuple(cast(list[str | int], location["json_path"]))
        if source.startswith("plugin:") and source.endswith(":parameters"):
            selector: dict[str, JsonValue] = {
                "plugin": source.removeprefix("plugin:").removesuffix(":parameters"),
                "path": actual_path(physical_path[2:]),
            }
        else:
            selector = {
                "file": Path(cast(str, location["physical_file"])).name,
                "path": actual_path(physical_path),
            }
        scopes[rule_key(selector)].add(candidate_id)
    return scopes


def project_rule_units(
    manifest: Sequence[Mapping[str, JsonValue]],
    locations_by_id: Mapping[str, Mapping[str, JsonValue]],
    *,
    validate_expected_manual_ids: bool = True,
) -> list[dict[str, JsonValue]]:
    projection: list[dict[str, JsonValue]] = []
    seen_candidates: set[str] = set()
    scopes = _rule_scope_index(locations_by_id)
    for manifest_item in manifest:
        rule = cast(dict[str, JsonValue], manifest_item["rule"])
        raw_candidate_ids = cast(list[JsonValue], manifest_item["candidate_ids"])
        rule_number = cast(int, manifest_item["rule_number"])
        selector = {key: value for key, value in rule.items() if key != "pattern"}
        if scopes.get(rule_key(selector)) != set(cast(list[str], raw_candidate_ids)):
            fail(
                "rules-manifest.json",
                f"第 {rule_number} 条 Rule 的实际来源范围与审核位置不一致",
                "重新运行 scan/finalize；生成规则只允许精确文件或插件路径，不得扩大到其他位置",
            )
        pattern = rule.get("pattern")
        if "pattern" in rule and (not isinstance(pattern, str) or not pattern.strip()):
            fail("rules-manifest.json", f"第 {rule_number} 条 pattern 无效", "填写非空正文捕获表达式")
        compiled = _python_extract_pattern(pattern) if isinstance(pattern, str) else None
        if compiled is not None and set(compiled.groupindex) != {"text"}:
            fail(
                "rules-manifest.json",
                f"第 {rule_number} 条 pattern 必须且只能包含 text 命名捕获",
                "修正 rules 审核决定的 pattern 后重新运行 finalize",
            )
        item_ids: list[str] = []
        item_locations: list[str] = []
        for raw_candidate_id in raw_candidate_ids:
            if not isinstance(raw_candidate_id, str) or raw_candidate_id not in locations_by_id:
                fail("rules-manifest.json", "Rules manifest 引用了未知位置", "重新运行 scan/finalize")
            if raw_candidate_id in seen_candidates:
                fail("rules-manifest.json", f"候选 {raw_candidate_id} 被多个 Rule 消费", "重新运行 finalize")
            seen_candidates.add(raw_candidate_id)
            item_ids.append(raw_candidate_id)
            location = locations_by_id[raw_candidate_id]
            natural_location = location.get("location")
            manual_id = location.get("expected_manual_id")
            source_text = location.get("source_text")
            if (
                not isinstance(natural_location, str)
                or not isinstance(manual_id, str)
                or not isinstance(source_text, str)
            ):
                fail("locations.jsonl", f"{raw_candidate_id} 缺少 Rules 投影事实", "重新运行 scan")
            item_locations.append(natural_location)
            if compiled is None:
                if requires_explicit_pattern(source_text):
                    fail(
                        "rules-manifest.json",
                        f"{natural_location} 含混合标签，不能按整串投影",
                        "在 rules 审核决定中明确填写正文 pattern 后重新运行 finalize",
                    )
                projected_texts = [source_text]
            else:
                projected_texts: list[str] = []
                for match in compiled.finditer(source_text):
                    start, end = match.span("text")
                    if not match.start() <= start < end <= match.end():
                        fail(
                            "rules-manifest.json",
                            f"第 {rule_number} 条 pattern 的 text 捕获为空或超出完整匹配",
                            "修正 rules 审核决定的 pattern 后重新运行 finalize",
                        )
                    text = match.group("text")
                    if not is_structural_blank(text):
                        projected_texts.append(text)
                if not projected_texts:
                    fail(
                        "rules-manifest.json",
                        f"第 {rule_number} 条不能投影 {manual_id}",
                        "来源或规则已不一致；重新运行 scan/finalize",
                    )
            contract = _rule_control_contract(location)
            for unit_index, projected_text in enumerate(projected_texts):
                projected_id = re.sub(r'text\[0\](?="?\Z)', f"text[{unit_index}]", manual_id)
                if projected_id == manual_id and unit_index != 0:
                    fail("locations.jsonl", f"{manual_id} 不能表达多个 Rules Unit", "重新运行 scan")
                projection.append(
                    _projection_row(
                        projected_id,
                        projected_text,
                        contract,
                        "value",
                        location,
                        owner="rules",
                        rule_number=rule_number,
                    )
                )
        if item_ids != cast(list[str], manifest_item["candidate_ids"]):
            raise AssertionError("Rules candidate 类型校验没有保持顺序")
        if item_locations != cast(list[str], manifest_item["locations"]):
            fail(
                "rules-manifest.json",
                f"第 {rule_number} 条 locations 与 Survey 不一致",
                "使用同一次 scan/finalize 的 Rules manifest",
            )
        expected_ids = sorted(
            cast(str, item["manual_id"]) for item in projection if item.get("rule_number") == rule_number
        )
        if validate_expected_manual_ids and expected_ids != cast(
            list[str], manifest_item["expected_manual_ids"]
        ):
            fail(
                "rules-manifest.json",
                f"第 {rule_number} 条 expected_manual_ids 与真实投影不一致",
                "重新运行 survey finalize",
            )
    return projection
