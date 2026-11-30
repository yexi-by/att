"""RPG Maker MV/MZ 无状态结构侦察脚本 (只读游戏目录, 不建库、不产出静态术语种子)。"""

from __future__ import annotations

import argparse
import contextlib
import json
import re
import signal
import sys
import tempfile
from collections import Counter
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal, NoReturn, cast

type EngineFlavor = Literal["mv", "mz"]
type JsonDict = dict[str, Any]

EXIT_SUCCESS = 0
EXIT_FATAL = 1
EXIT_VALIDATION = 2
EXIT_CANCELLED = 130

_STANDARD_DB_FILES: frozenset[str] = frozenset(
    {
        "Actors.json",
        "Animations.json",
        "Armors.json",
        "Classes.json",
        "CommonEvents.json",
        "Enemies.json",
        "Items.json",
        "MapInfos.json",
        "Skills.json",
        "States.json",
        "System.json",
        "Tilesets.json",
        "Troops.json",
        "Weapons.json",
    }
)
_MAP_FILE_RE = re.compile(r"^Map\d{3,}\.json$")
_PLUGINS_ASSIGN_RE = re.compile(r"\b(?:var|let|const)\s+\$plugins\s*=\s*(\[[\s\S]*\])\s*;?")
_CONTROL_CODE_ONLY_RE = re.compile(r"^(?:\s|\\[A-Za-z!.$|^><{}\\]+(?:\[[^\]]*\])?)+$")
_CJK_OR_KANA_RE = re.compile(r"[\u3040-\u30ff\u3400-\u9fff\uf900-\ufaff\uac00-\ud7af]")
_LATIN_WORDS_RE = re.compile(r"[A-Za-z]{2,}\s+[A-Za-z]{2,}")
_ASSET_OR_IDENT_RE = re.compile(
    r"^(?:[A-Za-z0-9_./\\-]+\.(?:png|jpg|jpeg|webp|ogg|m4a|wav|mp3|mp4|webm|json|js|css|ttf|otf|woff2?)"
    r"|#[0-9A-Fa-f]{3,8}"
    r"|rgba?\([^)]*\)"
    r"|-?\d+(?:\.\d+)?"
    r"|true|false|null"
    r"|[a-z][A-Za-z0-9_]*(?:_[A-Za-z0-9]+)+)$",
    re.IGNORECASE,
)
_SCRIPT_STRING_RE = re.compile(r"""(['"])((?:\\.|(?!\1)[^\\\r\n]){2,})\1""")

_TECHNICAL_KEY_EXACT: frozenset[str] = frozenset(
    {
        "align",
        "alpha",
        "anchor",
        "animationid",
        "bgm",
        "bgs",
        "blend",
        "blendmode",
        "code",
        "color",
        "commonevent",
        "commoneventid",
        "condition",
        "cursor",
        "enable",
        "enabled",
        "eval",
        "face",
        "faceindex",
        "facename",
        "file",
        "filename",
        "folder",
        "font",
        "fontface",
        "fontsize",
        "formula",
        "height",
        "icon",
        "iconindex",
        "id",
        "image",
        "img",
        "index",
        "key",
        "keycode",
        "layer",
        "me",
        "mode",
        "opacity",
        "origin",
        "padding",
        "pan",
        "path",
        "picture",
        "pitch",
        "position",
        "priority",
        "rect",
        "scale",
        "script",
        "se",
        "size",
        "sound",
        "speed",
        "sprite",
        "switch",
        "switchid",
        "symbol",
        "tone",
        "trigger",
        "type",
        "url",
        "var",
        "variable",
        "variableid",
        "visible",
        "volume",
        "width",
        "x",
        "y",
        "z",
    }
)
_TECHNICAL_KEY_SUFFIXES: tuple[str, ...] = (
    "switch",
    "switchid",
    "variable",
    "variableid",
    "commonevent",
    "commoneventid",
    "color",
    "opacity",
    "image",
    "picture",
    "filename",
    "fontsize",
    "width",
    "height",
    "volume",
    "pitch",
    "pan",
    "eval",
    "formula",
)

