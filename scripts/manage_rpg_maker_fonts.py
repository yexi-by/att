"""RPG Maker MV/MZ 字体检查、替换与备份还原脚本。"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import re
import signal
import struct
import sys
import tempfile
import unicodedata
from collections.abc import Sequence
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Literal, NoReturn, cast
from urllib.parse import unquote, urlsplit

type EngineFlavor = Literal["mv", "mz"]
type JsonDict = dict[str, Any]

EXIT_SUCCESS = 0
EXIT_FATAL = 1
EXIT_VALIDATION = 2
EXIT_CANCELLED = 130

_PRESET_FILENAMES: dict[str, str] = {
    "noto-sans": "NotoSansCJKsc-Regular.otf",
    "noto-serif": "NotoSerifCJKsc-Regular.otf",
    "lxgw-wenkai": "LXGWWenKaiGB-Regular.ttf",
}

_FONT_SUFFIXES: frozenset[str] = frozenset({".eot", ".otf", ".ttf", ".woff", ".woff2"})
_SFNT_MAGICS: frozenset[bytes] = frozenset({b"\x00\x01\x00\x00", b"OTTO", b"true", b"typ1"})

_BASELINE_CHARACTERS = (
    "中文简体汉字汉化测试验正运行开发语言文字体库界面菜单对话选项标题名称"
    "说明确认取消开始继续设置保存读取退出返回成功失败错误警告提示请稍候"
    "我们你们他们她们它这个那些什么怎么为什么可以能够应该必须已经正在"
    "因为所以如果虽然但是而且或者非常十分比较更加最很也都要就才又还再"
    "大小多少高低长短新旧好坏真假对错开关门进出上下左右前后里外中间"
    "时间空间世界故事角色人物主角系统装备道具技能魔法武器防具状态"
    "\uff0c\u3002\uff01\uff1f\uff1a\uff1b\u3001\u201c\u201d\u2018\u2019"
    "\uff08\uff09\u3010\u3011\u300a\u300b\u2026\u2014\u00b7"
    "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
)

_LINK_TAG_RE = re.compile(r"(?is)<link\b[^>]*>")
_SCRIPT_TAG_RE = re.compile(r"(?is)<script\b[^>]*>")
_ATTR_RE = re.compile(
    r"""(?is)\b(?P<name>[A-Za-z_:][A-Za-z0-9_.:-]*)\s*=\s*(?P<q>['"])(?P<val>[^'"]*)(?P=q)"""
)
_CSS_URL_RE = re.compile(
    r"""(?is)\burl\(\s*(?:(?P<quote>['"])(?P<qval>(?:\\.|(?!(?P=quote))[^\\\r\n])*)(?P=quote)|(?P<bval>[^'"()\s]+))\s*\)"""
)
_CSS_FORMAT_RE = re.compile(
    r"""(?is)^\s*(?P<func>format\(\s*(?P<quote>['"]?)(?P<val>[^'"()\r\n]+)(?P=quote)\s*\))"""
)
_CSS_FAMILY_RE = re.compile(r"""(?is)\bfont-family\s*:\s*(?P<val>[^;{}]+)""")
_FONT_LOAD_URL_KEY_RE = re.compile(r"^(?:FontUrl|フォントURL)([0-9]+)$")
_FONT_LOAD_NAME_KEY_MAP: tuple[tuple[str, str], ...] = (
    ("FontUrl", "FontName"),
    ("フォントURL", "フォント名"),
)
_PLUGIN_FONT_FILE_RE = re.compile(
    r"(?i)(?:[^\s'\"()<>\\,;\r\n]+\.(?:ttf|otf|woff2?))(?:[?#][^\s'\"()<>\\,;\r\n]*)?"
)
_JS_FONT_LOADER_START_RE = re.compile(
    r"\b(?P<api>Graphics\.loadFont|FontManager\.load|new\s+FontFace)\s*\("
)
_PRIMARY_CSS_FAMILIES: frozenset[str] = frozenset({"gamefont", "rmmz-mainfont"})
_ICON_OR_NUMBER_FONT_RE = re.compile(
    r"(?i)(?:^|[^a-z0-9])("
    r"rmmz-numberfont|numberfont|numfont|number|numbers|digit|digits|counter|damage|score|clock|lcd|led|7seg"
    r"|icon|icons|iconfont|fontawesome|fa-solid|fa-regular|fa-brands|icomoon|material-?icons|feather|remixicon"
    r"|glyph|glyphs|symbol|symbols|emoji|pict|dingbat|wingding|webding"
    r")(?:$|[^a-z0-9])"
)
_COVERAGE_SKIP_SYSTEM_KEYS: frozenset[str] = frozenset({"switches", "variables"})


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
    game_root: Path
    content_root: Path
    flavor: EngineFlavor
    package_json_path: Path | None
    main_html_path: Path | None
    linked_css_paths: tuple[Path, ...]
    linked_js_paths: tuple[Path, ...]


@dataclass(frozen=True, slots=True)
class FontCmapReport:
    path: str
    sfnt_tag: str
    supported_formats: tuple[int, ...]
    glyph_count: int
    checked_count: int
    baseline_checked_count: int
    extra_checked_count: int
    missing_characters: str
    baseline_missing_characters: str
    extra_missing_characters: str
    missing_count: int
    unattached_variation_selectors: str
    coverage_ok: bool
    coverage_complete: bool


@dataclass(frozen=True, slots=True)
class FontReferenceInfo:
    source: str
    kind: str
    family: str | None
    target: str
    format_hint: str | None


@dataclass(frozen=True, slots=True)
class FontReviewItem:
    source: str
    kind: str
    reason: str
    value: str
    location: str | None = None


@dataclass(frozen=True, slots=True)
class ByteMutation:
    relative_path: str
    original: bytes | None
    replacement: bytes


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _reject_json_constant(constant: str) -> NoReturn:
    raise ValueError(f"禁止使用非标准 JSON 常量 `{constant}`")


def _parse_json_bytes(raw: bytes, *, context: str) -> Any:
    try:
        text = raw.decode("utf-8-sig")
    except UnicodeDecodeError as err:
        raise CliError(EXIT_VALIDATION, "invalid_utf8", f"`{context}` 不是有效的 UTF-8 编码: {err}") from err
    try:
        return json.loads(text, parse_constant=_reject_json_constant)
    except ValueError as err:
        raise CliError(EXIT_VALIDATION, "invalid_json", f"`{context}` 不是有效的 JSON: {err}") from err


def _as_json_dict(value: Any) -> JsonDict | None:
    if isinstance(value, dict):
        return cast(JsonDict, value)
    return None


def _as_json_list(value: Any) -> list[Any] | None:
    if isinstance(value, list):
        return cast(list[Any], value)
    return None


def _ensure_within(path: Path, root: Path, *, label: str) -> Path:
    resolved_root = root.resolve(strict=True)
    resolved_path = path.resolve(strict=False)
    if not resolved_path.is_relative_to(resolved_root):
        raise CliError(
            EXIT_VALIDATION,
            "path_escapes_root",
            f"{label} 超出根目录 `{resolved_root}` 范围: {resolved_path}",
        )
    return resolved_path


def _resolve_html_asset(entry_dir: Path, game_root: Path, raw_ref: str) -> Path | None:
    stripped = raw_ref.strip()
    if not stripped or stripped.startswith("#"):
        return None
    parsed = urlsplit(stripped)
    if parsed.scheme or parsed.netloc:
        return None
    rel_part = unquote(parsed.path).lstrip("/") if parsed.path.startswith("/") else unquote(parsed.path)
    if not rel_part:
        return None
    candidate = entry_dir / Path(rel_part)
    resolved = _ensure_within(candidate, game_root, label=f"HTML 资源 `{raw_ref}`")
    return resolved if resolved.is_file() else None


def _parse_html_assets(html_path: Path, game_root: Path) -> tuple[tuple[Path, ...], tuple[Path, ...]]:
    try:
        html_text = html_path.read_text(encoding="utf-8-sig")
    except OSError, UnicodeDecodeError:
        return (), ()
    css_paths: list[Path] = []
    js_paths: list[Path] = []
    seen_css: set[Path] = set()
    seen_js: set[Path] = set()
    entry_dir = html_path.parent

    for match in _LINK_TAG_RE.finditer(html_text):
        attrs = {m.group("name").casefold(): m.group("val") for m in _ATTR_RE.finditer(match.group(0))}
        rel_val = attrs.get("rel", "").casefold().split()
        href_val = attrs.get("href", "")
        if ("stylesheet" in rel_val or href_val.casefold().endswith(".css")) and href_val:
            resolved = _resolve_html_asset(entry_dir, game_root, href_val)
            if resolved is not None and resolved not in seen_css:
                seen_css.add(resolved)
                css_paths.append(resolved)

    for match in _SCRIPT_TAG_RE.finditer(html_text):
        attrs = {m.group("name").casefold(): m.group("val") for m in _ATTR_RE.finditer(match.group(0))}
        src_val = attrs.get("src", "")
        if src_val:
            resolved = _resolve_html_asset(entry_dir, game_root, src_val)
            if resolved is not None and resolved not in seen_js:
                seen_js.add(resolved)
                js_paths.append(resolved)

    return tuple(css_paths), tuple(js_paths)


def discover_game_layout(game_dir: Path) -> GameLayout:
    """探测 RPG Maker MV/MZ 内容根目录、引擎变体、package.json 及 HTML 入口。"""

    if not game_dir.exists() or not game_dir.is_dir():
        raise CliError(
            EXIT_VALIDATION,
            "invalid_game_dir",
            f"`--game-dir` 不是已存在的目录: {game_dir}",
        )

    game_root = game_dir.resolve(strict=True)
    www_system = game_root / "www" / "data" / "System.json"
    root_system = game_root / "data" / "System.json"

    if www_system.is_file():
        _ensure_within(www_system, game_root, label="www/data/System.json")
        content_root = (game_root / "www").resolve(strict=True)
        flavor: EngineFlavor = "mv"
        system_bytes = www_system.read_bytes()
    elif root_system.is_file():
        _ensure_within(root_system, game_root, label="data/System.json")
        content_root = game_root
        system_bytes = root_system.read_bytes()
        system_obj = _as_json_dict(_parse_json_bytes(system_bytes, context=str(root_system)))
        if system_obj is None:
            raise CliError(EXIT_VALIDATION, "invalid_system_json", f"`{root_system}` 必须是 JSON 对象")
        advanced = _as_json_dict(system_obj.get("advanced"))
        is_mz = (content_root / "js" / "rmmz_core.js").is_file() or (
            advanced is not None and "mainFontFilename" in advanced
        )
        flavor = "mz" if is_mz else "mv"
    else:
        raise CliError(
            EXIT_VALIDATION,
            "not_rpg_maker_game",
            f"`{game_dir}` 下既不存在 `www/data/System.json`, 也不存在 `data/System.json`",
        )

    # 对 MV 同样校验 System.json 是否为合法 JSON。
    if flavor == "mv":
        system_obj = _as_json_dict(
            _parse_json_bytes(system_bytes, context=str(content_root / "data" / "System.json"))
        )
        if system_obj is None:
            raise CliError(
                EXIT_VALIDATION,
                "invalid_system_json",
                f"`{content_root / 'data' / 'System.json'}` 必须是 JSON 对象",
            )

    pkg_candidates: list[Path] = [game_root / "package.json"]
    if content_root != game_root:
        pkg_candidates.append(content_root / "package.json")

    selected_pkg: Path | None = None
    main_html: Path | None = None
    for pkg_path in pkg_candidates:
        if not pkg_path.is_file():
            continue
        _ensure_within(pkg_path, game_root, label="package.json")
        pkg_data = _as_json_dict(_parse_json_bytes(pkg_path.read_bytes(), context=str(pkg_path)))
        if pkg_data is None:
            raise CliError(EXIT_VALIDATION, "invalid_package_json", f"`{pkg_path}` 必须是 JSON 对象")
        if selected_pkg is None:
            selected_pkg = pkg_path
        main_raw = pkg_data.get("main")
        if isinstance(main_raw, str) and main_raw.strip():
            parsed = urlsplit(main_raw.strip())
            if parsed.scheme or parsed.netloc:
                raise CliError(
                    EXIT_VALIDATION,
                    "invalid_package_main",
                    f"`{pkg_path}` 的 main 入口不能为远程 URL: {main_raw}",
                )
            rel_main = unquote(parsed.path)
            candidate_html = pkg_path.parent / Path(rel_main)
            resolved_html = _ensure_within(candidate_html, game_root, label="package.json 的 main 入口")
            if resolved_html.is_file():
                selected_pkg = pkg_path
                main_html = resolved_html
                break

    if main_html is None:
        fallback_html = content_root / "index.html"
        if fallback_html.is_file():
            main_html = _ensure_within(fallback_html, game_root, label="index.html")

    linked_css: tuple[Path, ...] = ()
    linked_js: tuple[Path, ...] = ()
    if main_html is not None:
        linked_css, linked_js = _parse_html_assets(main_html, game_root)

    return GameLayout(
        game_root=game_root,
        content_root=content_root,
        flavor=flavor,
        package_json_path=selected_pkg,
        main_html_path=main_html,
        linked_css_paths=linked_css,
        linked_js_paths=linked_js,
    )


def _u16(data: bytes, offset: int) -> int:
    if offset < 0 or offset + 2 > len(data):
        raise CliError(EXIT_VALIDATION, "invalid_font_table", "字体表偏移越界 (u16)")
    return int(struct.unpack_from(">H", data, offset)[0])


def _u32(data: bytes, offset: int) -> int:
    if offset < 0 or offset + 4 > len(data):
        raise CliError(EXIT_VALIDATION, "invalid_font_table", "字体表偏移越界 (u32)")
    return int(struct.unpack_from(">I", data, offset)[0])


def _parse_cmap_format_4(data: bytes, offset: int) -> set[int]:
    length = _u16(data, offset + 2)
    end = offset + length
    if length < 16 or end > len(data):
        raise CliError(EXIT_VALIDATION, "invalid_cmap_format_4", "cmap format 4 子表长度无效")
    seg_count = _u16(data, offset + 6) // 2
    end_codes = offset + 14
    start_codes = end_codes + 2 * seg_count + 2
    deltas = start_codes + 2 * seg_count
    ranges = deltas + 2 * seg_count
    if ranges + 2 * seg_count > end:
        raise CliError(EXIT_VALIDATION, "invalid_cmap_format_4", "cmap format 4 分段数组被截断")

    codepoints: set[int] = set()
    for idx in range(seg_count):
        seg_end = _u16(data, end_codes + 2 * idx)
        seg_start = _u16(data, start_codes + 2 * idx)
        delta = _u16(data, deltas + 2 * idx)
        range_pos = ranges + 2 * idx
        range_offset = _u16(data, range_pos)
        if seg_start > seg_end:
            raise CliError(EXIT_VALIDATION, "invalid_cmap_format_4", "cmap format 4 分段起止范围倒置")
        for cp in range(seg_start, seg_end + 1):
            if cp == 0xFFFF:
                continue
            if range_offset == 0:
                glyph = (cp + delta) & 0xFFFF
            else:
                glyph_pos = range_pos + range_offset + 2 * (cp - seg_start)
                if glyph_pos + 2 > end:
                    raise CliError(
                        EXIT_VALIDATION,
                        "invalid_cmap_format_4",
                        "cmap format 4 的 glyphIdArray 偏移越界",
                    )
                glyph = _u16(data, glyph_pos)
                if glyph:
                    glyph = (glyph + delta) & 0xFFFF
            if glyph:
                codepoints.add(cp)
    return codepoints


def _parse_cmap_format_12_or_13(data: bytes, offset: int, fmt: int) -> set[int]:
    length = _u32(data, offset + 4)
    end = offset + length
    groups = _u32(data, offset + 12)
    if length < 16 or offset + 16 + groups * 12 > end or end > len(data):
        raise CliError(EXIT_VALIDATION, f"invalid_cmap_format_{fmt}", f"cmap format {fmt} 子表长度无效")
    codepoints: set[int] = set()
    for idx in range(groups):
        pos = offset + 16 + idx * 12
        start = _u32(data, pos)
        finish = _u32(data, pos + 4)
        glyph = _u32(data, pos + 8)
        if start > finish or finish > 0x10FFFF:
            raise CliError(
                EXIT_VALIDATION,
                f"invalid_cmap_format_{fmt}",
                f"cmap format {fmt} 码点范围无效",
            )
        if fmt == 13 and glyph == 0:
            continue
        if fmt == 12 and glyph == 0:
            start += 1
        if start <= finish:
            codepoints.update(range(start, finish + 1))
    return codepoints


def _collect_text_characters(text: str) -> tuple[str, str]:
    chars: set[str] = set()
    unattached: set[str] = set()
    can_attach = False
    for ch in text:
        cp = ord(ch)
        is_vs = 0x180B <= cp <= 0x180D or cp == 0x180F or 0xFE00 <= cp <= 0xFE0F or 0xE0100 <= cp <= 0xE01EF
        if is_vs:
            if not can_attach:
                unattached.add(ch)
            can_attach = False
            continue
        can_attach = not ch.isspace() and unicodedata.category(ch) not in {
            "Cc",
            "Cf",
            "Cs",
            "Cn",
            "Mn",
            "Mc",
            "Me",
        }
        if ch not in {"\ufeff", "\ufffe", "\xffff"} and not ch.isspace():
            chars.add(ch)
    return "".join(sorted(chars, key=ord)), "".join(sorted(unattached, key=ord))


def inspect_sfnt_font(font_path: Path, *, extra_text: str = "") -> FontCmapReport:
    """解析 SFNT 的 cmap format 4/12/13 子表并检查简体中文基准覆盖度。"""

    if not font_path.exists() or not font_path.is_file():
        raise CliError(EXIT_VALIDATION, "font_not_found", f"字体文件不存在: {font_path}")
    try:
        data = font_path.read_bytes()
    except OSError as err:
        raise CliError(EXIT_FATAL, "io_read_error", f"读取字体 `{font_path}` 失败: {err}") from err

    if data[:4] == b"ttcf":
        raise CliError(
            EXIT_VALIDATION,
            "ttc_collection_unsupported",
            f"不支持 TTC/OTC 字体集合; 请提供单个 .ttf 或 .otf 字体文件: {font_path}",
        )
    if len(data) < 12 or data[:4] not in _SFNT_MAGICS:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_sfnt_font",
            f"无法识别为单个 SFNT (.ttf/.otf) 字体文件: {font_path}",
        )

    sfnt_tag = data[:4].decode("latin-1")
    num_tables = _u16(data, 4)
    cmap_offset: int | None = None
    cmap_length: int | None = None
    for idx in range(num_tables):
        pos = 12 + idx * 16
        if pos + 16 > len(data):
            raise CliError(EXIT_VALIDATION, "invalid_sfnt_font", "SFNT 表目录被截断")
        if data[pos : pos + 4] == b"cmap":
            cmap_offset = _u32(data, pos + 8)
            cmap_length = _u32(data, pos + 12)
            break

    if cmap_offset is None or cmap_length is None or cmap_offset + cmap_length > len(data):
        raise CliError(EXIT_VALIDATION, "missing_cmap_table", f"字体 `{font_path}` 缺少有效的 `cmap` 表")

    encoding_count = _u16(data, cmap_offset + 2)
    subtables: set[int] = set()
    for idx in range(encoding_count):
        pos = cmap_offset + 4 + idx * 8
        platform_id = _u16(data, pos)
        encoding_id = _u16(data, pos + 2)
        sub_offset = cmap_offset + _u32(data, pos + 4)
        if platform_id == 0 or (platform_id == 3 and encoding_id in {1, 10}):
            subtables.add(sub_offset)

    codepoints: set[int] = set()
    formats: set[int] = set()
    for sub in sorted(subtables):
        fmt = _u16(data, sub)
        if fmt == 4:
            formats.add(4)
            codepoints.update(_parse_cmap_format_4(data, sub))
        elif fmt in {12, 13}:
            formats.add(fmt)
            codepoints.update(_parse_cmap_format_12_or_13(data, sub, fmt))

    if not codepoints:
        raise CliError(
            EXIT_VALIDATION,
            "no_unicode_cmap",
            f"字体 `{font_path}` 不包含可读的 Unicode cmap format 4/12/13 子表",
        )

    checked_base, _ = _collect_text_characters(_BASELINE_CHARACTERS)
    checked_extra, unattached = _collect_text_characters(extra_text)
    baseline_missing = "".join(ch for ch in checked_base if ord(ch) not in codepoints)
    extra_missing = "".join(ch for ch in checked_extra if ord(ch) not in codepoints)
    all_checked = "".join(sorted(set(checked_base) | set(checked_extra), key=ord))
    missing = "".join(ch for ch in all_checked if ord(ch) not in codepoints)
    coverage_ok = len(missing) == 0 and len(unattached) == 0

    return FontCmapReport(
        path=str(font_path),
        sfnt_tag=sfnt_tag,
        supported_formats=tuple(sorted(formats)),
        glyph_count=len(codepoints),
        checked_count=len(all_checked),
        baseline_checked_count=len(checked_base),
        extra_checked_count=len(checked_extra),
        missing_characters=missing,
        baseline_missing_characters=baseline_missing,
        extra_missing_characters=extra_missing,
        missing_count=len(missing),
        unattached_variation_selectors=unattached,
        coverage_ok=coverage_ok,
        coverage_complete=coverage_ok,
    )


