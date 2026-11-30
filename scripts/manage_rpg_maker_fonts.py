"""Stateless RPG Maker MV/MZ font inspector, applier, and drift-safe restorer."""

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
    missing_characters: str
    unattached_variation_selectors: str
    coverage_ok: bool


@dataclass(frozen=True, slots=True)
class FontReferenceInfo:
    source: str
    kind: str
    family: str | None
    target: str
    format_hint: str | None


@dataclass(frozen=True, slots=True)
class ByteMutation:
    relative_path: str
    original: bytes | None
    replacement: bytes


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _reject_json_constant(constant: str) -> NoReturn:
    raise ValueError(f"Non-standard JSON constant `{constant}` is forbidden")


def _parse_json_bytes(raw: bytes, *, context: str) -> Any:
    try:
        text = raw.decode("utf-8-sig")
    except UnicodeDecodeError as err:
        raise CliError(EXIT_VALIDATION, "invalid_utf8", f"`{context}` is not valid UTF-8: {err}") from err
    try:
        return json.loads(text, parse_constant=_reject_json_constant)
    except ValueError as err:
        raise CliError(EXIT_VALIDATION, "invalid_json", f"`{context}` is not valid JSON: {err}") from err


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
            f"{label} escapes game root `{resolved_root}`: {resolved_path}",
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
    resolved = _ensure_within(candidate, game_root, label=f"HTML asset `{raw_ref}`")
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
    """Discover MV/MZ content root, flavor, package.json, and HTML entry."""

    if not game_dir.exists() or not game_dir.is_dir():
        raise CliError(
            EXIT_VALIDATION,
            "invalid_game_dir",
            f"`--game-dir` is not an existing directory: {game_dir}",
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
            raise CliError(EXIT_VALIDATION, "invalid_system_json", f"`{root_system}` must be a JSON object")
        advanced = _as_json_dict(system_obj.get("advanced"))
        is_mz = (content_root / "js" / "rmmz_core.js").is_file() or (
            advanced is not None and "mainFontFilename" in advanced
        )
        flavor = "mz" if is_mz else "mv"
    else:
        raise CliError(
            EXIT_VALIDATION,
            "not_rpg_maker_game",
            f"Neither `www/data/System.json` nor `data/System.json` exists under `{game_dir}`",
        )

    # Verify System.json is valid JSON for MV too.
    if flavor == "mv":
        system_obj = _as_json_dict(
            _parse_json_bytes(system_bytes, context=str(content_root / "data" / "System.json"))
        )
        if system_obj is None:
            raise CliError(
                EXIT_VALIDATION,
                "invalid_system_json",
                f"`{content_root / 'data' / 'System.json'}` must be a JSON object",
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
            raise CliError(EXIT_VALIDATION, "invalid_package_json", f"`{pkg_path}` must be a JSON object")
        if selected_pkg is None:
            selected_pkg = pkg_path
        main_raw = pkg_data.get("main")
        if isinstance(main_raw, str) and main_raw.strip():
            parsed = urlsplit(main_raw.strip())
            if parsed.scheme or parsed.netloc:
                raise CliError(
                    EXIT_VALIDATION,
                    "invalid_package_main",
                    f"`{pkg_path}` main entry cannot be a remote URL: {main_raw}",
                )
            rel_main = unquote(parsed.path)
            candidate_html = pkg_path.parent / Path(rel_main)
            resolved_html = _ensure_within(candidate_html, game_root, label="package.json main")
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
        raise CliError(EXIT_VALIDATION, "invalid_font_table", "Font table offset out of bounds (u16)")
    return int(struct.unpack_from(">H", data, offset)[0])


def _u32(data: bytes, offset: int) -> int:
    if offset < 0 or offset + 4 > len(data):
        raise CliError(EXIT_VALIDATION, "invalid_font_table", "Font table offset out of bounds (u32)")
    return int(struct.unpack_from(">I", data, offset)[0])


def _parse_cmap_format_4(data: bytes, offset: int) -> set[int]:
    length = _u16(data, offset + 2)
    end = offset + length
    if length < 16 or end > len(data):
        raise CliError(EXIT_VALIDATION, "invalid_cmap_format_4", "Invalid cmap format 4 subtable length")
    seg_count = _u16(data, offset + 6) // 2
    end_codes = offset + 14
    start_codes = end_codes + 2 * seg_count + 2
    deltas = start_codes + 2 * seg_count
    ranges = deltas + 2 * seg_count
    if ranges + 2 * seg_count > end:
        raise CliError(EXIT_VALIDATION, "invalid_cmap_format_4", "Truncated cmap format 4 segment arrays")

    codepoints: set[int] = set()
    for idx in range(seg_count):
        seg_end = _u16(data, end_codes + 2 * idx)
        seg_start = _u16(data, start_codes + 2 * idx)
        delta = _u16(data, deltas + 2 * idx)
        range_pos = ranges + 2 * idx
        range_offset = _u16(data, range_pos)
        if seg_start > seg_end:
            raise CliError(EXIT_VALIDATION, "invalid_cmap_format_4", "Reversed cmap format 4 segment range")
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
                        "cmap format 4 glyphIdArray offset out of bounds",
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
        raise CliError(EXIT_VALIDATION, f"invalid_cmap_format_{fmt}", f"Invalid cmap format {fmt} length")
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
                f"Invalid cmap format {fmt} codepoint range",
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
    """Parse SFNT cmap format 4/12/13 and check Simplified Chinese coverage."""

    if not font_path.exists() or not font_path.is_file():
        raise CliError(EXIT_VALIDATION, "font_not_found", f"Font file does not exist: {font_path}")
    try:
        data = font_path.read_bytes()
    except OSError as err:
        raise CliError(EXIT_FATAL, "io_read_error", f"Failed to read font `{font_path}`: {err}") from err

    if data[:4] == b"ttcf":
        raise CliError(
            EXIT_VALIDATION,
            "ttc_collection_unsupported",
            f"TTC/OTC font collections are not supported; provide a single .ttf or .otf file: {font_path}",
        )
    if len(data) < 12 or data[:4] not in _SFNT_MAGICS:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_sfnt_font",
            f"Not a recognized single SFNT (.ttf/.otf) font file: {font_path}",
        )

    sfnt_tag = data[:4].decode("latin-1")
    num_tables = _u16(data, 4)
    cmap_offset: int | None = None
    cmap_length: int | None = None
    for idx in range(num_tables):
        pos = 12 + idx * 16
        if pos + 16 > len(data):
            raise CliError(EXIT_VALIDATION, "invalid_sfnt_font", "Truncated SFNT table directory")
        if data[pos : pos + 4] == b"cmap":
            cmap_offset = _u32(data, pos + 8)
            cmap_length = _u32(data, pos + 12)
            break

    if cmap_offset is None or cmap_length is None or cmap_offset + cmap_length > len(data):
        raise CliError(
            EXIT_VALIDATION, "missing_cmap_table", f"Font `{font_path}` lacks a valid `cmap` table"
        )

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
            f"Font `{font_path}` has no readable Unicode cmap format 4/12/13 subtable",
        )

    checked_base, _ = _collect_text_characters(_BASELINE_CHARACTERS)
    checked_extra, unattached = _collect_text_characters(extra_text)
    all_checked = "".join(sorted(set(checked_base) | set(checked_extra), key=ord))
    missing = "".join(ch for ch in all_checked if ord(ch) not in codepoints)

    return FontCmapReport(
        path=str(font_path),
        sfnt_tag=sfnt_tag,
        supported_formats=tuple(sorted(formats)),
        glyph_count=len(codepoints),
        checked_count=len(all_checked),
        missing_characters=missing,
        unattached_variation_selectors=unattached,
        coverage_ok=(len(missing) == 0 and len(unattached) == 0),
    )