# MV 首行 401 常见说话人模式: (模式名称, 匹配正则, 建议写入 mv-dialogue.toml 的 PCRE2 正则)
_MV_SPEAKER_PATTERNS: tuple[tuple[str, re.Pattern[str], str], ...] = (
    (
        "backslash_name_tag",
        re.compile(r"^\\N<([^>\r\n]{1,32})>\s*$"),
        r"^\\N<(?<speaker>[^>\r\n]+)>\s*$",
    ),
    (
        "lenticular_brackets",
        re.compile(r"^\u3010([^\u3011\r\n]{1,32})\u3011\s*$"),
        r"^\u3010(?<speaker>[^\u3011\r\n]+)\u3011\s*$",
    ),
    (
        "square_brackets",
        re.compile(r"^\[([^\]\r\n]{1,32})\]\s*$"),
        r"^\[(?<speaker>[^\]\r\n]+)\]\s*$",
    ),
    (
        "angle_brackets",
        re.compile(r"^<([^>\r\n]{1,32})>\s*$"),
        r"^<(?<speaker>[^>\r\n]+)>\s*$",
    ),
)


class CliError(Exception):
    """映射到显式退出码的结构化 CLI 错误。"""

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


class _JsonAwareArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:
        raise CliError(EXIT_VALIDATION, "cli_validation_error", message)


@dataclass(frozen=True, slots=True)
class GameLayout:
    game_dir: Path
    content_root: Path
    data_dir: Path
    js_dir: Path
    flavor: EngineFlavor


@dataclass(slots=True)
class _PathBucket:
    count: int = 0
    sample: str = ""
    decode_json: bool = False

    def record(self, text: str, *, decode_json: bool = False) -> None:
        self.count += 1
        if decode_json:
            self.decode_json = True
        if not self.sample:
            self.sample = _truncate_sample(text)


def _truncate_sample(text: str, limit: int = 80) -> str:
    compact = " ".join(text.splitlines()).strip()
    if len(compact) <= limit:
        return compact
    return compact[: limit - 3] + "..."


def _is_technical_key(key: str) -> bool:
    norm = re.sub(r"[\s_-]+", "", key).lower()
    if norm in _TECHNICAL_KEY_EXACT:
        return True
    return any(norm.endswith(suffix) and len(norm) > len(suffix) for suffix in _TECHNICAL_KEY_SUFFIXES)


def _is_likely_natural_text(value: str) -> bool:
    stripped = value.strip()
    if not stripped or len(stripped) > 4000:
        return False
    if _CONTROL_CODE_ONLY_RE.match(stripped):
        return False
    if _ASSET_OR_IDENT_RE.match(stripped):
        return False
    if _CJK_OR_KANA_RE.search(stripped):
        return True
    return bool(_LATIN_WORDS_RE.search(stripped))


def _format_step(parent: str, key: str) -> str:
    if re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", key):
        return f"{parent}.{key}" if parent else key
    escaped = key.replace("\\", "\\\\").replace('"', '\\"')
    prefix = parent if parent else ""
    return f'{prefix}["{escaped}"]'


def _format_wildcard(parent: str) -> str:
    return f"{parent}[*]" if parent else "[*]"


def _try_parse_embedded_json(raw: str) -> Any | None:
    s = raw.strip()
    if len(s) < 2 or s[0] not in "{[":
        return None
    if (s[0] == "{" and s[-1] != "}") or (s[0] == "[" and s[-1] != "]"):
        return None
    try:
        parsed = json.loads(s)
    except json.JSONDecodeError:
        return None
    if isinstance(parsed, (dict, list)):
        return cast(Any, parsed)
    return None