def _try_parse_embedded_json(raw: str) -> Any | None:
    stripped = raw.strip()
    if len(stripped) < 2 or stripped[0] not in "{[":
        return None
    if (stripped[0] == "{" and stripped[-1] != "}") or (stripped[0] == "[" and stripped[-1] != "]"):
        return None
    try:
        parsed = json.loads(stripped, parse_constant=_reject_json_constant)
    except ValueError:
        return None
    if isinstance(parsed, (dict, list)):
        return cast(Any, parsed)
    return None


def _collect_strings_recursive(
    node: Any,
    out: list[str],
    *,
    decode_embedded_json: bool = True,
    skip_top_keys: frozenset[str] = frozenset(),
    depth: int = 0,
) -> None:
    if depth > 16:
        return
    if isinstance(node, dict):
        for key, value in cast(JsonDict, node).items():
            if depth == 0 and key in skip_top_keys:
                continue
            _collect_strings_recursive(
                value,
                out,
                decode_embedded_json=decode_embedded_json,
                depth=depth + 1,
            )
    elif isinstance(node, list):
        for item in cast(list[Any], node):
            _collect_strings_recursive(
                item,
                out,
                decode_embedded_json=decode_embedded_json,
                depth=depth + 1,
            )
    elif isinstance(node, str):
        if decode_embedded_json:
            embedded = _try_parse_embedded_json(node)
            if embedded is not None:
                _collect_strings_recursive(
                    embedded,
                    out,
                    decode_embedded_json=True,
                    depth=depth + 1,
                )
                return
        if node:
            out.append(node)