def _strip_css_comments_preserving_length(css: str) -> str:
    """Replace /* ... */ comments with spaces while keeping character offsets identical."""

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
    """Find (body_start, body_end) spans for @font-face { ... } blocks in comment-masked CSS."""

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


def _inspect_and_rewrite_css(
    css_path: Path,
    *,
    game_root: Path,
    content_root: Path,
    new_font_filename: str | None,
) -> tuple[list[FontReferenceInfo], str]:
    raw_css = css_path.read_text(encoding="utf-8-sig")
    masked = _strip_css_comments_preserving_length(raw_css)
    blocks = _find_font_face_blocks(masked)
    refs: list[FontReferenceInfo] = []
    edits: list[tuple[int, int, str]] = []

    rel_source = css_path.relative_to(game_root).as_posix()
    target_url = (
        _css_relative_font_url(css_path, content_root / "fonts" / new_font_filename)
        if new_font_filename is not None
        else None
    )
    new_fmt = _font_format_for_suffix(new_font_filename) if new_font_filename is not None else None

    for body_start, body_end in blocks:
        block_masked = masked[body_start:body_end]
        fam_match = _CSS_FAMILY_RE.search(block_masked)
        family = _clean_css_family(fam_match.group("val")) if fam_match else None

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

            if target_url is not None:
                edits.append((abs_url_start, abs_url_end, f"url({quote}{target_url}{quote})"))
                if fmt_match is not None and new_fmt is not None:
                    fmt_abs_start = abs_url_end + fmt_match.start("func")
                    fmt_abs_end = abs_url_end + fmt_match.end("func")
                    fmt_quote = fmt_match.group("quote") or "'"
                    edits.append((fmt_abs_start, fmt_abs_end, f"format({fmt_quote}{new_fmt}{fmt_quote})"))

    if not edits:
        return refs, raw_css

    rebuilt = raw_css
    for start, end, replacement in sorted(edits, key=lambda item: item[0], reverse=True):
        rebuilt = rebuilt[:start] + replacement + rebuilt[end:]
    return refs, rebuilt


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
            f"`{plugins_js_path}` is not valid UTF-8: {err}",
        ) from err

    after_ident = _find_var_plugins_decl(raw)
    if after_ident is None:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"Could not parse `$plugins` array in `{plugins_js_path}`",
        )
    eq_pos = _skip_js_trivia(raw, after_ident)
    if eq_pos >= len(raw) or raw[eq_pos] != "=":
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"Could not parse `$plugins` array in `{plugins_js_path}`",
        )
    arr_start = _skip_js_trivia(raw, eq_pos + 1)
    if arr_start >= len(raw) or raw[arr_start] != "[":
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"Could not parse `$plugins` array in `{plugins_js_path}`",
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
            f"Could not parse `$plugins` array in `{plugins_js_path}`",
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
            f"Invalid JSON inside `{plugins_js_path}`: {err}",
        ) from err
    if parsed is None:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_plugins_js",
            f"`$plugins` in `{plugins_js_path}` is not a list",
        )
    entries: list[JsonDict] = []
    for item in parsed:
        item_dict = _as_json_dict(item)
        if item_dict is not None:
            entries.append(item_dict)
    return leading, entries, suffix