def _detect_layout(game_dir: Path, requested_flavor: EngineFlavor | None) -> GameLayout:
    resolved = game_dir.resolve()
    if not resolved.exists() or not resolved.is_dir():
        raise CliError(
            EXIT_VALIDATION,
            "invalid_game_dir",
            f"游戏目录不存在或不是目录: {resolved}",
        )

    www_data = resolved / "www" / "data"
    root_data = resolved / "data"

    if (www_data / "System.json").is_file():
        content_root = resolved / "www"
        data_dir = www_data
        detected: EngineFlavor = "mv"
    elif (root_data / "System.json").is_file():
        content_root = resolved
        data_dir = root_data
        js_probe = content_root / "js"
        if (js_probe / "rmmz_core.js").is_file():
            detected = "mz"
        elif (js_probe / "rpg_core.js").is_file():
            detected = "mv"
        else:
            detected = requested_flavor or "mz"
    else:
        raise CliError(
            EXIT_VALIDATION,
            "system_json_not_found",
            f"在 `{resolved}` 下未找到 `data/System.json` 或 `www/data/System.json`",
        )

    flavor = requested_flavor or detected
    if requested_flavor == "mz" and content_root.name == "www":
        raise CliError(
            EXIT_VALIDATION,
            "flavor_layout_mismatch",
            f"指定了 `--flavor mz`, 但目录 `{resolved}` 为 MV 的 `www/data` 结构",
        )

    return GameLayout(
        game_dir=resolved,
        content_root=content_root,
        data_dir=data_dir,
        js_dir=content_root / "js",
        flavor=flavor,
    )


def _load_json_file(path: Path) -> Any:
    raw = path.read_text(encoding="utf-8-sig")
    try:
        return json.loads(raw)
    except json.JSONDecodeError as err:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_json",
            f"解析 JSON 失败 `{path.name}`: {err}",
        ) from err


def _walk_json_for_text(
    node: Any,
    path: str,
    buckets: dict[str, _PathBucket],
    *,
    allow_embedded_json: bool,
    via_decoded: bool,
    skip_technical_keys: bool,
    depth: int = 0,
) -> None:
    if depth > 12:
        return
    if isinstance(node, dict):
        for raw_key, val in cast(dict[str, Any], node).items():
            if skip_technical_keys and _is_technical_key(raw_key):
                continue
            child_path = _format_step(path, raw_key)
            _walk_json_for_text(
                val,
                child_path,
                buckets,
                allow_embedded_json=allow_embedded_json,
                via_decoded=via_decoded,
                skip_technical_keys=skip_technical_keys,
                depth=depth + 1,
            )
    elif isinstance(node, list):
        child_path = _format_wildcard(path)
        for item in cast(list[Any], node):
            _walk_json_for_text(
                item,
                child_path,
                buckets,
                allow_embedded_json=allow_embedded_json,
                via_decoded=via_decoded,
                skip_technical_keys=skip_technical_keys,
                depth=depth + 1,
            )
    elif isinstance(node, str):
        if allow_embedded_json:
            embedded = _try_parse_embedded_json(node)
            if embedded is not None:
                _walk_json_for_text(
                    embedded,
                    path,
                    buckets,
                    allow_embedded_json=True,
                    via_decoded=True,
                    skip_technical_keys=skip_technical_keys,
                    depth=depth + 1,
                )
                return
        if path and _is_likely_natural_text(node):
            bucket = buckets.setdefault(path, _PathBucket())
            bucket.record(node, decode_json=via_decoded)


def _scan_custom_data_files(data_dir: Path) -> list[JsonDict]:
    results: list[JsonDict] = []
    for json_path in sorted(data_dir.glob("*.json")):
        name = json_path.name
        if name in _STANDARD_DB_FILES or _MAP_FILE_RE.match(name):
            continue
        try:
            payload = _load_json_file(json_path)
        except CliError:
            results.append({"file": name, "parse_error": True, "candidates": []})
            continue
        buckets: dict[str, _PathBucket] = {}
        _walk_json_for_text(
            payload,
            "",
            buckets,
            allow_embedded_json=True,
            via_decoded=False,
            skip_technical_keys=True,
        )
        candidates = [
            {
                "path": path,
                "decode_json": bucket.decode_json,
                "count": bucket.count,
                "sample": bucket.sample,
            }
            for path, bucket in sorted(buckets.items(), key=lambda kv: (-kv[1].count, kv[0]))
        ]
        results.append({"file": name, "parse_error": False, "candidates": candidates})
    return results