def _extract_translations_from_json_value(node: Any, out: list[str], *, depth: int = 0) -> None:
    """从 att query --json、ATT 2.0 JSONL、att patch 或通用 JSON 提取译文文本。"""

    if depth > 16:
        return
    if isinstance(node, list):
        for item in cast(list[Any], node):
            _extract_translations_from_json_value(item, out, depth=depth + 1)
        return
    if isinstance(node, str):
        if node:
            out.append(node)
        return
    if not isinstance(node, dict):
        return

    obj = cast(JsonDict, node)

    # 1. att query --json 顶层信封: {"ok": true, "command": "query", "data": {"results": [...]}}
    data_obj = _as_json_dict(obj.get("data"))
    if data_obj is not None and isinstance(data_obj.get("results"), list):
        _extract_translations_from_json_value(data_obj, out, depth=depth + 1)
        return

    # 2. att query --json 的 data 对象: {"total_matched": N, "results": [...]}
    results_list = _as_json_list(obj.get("results"))
    if results_list is not None:
        for raw_item in results_list:
            item = _as_json_dict(raw_item)
            if item is None:
                continue
            translated = item.get("translated_text")
            if isinstance(translated, str) and translated:
                out.append(translated)
                continue
            fallback_tr = item.get("translation")
            if isinstance(fallback_tr, str) and fallback_tr:
                out.append(fallback_tr)
        return

    # 3. ATT 2.0 JSONL Group 行: {"scope": ..., "group_id": ..., "units": [...]}
    units_list = _as_json_list(obj.get("units"))
    if units_list is not None:
        for raw_unit in units_list:
            unit = _as_json_dict(raw_unit)
            if unit is None:
                continue
            if "translation" in unit:
                tr_val = unit.get("translation")
                if isinstance(tr_val, str) and tr_val:
                    out.append(tr_val)
            elif "translated_text" in unit:
                tr_val = unit.get("translated_text")
                if isinstance(tr_val, str) and tr_val:
                    out.append(tr_val)
            else:
                text_val = unit.get("text")
                if isinstance(text_val, str) and text_val:
                    out.append(text_val)
        return

    # 4. 单条含 translated_text / translation 的对象 (如 att patch 输入或导出数组项)
    if "translated_text" in obj:
        tr_val = obj.get("translated_text")
        if isinstance(tr_val, str) and tr_val:
            out.append(tr_val)
        return
    if "translation" in obj:
        tr_val = obj.get("translation")
        if isinstance(tr_val, str) and tr_val:
            out.append(tr_val)
        return

    # 5. terms.json ({"terms": [{"source": ..., "target": ...}]})
    terms_list = _as_json_list(obj.get("terms"))
    if terms_list is not None:
        for raw_term in terms_list:
            term = _as_json_dict(raw_term)
            if term is not None:
                target_val = term.get("target")
                if isinstance(target_val, str) and target_val:
                    out.append(target_val)
        return

    # 6. 通用对象回退: 递归提取所有字符串值
    for val in obj.values():
        _extract_translations_from_json_value(val, out, depth=depth + 1)


def _extract_coverage_text_from_file(path: Path) -> str:
    if not path.exists() or not path.is_file():
        raise CliError(
            EXIT_VALIDATION,
            "coverage_text_not_found",
            f"`--coverage-text` 文件不存在或不是普通文件: {path}",
        )
    try:
        raw_bytes = path.read_bytes()
    except OSError as err:
        raise CliError(
            EXIT_FATAL,
            "io_read_error",
            f"读取 `--coverage-text` 文件 `{path}` 失败: {err}",
        ) from err

    try:
        text = raw_bytes.decode("utf-8-sig")
    except UnicodeDecodeError as err:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_utf8",
            f"`--coverage-text` 文件 `{path}` 不是有效的 UTF-8 编码: {err}",
        ) from err

    suffix = path.suffix.casefold()
    extracted: list[str] = []

    if suffix in {".jsonl", ".ndjson"}:
        for lineno, line in enumerate(text.splitlines(), start=1):
            stripped = line.strip()
            if not stripped:
                continue
            try:
                parsed = json.loads(stripped, parse_constant=_reject_json_constant)
            except ValueError as err:
                raise CliError(
                    EXIT_VALIDATION,
                    "invalid_coverage_jsonl",
                    f"`{path}` 第 {lineno} 行不是有效的 JSONL: {err}",
                ) from err
            _extract_translations_from_json_value(parsed, extracted)
        return "\n".join(extracted)

    if suffix == ".json":
        parsed = _parse_json_bytes(raw_bytes, context=str(path))
        _extract_translations_from_json_value(parsed, extracted)
        return "\n".join(extracted)

    stripped_all = text.strip()
    if stripped_all.startswith(("{", "[")):
        try:
            parsed = json.loads(stripped_all, parse_constant=_reject_json_constant)
        except ValueError:
            parsed = None
        if isinstance(parsed, (dict, list)):
            _extract_translations_from_json_value(parsed, extracted)
            return "\n".join(extracted)

    non_empty_lines = [ln.strip() for ln in text.splitlines() if ln.strip()]
    if non_empty_lines and all(ln.startswith("{") and ln.endswith("}") for ln in non_empty_lines):
        parsed_lines: list[Any] = []
        all_valid_dicts = True
        for ln in non_empty_lines:
            try:
                obj = json.loads(ln, parse_constant=_reject_json_constant)
            except ValueError:
                all_valid_dicts = False
                break
            if not isinstance(obj, dict):
                all_valid_dicts = False
                break
            parsed_lines.append(obj)
        if all_valid_dicts:
            for obj in parsed_lines:
                _extract_translations_from_json_value(obj, extracted)
            return "\n".join(extracted)

    return text


def _extract_coverage_text_from_game_data(target_dir: Path) -> str:
    if not target_dir.exists() or not target_dir.is_dir():
        raise CliError(
            EXIT_VALIDATION,
            "coverage_game_data_not_found",
            f"`--coverage-game-data` 目录不存在或不是目录: {target_dir}",
        )
    resolved = target_dir.resolve(strict=True)
    data_dir: Path | None = None
    plugins_js: Path | None = None

    if (resolved / "www" / "data").is_dir():
        data_dir = resolved / "www" / "data"
        cand_plugins = resolved / "www" / "js" / "plugins.js"
        if cand_plugins.is_file():
            plugins_js = cand_plugins
    elif (resolved / "data").is_dir():
        data_dir = resolved / "data"
        cand_plugins = resolved / "js" / "plugins.js"
        if cand_plugins.is_file():
            plugins_js = cand_plugins
    elif any(resolved.glob("*.json")):
        data_dir = resolved
        cand_plugins = resolved.parent / "js" / "plugins.js"
        if cand_plugins.is_file():
            plugins_js = cand_plugins

    if data_dir is None:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_coverage_game_data",
            f"`--coverage-game-data` 目录 `{target_dir}` 下未找到 `data/*.json` 或 `www/data/*.json`",
        )

    extracted: list[str] = []
    empty_skip_keys: frozenset[str] = frozenset()
    for json_file in sorted(data_dir.glob("*.json"), key=lambda p: p.name.casefold()):
        if not json_file.is_file():
            continue
        parsed = _parse_json_bytes(json_file.read_bytes(), context=str(json_file))
        skip_keys: frozenset[str] = (
            _COVERAGE_SKIP_SYSTEM_KEYS if json_file.name == "System.json" else empty_skip_keys
        )
        _collect_strings_recursive(parsed, extracted, decode_embedded_json=True, skip_top_keys=skip_keys)

    if plugins_js is not None:
        _, plugins, _ = _read_plugins_js(plugins_js)
        for entry in plugins:
            if entry.get("status") is not True:
                continue
            params = entry.get("parameters")
            if isinstance(params, dict):
                _collect_strings_recursive(params, extracted, decode_embedded_json=True)

    return "\n".join(extracted)


def _collect_extra_coverage_text(
    *,
    coverage_text_paths: Sequence[Path],
    coverage_game_data_dirs: Sequence[Path],
) -> tuple[str, list[JsonDict]]:
    chunks: list[str] = []
    sources: list[JsonDict] = []
    for path in coverage_text_paths:
        text = _extract_coverage_text_from_file(path)
        chars, _ = _collect_text_characters(text)
        chunks.append(text)
        sources.append({"kind": "text", "path": str(path.resolve(strict=False)), "unique_chars": len(chars)})
    for data_dir in coverage_game_data_dirs:
        text = _extract_coverage_text_from_game_data(data_dir)
        chars, _ = _collect_text_characters(text)
        chunks.append(text)
        sources.append(
            {"kind": "game_data", "path": str(data_dir.resolve(strict=False)), "unique_chars": len(chars)}
        )
    return "\n".join(chunks), sources


def _format_missing_preview(chars: str, *, limit: int = 24) -> str:
    if len(chars) <= limit:
        return chars
    return f"{chars[:limit]}... (共 {len(chars)} 字)"


def _append_cmap_warnings(warnings: list[str], *, label: str, cmap: FontCmapReport) -> None:
    if cmap.baseline_missing_characters:
        warnings.append(
            f"{label}缺少 {len(cmap.baseline_missing_characters)} 个基准字符: "
            f"{_format_missing_preview(cmap.baseline_missing_characters)}"
        )
    if cmap.extra_missing_characters:
        warnings.append(
            f"{label}缺少 {len(cmap.extra_missing_characters)} 个项目译文字符: "
            f"{_format_missing_preview(cmap.extra_missing_characters)}"
        )
    if cmap.unattached_variation_selectors:
        warnings.append(
            f"{label}输入文本包含 {len(cmap.unattached_variation_selectors)} 个游离变体选择符"
        )


def _strip_css_comments_preserving_length(css: str) -> str:
    """将 /* ... */ 注释替换为空格, 同时保持各字符偏移量不变。"""

    chars = list(css)
    n = len(chars)
    i = 0
    in_quote: str | None = None
    while i < n:
        ch = chars[i]
        if in_quote is not None:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == in_quote:
                in_quote = None
            i += 1
            continue
        if ch in {"'", '"'}:
            in_quote = ch
            i += 1
            continue
        if ch == "/" and i + 1 < n and chars[i + 1] == "*":
            chars[i] = " "
            chars[i + 1] = " "
            i += 2
            while i < n:
                if chars[i] == "*" and i + 1 < n and chars[i + 1] == "/":
                    chars[i] = " "
                    chars[i + 1] = " "
                    i += 2
                    break
                if chars[i] not in {"\r", "\n"}:
                    chars[i] = " "
                i += 1
            continue
        i += 1
    return "".join(chars)


def _find_font_face_blocks(masked_css: str) -> list[tuple[int, int]]:
    """在已屏蔽注释的 CSS 文本中查找所有 @font-face { ... } 块的 (body_start, body_end) 区间。"""

    blocks: list[tuple[int, int]] = []
    for match in re.finditer(r"(?is)@font-face\s*\{", masked_css):
        brace_open = match.end() - 1
        i = brace_open + 1
        depth = 1
        in_quote: str | None = None
        while i < len(masked_css) and depth > 0:
            ch = masked_css[i]
            if in_quote is not None:
                if ch == "\\" and i + 1 < len(masked_css):
                    i += 2
                    continue
                if ch == in_quote:
                    in_quote = None
                i += 1
                continue
            if ch in {"'", '"'}:
                in_quote = ch
            elif ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    blocks.append((brace_open + 1, i))
                    break
            i += 1
    return blocks


def _clean_css_family(raw_family: str) -> str:
    stripped = raw_family.strip()
    if len(stripped) >= 2 and stripped[0] == stripped[-1] and stripped[0] in {"'", '"'}:
        return stripped[1:-1]
    return stripped


def _css_relative_font_url(css_path: Path, target_font_in_content: Path) -> str:
    css_dir = css_path.parent
    try:
        rel = target_font_in_content.relative_to(css_dir)
        return rel.as_posix()
    except ValueError:
        parts: list[str] = []
        current = css_dir
        while not target_font_in_content.is_relative_to(current):
            parts.append("..")
            if current.parent == current:
                return target_font_in_content.name
            current = current.parent
        rel = target_font_in_content.relative_to(current)
        return "/".join([*parts, *rel.parts])


def _font_format_for_suffix(font_filename: str) -> str | None:
    suffix = Path(font_filename).suffix.casefold()
    if suffix == ".otf":
        return "opentype"
    if suffix == ".ttf":
        return "truetype"
    if suffix == ".woff":
        return "woff"
    if suffix == ".woff2":
        return "woff2"
    return None