def _inspect_and_rewrite_plugins(
    plugins_js_path: Path,
    *,
    content_root: Path,
    new_font_filename: str | None,
) -> tuple[list[FontReferenceInfo], str | None]:
    leading, plugins, suffix = _read_plugins_js(plugins_js_path)
    rel_source = plugins_js_path.relative_to(content_root).as_posix()
    refs: list[FontReferenceInfo] = []
    changed = False

    for entry in plugins:
        if entry.get("status") is not True:
            continue
        name = entry.get("name")
        params = _as_json_dict(entry.get("parameters"))
        if not isinstance(name, str) or params is None:
            continue

        if name == "YEP_LoadCustomFonts":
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
            for key, value in list(params.items()):
                url_match = _FONT_LOAD_URL_KEY_RE.match(key)
                if url_match is None or not isinstance(value, str) or not value.strip():
                    continue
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

    if not changed:
        return refs, None

    rebuilt_json = json.dumps(plugins, ensure_ascii=False, indent=4)
    return refs, leading + rebuilt_json + suffix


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
            f"Unknown preset `{preset}`; expected one of: {', '.join(_PRESET_FILENAMES)}",
        )
    repo_root = Path(__file__).resolve().parents[1]
    font_path = repo_root / "assets" / "fonts" / filename
    if not font_path.is_file():
        raise CliError(
            EXIT_FATAL,
            "preset_asset_missing",
            f"Bundled preset font `{preset}` not found at `{font_path}`",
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


def inspect_game_fonts(
    *,
    game_dir: Path,
    font_path: Path | None = None,
) -> tuple[JsonDict, list[str]]:
    layout = discover_game_layout(game_dir)
    warnings: list[str] = []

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
        css_refs, _ = _inspect_and_rewrite_css(
            css_path,
            game_root=layout.game_root,
            content_root=layout.content_root,
            new_font_filename=None,
        )
        references.extend(css_refs)

    plugins_js = layout.content_root / "js" / "plugins.js"
    if plugins_js.is_file():
        plugin_refs, _ = _inspect_and_rewrite_plugins(
            plugins_js,
            content_root=layout.content_root,
            new_font_filename=None,
        )
        references.extend(plugin_refs)

    installed_fonts: list[JsonDict] = []
    for existing_font in _discover_font_files(layout.content_root):
        rel = existing_font.relative_to(layout.content_root).as_posix()
        entry: JsonDict = {
            "path": rel,
            "size_bytes": existing_font.stat().st_size,
            "suffix": existing_font.suffix.casefold(),
        }
        if existing_font.suffix.casefold() in {".ttf", ".otf"}:
            try:
                cmap = inspect_sfnt_font(existing_font)
                entry["cmap_checked"] = True
                entry["glyph_count"] = cmap.glyph_count
                entry["supported_formats"] = list(cmap.supported_formats)
                entry["coverage_ok"] = cmap.coverage_ok
                entry["missing_count"] = len(cmap.missing_characters)
            except CliError as err:
                entry["cmap_checked"] = False
                entry["cmap_error"] = err.message
        else:
            entry["cmap_checked"] = False
        installed_fonts.append(entry)

    target_font_report: JsonDict | None = None
    if font_path is not None:
        cmap_report = inspect_sfnt_font(font_path)
        target_font_report = asdict(cmap_report)
        target_font_report["supported_formats"] = list(cmap_report.supported_formats)
        if not cmap_report.coverage_ok:
            missing_n = len(cmap_report.missing_characters)
            warnings.append(f"Target font `{font_path.name}` is missing {missing_n} baseline characters")

    data: JsonDict = {
        "game_root": str(layout.game_root),
        "content_root": str(layout.content_root),
        "flavor": layout.flavor,
        "package_json": str(layout.package_json_path) if layout.package_json_path else None,
        "main_html": str(layout.main_html_path) if layout.main_html_path else None,
        "css_files": [p.relative_to(layout.game_root).as_posix() for p in css_files],
        "installed_fonts": installed_fonts,
        "references": [asdict(ref) for ref in references],
        "target_font": target_font_report,
    }
    return data, warnings


def _plan_mutations(
    layout: GameLayout,
    *,
    target_font: Path,
) -> tuple[list[ByteMutation], list[FontReferenceInfo], bool]:
    font_bytes = target_font.read_bytes()
    new_font_filename = target_font.name
    mutations: list[ByteMutation] = []
    references: list[FontReferenceInfo] = []
    number_font_preserved = False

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

    for css_path in _discover_css_files(layout):
        orig_css_bytes = css_path.read_bytes()
        css_refs, rewritten_css = _inspect_and_rewrite_css(
            css_path,
            game_root=layout.game_root,
            content_root=layout.content_root,
            new_font_filename=new_font_filename,
        )
        references.extend(css_refs)
        has_bom = orig_css_bytes.startswith(b"\xef\xbb\xbf")
        new_css_bytes = (("\ufeff" if has_bom else "") + rewritten_css).encode("utf-8")
        if new_css_bytes != orig_css_bytes:
            mutations.append(
                ByteMutation(
                    relative_path=css_path.relative_to(layout.game_root).as_posix(),
                    original=orig_css_bytes,
                    replacement=new_css_bytes,
                )
            )

    plugins_js = layout.content_root / "js" / "plugins.js"
    if plugins_js.is_file():
        orig_plugins_bytes = plugins_js.read_bytes()
        plugin_refs, rewritten_plugins = _inspect_and_rewrite_plugins(
            plugins_js,
            content_root=layout.content_root,
            new_font_filename=new_font_filename,
        )
        references.extend(plugin_refs)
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

    return mutations, references, number_font_preserved


def apply_font(
    *,
    game_dir: Path,
    font_path: Path | None,
    preset: str | None,
    backup_dir: Path | None,
    dry_run: bool,
) -> tuple[JsonDict, list[str]]:
    layout = discover_game_layout(game_dir)
    selected_font = _resolve_preset_path(preset) if preset is not None else font_path
    assert selected_font is not None
    selected_font = selected_font.resolve(strict=False)
    cmap_report = inspect_sfnt_font(selected_font)

    warnings: list[str] = []
    if not cmap_report.coverage_ok:
        missing_n = len(cmap_report.missing_characters)
        warnings.append(f"Target font `{selected_font.name}` is missing {missing_n} baseline characters")

    raw_backup_dir = backup_dir if backup_dir is not None else layout.game_root / ".att-font-backup"
    effective_backup_dir = raw_backup_dir.resolve(strict=False)
    manifest_path = effective_backup_dir / "manifest.json"
    if manifest_path.exists():
        existing_manifest = _as_json_dict(
            _parse_json_bytes(manifest_path.read_bytes(), context=str(manifest_path))
        )
        if existing_manifest is not None and existing_manifest.get("status") in {"applied", "prepared"}:
            raise CliError(
                EXIT_VALIDATION,
                "unrestored_backup_exists",
                f"Backup directory `{effective_backup_dir}` already contains an un-restored backup; "
                "restore it or choose a different --backup-dir",
            )

    mutations, references, number_font_preserved = _plan_mutations(layout, target_font=selected_font)
    if number_font_preserved:
        warnings.append("MZ `advanced.numberFontFilename` differs from `mainFontFilename` and was preserved")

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
        "selected_font": str(selected_font),
        "preset": preset,
        "backup_dir": str(effective_backup_dir),
        "number_font_preserved": number_font_preserved,
        "target_font_cmap": {
            "sfnt_tag": cmap_report.sfnt_tag,
            "supported_formats": list(cmap_report.supported_formats),
            "glyph_count": cmap_report.glyph_count,
            "coverage_ok": cmap_report.coverage_ok,
        },
        "references_found": len(references),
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
        for mutation in reversed(written):
            target = layout.game_root / Path(mutation.relative_path)
            try:
                if mutation.original is None:
                    if target.exists():
                        target.unlink()
                else:
                    _atomic_write_bytes(target, mutation.original)
            except OSError:
                pass
        manifest_obj["status"] = "rolled_back"
        with contextlib.suppress(OSError):
            _atomic_write_bytes(
                manifest_path,
                (json.dumps(manifest_obj, ensure_ascii=False, indent=2) + "\n").encode("utf-8"),
            )
        if isinstance(err, KeyboardInterrupt):
            raise
        raise CliError(EXIT_FATAL, "apply_failed", f"Failed while applying font mutations: {err}") from err

    return result_data, warnings


def restore_font(*, game_dir: Path, backup_dir: Path | None) -> tuple[JsonDict, list[str]]:
    layout = discover_game_layout(game_dir)
    raw_backup_dir = backup_dir if backup_dir is not None else layout.game_root / ".att-font-backup"
    effective_backup_dir = raw_backup_dir.resolve(strict=False)
    manifest_path = effective_backup_dir / "manifest.json"
    if not manifest_path.is_file():
        raise CliError(
            EXIT_VALIDATION,
            "backup_manifest_missing",
            f"Backup manifest does not exist: {manifest_path}",
        )

    manifest_obj = _as_json_dict(_parse_json_bytes(manifest_path.read_bytes(), context=str(manifest_path)))
    if manifest_obj is None or manifest_obj.get("version") != 2:
        raise CliError(
            EXIT_VALIDATION,
            "invalid_backup_manifest",
            f"Invalid backup manifest: {manifest_path}",
        )

    if manifest_obj.get("status") != "applied":
        raise CliError(
            EXIT_VALIDATION,
            "backup_not_restorable",
            f"Backup manifest status is `{manifest_obj.get('status')}`, expected `applied`",
        )

    recorded_root = manifest_obj.get("game_root")
    if not isinstance(recorded_root, str) or Path(recorded_root).resolve(strict=False) != layout.game_root:
        raise CliError(
            EXIT_VALIDATION,
            "backup_game_mismatch",
            f"Backup manifest belongs to `{recorded_root}`, not `{layout.game_root}`",
        )

    entries_raw = _as_json_list(manifest_obj.get("entries"))
    if entries_raw is None:
        raise CliError(EXIT_VALIDATION, "invalid_backup_manifest", "Manifest `entries` must be a list")

    # Drift detection before modifying anything.
    resolved_entries: list[tuple[Path, bool, bytes | None, str]] = []
    drifts: list[str] = []
    for raw_entry in entries_raw:
        entry = _as_json_dict(raw_entry)
        if entry is None:
            raise CliError(EXIT_VALIDATION, "invalid_backup_manifest", "Manifest entry must be a JSON object")
        rel_path = entry.get("relative_path")
        created = entry.get("created")
        before_file = entry.get("before_file")
        before_sha = entry.get("before_sha256")
        after_sha = entry.get("after_sha256")
        if not isinstance(rel_path, str) or not isinstance(created, bool) or not isinstance(after_sha, str):
            raise CliError(EXIT_VALIDATION, "invalid_backup_manifest", "Malformed manifest entry fields")

        target = _ensure_within(layout.game_root / Path(rel_path), layout.game_root, label="restore target")
        if not target.is_file():
            drifts.append(f"{rel_path}: missing on disk")
            continue
        current_sha = _sha256_bytes(target.read_bytes())
        if current_sha != after_sha:
            drifts.append(f"{rel_path}: expected sha256 {after_sha}, found {current_sha}")
            continue

        before_bytes: bytes | None = None
        if not created:
            if not isinstance(before_file, str) or not isinstance(before_sha, str):
                raise CliError(
                    EXIT_VALIDATION,
                    "invalid_backup_manifest",
                    f"Missing before metadata for {rel_path}",
                )
            backup_file_path = _ensure_within(
                effective_backup_dir / Path(before_file),
                effective_backup_dir,
                label="backup file",
            )
            if not backup_file_path.is_file():
                raise CliError(
                    EXIT_VALIDATION,
                    "backup_file_missing",
                    f"Backup payload missing: {backup_file_path}",
                )
            before_bytes = backup_file_path.read_bytes()
            if _sha256_bytes(before_bytes) != before_sha:
                raise CliError(
                    EXIT_VALIDATION,
                    "backup_corrupted",
                    f"Backup payload SHA-256 mismatch for {before_file}",
                )

        resolved_entries.append((target, created, before_bytes, rel_path))

    if drifts:
        raise CliError(
            EXIT_VALIDATION,
            "restore_drift_detected",
            "Refusing to restore because files on disk changed after apply",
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
        description="Stateless RPG Maker MV/MZ font inspector, applier, and restorer.",
    )
    subparsers = parser.add_subparsers(dest="command", required=True, parser_class=_JsonAwareArgumentParser)

    inspect_p = subparsers.add_parser("inspect", help="Inspect game font setup and optional font cmap")
    inspect_p.add_argument("--game-dir", required=True, help="Path to RPG Maker MV/MZ game directory")
    inspect_p.add_argument(
        "--font",
        default=None,
        help="Optional .ttf/.otf font file to verify cmap coverage",
    )
    inspect_p.add_argument("--json", action="store_true", help="Emit machine-readable JSON to stdout")

    apply_p = subparsers.add_parser("apply", help="Safely apply a replacement font with reversible backup")
    apply_p.add_argument("--game-dir", required=True, help="Path to RPG Maker MV/MZ game directory")
    font_group = apply_p.add_mutually_exclusive_group(required=True)
    font_group.add_argument("--font", default=None, help="Path to replacement .ttf/.otf font file")
    font_group.add_argument(
        "--preset",
        choices=tuple(_PRESET_FILENAMES.keys()),
        default=None,
        help="Bundled OFL preset font name",
    )
    apply_p.add_argument(
        "--backup-dir",
        default=None,
        help="Backup directory (default: <game-dir>/.att-font-backup)",
    )
    apply_p.add_argument("--dry-run", action="store_true", help="Plan mutations without writing to disk")
    apply_p.add_argument("--json", action="store_true", help="Emit machine-readable JSON to stdout")

    restore_p = subparsers.add_parser("restore", help="Restore original fonts using SHA-256 verified backup")
    restore_p.add_argument("--game-dir", required=True, help="Path to RPG Maker MV/MZ game directory")
    restore_p.add_argument(
        "--backup-dir",
        default=None,
        help="Backup directory (default: <game-dir>/.att-font-backup)",
    )
    restore_p.add_argument("--json", action="store_true", help="Emit machine-readable JSON to stdout")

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
            data, warnings = inspect_game_fonts(game_dir=Path(args.game_dir), font_path=font_arg)
            if use_json:
                _emit_json(ok=True, command="inspect", exit_code=EXIT_SUCCESS, data=data, warnings=warnings)
            else:
                print(
                    f"Inspected `{data['game_root']}` ({data['flavor']}): "
                    f"{len(data['installed_fonts'])} font file(s), {len(data['references'])} reference(s)"
                )
            return EXIT_SUCCESS

        if command == "apply":
            font_arg = Path(args.font) if args.font else None
            backup_arg = Path(args.backup_dir) if args.backup_dir else None
            data, warnings = apply_font(
                game_dir=Path(args.game_dir),
                font_path=font_arg,
                preset=args.preset,
                backup_dir=backup_arg,
                dry_run=bool(args.dry_run),
            )
            if use_json:
                _emit_json(ok=True, command="apply", exit_code=EXIT_SUCCESS, data=data, warnings=warnings)
            else:
                mode_label = "DRY-RUN" if data["dry_run"] else "APPLIED"
                print(f"{mode_label}: {len(data['mutations'])} file(s) for `{data['game_root']}`")
            return EXIT_SUCCESS

        if command == "restore":
            backup_arg = Path(args.backup_dir) if args.backup_dir else None
            data, warnings = restore_font(game_dir=Path(args.game_dir), backup_dir=backup_arg)
            if use_json:
                _emit_json(ok=True, command="restore", exit_code=EXIT_SUCCESS, data=data, warnings=warnings)
            else:
                print(
                    f"RESTORED `{data['game_root']}`: "
                    f"{len(data['restored_files'])} restored, {len(data['deleted_files'])} deleted"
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