def _strip_js_comments_outside_strings(source: str) -> str:
    out: list[str] = []
    i = 0
    n = len(source)
    in_str: str | None = None
    while i < n:
        ch = source[i]
        if in_str is not None:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(source[i + 1])
                i += 2
                continue
            if ch == in_str:
                in_str = None
            i += 1
            continue
        if ch in {'"', "'"}:
            in_str = ch
            out.append(ch)
            i += 1
            continue
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            i += 2
            while i < n and source[i] != "\n":
                i += 1
            continue
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            i += 2
            while i + 1 < n and not (source[i] == "*" and source[i + 1] == "/"):
                i += 1
            i += 2
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _scan_plugins_js(js_dir: Path) -> JsonDict:
    plugins_path = js_dir / "plugins.js"
    if not plugins_path.is_file():
        return {
            "exists": False,
            "total_plugins": 0,
            "active_plugins": 0,
            "candidates": [],
        }

    raw = plugins_path.read_text(encoding="utf-8-sig")
    cleaned = _strip_js_comments_outside_strings(raw)
    match = _PLUGINS_ASSIGN_RE.search(cleaned)
    if not match:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"无法从 `{plugins_path}` 解析 `var $plugins = [...]` 数组",
        )
    try:
        entries = json.loads(match.group(1))
    except json.JSONDecodeError as err:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"`plugins.js` 中的 `$plugins` JSON 解析失败: {err}",
        ) from err
    if not isinstance(entries, list):
        raise CliError(EXIT_VALIDATION, "invalid_plugins_js", "`$plugins` 顶层必须是数组")

    active_count = 0
    candidates: list[JsonDict] = []
    for entry in cast(list[Any], entries):
        if not isinstance(entry, dict):
            continue
        entry_dict = cast(JsonDict, entry)
        if entry_dict.get("status") is not True:
            continue
        active_count += 1
        plugin_name = str(entry_dict.get("name", "")).strip()
        params = entry_dict.get("parameters")
        if not plugin_name or not isinstance(params, dict):
            continue
        buckets: dict[str, _PathBucket] = {}
        _walk_json_for_text(
            params,
            "",
            buckets,
            allow_embedded_json=True,
            via_decoded=False,
            skip_technical_keys=True,
        )
        for path, bucket in sorted(buckets.items(), key=lambda kv: (-kv[1].count, kv[0])):
            candidates.append(
                {
                    "plugin": plugin_name,
                    "path": path,
                    "decode_json": bucket.decode_json,
                    "count": bucket.count,
                    "sample": bucket.sample,
                }
            )

    return {
        "exists": True,
        "total_plugins": len(cast(list[Any], entries)),
        "active_plugins": active_count,
        "candidates": candidates,
    }


def _iter_event_command_lists(data_dir: Path) -> list[tuple[str, list[JsonDict]]]:
    lists: list[tuple[str, list[JsonDict]]] = []

    for map_path in sorted(data_dir.glob("Map*.json")):
        if not _MAP_FILE_RE.match(map_path.name):
            continue
        payload = _load_json_file(map_path)
        if not isinstance(payload, dict):
            continue
        events = cast(JsonDict, payload).get("events")
        if not isinstance(events, list):
            continue
        for ev in cast(list[Any], events):
            if not isinstance(ev, dict):
                continue
            pages = cast(JsonDict, ev).get("pages")
            if not isinstance(pages, list):
                continue
            for page in cast(list[Any], pages):
                if isinstance(page, dict) and isinstance(cast(JsonDict, page).get("list"), list):
                    cmd_list = [
                        cast(JsonDict, c)
                        for c in cast(list[Any], cast(JsonDict, page)["list"])
                        if isinstance(c, dict)
                    ]
                    lists.append((map_path.name, cmd_list))

    common_path = data_dir / "CommonEvents.json"
    if common_path.is_file():
        payload = _load_json_file(common_path)
        if isinstance(payload, list):
            for ce in cast(list[Any], payload):
                if isinstance(ce, dict) and isinstance(cast(JsonDict, ce).get("list"), list):
                    cmd_list = [
                        cast(JsonDict, c)
                        for c in cast(list[Any], cast(JsonDict, ce)["list"])
                        if isinstance(c, dict)
                    ]
                    lists.append((common_path.name, cmd_list))

    troops_path = data_dir / "Troops.json"
    if troops_path.is_file():
        payload = _load_json_file(troops_path)
        if isinstance(payload, list):
            for troop in cast(list[Any], payload):
                if not isinstance(troop, dict):
                    continue
                pages = cast(JsonDict, troop).get("pages")
                if not isinstance(pages, list):
                    continue
                for page in cast(list[Any], pages):
                    if isinstance(page, dict) and isinstance(cast(JsonDict, page).get("list"), list):
                        cmd_list = [
                            cast(JsonDict, c)
                            for c in cast(list[Any], cast(JsonDict, page)["list"])
                            if isinstance(c, dict)
                        ]
                        lists.append((troops_path.name, cmd_list))

    return lists