def _decode_css_bytes(
    raw_bytes: bytes,
    *,
    context: str,
    warnings: list[str],
) -> tuple[str, str, bool]:
    try:
        return raw_bytes.decode("utf-8-sig"), "utf-8", raw_bytes.startswith(b"\xef\xbb\xbf")
    except UnicodeDecodeError:
        pass
    for fallback_enc in ("cp932", "shift_jis"):
        try:
            decoded = raw_bytes.decode(fallback_enc)
        except UnicodeDecodeError:
            continue
        warnings.append(f"CSS 文件 `{context}` 非 UTF-8 编码, 已按 `{fallback_enc}` 回退解码")
        return decoded, fallback_enc, False
    raise CliError(
        EXIT_VALIDATION,
        "invalid_css_encoding",
        f"CSS 文件 `{context}` 既不是有效的 UTF-8, 也无法按 CP932/Shift_JIS 解码",
    )


def _encode_css_text(
    text: str,
    *,
    encoding: str,
    has_utf8_bom: bool,
    context: str,
    warnings: list[str],
) -> bytes:
    if encoding == "utf-8":
        return (("\ufeff" if has_utf8_bom else "") + text).encode("utf-8")
    try:
        return text.encode(encoding)
    except UnicodeEncodeError:
        warnings.append(f"CSS 文件 `{context}` 无法按原编码 `{encoding}` 写入新字体路径, 已改写为 UTF-8")
        return text.encode("utf-8")


def _url_asset_basename(raw_url: str) -> str:
    parsed = urlsplit(raw_url.strip())
    return Path(unquote(parsed.path)).name.casefold()


def _is_icon_or_number_font(
    family: str | None,
    targets: Sequence[str],
    *,
    preserved_number_assets: frozenset[str],
) -> bool:
    fam_norm = (family or "").strip().casefold()
    if fam_norm in _PRIMARY_CSS_FAMILIES:
        return False
    if family and _ICON_OR_NUMBER_FONT_RE.search(family):
        return True
    for raw_target in targets:
        base = _url_asset_basename(raw_target)
        if not base:
            continue
        if base in preserved_number_assets:
            return True
        if _ICON_OR_NUMBER_FONT_RE.search(Path(base).stem):
            return True
    return False


@dataclass(frozen=True, slots=True)
class _CssUrlMatch:
    abs_url_start: int
    abs_url_end: int
    quote: str
    val: str
    fmt_match: re.Match[str] | None
    fmt_hint: str | None


@dataclass(frozen=True, slots=True)
class _ParsedFontFaceBlock:
    family: str | None
    urls: tuple[_CssUrlMatch, ...]


def _inspect_and_rewrite_css(
    css_path: Path,
    *,
    game_root: Path,
    content_root: Path,
    new_font_filename: str | None,
    all_font_faces: bool = False,
    primary_asset_names: frozenset[str] = frozenset(),
    preserved_number_assets: frozenset[str] = frozenset(),
    warnings: list[str] | None = None,
    review_items: list[FontReviewItem] | None = None,
) -> tuple[list[FontReferenceInfo], str, str, bool]:
    local_warnings = warnings if warnings is not None else []
    local_reviews = review_items if review_items is not None else []
    rel_source = css_path.relative_to(game_root).as_posix()
    raw_bytes = css_path.read_bytes()
    raw_css, encoding_used, has_utf8_bom = _decode_css_bytes(
        raw_bytes,
        context=rel_source,
        warnings=local_warnings,
    )
    masked = _strip_css_comments_preserving_length(raw_css)
    blocks = _find_font_face_blocks(masked)
    refs: list[FontReferenceInfo] = []
    edits: list[tuple[int, int, str]] = []

    target_url = (
        _css_relative_font_url(css_path, content_root / "fonts" / new_font_filename)
        if new_font_filename is not None
        else None
    )
    new_fmt = _font_format_for_suffix(new_font_filename) if new_font_filename is not None else None

    parsed_blocks: list[_ParsedFontFaceBlock] = []
    local_primary_assets: set[str] = set(primary_asset_names)

    for body_start, body_end in blocks:
        block_masked = masked[body_start:body_end]
        fam_match = _CSS_FAMILY_RE.search(block_masked)
        family = _clean_css_family(fam_match.group("val")) if fam_match else None
        block_urls: list[_CssUrlMatch] = []

        for url_match in _CSS_URL_RE.finditer(block_masked):
            quote = url_match.group("quote") or "'"
            qval = url_match.group("qval")
            raw_val = qval if qval is not None else url_match.group("bval")
            if raw_val is None:
                continue
            val = raw_val.strip()
            if val.casefold().startswith("data:"):
                continue

            abs_url_start = body_start + url_match.start()
            abs_url_end = body_start + url_match.end()
            fmt_match = _CSS_FORMAT_RE.match(masked[abs_url_end:body_end])
            fmt_hint = fmt_match.group("val").strip() if fmt_match else None

            refs.append(
                FontReferenceInfo(
                    source=rel_source,
                    kind="css_font_face",
                    family=family,
                    target=val,
                    format_hint=fmt_hint,
                )
            )
            block_urls.append(
                _CssUrlMatch(
                    abs_url_start=abs_url_start,
                    abs_url_end=abs_url_end,
                    quote=quote,
                    val=val,
                    fmt_match=fmt_match,
                    fmt_hint=fmt_hint,
                )
            )

        if block_urls:
            parsed_blocks.append(_ParsedFontFaceBlock(family=family, urls=tuple(block_urls)))
            if (family or "").strip().casefold() in _PRIMARY_CSS_FAMILIES:
                for u in block_urls:
                    base = _url_asset_basename(u.val)
                    if base:
                        local_primary_assets.add(base)

    if target_url is not None and parsed_blocks:
        distinct_families = {
            (b.family or "").strip().casefold() for b in parsed_blocks if (b.family or "").strip()
        }
        distinct_bases = {_url_asset_basename(u.val) for b in parsed_blocks for u in b.urls}
        has_multiple_rules = len(parsed_blocks) > 1 and (
            len(distinct_families) > 1 or len(distinct_bases) > 1
        )

        classified: list[tuple[_ParsedFontFaceBlock, bool, bool]] = []
        for blk in parsed_blocks:
            url_vals = [u.val for u in blk.urls]
            is_icon_num = _is_icon_or_number_font(
                blk.family,
                url_vals,
                preserved_number_assets=preserved_number_assets,
            )
            fam_is_primary = (blk.family or "").strip().casefold() in _PRIMARY_CSS_FAMILIES
            asset_is_primary = any(
                _url_asset_basename(u.val) in local_primary_assets for u in blk.urls
            )
            is_primary = (not is_icon_num) and (fam_is_primary or asset_is_primary)
            classified.append((blk, is_icon_num, is_primary))

        has_any_primary = any(is_primary for _, _, is_primary in classified)

        for blk, is_icon_num, is_primary in classified:
            fam_label = blk.family or "<anonymous>"
            targets_preview = ", ".join(u.val for u in blk.urls)
            if not all_font_faces and is_icon_num:
                reason = (
                    f"CSS `{rel_source}` 中的图标/独立数字字体规则 `{fam_label}` ({targets_preview}) "
                    "已默认保留未改写; 如确需替换请传 `--all-font-faces`"
                )
                local_reviews.append(
                    FontReviewItem(
                        source=rel_source,
                        kind="css_font_face_preserved",
                        location=f"{rel_source}:{fam_label}",
                        value=targets_preview,
                        reason=reason,
                    )
                )
                local_warnings.append(reason)
                continue
            if not all_font_faces and has_multiple_rules and has_any_primary and not is_primary:
                reason = (
                    f"CSS `{rel_source}` 存在多个字体规则, 非主字体 `{fam_label}` ({targets_preview}) "
                    "已保留未改写; 如需全部替换请传 `--all-font-faces`"
                )
                local_reviews.append(
                    FontReviewItem(
                        source=rel_source,
                        kind="css_font_face_preserved",
                        location=f"{rel_source}:{fam_label}",
                        value=targets_preview,
                        reason=reason,
                    )
                )
                local_warnings.append(reason)
                continue

            for u in blk.urls:
                edits.append((u.abs_url_start, u.abs_url_end, f"url({u.quote}{target_url}{u.quote})"))
                if u.fmt_match is not None and new_fmt is not None:
                    fmt_abs_start = u.abs_url_end + u.fmt_match.start("func")
                    fmt_abs_end = u.abs_url_end + u.fmt_match.end("func")
                    fmt_quote = u.fmt_match.group("quote") or "'"
                    edits.append((fmt_abs_start, fmt_abs_end, f"format({fmt_quote}{new_fmt}{fmt_quote})"))

    if not edits:
        return refs, raw_css, encoding_used, has_utf8_bom

    rebuilt = raw_css
    for start, end, replacement in sorted(edits, key=lambda item: item[0], reverse=True):
        rebuilt = rebuilt[:start] + replacement + rebuilt[end:]
    return refs, rebuilt, encoding_used, has_utf8_bom


def _discover_css_files(layout: GameLayout) -> list[Path]:
    candidates: list[Path] = []
    seen: set[Path] = set()

    def _add(p: Path) -> None:
        if p.is_file():
            resolved = p.resolve(strict=True)
            if resolved.is_relative_to(layout.game_root) and resolved not in seen:
                seen.add(resolved)
                candidates.append(resolved)

    _add(layout.content_root / "fonts" / "gamefont.css")
    for linked in layout.linked_css_paths:
        _add(linked)
    for folder_name in ("fonts", "css"):
        folder = layout.content_root / folder_name
        if folder.is_dir():
            for child in sorted(folder.iterdir(), key=lambda p: p.name.casefold()):
                if child.is_file() and child.suffix.casefold() == ".css":
                    _add(child)
    return candidates


def _is_js_ident_continue(ch: str) -> bool:
    return ch.isalnum() or ch in ("_", "$")


def _skip_js_trivia(text: str, i: int) -> int:
    n = len(text)
    while i < n:
        if text.startswith("//", i):
            nl = text.find("\n", i)
            if nl == -1:
                return n
            i = nl + 1
        elif text.startswith("/*", i):
            end = text.find("*/", i + 2)
            if end == -1:
                return n
            i = end + 2
        elif text[i].isspace():
            i += 1
        else:
            break
    return i


def _skip_js_string(text: str, start: int) -> int:
    quote = text[start]
    i = start + 1
    n = len(text)
    esc = False
    while i < n:
        ch = text[i]
        if esc:
            esc = False
        elif ch == "\\":
            esc = True
        elif ch == quote:
            return i + 1
        i += 1
    return n


def _find_var_plugins_decl(text: str) -> int | None:
    n = len(text)
    i = 0
    while i < n:
        if text.startswith("//", i):
            nl = text.find("\n", i)
            if nl == -1:
                return None
            i = nl + 1
            continue
        if text.startswith("/*", i):
            end = text.find("*/", i + 2)
            if end == -1:
                return None
            i = end + 2
            continue
        ch = text[i]
        if ch in ('"', "'", "`"):
            i = _skip_js_string(text, i)
            continue
        if text.startswith("var", i):
            left_ok = i == 0 or not _is_js_ident_continue(text[i - 1])
            after_var = i + 3
            right_var_ok = after_var < n and not _is_js_ident_continue(text[after_var])
            if left_ok and right_var_ok:
                ident_pos = _skip_js_trivia(text, after_var)
                if text.startswith("$plugins", ident_pos):
                    after_ident = ident_pos + len("$plugins")
                    right_ident_ok = after_ident == n or not _is_js_ident_continue(text[after_ident])
                    if right_ident_ok:
                        return after_ident
            i = after_var
            continue
        i += 1
    return None