def _scan_events(data_dir: Path) -> JsonDict:
    cmd356_counts: Counter[str] = Counter()
    cmd356_samples: dict[str, str] = {}
    cmd357_buckets: dict[tuple[str, str, str], _PathBucket] = {}
    comment_count = 0
    comment_samples: list[str] = []
    script_count = 0
    script_samples: list[str] = []
    mv_speaker_counts: Counter[str] = Counter()
    mv_speaker_samples: dict[str, str] = {}
    mv_speaker_regex: dict[str, str] = {name: pcre for name, _, pcre in _MV_SPEAKER_PATTERNS}

    for _file_name, cmds in _iter_event_command_lists(data_dir):
        idx = 0
        total = len(cmds)
        while idx < total:
            cmd = cmds[idx]
            code = cmd.get("code")
            params = cmd.get("parameters")
            if not isinstance(params, list):
                idx += 1
                continue
            params_list = cast(list[Any], params)

            if code == 356 and params_list and isinstance(params_list[0], str):
                text = params_list[0].strip()
                if text:
                    head = text.split(None, 1)[0]
                    cmd356_counts[head] += 1
                    cmd356_samples.setdefault(head, _truncate_sample(text))
            elif code == 357 and len(params_list) >= 4:
                plugin_name = str(params_list[0]).strip()
                command_name = str(params_list[1]).strip()
                args_obj = params_list[3]
                if plugin_name and command_name and isinstance(args_obj, dict):
                    local_buckets: dict[str, _PathBucket] = {}
                    _walk_json_for_text(
                        args_obj,
                        "",
                        local_buckets,
                        allow_embedded_json=True,
                        via_decoded=False,
                        skip_technical_keys=True,
                    )
                    for arg_path, bucket in local_buckets.items():
                        key = (plugin_name, command_name, arg_path)
                        target = cmd357_buckets.setdefault(key, _PathBucket())
                        target.count += bucket.count
                        if bucket.decode_json:
                            target.decode_json = True
                        if not target.sample:
                            target.sample = bucket.sample
            elif code in {108, 408} and params_list and isinstance(params_list[0], str):
                text = params_list[0].strip()
                if text and _is_likely_natural_text(text):
                    comment_count += 1
                    if len(comment_samples) < 8:
                        comment_samples.append(_truncate_sample(text))
            elif code in {355, 655} and params_list and isinstance(params_list[0], str):
                line = params_list[0]
                for str_match in _SCRIPT_STRING_RE.finditer(line):
                    literal = str_match.group(2)
                    if _is_likely_natural_text(literal):
                        script_count += 1
                        if len(script_samples) < 8:
                            script_samples.append(_truncate_sample(line))
                        break
            elif code == 101 and idx + 1 < total:
                next_cmd = cmds[idx + 1]
                next_params = next_cmd.get("parameters")
                if (
                    next_cmd.get("code") == 401
                    and isinstance(next_params, list)
                    and next_params
                    and isinstance(next_params[0], str)
                ):
                    first_line = next_params[0].strip()
                    for pattern_name, regex, _pcre in _MV_SPEAKER_PATTERNS:
                        if regex.match(first_line):
                            mv_speaker_counts[pattern_name] += 1
                            mv_speaker_samples.setdefault(pattern_name, _truncate_sample(first_line))
                            break
            idx += 1

    cmd356_list = [
        {"command": head, "count": cnt, "sample": cmd356_samples[head]}
        for head, cnt in cmd356_counts.most_common()
    ]
    cmd357_list = [
        {
            "plugin": plugin_name,
            "command": command_name,
            "path": arg_path,
            "decode_json": bucket.decode_json,
            "count": bucket.count,
            "sample": bucket.sample,
        }
        for (plugin_name, command_name, arg_path), bucket in sorted(
            cmd357_buckets.items(), key=lambda kv: (-kv[1].count, kv[0])
        )
    ]
    mv_speaker_list = [
        {
            "pattern_name": name,
            "count": cnt,
            "sample": mv_speaker_samples[name],
            "suggested_mv_dialogue_pattern": mv_speaker_regex[name],
        }
        for name, cnt in mv_speaker_counts.most_common()
    ]

    return {
        "plugin_commands_356": cmd356_list,
        "plugin_commands_357": cmd357_list,
        "comment_natural_text_count": comment_count,
        "comment_samples": comment_samples,
        "script_literal_text_count": script_count,
        "script_samples": script_samples,
        "mv_first_line_speaker_patterns": mv_speaker_list,
    }


def _toml_quote(value: str) -> str:
    escaped = value.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def _render_rules_seed_toml(report: JsonDict) -> str:
    lines: list[str] = [
        "# ATT 2.0 RPG Maker 提取规则侦察脚手架 (extract-rules.toml, version = 2)",
        "# 由 scripts/inspect_rpg_maker.py 只读生成; 候选项默认注释, 需结合插件 JS 核对。",
        "# 启用下方任意 `[[rule]]` 条目时, 请同时删除或注释本行的 `rule = []`。",
        "version = 2",
        "rule = []",
        "",
    ]

    custom_files = cast(list[JsonDict], report["custom_data_files"])
    if any(cast(list[Any], item["candidates"]) for item in custom_files):
        lines.append("# === 1. 自定义 data/*.json 候选路径 ===")
        for item in custom_files:
            file_name = str(item["file"])
            for cand in cast(list[JsonDict], item["candidates"]):
                lines.append(f"# 出现 {cand['count']} 次 | 样例: {cand['sample']}")
                lines.append("# [[rule]]")
                lines.append(f"# file = {_toml_quote(file_name)}")
                lines.append(f"# path = {_toml_quote(str(cand['path']))}")
                if cand["decode_json"]:
                    lines.append("# decode_json = true")
                lines.append('# kind = "database"')
                lines.append('# role = "text"')
                lines.append("")

    plugins_section = cast(JsonDict, report["plugins_js"])
    plugin_cands = cast(list[JsonDict], plugins_section["candidates"])
    if plugin_cands:
        lines.append("# === 2. 活动 js/plugins.js 参数候选路径 ===")
        for cand in plugin_cands:
            lines.append(f"# 出现 {cand['count']} 次 | 样例: {cand['sample']}")
            lines.append("# [[rule]]")
            lines.append(f"# plugin = {_toml_quote(str(cand['plugin']))}")
            lines.append(f"# path = {_toml_quote(str(cand['path']))}")
            if cand["decode_json"]:
                lines.append("# decode_json = true")
            lines.append('# kind = "plugin"')
            lines.append('# role = "text"')
            lines.append("")

    events_section = cast(JsonDict, report["events"])
    cmd357 = cast(list[JsonDict], events_section["plugin_commands_357"])
    if cmd357:
        lines.append("# === 3. MZ 插件指令 (code = 357, parameter = 3) 候选路径 ===")
        for cand in cmd357:
            lines.append(
                f"# 插件 {cand['plugin']} / 指令 {cand['command']} "
                f"| 出现 {cand['count']} 次 | 样例: {cand['sample']}"
            )
            lines.append("# [[rule]]")
            lines.append("# code = 357")
            lines.append("# parameter = 3")
            lines.append(f"# path = {_toml_quote(str(cand['path']))}")
            if cand["decode_json"]:
                lines.append("# decode_json = true")
            lines.append('# kind = "plugin"')
            lines.append('# role = "text"')
            lines.append("")

    cmd356 = cast(list[JsonDict], events_section["plugin_commands_356"])
    if cmd356:
        lines.append("# === 4. MV 插件指令 (code = 356, parameter = 0) 候选前缀 ===")
        for cand in cmd356[:20]:
            cmd_head = str(cand["command"])
            lines.append(f"# 出现 {cand['count']} 次 | 样例: {cand['sample']}")
            lines.append("# [[rule]]")
            lines.append("# code = 356")
            lines.append("# parameter = 0")
            lines.append(f"# pattern = {_toml_quote(f'^{re.escape(cmd_head)}\\s+(?<text>.+)$')}")
            lines.append('# kind = "plugin"')
            lines.append('# role = "text"')
            lines.append("")

    mv_speakers = cast(list[JsonDict], events_section["mv_first_line_speaker_patterns"])
    if mv_speakers:
        lines.append(
            "# === 5. MV 首行 401 说话人候选 (请单独写入 mv-dialogue.toml, 勿混入 extract-rules.toml) ==="
        )
        for sp in mv_speakers:
            lines.append(
                f"# 模式 {sp['pattern_name']} (出现 {sp['count']} 次, 样例: {sp['sample']}): "
                f"pattern = {_toml_quote(str(sp['suggested_mv_dialogue_pattern']))}"
            )
        lines.append("")

    return "\n".join(lines)