def _read_plugins_js(plugins_js_path: Path) -> tuple[str, list[JsonDict], str]:
    try:
        raw = plugins_js_path.read_bytes().decode("utf-8-sig")
    except UnicodeDecodeError as err:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_utf8",
            f"`{plugins_js_path}` 不是有效的 UTF-8 编码: {err}",
        ) from err

    after_ident = _find_var_plugins_decl(raw)
    if after_ident is None:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"无法解析 `{plugins_js_path}` 中的 `$plugins` 数组",
        )
    eq_pos = _skip_js_trivia(raw, after_ident)
    if eq_pos >= len(raw) or raw[eq_pos] != "=":
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"无法解析 `{plugins_js_path}` 中的 `$plugins` 数组",
        )
    arr_start = _skip_js_trivia(raw, eq_pos + 1)
    if arr_start >= len(raw) or raw[arr_start] != "[":
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"无法解析 `{plugins_js_path}` 中的 `$plugins` 数组",
        )

    depth = 0
    in_str = False
    esc = False
    arr_end: int | None = None
    i = arr_start
    n = len(raw)
    while i < n:
        ch = raw[i]
        if in_str:
            if esc:
                esc = False
            elif ch == "\\":
                esc = True
            elif ch == '"':
                in_str = False
        else:
            if ch == '"':
                in_str = True
            elif ch == "[":
                depth += 1
            elif ch == "]":
                depth -= 1
                if depth == 0:
                    arr_end = i
                    break
        i += 1

    if arr_end is None:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"无法解析 `{plugins_js_path}` 中的 `$plugins` 数组",
        )

    leading = raw[:arr_start]
    array_text = raw[arr_start : arr_end + 1]
    suffix = raw[arr_end + 1 :]
    try:
        parsed = _as_json_list(json.loads(array_text, parse_constant=_reject_json_constant))
    except ValueError as err:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"`{plugins_js_path}` 中包含无效的 JSON: {err}",
        ) from err
    if parsed is None:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"`{plugins_js_path}` 中的 `$plugins` 不是数组",
        )
    entries: list[JsonDict] = []
    for item in parsed:
        item_dict = _as_json_dict(item)
        if item_dict is not None:
            entries.append(item_dict)
    return leading, entries, suffix


def _extract_font_file_targets_from_string(raw: str) -> list[str]:
    lower = raw.casefold()
    if not any(ext in lower for ext in (".ttf", ".otf", ".woff", ".woff2")):
        return []
    stripped = raw.strip()
    if stripped and not any(sep in stripped for sep in (",", ";", "\n", "\r")):
        parsed_path = urlsplit(stripped).path
        if Path(parsed_path).suffix.casefold() in {".ttf", ".otf", ".woff", ".woff2"}:
            return [stripped]
    seen: set[str] = set()
    found: list[str] = []
    for match in _PLUGIN_FONT_FILE_RE.finditer(raw):
        token = match.group(0).strip()
        if token and token not in seen:
            seen.add(token)
            found.append(token)
    return found


def _format_param_path(parent: str, key: str) -> str:
    if re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", key):
        return f"{parent}.{key}" if parent else key
    escaped = key.replace("\\", "\\\\").replace('"', '\\"')
    return f'{parent}["{escaped}"]' if parent else f'["{escaped}"]'


def _scan_plugin_param_font_refs(
    node: Any,
    *,
    plugin_name: str,
    rel_source: str,
    path_str: str,
    handled_top_keys: frozenset[str],
    refs: list[FontReferenceInfo],
    review_items: list[FontReviewItem],
    warnings: list[str],
    depth: int = 0,
) -> None:
    if depth > 12:
        return
    if isinstance(node, dict):
        for key, value in cast(JsonDict, node).items():
            if depth == 0 and key in handled_top_keys:
                continue
            child_path = _format_param_path(path_str, key)
            _scan_plugin_param_font_refs(
                value,
                plugin_name=plugin_name,
                rel_source=rel_source,
                path_str=child_path,
                handled_top_keys=handled_top_keys,
                refs=refs,
                review_items=review_items,
                warnings=warnings,
                depth=depth + 1,
            )
    elif isinstance(node, list):
        for idx, item in enumerate(cast(list[Any], node)):
            child_path = f"{path_str}[{idx}]"
            _scan_plugin_param_font_refs(
                item,
                plugin_name=plugin_name,
                rel_source=rel_source,
                path_str=child_path,
                handled_top_keys=handled_top_keys,
                refs=refs,
                review_items=review_items,
                warnings=warnings,
                depth=depth + 1,
            )
    elif isinstance(node, str):
        embedded = _try_parse_embedded_json(node)
        if embedded is not None:
            _scan_plugin_param_font_refs(
                embedded,
                plugin_name=plugin_name,
                rel_source=rel_source,
                path_str=path_str,
                handled_top_keys=handled_top_keys,
                refs=refs,
                review_items=review_items,
                warnings=warnings,
                depth=depth + 1,
            )
            return
        for target in _extract_font_file_targets_from_string(node):
            refs.append(
                FontReferenceInfo(
                    source=rel_source,
                    kind="plugin_parameter_font",
                    family=None,
                    target=target,
                    format_hint=None,
                )
            )
            loc = f"{plugin_name}.{path_str}" if path_str else plugin_name
            reason = f"活动插件 `{plugin_name}` 参数 `{path_str}` 引用字体 `{target}`, 未自动改写, 请人工核查"
            review_items.append(
                FontReviewItem(
                    source=rel_source,
                    kind="plugin_parameter_font",
                    location=loc,
                    value=target,
                    reason=reason,
                )
            )
            warnings.append(reason)


def _strip_js_comments_preserving_lines(source: str) -> str:
    chars = list(source)
    n = len(chars)
    i = 0
    in_quote: str | None = None
    while i < n:
        ch = chars[i]
        if in_quote is not None:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == in_quote:
                in_quote = None
            i += 1
            continue
        if ch in {'"', "'", "`"}:
            in_quote = ch
            i += 1
            continue
        if ch == "/" and i + 1 < n and chars[i + 1] == "/":
            chars[i] = " "
            chars[i + 1] = " "
            i += 2
            while i < n and chars[i] not in {"\r", "\n"}:
                chars[i] = " "
                i += 1
            continue
        if ch == "/" and i + 1 < n and chars[i + 1] == "*":
            chars[i] = " "
            chars[i + 1] = " "
            i += 2
            while i < n:
                if chars[i] == "*" and i + 1 < n and chars[i + 1] == "/":
                    chars[i] = " "
                    chars[i + 1] = " "
                    i += 2
                    break
                if chars[i] not in {"\r", "\n"}:
                    chars[i] = " "
                i += 1
            continue
        i += 1
    return "".join(chars)


def _extract_balanced_call_snippet(source: str, open_paren_pos: int, *, max_len: int = 240) -> str:
    n = len(source)
    i = open_paren_pos
    depth = 0
    in_quote: str | None = None
    end = min(n, open_paren_pos + max_len)
    while i < end:
        ch = source[i]
        if in_quote is not None:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == in_quote:
                in_quote = None
            i += 1
            continue
        if ch in {'"', "'", "`"}:
            in_quote = ch
            i += 1
            continue
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                return source[open_paren_pos : i + 1]
        i += 1
    return source[open_paren_pos:end].strip()


def _extract_first_js_string_arg(args_paren: str) -> str | None:
    inner = args_paren.lstrip("(").strip()
    if not inner or inner[0] not in {'"', "'"}:
        return None
    quote = inner[0]
    i = 1
    buf: list[str] = []
    while i < len(inner):
        ch = inner[i]
        if ch == "\\" and i + 1 < len(inner):
            buf.append(inner[i + 1])
            i += 2
            continue
        if ch == quote:
            val = "".join(buf).strip()
            return val or None
        buf.append(ch)
        i += 1
    return None


def _decode_plugin_js_bytes(raw_bytes: bytes) -> str:
    for enc in ("utf-8-sig", "cp932", "shift_jis"):
        try:
            return raw_bytes.decode(enc)
        except UnicodeDecodeError:
            continue
    return raw_bytes.decode("utf-8", errors="replace")


def _scan_plugin_js_loaders(
    *,
    content_root: Path,
    game_root: Path,
    disabled_plugins: frozenset[str],
    auto_handled_plugins: frozenset[str],
) -> tuple[list[FontReferenceInfo], list[FontReviewItem], list[str]]:
    plugins_dir = content_root / "js" / "plugins"
    if not plugins_dir.is_dir():
        return [], [], []

    refs: list[FontReferenceInfo] = []
    review_items: list[FontReviewItem] = []
    warnings: list[str] = []

    js_files = sorted(
        (p for p in plugins_dir.rglob("*.js") if p.is_file()),
        key=lambda p: p.relative_to(plugins_dir).as_posix().casefold(),
    )
    for js_file in js_files:
        resolved = js_file.resolve(strict=False)
        if not resolved.is_relative_to(game_root):
            continue
        plugin_key = js_file.relative_to(plugins_dir).with_suffix("").as_posix().casefold()
        if plugin_key in disabled_plugins or plugin_key in auto_handled_plugins:
            continue
        try:
            source_text = _decode_plugin_js_bytes(js_file.read_bytes())
        except OSError:
            continue

        masked = _strip_js_comments_preserving_lines(source_text)
        rel_source = resolved.relative_to(game_root).as_posix()
        for match in _JS_FONT_LOADER_START_RE.finditer(masked):
            api = " ".join(match.group("api").split())
            open_paren = match.end() - 1
            args_snippet = _extract_balanced_call_snippet(masked, open_paren)
            compact_call = " ".join(f"{api}{args_snippet}".split())
            line_no = masked.count("\n", 0, match.start()) + 1
            family_hint = _extract_first_js_string_arg(args_snippet)

            refs.append(
                FontReferenceInfo(
                    source=rel_source,
                    kind="plugin_js_font_loader",
                    family=family_hint,
                    target=compact_call,
                    format_hint=None,
                )
            )
            reason = (
                f"插件脚本 `{rel_source}` 第 {line_no} 行调用 `{api}` 加载字体 "
                f"({compact_call}), 未自动改写, 请人工核查"
            )
            review_items.append(
                FontReviewItem(
                    source=rel_source,
                    kind="plugin_js_font_loader",
                    location=f"{rel_source}:{line_no}",
                    value=compact_call,
                    reason=reason,
                )
            )
            warnings.append(reason)

    return refs, review_items, warnings