def _atomic_write_text(path: Path, content: str) -> None:
    resolved = path.resolve()
    resolved.parent.mkdir(parents=True, exist_ok=True)
    tmp_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            newline="\n",
            dir=resolved.parent,
            prefix=f".{resolved.name}.",
            suffix=".tmp",
            delete=False,
        ) as handle:
            handle.write(content)
            tmp_path = Path(handle.name)
        tmp_path.replace(resolved)
    except BaseException:
        if tmp_path is not None:
            with contextlib.suppress(OSError):
                tmp_path.unlink()
        raise


def inspect_rpg_maker(
    game_dir: Path,
    *,
    flavor: EngineFlavor | None = None,
    emit_rules_seed: Path | None = None,
) -> JsonDict:
    layout = _detect_layout(game_dir, flavor)
    custom_data_files = _scan_custom_data_files(layout.data_dir)
    plugins_js = _scan_plugins_js(layout.js_dir)
    events = _scan_events(layout.data_dir)

    report: JsonDict = {
        "game_dir": str(layout.game_dir),
        "content_root": str(layout.content_root),
        "data_dir": str(layout.data_dir),
        "flavor": layout.flavor,
        "custom_data_files": custom_data_files,
        "plugins_js": plugins_js,
        "events": events,
        "rules_seed_path": None,
    }

    if emit_rules_seed is not None:
        resolved_out = emit_rules_seed.resolve()
        if resolved_out.is_relative_to(layout.game_dir):
            raise CliError(
                EXIT_VALIDATION,
                "readonly_game_dir_violation",
                f"`--emit-rules-seed` 禁止写入原版只读游戏目录内: {resolved_out}",
            )
        toml_text = _render_rules_seed_toml(report)
        _atomic_write_text(resolved_out, toml_text)
        report["rules_seed_path"] = str(resolved_out)

    return report


def _emit_json(
    *,
    ok: bool,
    exit_code: int,
    data: JsonDict,
    error: JsonDict | None = None,
) -> None:
    envelope: JsonDict = {
        "ok": ok,
        "command": "inspect_rpg_maker",
        "exit_code": exit_code,
        "data": data,
    }
    if error is not None:
        envelope["error"] = error
    print(json.dumps(envelope, ensure_ascii=False, indent=2))