def _inspect_and_rewrite_plugins(
    plugins_js_path: Path,
    *,
    content_root: Path,
    new_font_filename: str | None,
) -> tuple[
    list[FontReferenceInfo],
    str | None,
    list[FontReviewItem],
    list[str],
    frozenset[str],
    frozenset[str],
]:
    leading, plugins, suffix = _read_plugins_js(plugins_js_path)
    rel_source = plugins_js_path.relative_to(content_root).as_posix()
    refs: list[FontReferenceInfo] = []
    review_items: list[FontReviewItem] = []
    warnings: list[str] = []
    disabled_plugins: set[str] = set()
    auto_handled_plugins: set[str] = set()
    changed = False

    for entry in plugins:
        name = entry.get("name")
        if entry.get("status") is not True:
            if isinstance(name, str) and name.strip() and entry.get("status") is False:
                disabled_plugins.add(name.strip().casefold())
            continue
        params = _as_json_dict(entry.get("parameters"))
        if not isinstance(name, str) or params is None:
            continue

        handled_top_keys: set[str] = set()

        if name == "YEP_LoadCustomFonts":
            handled_top_keys.add("Font Filenames")
            auto_handled_plugins.add(name.casefold())
            families_raw = str(params.get("Font Families", ""))
            filenames_raw = str(params.get("Font Filenames", ""))
            families = [part.strip() for part in families_raw.split(",") if part.strip()]
            filenames = [part.strip() for part in filenames_raw.split(",") if part.strip()]
            for idx, fname in enumerate(filenames):
                fam = families[idx] if idx < len(families) else None
                refs.append(
                    FontReferenceInfo(
                        source=rel_source,
                        kind="plugin_YEP_LoadCustomFonts",
                        family=fam,
                        target=fname,
                        format_hint=None,
                    )
                )
            if new_font_filename is not None and filenames:
                params["Font Filenames"] = ", ".join([new_font_filename] * len(filenames))
                changed = True

        elif name == "FontLoad":
            auto_handled_plugins.add(name.casefold())
            for key, value in list(params.items()):
                url_match = _FONT_LOAD_URL_KEY_RE.match(key)
                if url_match is None or not isinstance(value, str) or not value.strip():
                    continue
                handled_top_keys.add(key)
                idx_suffix = url_match.group(1)
                family_val: str | None = None
                for url_prefix, name_prefix in _FONT_LOAD_NAME_KEY_MAP:
                    if key.startswith(url_prefix):
                        cand = params.get(f"{name_prefix}{idx_suffix}")
                        if isinstance(cand, str) and cand.strip():
                            family_val = cand.strip()
                        break
                refs.append(
                    FontReferenceInfo(
                        source=rel_source,
                        kind="plugin_FontLoad",
                        family=family_val,
                        target=value.strip(),
                        format_hint=None,
                    )
                )
                if new_font_filename is not None:
                    stripped = value.strip()
                    new_val = (
                        f"fonts/{new_font_filename}"
                        if "/" in stripped or stripped.casefold().startswith("fonts/")
                        else new_font_filename
                    )
                    if new_val != value:
                        params[key] = new_val
                        changed = True

        _scan_plugin_param_font_refs(
            params,
            plugin_name=name,
            rel_source=rel_source,
            path_str="",
            handled_top_keys=frozenset(handled_top_keys),
            refs=refs,
            review_items=review_items,
            warnings=warnings,
        )

    rewritten: str | None = None
    if changed:
        rebuilt_json = json.dumps(plugins, ensure_ascii=False, indent=4)
        rewritten = leading + rebuilt_json + suffix

    return (
        refs,
        rewritten,
        review_items,
        warnings,
        frozenset(disabled_plugins),
        frozenset(auto_handled_plugins),
    )


def _default_backup_dir(game_root: Path) -> Path:
    if game_root.name:
        return game_root.parent / f"{game_root.name}.att-font-backup"
    return game_root / ".att-font-backup"


def _discover_font_files(content_root: Path) -> list[Path]:
    fonts_dir = content_root / "fonts"
    if not fonts_dir.is_dir():
        return []
    found: list[Path] = []
    for item in sorted(fonts_dir.iterdir(), key=lambda p: p.name.casefold()):
        if item.is_file() and item.suffix.casefold() in _FONT_SUFFIXES:
            found.append(item)
    return found


def _resolve_preset_path(preset: str) -> Path:
    filename = _PRESET_FILENAMES.get(preset)
    if filename is None:
        raise CliError(
            EXIT_VALIDATION,
            "unknown_preset",
            f"未知的预设字体 `{preset}`; 可选值: {', '.join(_PRESET_FILENAMES)}",
        )
    repo_root = Path(__file__).resolve().parents[1]
    font_path = repo_root / "assets" / "fonts" / filename
    if not font_path.is_file():
        raise CliError(
            EXIT_FATAL,
            "preset_asset_missing",
            f"未在 `{font_path}` 找到内置预设字体 `{preset}`",
        )
    return font_path


def _atomic_write_bytes(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="wb",
            dir=path.parent,
            prefix=f".{path.name}.",
            suffix=".tmp",
            delete=False,
        ) as handle:
            tmp_path = Path(handle.name)
            handle.write(data)
        tmp_path.replace(path)
    except BaseException:
        if tmp_path is not None:
            with contextlib.suppress(OSError):
                tmp_path.unlink(missing_ok=True)
        raise


def _cmap_report_to_dict(cmap: FontCmapReport) -> JsonDict:
    payload = asdict(cmap)
    payload["supported_formats"] = list(cmap.supported_formats)
    return payload


def inspect_game_fonts(
    *,
    game_dir: Path,
    font_path: Path | None = None,
    coverage_text_paths: Sequence[Path] = (),
    coverage_game_data_dirs: Sequence[Path] = (),
) -> tuple[JsonDict, list[str]]:
    layout = discover_game_layout(game_dir)
    warnings: list[str] = []
    review_items: list[FontReviewItem] = []

    extra_text, coverage_sources = _collect_extra_coverage_text(
        coverage_text_paths=coverage_text_paths,
        coverage_game_data_dirs=coverage_game_data_dirs,
    )
    extra_unique_chars, _ = _collect_text_characters(extra_text)

    system_path = layout.content_root / "data" / "System.json"
    system_data = _as_json_dict(_parse_json_bytes(system_path.read_bytes(), context=str(system_path)))
    assert system_data is not None

    references: list[FontReferenceInfo] = []
    if layout.flavor == "mz":
        advanced = _as_json_dict(system_data.get("advanced"))
        if advanced is not None:
            main_font = advanced.get("mainFontFilename")
            number_font = advanced.get("numberFontFilename")
            if isinstance(main_font, str) and main_font.strip():
                references.append(
                    FontReferenceInfo(
                        source="data/System.json",
                        kind="mz_main_font",
                        family="rmmz-mainfont",
                        target=main_font.strip(),
                        format_hint=None,
                    )
                )
            if isinstance(number_font, str) and number_font.strip():
                references.append(
                    FontReferenceInfo(
                        source="data/System.json",
                        kind="mz_number_font",
                        family="rmmz-numberfont",
                        target=number_font.strip(),
                        format_hint=None,
                    )
                )

    css_files = _discover_css_files(layout)
    for css_path in css_files:
        css_refs, _, _, _ = _inspect_and_rewrite_css(
            css_path,
            game_root=layout.game_root,
            content_root=layout.content_root,
            new_font_filename=None,
            warnings=warnings,
            review_items=review_items,
        )
        references.extend(css_refs)

    disabled_plugins: frozenset[str] = frozenset()
    auto_handled_plugins: frozenset[str] = frozenset()
    plugins_js = layout.content_root / "js" / "plugins.js"
    if plugins_js.is_file():
        (
            plugin_refs,
            _,
            plugin_reviews,
            plugin_warnings,
            disabled_plugins,
            auto_handled_plugins,
        ) = _inspect_and_rewrite_plugins(
            plugins_js,
            content_root=layout.content_root,
            new_font_filename=None,
        )
        references.extend(plugin_refs)
        review_items.extend(plugin_reviews)
        warnings.extend(plugin_warnings)

    js_loader_refs, js_loader_reviews, js_loader_warnings = _scan_plugin_js_loaders(
        content_root=layout.content_root,
        game_root=layout.game_root,
        disabled_plugins=disabled_plugins,
        auto_handled_plugins=auto_handled_plugins,
    )
    references.extend(js_loader_refs)
    review_items.extend(js_loader_reviews)
    warnings.extend(js_loader_warnings)

    installed_fonts: list[JsonDict] = []
    checked_installed_complete: list[bool] = []
    for existing_font in _discover_font_files(layout.content_root):
        rel = existing_font.relative_to(layout.content_root).as_posix()
        entry: JsonDict = {
            "path": rel,
            "size_bytes": existing_font.stat().st_size,
            "suffix": existing_font.suffix.casefold(),
        }
        if existing_font.suffix.casefold() in {".ttf", ".otf"}:
            try:
                cmap = inspect_sfnt_font(existing_font, extra_text=extra_text)
                entry["cmap_checked"] = True
                entry["glyph_count"] = cmap.glyph_count
                entry["supported_formats"] = list(cmap.supported_formats)
                entry["checked_count"] = cmap.checked_count
                entry["baseline_checked_count"] = cmap.baseline_checked_count
                entry["extra_checked_count"] = cmap.extra_checked_count
                entry["coverage_ok"] = cmap.coverage_ok
                entry["coverage_complete"] = cmap.coverage_complete
                entry["missing_count"] = cmap.missing_count
                entry["baseline_missing_characters"] = cmap.baseline_missing_characters
                entry["extra_missing_characters"] = cmap.extra_missing_characters
                checked_installed_complete.append(cmap.coverage_complete)
                if font_path is None and extra_unique_chars and not cmap.coverage_complete:
                    _append_cmap_warnings(warnings, label=f"已安装字体 `{rel}` ", cmap=cmap)
            except CliError as err:
                entry["cmap_checked"] = False
                entry["cmap_error"] = err.message
        else:
            entry["cmap_checked"] = False
        installed_fonts.append(entry)

    target_font_report: JsonDict | None = None
    coverage_complete: bool | None = None
    if font_path is not None:
        cmap_report = inspect_sfnt_font(font_path, extra_text=extra_text)
        target_font_report = _cmap_report_to_dict(cmap_report)
        coverage_complete = cmap_report.coverage_complete
        if not cmap_report.coverage_complete:
            _append_cmap_warnings(warnings, label=f"目标字体 `{font_path.name}` ", cmap=cmap_report)
    elif checked_installed_complete:
        coverage_complete = all(checked_installed_complete)

    data: JsonDict = {
        "game_root": str(layout.game_root),
        "content_root": str(layout.content_root),
        "flavor": layout.flavor,
        "package_json": str(layout.package_json_path) if layout.package_json_path else None,
        "main_html": str(layout.main_html_path) if layout.main_html_path else None,
        "css_files": [p.relative_to(layout.game_root).as_posix() for p in css_files],
        "installed_fonts": installed_fonts,
        "references": [asdict(ref) for ref in references],
        "review_items": [asdict(item) for item in review_items],
        "coverage_sources": coverage_sources,
        "extra_character_count": len(extra_unique_chars),
        "coverage_complete": coverage_complete,
        "target_font": target_font_report,
    }
    return data, warnings


def _plan_mutations(
    layout: GameLayout,
    *,
    target_font: Path,
    all_font_faces: bool = False,
) -> tuple[list[ByteMutation], list[FontReferenceInfo], list[FontReviewItem], list[str], bool]:
    font_bytes = target_font.read_bytes()
    new_font_filename = target_font.name
    mutations: list[ByteMutation] = []
    references: list[FontReferenceInfo] = []
    review_items: list[FontReviewItem] = []
    warnings: list[str] = []
    number_font_preserved = False
    primary_asset_names: set[str] = set()
    preserved_number_assets: set[str] = set()

    dest_font_path = layout.content_root / "fonts" / new_font_filename
    rel_dest_font = dest_font_path.relative_to(layout.game_root).as_posix()
    existing_font_bytes = dest_font_path.read_bytes() if dest_font_path.is_file() else None
    if existing_font_bytes != font_bytes:
        mutations.append(
            ByteMutation(
                relative_path=rel_dest_font,
                original=existing_font_bytes,
                replacement=font_bytes,
            )
        )

    if layout.flavor == "mz":
        system_path = layout.content_root / "data" / "System.json"
        orig_system_bytes = system_path.read_bytes()
        orig_system_text = orig_system_bytes.decode("utf-8-sig")
        system_obj = _as_json_dict(_parse_json_bytes(orig_system_bytes, context=str(system_path)))
        assert system_obj is not None
        advanced = _as_json_dict(system_obj.get("advanced"))
        if advanced is None:
            advanced = {}
            system_obj["advanced"] = advanced
        old_main = advanced.get("mainFontFilename")
        old_num = advanced.get("numberFontFilename")

        if isinstance(old_main, str) and old_main.strip():
            primary_asset_names.add(Path(old_main.strip()).name.casefold())

        advanced["mainFontFilename"] = new_font_filename
        references.append(
            FontReferenceInfo(
                source="data/System.json",
                kind="mz_main_font",
                family="rmmz-mainfont",
                target=str(old_main or ""),
                format_hint=None,
            )
        )
        if isinstance(old_num, str) and old_num.strip():
            if old_num == old_main:
                advanced["numberFontFilename"] = new_font_filename
                references.append(
                    FontReferenceInfo(
                        source="data/System.json",
                        kind="mz_number_font",
                        family="rmmz-numberfont",
                        target=old_num,
                        format_hint=None,
                    )
                )
            else:
                number_font_preserved = True
                preserved_number_assets.add(Path(old_num.strip()).name.casefold())

        has_bom = orig_system_bytes.startswith(b"\xef\xbb\xbf")
        indent = 2 if "\n" in orig_system_text else None
        separators = (", ", ": ") if indent is not None else (",", ":")
        trailing_nl = "\n" if orig_system_text.endswith("\n") else ""
        new_system_text = json.dumps(system_obj, ensure_ascii=False, indent=indent, separators=separators)
        new_system_bytes = (("\ufeff" if has_bom else "") + new_system_text + trailing_nl).encode("utf-8")
        if new_system_bytes != orig_system_bytes:
            mutations.append(
                ByteMutation(
                    relative_path=system_path.relative_to(layout.game_root).as_posix(),
                    original=orig_system_bytes,
                    replacement=new_system_bytes,
                )
            )

    css_files = _discover_css_files(layout)
    # 预先收集所有 CSS 中的 GameFont/rmmz-mainfont 主字体资产名, 供跨文件引用匹配。
    for css_path in css_files:
        probe_warnings: list[str] = []
        probe_refs, _, _, _ = _inspect_and_rewrite_css(
            css_path,
            game_root=layout.game_root,
            content_root=layout.content_root,
            new_font_filename=None,
            warnings=probe_warnings,
        )
        for ref in probe_refs:
            if (ref.family or "").strip().casefold() in _PRIMARY_CSS_FAMILIES:
                base = _url_asset_basename(ref.target)
                if base:
                    primary_asset_names.add(base)

    for css_path in css_files:
        orig_css_bytes = css_path.read_bytes()
        rel_css = css_path.relative_to(layout.game_root).as_posix()
        css_refs, rewritten_css, encoding_used, has_utf8_bom = _inspect_and_rewrite_css(
            css_path,
            game_root=layout.game_root,
            content_root=layout.content_root,
            new_font_filename=new_font_filename,
            all_font_faces=all_font_faces,
            primary_asset_names=frozenset(primary_asset_names),
            preserved_number_assets=frozenset(preserved_number_assets),
            warnings=warnings,
            review_items=review_items,
        )
        references.extend(css_refs)
        new_css_bytes = _encode_css_text(
            rewritten_css,
            encoding=encoding_used,
            has_utf8_bom=has_utf8_bom,
            context=rel_css,
            warnings=warnings,
        )
        if new_css_bytes != orig_css_bytes:
            mutations.append(
                ByteMutation(
                    relative_path=rel_css,
                    original=orig_css_bytes,
                    replacement=new_css_bytes,
                )
            )

    disabled_plugins: frozenset[str] = frozenset()
    auto_handled_plugins: frozenset[str] = frozenset()
    plugins_js = layout.content_root / "js" / "plugins.js"
    if plugins_js.is_file():
        orig_plugins_bytes = plugins_js.read_bytes()
        (
            plugin_refs,
            rewritten_plugins,
            plugin_reviews,
            plugin_warnings,
            disabled_plugins,
            auto_handled_plugins,
        ) = _inspect_and_rewrite_plugins(
            plugins_js,
            content_root=layout.content_root,
            new_font_filename=new_font_filename,
        )
        references.extend(plugin_refs)
        review_items.extend(plugin_reviews)
        warnings.extend(plugin_warnings)
        if rewritten_plugins is not None:
            has_bom = orig_plugins_bytes.startswith(b"\xef\xbb\xbf")
            new_plugins_bytes = (("\ufeff" if has_bom else "") + rewritten_plugins).encode("utf-8")
            if new_plugins_bytes != orig_plugins_bytes:
                mutations.append(
                    ByteMutation(
                        relative_path=plugins_js.relative_to(layout.game_root).as_posix(),
                        original=orig_plugins_bytes,
                        replacement=new_plugins_bytes,
                    )
                )

    js_loader_refs, js_loader_reviews, js_loader_warnings = _scan_plugin_js_loaders(
        content_root=layout.content_root,
        game_root=layout.game_root,
        disabled_plugins=disabled_plugins,
        auto_handled_plugins=auto_handled_plugins,
    )
    references.extend(js_loader_refs)
    review_items.extend(js_loader_reviews)
    warnings.extend(js_loader_warnings)

    return mutations, references, review_items, warnings, number_font_preserved