def _print_human_summary(report: JsonDict) -> None:
    custom_files = cast(list[JsonDict], report["custom_data_files"])
    custom_paths = sum(len(cast(list[Any], f["candidates"])) for f in custom_files)
    plugins_js = cast(JsonDict, report["plugins_js"])
    events = cast(JsonDict, report["events"])
    print(f"RPG Maker 侦察完成 ({report['flavor']}): {report['game_dir']}")
    print(f"  自定义 data/*.json: {len(custom_files)} 个文件, {custom_paths} 条候选路径")
    print(
        f"  js/plugins.js: 活动插件 {plugins_js['active_plugins']}/{plugins_js['total_plugins']}, "
        f"候选参数 {len(cast(list[Any], plugins_js['candidates']))} 条"
    )
    print(
        f"  事件指令: 356 前缀 {len(cast(list[Any], events['plugin_commands_356']))} 种, "
        f"357 候选参数 {len(cast(list[Any], events['plugin_commands_357']))} 条, "
        f"注释自然文本 {events['comment_natural_text_count']} 条, "
        f"脚本字符串 {events['script_literal_text_count']} 条"
    )
    mv_speakers = cast(list[JsonDict], events["mv_first_line_speaker_patterns"])
    if mv_speakers:
        summary = ", ".join(f"{s['pattern_name']}({s['count']})" for s in mv_speakers)
        print(f"  MV 首行 401 说话人候选: {summary}")
    if report["rules_seed_path"]:
        print(f"  已写出规则脚手架: {report['rules_seed_path']}")


def _build_parser() -> _JsonAwareArgumentParser:
    parser = _JsonAwareArgumentParser(
        prog="inspect_rpg_maker.py",
        description="无状态、只读侦察 RPG Maker MV/MZ 的自定义 JSON、活动插件参数与事件指令结构。",
    )
    parser.add_argument("--game-dir", required=True, help="只读原版 RPG Maker 游戏根目录")
    parser.add_argument(
        "--flavor",
        choices=("mv", "mz"),
        default=None,
        help="显式指定引擎版本 (未传时按目录与核心 JS 文件自动识别)",
    )
    parser.add_argument(
        "--emit-rules-seed",
        default=None,
        help="可选: 输出合法 v2 `extract-rules.toml` 候选脚手架文件 (路径不可位于原版游戏目录内)",
    )
    parser.add_argument("--json", action="store_true", help="以机器可读 JSON 信封输出结果")
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    json_requested = "--json" in raw_argv

    def _handle_sigint(_signum: int, _frame: Any) -> NoReturn:
        raise KeyboardInterrupt

    previous_handler = signal.getsignal(signal.SIGINT)
    signal.signal(signal.SIGINT, _handle_sigint)
    try:
        parser = _build_parser()
        args = parser.parse_args(raw_argv)
        use_json = bool(args.json)
        flavor = cast(EngineFlavor | None, args.flavor)
        emit_seed = Path(args.emit_rules_seed) if args.emit_rules_seed else None

        report = inspect_rpg_maker(
            Path(args.game_dir),
            flavor=flavor,
            emit_rules_seed=emit_seed,
        )
        if use_json:
            _emit_json(ok=True, exit_code=EXIT_SUCCESS, data=report)
        else:
            _print_human_summary(report)
        return EXIT_SUCCESS

    except KeyboardInterrupt:
        if json_requested:
            _emit_json(
                ok=False,
                exit_code=EXIT_CANCELLED,
                data={},
                error={"code": "cancelled", "message": "操作已被 SIGINT 中断"},
            )
        else:
            print("已中断 (SIGINT)", file=sys.stderr)
        return EXIT_CANCELLED

    except CliError as err:
        if json_requested:
            error_obj: JsonDict = {"code": err.code, "message": err.message}
            if err.details is not None:
                error_obj["details"] = err.details
            _emit_json(ok=False, exit_code=err.exit_code, data={}, error=error_obj)
        else:
            print(f"错误 [{err.code}]: {err.message}", file=sys.stderr)
        return err.exit_code

    except OSError as err:
        if json_requested:
            _emit_json(
                ok=False,
                exit_code=EXIT_FATAL,
                data={},
                error={"code": "io_error", "message": str(err)},
            )
        else:
            print(f"致命 I/O 错误: {err}", file=sys.stderr)
        return EXIT_FATAL

    finally:
        signal.signal(signal.SIGINT, previous_handler)


if __name__ == "__main__":
    raise SystemExit(main())