def apply_font(
    *,
    game_dir: Path,
    font_path: Path | None,
    preset: str | None,
    backup_dir: Path | None,
    dry_run: bool,
    all_font_faces: bool = False,
    coverage_text_paths: Sequence[Path] = (),
    coverage_game_data_dirs: Sequence[Path] = (),
) -> tuple[JsonDict, list[str]]:
    layout = discover_game_layout(game_dir)
    selected_font = _resolve_preset_path(preset) if preset is not None else font_path
    assert selected_font is not None
    selected_font = selected_font.resolve(strict=False)

    extra_text, coverage_sources = _collect_extra_coverage_text(
        coverage_text_paths=coverage_text_paths,
        coverage_game_data_dirs=coverage_game_data_dirs,
    )
    extra_unique_chars, _ = _collect_text_characters(extra_text)
    cmap_report = inspect_sfnt_font(selected_font, extra_text=extra_text)

    warnings: list[str] = []
    if not cmap_report.coverage_complete:
        _append_cmap_warnings(warnings, label=f"目标字体 `{selected_font.name}` ", cmap=cmap_report)

    raw_backup_dir = backup_dir if backup_dir is not None else _default_backup_dir(layout.game_root)
    effective_backup_dir = raw_backup_dir.resolve(strict=False)
    manifest_path = effective_backup_dir / "manifest.json"
    if manifest_path.exists():
        existing_manifest = _as_json_dict(
            _parse_json_bytes(manifest_path.read_bytes(), context=str(manifest_path))
        )
        if existing_manifest is not None and existing_manifest.get("status") in {
            "applied",
            "prepared",
            "recovery_required",
        }:
            status_val = str(existing_manifest.get("status"))
            raise CliError(
                EXIT_VALIDATION,
                "unrestored_backup_exists",
                f"备份目录 `{effective_backup_dir}` 已存在状态为 `{status_val}` 的备份; "
                "请先执行还原/人工恢复或指定其他 --backup-dir",
            )

    mutations, references, review_items, plan_warnings, number_font_preserved = _plan_mutations(
        layout,
        target_font=selected_font,
        all_font_faces=all_font_faces,
    )
    warnings.extend(plan_warnings)
    if number_font_preserved:
        warnings.append("MZ 的 `advanced.numberFontFilename` 与 `mainFontFilename` 不同, 已保留原设置")

    planned_files = [
        {
            "relative_path": m.relative_path,
            "action": "create" if m.original is None else "modify",
            "before_sha256": _sha256_bytes(m.original) if m.original is not None else None,
            "after_sha256": _sha256_bytes(m.replacement),
        }
        for m in mutations
    ]

    result_data: JsonDict = {
        "game_root": str(layout.game_root),
        "content_root": str(layout.content_root),
        "flavor": layout.flavor,
        "dry_run": dry_run,
        "all_font_faces": all_font_faces,
        "selected_font": str(selected_font),
        "preset": preset,
        "backup_dir": str(effective_backup_dir),
        "number_font_preserved": number_font_preserved,
        "coverage_sources": coverage_sources,
        "extra_character_count": len(extra_unique_chars),
        "coverage_complete": cmap_report.coverage_complete,
        "target_font_cmap": {
            "sfnt_tag": cmap_report.sfnt_tag,
            "supported_formats": list(cmap_report.supported_formats),
            "glyph_count": cmap_report.glyph_count,
            "checked_count": cmap_report.checked_count,
            "baseline_checked_count": cmap_report.baseline_checked_count,
            "extra_checked_count": cmap_report.extra_checked_count,
            "missing_count": cmap_report.missing_count,
            "missing_characters": cmap_report.missing_characters,
            "baseline_missing_characters": cmap_report.baseline_missing_characters,
            "extra_missing_characters": cmap_report.extra_missing_characters,
            "unattached_variation_selectors": cmap_report.unattached_variation_selectors,
            "coverage_ok": cmap_report.coverage_ok,
            "coverage_complete": cmap_report.coverage_complete,
        },
        "references_found": len(references),
        "review_items": [asdict(item) for item in review_items],
        "mutations": planned_files,
    }

    if dry_run:
        return result_data, warnings

    effective_backup_dir.mkdir(parents=True, exist_ok=True)
    before_dir = effective_backup_dir / "before"
    before_dir.mkdir(parents=True, exist_ok=True)

    manifest_entries: list[JsonDict] = []
    for idx, mutation in enumerate(mutations, start=1):
        before_rel: str | None = None
        if mutation.original is not None:
            before_rel = f"before/{idx:06d}.bin"
            _atomic_write_bytes(effective_backup_dir / before_rel, mutation.original)
        manifest_entries.append(
            {
                "relative_path": mutation.relative_path,
                "created": mutation.original is None,
                "before_file": before_rel,
                "before_sha256": _sha256_bytes(mutation.original) if mutation.original is not None else None,
                "after_sha256": _sha256_bytes(mutation.replacement),
            }
        )

    manifest_obj: JsonDict = {
        "version": 2,
        "status": "prepared",
        "game_root": str(layout.game_root),
        "content_root": str(layout.content_root),
        "selected_font": str(selected_font),
        "entries": manifest_entries,
    }
    _atomic_write_bytes(
        manifest_path,
        (json.dumps(manifest_obj, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
    )

    written: list[ByteMutation] = []
    try:
        for mutation in mutations:
            target = layout.game_root / Path(mutation.relative_path)
            _atomic_write_bytes(target, mutation.replacement)
            written.append(mutation)
        manifest_obj["status"] = "applied"
        _atomic_write_bytes(
            manifest_path,
            (json.dumps(manifest_obj, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
        )
    except BaseException as err:
        rollback_failures: list[JsonDict] = []
        for mutation in reversed(written):
            target = layout.game_root / Path(mutation.relative_path)
            try:
                if mutation.original is None:
                    if target.exists():
                        target.unlink()
                else:
                    _atomic_write_bytes(target, mutation.original)
            except OSError as rb_err:
                rollback_failures.append(
                    {
                        "relative_path": mutation.relative_path,
                        "action": "unlink" if mutation.original is None else "restore",
                        "error": str(rb_err),
                    }
                )

        if rollback_failures:
            manifest_obj["status"] = "recovery_required"
            manifest_obj["rollback_failures"] = rollback_failures
            manifest_obj["apply_error"] = str(err)
        else:
            manifest_obj["status"] = "rolled_back"

        manifest_write_error: str | None = None
        try:
            _atomic_write_bytes(
                manifest_path,
                (json.dumps(manifest_obj, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
            )
        except OSError as mf_err:
            manifest_write_error = str(mf_err)

        if isinstance(err, KeyboardInterrupt):
            raise
        if rollback_failures:
            details: JsonDict = {
                "status": "recovery_required",
                "backup_dir": str(effective_backup_dir),
                "apply_error": str(err),
                "rollback_failures": rollback_failures,
            }
            if manifest_write_error is not None:
                details["manifest_write_error"] = manifest_write_error
            raise CliError(
                EXIT_FATAL,
                "rollback_failed_recovery_required",
                f"应用字体变更失败且回滚不完整 ({len(rollback_failures)} 项失败, 需人工恢复): {err}",
                details=details,
            ) from err
        fail_details: JsonDict = {
            "status": "rolled_back",
            "backup_dir": str(effective_backup_dir),
            "apply_error": str(err),
        }
        if manifest_write_error is not None:
            fail_details["manifest_write_error"] = manifest_write_error
        raise CliError(
            EXIT_FATAL,
            "apply_failed",
            f"应用字体变更时失败 (已回滚): {err}",
            details=fail_details,
        ) from err

    return result_data, warnings


def restore_font(*, game_dir: Path, backup_dir: Path | None) -> tuple[JsonDict, list[str]]:
    layout = discover_game_layout(game_dir)
    raw_backup_dir = backup_dir if backup_dir is not None else _default_backup_dir(layout.game_root)
    effective_backup_dir = raw_backup_dir.resolve(strict=False)
    manifest_path = effective_backup_dir / "manifest.json"
    if not manifest_path.is_file():
        raise CliError(
            EXIT_VALIDATION,
            "backup_manifest_missing",
            f"备份清单不存在: {manifest_path}",
        )

    manifest_obj = _as_json_dict(_parse_json_bytes(manifest_path.read_bytes(), context=str(manifest_path)))
    if manifest_obj is None or manifest_obj.get("version") != 2:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_backup_manifest",
            f"备份清单无效: {manifest_path}",
        )

    if manifest_obj.get("status") != "applied":
        raise CliError(
            EXIT_VALIDATION,
            "backup_not_restorable",
            f"备份清单状态为 `{manifest_obj.get('status')}`, 预期为 `applied`",
        )

    recorded_root = manifest_obj.get("game_root")
    if not isinstance(recorded_root, str) or Path(recorded_root).resolve(strict=False) != layout.game_root:
        raise CliError(
            EXIT_VALIDATION,
            "backup_game_mismatch",
            f"备份清单属于 `{recorded_root}`, 与当前游戏目录 `{layout.game_root}` 不匹配",
        )

    entries_raw = _as_json_list(manifest_obj.get("entries"))
    if entries_raw is None:
        raise CliError(EXIT_VALIDATION, "invalid_backup_manifest", "备份清单的 `entries` 必须是数组")

    # 修改任何文件前先执行漂移检测。
    resolved_entries: list[tuple[Path, bool, bytes | None, str]] = []
    drifts: list[str] = []
    for raw_entry in entries_raw:
        entry = _as_json_dict(raw_entry)
        if entry is None:
            raise CliError(EXIT_VALIDATION, "invalid_backup_manifest", "备份清单条目必须是 JSON 对象")
        rel_path = entry.get("relative_path")
        created = entry.get("created")
        before_file = entry.get("before_file")
        before_sha = entry.get("before_sha256")
        after_sha = entry.get("after_sha256")
        if not isinstance(rel_path, str) or not isinstance(created, bool) or not isinstance(after_sha, str):
            raise CliError(EXIT_VALIDATION, "invalid_backup_manifest", "备份清单条目字段格式无效")

        target = _ensure_within(layout.game_root / Path(rel_path), layout.game_root, label="还原目标")
        if not target.is_file():
            drifts.append(f"{rel_path}: 磁盘上文件缺失")
            continue
        current_sha = _sha256_bytes(target.read_bytes())
        if current_sha != after_sha:
            drifts.append(f"{rel_path}: 预期 SHA-256 为 {after_sha}, 实际为 {current_sha}")
            continue

        before_bytes: bytes | None = None
        if not created:
            if not isinstance(before_file, str) or not isinstance(before_sha, str):
                raise CliError(
                    EXIT_VALIDATION,
                    "invalid_backup_manifest",
                    f"{rel_path} 缺少变更前的备份元数据",
                )
            backup_file_path = _ensure_within(
                effective_backup_dir / Path(before_file),
                effective_backup_dir,
                label="备份文件",
            )
            if not backup_file_path.is_file():
                raise CliError(
                    EXIT_VALIDATION,
                    "backup_file_missing",
                    f"备份数据文件缺失: {backup_file_path}",
                )
            before_bytes = backup_file_path.read_bytes()
            if _sha256_bytes(before_bytes) != before_sha:
                raise CliError(
                    EXIT_VALIDATION,
                    "backup_corrupted",
                    f"备份数据文件 {before_file} 的 SHA-256 校验不匹配",
                )

        resolved_entries.append((target, created, before_bytes, rel_path))

    if drifts:
        raise CliError(
            EXIT_VALIDATION,
            "restore_drift_detected",
            "磁盘文件在应用字体后已被修改, 拒绝执行还原",
            details={"drifts": drifts},
        )

    restored_paths: list[str] = []
    deleted_paths: list[str] = []
    for target, created, before_bytes, rel_path in resolved_entries:
        if created:
            target.unlink()
            deleted_paths.append(rel_path)
        else:
            assert before_bytes is not None
            _atomic_write_bytes(target, before_bytes)
            restored_paths.append(rel_path)

    manifest_obj["status"] = "restored"
    _atomic_write_bytes(
        manifest_path,
        (json.dumps(manifest_obj, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
    )

    return {
        "game_root": str(layout.game_root),
        "backup_dir": str(effective_backup_dir),
        "restored_files": restored_paths,
        "deleted_files": deleted_paths,
    }, []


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
        if token in {"inspect", "apply", "restore"}:
            return token
    return "manage_rpg_maker_fonts"


def _build_parser() -> _JsonAwareArgumentParser:
    parser = _JsonAwareArgumentParser(
        prog="manage_rpg_maker_fonts.py",
        description="无状态 RPG Maker MV/MZ 字体检查、替换与还原工具。",
    )
    subparsers = parser.add_subparsers(dest="command", required=True, parser_class=_JsonAwareArgumentParser)

    inspect_p = subparsers.add_parser("inspect", help="检查游戏字体配置并可选校验目标字体 cmap 覆盖度")
    inspect_p.add_argument("--game-dir", required=True, help="RPG Maker MV/MZ 游戏目录路径")
    inspect_p.add_argument(
        "--font",
        default=None,
        help="可选的 .ttf/.otf 字体文件路径, 用于校验 cmap 字符覆盖度",
    )
    inspect_p.add_argument(
        "--coverage-text",
        action="append",
        default=[],
        metavar="PATH",
        help="可重复: 附加用于 cmap 覆盖度校验的 UTF-8 文本、JSON (如 att query --json) 或 JSONL 文件",
    )
    inspect_p.add_argument(
        "--coverage-game-data",
        action="append",
        default=[],
        metavar="DIR",
        help="可重复: 扫描写回后的游戏目录或 data/ 目录中的 data/*.json 与 js/plugins.js 译文字符",
    )
    inspect_p.add_argument("--json", action="store_true", help="向标准输出打印机器可读的 JSON 结果")

    apply_p = subparsers.add_parser("apply", help="安全替换游戏字体并生成可逆的校验备份")
    apply_p.add_argument("--game-dir", required=True, help="RPG Maker MV/MZ 游戏目录路径")
    font_group = apply_p.add_mutually_exclusive_group(required=True)
    font_group.add_argument("--font", default=None, help="用于替换的 .ttf/.otf 字体文件路径")
    font_group.add_argument(
        "--preset",
        choices=tuple(_PRESET_FILENAMES.keys()),
        default=None,
        help="内置 OFL 预设字体名称",
    )
    apply_p.add_argument(
        "--backup-dir",
        default=None,
        help="备份目录路径 (默认: 游戏目录外部同级路径 <game-dir>.att-font-backup)",
    )
    apply_p.add_argument(
        "--coverage-text",
        action="append",
        default=[],
        metavar="PATH",
        help="可重复: 附加用于 cmap 覆盖度校验的 UTF-8 文本、JSON (如 att query --json) 或 JSONL 文件",
    )
    apply_p.add_argument(
        "--coverage-game-data",
        action="append",
        default=[],
        metavar="DIR",
        help="可重复: 扫描写回后的游戏目录或 data/ 目录中的 data/*.json 与 js/plugins.js 译文字符",
    )
    apply_p.add_argument(
        "--all-font-faces",
        action="store_true",
        help="显式替换 CSS 中的全部 @font-face 规则 (默认仅优先替换主字体并保留图标/独立数字及非主字体规则)",
    )
    apply_p.add_argument("--dry-run", action="store_true", help="仅规划文件变更, 不写入磁盘")
    apply_p.add_argument("--json", action="store_true", help="向标准输出打印机器可读的 JSON 结果")

    restore_p = subparsers.add_parser("restore", help="依据带 SHA-256 校验的备份还原原始字体")
    restore_p.add_argument("--game-dir", required=True, help="RPG Maker MV/MZ 游戏目录路径")
    restore_p.add_argument(
        "--backup-dir",
        default=None,
        help="备份目录路径 (默认: 游戏目录外部同级路径 <game-dir>.att-font-backup)",
    )
    restore_p.add_argument("--json", action="store_true", help="向标准输出打印机器可读的 JSON 结果")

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

        if command == "inspect":
            font_arg = Path(args.font) if args.font else None
            cov_texts = [Path(p) for p in cast(list[str], args.coverage_text)]
            cov_dirs = [Path(p) for p in cast(list[str], args.coverage_game_data)]
            data, warnings = inspect_game_fonts(
                game_dir=Path(args.game_dir),
                font_path=font_arg,
                coverage_text_paths=cov_texts,
                coverage_game_data_dirs=cov_dirs,
            )
            if use_json:
                _emit_json(ok=True, command="inspect", exit_code=EXIT_SUCCESS, data=data, warnings=warnings)
            else:
                print(
                    f"已检查 `{data['game_root']}` ({data['flavor']}): "
                    f"共 {len(data['installed_fonts'])} 个字体文件, {len(data['references'])} 处字体引用, "
                    f"{len(data['review_items'])} 项人工核查提示"
                )
                for w in warnings:
                    print(f"警告: {w}", file=sys.stderr)
            return EXIT_SUCCESS

        if command == "apply":
            font_arg = Path(args.font) if args.font else None
            backup_arg = Path(args.backup_dir) if args.backup_dir else None
            cov_texts = [Path(p) for p in cast(list[str], args.coverage_text)]
            cov_dirs = [Path(p) for p in cast(list[str], args.coverage_game_data)]
            data, warnings = apply_font(
                game_dir=Path(args.game_dir),
                font_path=font_arg,
                preset=args.preset,
                backup_dir=backup_arg,
                dry_run=bool(args.dry_run),
                all_font_faces=bool(args.all_font_faces),
                coverage_text_paths=cov_texts,
                coverage_game_data_dirs=cov_dirs,
            )
            if use_json:
                _emit_json(ok=True, command="apply", exit_code=EXIT_SUCCESS, data=data, warnings=warnings)
            else:
                mode_label = "预演" if data["dry_run"] else "已应用"
                print(f"{mode_label}: `{data['game_root']}` 涉及 {len(data['mutations'])} 个文件")
                for w in warnings:
                    print(f"警告: {w}", file=sys.stderr)
            return EXIT_SUCCESS

        if command == "restore":
            backup_arg = Path(args.backup_dir) if args.backup_dir else None
            data, warnings = restore_font(game_dir=Path(args.game_dir), backup_dir=backup_arg)
            if use_json:
                _emit_json(ok=True, command="restore", exit_code=EXIT_SUCCESS, data=data, warnings=warnings)
            else:
                print(
                    f"已还原 `{data['game_root']}`: "
                    f"恢复 {len(data['restored_files'])} 个文件, 删除 {len(data['deleted_files'])} 个文件"
                )
            return EXIT_SUCCESS

        raise CliError(EXIT_VALIDATION, "unknown_command", f"不支持的子命令: {command}")

    except KeyboardInterrupt:
        if json_requested:
            _emit_json(
                ok=False,
                command=command_hint,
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
            _emit_json(
                ok=False,
                command=command_hint,
                exit_code=err.exit_code,
                data={},
                error=error_obj,
            )
        else:
            print(f"错误 [{err.code}]: {err.message}", file=sys.stderr)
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
            print(f"致命 I/O 错误: {err}", file=sys.stderr)
        return EXIT_FATAL

    finally:
        signal.signal(signal.SIGINT, previous_handler)


if __name__ == "__main__":
    raise SystemExit(main())
