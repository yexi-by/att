"""Unit tests for scripts/manage_rpg_maker_fonts.py."""

from __future__ import annotations

import json
import struct
from pathlib import Path
from typing import Any, cast
from unittest.mock import patch

import manage_rpg_maker_fonts as mf
import pytest


def _build_cmap_format4(codepoints: list[int]) -> bytes:
    sorted_cps = sorted({cp for cp in codepoints if 0 <= cp < 0xFFFF})
    segments: list[tuple[int, int, int]] = []
    for cp in sorted_cps:
        if segments and segments[-1][1] + 1 == cp:
            start, _, gid = segments[-1]
            segments[-1] = (start, cp, gid)
        else:
            segments.append((cp, cp, 1))
    # Add required 0xFFFF sentinel segment.
    segments.append((0xFFFF, 0xFFFF, 1))
    seg_count = len(segments)
    seg_count_x2 = seg_count * 2
    end_codes = b"".join(struct.pack(">H", s[1]) for s in segments)
    start_codes = b"".join(struct.pack(">H", s[0]) for s in segments)
    deltas: list[int] = []
    for idx, (start, _end, _gid) in enumerate(segments):
        if start == 0xFFFF:
            deltas.append(1)
        else:
            # Map start..end to non-zero glyph IDs starting at idx + 1.
            deltas.append(((idx + 1) - start) & 0xFFFF)
    id_deltas = b"".join(struct.pack(">H", d) for d in deltas)
    id_ranges = b"\x00\x00" * seg_count
    body = end_codes + b"\x00\x00" + start_codes + id_deltas + id_ranges
    total_len = 14 + len(body)
    header = struct.pack(">HHHHHHH", 4, total_len, 0, seg_count_x2, 2, 1, 0)
    return header + body


def _build_cmap_format12_or_13(codepoints: list[int], fmt: int = 12) -> bytes:
    sorted_cps = sorted({cp for cp in codepoints if 0 <= cp <= 0x10FFFF})
    groups: list[tuple[int, int]] = []
    for cp in sorted_cps:
        if groups and groups[-1][1] + 1 == cp:
            groups[-1] = (groups[-1][0], cp)
        else:
            groups.append((cp, cp))
    group_bytes = b"".join(
        struct.pack(">III", start, end, idx + 1) for idx, (start, end) in enumerate(groups)
    )
    total_len = 16 + len(group_bytes)
    header = struct.pack(">HHIII", fmt, 0, total_len, 0, len(groups))
    return header + group_bytes


def build_synthetic_sfnt(
    codepoints: list[int],
    *,
    sfnt_tag: bytes = b"\x00\x01\x00\x00",
    cmap_formats: tuple[int, ...] = (4,),
) -> bytes:
    subtables: list[tuple[int, int, bytes]] = []
    for fmt in cmap_formats:
        if fmt == 4:
            subtables.append((3, 1, _build_cmap_format4(codepoints)))
        elif fmt == 12:
            subtables.append((3, 10, _build_cmap_format12_or_13(codepoints, fmt=12)))
        elif fmt == 13:
            subtables.append((0, 5, _build_cmap_format12_or_13(codepoints, fmt=13)))

    enc_records_offset = 4 + 8 * len(subtables)
    sub_offset = enc_records_offset
    enc_records = bytearray()
    sub_blobs = bytearray()
    for platform_id, encoding_id, blob in subtables:
        enc_records.extend(struct.pack(">HHI", platform_id, encoding_id, sub_offset))
        sub_blobs.extend(blob)
        sub_offset += len(blob)

    cmap_table = struct.pack(">HH", 0, len(subtables)) + bytes(enc_records) + bytes(sub_blobs)
    sfnt_header = sfnt_tag + struct.pack(">HHHH", 1, 16, 0, 0)
    table_dir_entry = struct.pack(">4sIII", b"cmap", 0, 12 + 16, len(cmap_table))
    return sfnt_header + table_dir_entry + cmap_table


def _baseline_codepoints() -> list[int]:
    baseline = (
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
    return sorted({ord(ch) for ch in baseline})


def _run_cli(argv: list[str], capsys: pytest.CaptureFixture[str]) -> tuple[int, dict[str, Any]]:
    code = mf.main(argv)
    captured = capsys.readouterr()
    payload = json.loads(captured.out)
    assert isinstance(payload, dict)
    return code, cast(dict[str, Any], payload)


def _create_mv_game(
    root: Path,
    *,
    css_text: str,
    plugins_js: str | None = None,
    dual_package: bool = True,
) -> Path:
    www = root / "www"
    (www / "data").mkdir(parents=True, exist_ok=True)
    (www / "fonts").mkdir(parents=True, exist_ok=True)
    (www / "js").mkdir(parents=True, exist_ok=True)
    (www / "css").mkdir(parents=True, exist_ok=True)

    (www / "data" / "System.json").write_text(json.dumps({"gameTitle": "TestMV"}), encoding="utf-8")
    (www / "fonts" / "gamefont.css").write_text(css_text, encoding="utf-8")
    (www / "fonts" / "mplus-1m-regular.ttf").write_bytes(build_synthetic_sfnt([ord("A")]))
    (www / "js" / "rpg_core.js").write_text("// rpg_core", encoding="utf-8")
    (www / "index.html").write_text(
        '<!doctype html><html><head><link rel="stylesheet" href="fonts/gamefont.css">'
        "</head><body></body></html>",
        encoding="utf-8",
    )
    (root / "package.json").write_text(
        json.dumps({"name": "mv", "main": "www/index.html"}),
        encoding="utf-8",
    )
    if dual_package:
        (www / "package.json").write_text(json.dumps({"name": "mv", "main": "index.html"}), encoding="utf-8")
    if plugins_js is not None:
        (www / "js" / "plugins.js").write_text(plugins_js, encoding="utf-8")
    return root


def _create_mz_game(
    root: Path,
    *,
    main_font: str = "mplus-1m-regular.woff",
    number_font: str = "mplus-2p-bold-sub.woff",
) -> Path:
    (root / "data").mkdir(parents=True, exist_ok=True)
    (root / "fonts").mkdir(parents=True, exist_ok=True)
    (root / "js").mkdir(parents=True, exist_ok=True)
    (root / "css").mkdir(parents=True, exist_ok=True)

    system_obj = {
        "gameTitle": "TestMZ",
        "advanced": {
            "mainFontFilename": main_font,
            "numberFontFilename": number_font,
            "fallbackFonts": "Verdana, sans-serif",
            "fontSize": 26,
        },
    }
    (root / "data" / "System.json").write_text(
        json.dumps(system_obj, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    (root / "js" / "rmmz_core.js").write_text("// rmmz_core", encoding="utf-8")
    (root / "css" / "game.css").write_text(
        "#errorPrinter { font-family: rmmz-numberfont; }", encoding="utf-8"
    )
    (root / "fonts" / main_font).write_bytes(b"wOFFdummy")
    if number_font != main_font:
        (root / "fonts" / number_font).write_bytes(b"wOFFnum")
    (root / "index.html").write_text(
        '<!doctype html><html><head><link rel="stylesheet" href="css/game.css"></head><body></body></html>',
        encoding="utf-8",
    )
    (root / "package.json").write_text(json.dumps({"name": "mz", "main": "index.html"}), encoding="utf-8")
    return root


def test_sfnt_cmap_formats_and_ttcf_rejection(tmp_path: Path) -> None:
    ttf_4 = tmp_path / "fmt4.ttf"
    ttf_4.write_bytes(
        build_synthetic_sfnt(_baseline_codepoints(), sfnt_tag=b"\x00\x01\x00\x00", cmap_formats=(4,))
    )
    rep4 = mf.inspect_sfnt_font(ttf_4)
    assert rep4.sfnt_tag == "\x00\x01\x00\x00"
    assert rep4.supported_formats == (4,)
    assert rep4.coverage_ok is True

    otf_12 = tmp_path / "fmt12.otf"
    cps_with_astral = [*_baseline_codepoints(), 0x20000]
    otf_12.write_bytes(build_synthetic_sfnt(cps_with_astral, sfnt_tag=b"OTTO", cmap_formats=(4, 12)))
    rep12 = mf.inspect_sfnt_font(otf_12)
    assert rep12.sfnt_tag == "OTTO"
    assert rep12.supported_formats == (4, 12)
    assert rep12.coverage_ok is True
    assert rep12.glyph_count >= len(cps_with_astral)

    ttf_13 = tmp_path / "fmt13.ttf"
    ttf_13.write_bytes(build_synthetic_sfnt([ord("A"), ord("B")], cmap_formats=(13,)))
    rep13 = mf.inspect_sfnt_font(ttf_13)
    assert rep13.supported_formats == (13,)
    assert rep13.coverage_ok is False
    assert "汉" in rep13.missing_characters

    ttc_file = tmp_path / "collection.ttc"
    ttc_file.write_bytes(b"ttcf\x00\x01\x00\x00" + b"\x00" * 16)
    with pytest.raises(mf.CliError) as exc_info:
        mf.inspect_sfnt_font(ttc_file)
    assert exc_info.value.exit_code == 2
    assert exc_info.value.code == "ttc_collection_unsupported"


def test_bundled_preset_fonts_cmap_coverage() -> None:
    fonts_dir = Path(__file__).resolve().parents[2] / "assets" / "fonts"
    presets = {
        "noto-sans": "NotoSansCJKsc-Regular.otf",
        "noto-serif": "NotoSerifCJKsc-Regular.otf",
        "lxgw-wenkai": "LXGWWenKaiGB-Regular.ttf",
    }
    for preset, filename in presets.items():
        font_path = fonts_dir / filename
        if not font_path.is_file():
            pytest.skip(f"Bundled font {font_path} not present")
        rep = mf.inspect_sfnt_font(font_path)
        assert rep.coverage_ok is True, f"Preset {preset} missing: {rep.missing_characters}"
        assert rep.glyph_count > 40_000


def test_mv_multiface_comments_plugins_and_bracket_path(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    game_dir = tmp_path / "[kimochi] サキュバステスト"
    css = (
        "@font-face {\n"
        "  font-family: GameFont;\n"
        "  src: url('GenEiLateMin_v2.woff2') format('woff2');\n"
        "}\n"
        "@font-face {\n"
        "  font-family: MaleFont;\n"
        "  /*src: url('kf-b.ttf');*/\n"
        "  src: url('kf-b.woff2') format('woff2');\n"
        "}\n"
        "@font-face {\n"
        "  font-family: ENFont;\n"
        "  src: url('JosefinSans-Bold.ttf');\n"
        "}\n"
    )
    plugins_data = [
        {
            "name": "FontLoad",
            "status": True,
            "description": "",
            "parameters": {
                "フォント名1": "SuccubusFont",
                "フォントURL1": "fonts/JKG-L_3.woff2",
            },
        },
        {
            "name": "YEP_LoadCustomFonts",
            "status": True,
            "description": "",
            "parameters": {
                "Font Filenames": "CustomA.ttf, CustomB.woff2",
                "Font Families": "CustomA, CustomB",
            },
        },
    ]
    plugins_js = f"var $plugins =\n{json.dumps(plugins_data, ensure_ascii=False, indent=4)};\n"
    _create_mv_game(game_dir, css_text=css, plugins_js=plugins_js)

    new_font = tmp_path / "MySCFont.otf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), sfnt_tag=b"OTTO", cmap_formats=(4, 12)))

    orig_css_bytes = (game_dir / "www" / "fonts" / "gamefont.css").read_bytes()
    orig_plugins_bytes = (game_dir / "www" / "js" / "plugins.js").read_bytes()

    # Dry run makes zero writes.
    dry_code, dry_payload = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--dry-run", "--json"],
        capsys,
    )
    assert dry_code == 0
    assert dry_payload["data"]["dry_run"] is True
    assert not (game_dir / ".att-font-backup").exists()
    assert (game_dir / "www" / "fonts" / "gamefont.css").read_bytes() == orig_css_bytes

    # Apply using default backup dir.
    app_code, app_payload = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert app_code == 0
    assert app_payload["ok"] is True

    updated_css = (game_dir / "www" / "fonts" / "gamefont.css").read_text(encoding="utf-8")
    assert "font-family: GameFont;" in updated_css
    assert "font-family: MaleFont;" in updated_css
    assert "font-family: ENFont;" in updated_css
    assert "/*src: url('kf-b.ttf');*/" in updated_css
    assert "url('MySCFont.otf') format('opentype')" in updated_css
    assert "woff2" not in updated_css
    assert (game_dir / "www" / "fonts" / "MySCFont.otf").is_file()

    updated_plugins = (game_dir / "www" / "js" / "plugins.js").read_text(encoding="utf-8")
    assert '"フォント名1": "SuccubusFont"' in updated_plugins
    assert '"フォントURL1": "fonts/MySCFont.otf"' in updated_plugins
    assert '"Font Families": "CustomA, CustomB"' in updated_plugins
    assert '"Font Filenames": "MySCFont.otf, MySCFont.otf"' in updated_plugins

    # Refusing to overwrite un-restored backup -> exit 2.
    reapply_code, reapply_payload = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert reapply_code == 2
    assert reapply_payload["error"]["code"] == "unrestored_backup_exists"

    # Restore brings exact original bytes back and removes created font.
    res_code, res_payload = _run_cli(["restore", "--game-dir", str(game_dir), "--json"], capsys)
    assert res_code == 0
    assert res_payload["ok"] is True
    assert (game_dir / "www" / "fonts" / "gamefont.css").read_bytes() == orig_css_bytes
    assert (game_dir / "www" / "js" / "plugins.js").read_bytes() == orig_plugins_bytes
    assert not (game_dir / "www" / "fonts" / "MySCFont.otf").exists()


def test_mz_system_json_and_restore_drift_detection(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    game_dir = _create_mz_game(
        tmp_path / "mz_distinct",
        main_font="mplus-1m-regular.woff",
        number_font="mplus-2p-bold-sub.woff",
    )
    new_font = tmp_path / "TestWenKai.ttf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), cmap_formats=(4,)))
    backup_dir = tmp_path / "custom_backup"

    ins_code, ins_payload = _run_cli(
        ["inspect", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert ins_code == 0
    assert ins_payload["data"]["flavor"] == "mz"
    assert ins_payload["data"]["target_font"]["coverage_ok"] is True

    app_code, app_payload = _run_cli(
        [
            "apply",
            "--game-dir",
            str(game_dir),
            "--font",
            str(new_font),
            "--backup-dir",
            str(backup_dir),
            "--json",
        ],
        capsys,
    )
    assert app_code == 0
    assert app_payload["data"]["number_font_preserved"] is True

    sys_after = json.loads((game_dir / "data" / "System.json").read_text(encoding="utf-8"))
    assert sys_after["advanced"]["mainFontFilename"] == "TestWenKai.ttf"
    assert sys_after["advanced"]["numberFontFilename"] == "mplus-2p-bold-sub.woff"

    # Mutate file on disk to trigger drift detection on restore -> exit 2.
    (game_dir / "data" / "System.json").write_text('{"drifted": true}', encoding="utf-8")
    drift_code, drift_payload = _run_cli(
        ["restore", "--game-dir", str(game_dir), "--backup-dir", str(backup_dir), "--json"],
        capsys,
    )
    assert drift_code == 2
    assert drift_payload["error"]["code"] == "restore_drift_detected"


def test_mz_shared_number_font_and_sigint(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    game_dir = _create_mz_game(
        tmp_path / "mz_shared",
        main_font="kotori.ttf",
        number_font="kotori.ttf",
    )
    new_font = tmp_path / "SharedSC.ttf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), cmap_formats=(4,)))

    app_code, app_payload = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert app_code == 0
    assert app_payload["data"]["number_font_preserved"] is False
    sys_after = json.loads((game_dir / "data" / "System.json").read_text(encoding="utf-8"))
    assert sys_after["advanced"]["mainFontFilename"] == "SharedSC.ttf"
    assert sys_after["advanced"]["numberFontFilename"] == "SharedSC.ttf"

    with patch.object(mf, "inspect_game_fonts", side_effect=KeyboardInterrupt):
        sig_code, sig_payload = _run_cli(["inspect", "--game-dir", str(game_dir), "--json"], capsys)
    assert sig_code == 130
    assert sig_payload["exit_code"] == 130
    assert sig_payload["error"]["code"] == "cancelled"


def test_mv_root_html_linked_css_outside_www_inspect_apply_restore(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    game_dir = _create_mv_game(
        tmp_path / "mv_root_css",
        css_text="@font-face {\n  font-family: GameFont;\n  src: url('mplus-1m-regular.ttf');\n}\n",
        dual_package=False,
    )
    (game_dir / "package.json").write_text(json.dumps({"name": "mv", "main": "index.html"}), encoding="utf-8")
    (game_dir / "index.html").write_text(
        "<!doctype html><html><head>"
        '<link rel="stylesheet" href="extra.css">'
        '<link rel="stylesheet" href="styles/sub.css">'
        "</head><body></body></html>",
        encoding="utf-8",
    )
    orig_extra = "@font-face {\n  font-family: ExtraFont;\n  src: url('old.ttf') format('truetype');\n}\n"
    orig_sub = '@font-face {\n  font-family: SubFont;\n  src: url("../www/fonts/old.woff2");\n}\n'
    (game_dir / "extra.css").write_text(orig_extra, encoding="utf-8")
    (game_dir / "styles").mkdir()
    (game_dir / "styles" / "sub.css").write_text(orig_sub, encoding="utf-8")

    ins_code, ins_payload = _run_cli(["inspect", "--game-dir", str(game_dir), "--json"], capsys)
    assert ins_code == 0
    assert ins_payload["data"]["css_files"] == ["www/fonts/gamefont.css", "extra.css", "styles/sub.css"]
    sources = {ref["source"] for ref in ins_payload["data"]["references"]}
    assert sources == {"www/fonts/gamefont.css", "extra.css", "styles/sub.css"}

    new_font = tmp_path / "RootSC.otf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), sfnt_tag=b"OTTO", cmap_formats=(4,)))

    app_code, app_payload = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert app_code == 0
    mutated_paths = {m["relative_path"] for m in app_payload["data"]["mutations"]}
    assert {"www/fonts/RootSC.otf", "www/fonts/gamefont.css", "extra.css", "styles/sub.css"} <= mutated_paths

    updated_extra = (game_dir / "extra.css").read_text(encoding="utf-8")
    assert "url('www/fonts/RootSC.otf') format('opentype')" in updated_extra
    updated_sub = (game_dir / "styles" / "sub.css").read_text(encoding="utf-8")
    assert 'url("../www/fonts/RootSC.otf")' in updated_sub
    updated_gamefont = (game_dir / "www" / "fonts" / "gamefont.css").read_text(encoding="utf-8")
    assert "url('RootSC.otf')" in updated_gamefont

    res_code, _ = _run_cli(["restore", "--game-dir", str(game_dir), "--json"], capsys)
    assert res_code == 0
    assert (game_dir / "extra.css").read_text(encoding="utf-8") == orig_extra
    assert (game_dir / "styles" / "sub.css").read_text(encoding="utf-8") == orig_sub
    assert not (game_dir / "www" / "fonts" / "RootSC.otf").exists()


def test_css_preserves_inline_comment_between_url_and_format(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    css = (
        "@font-face {\n  font-family: GameFont;\n  src: url('old.woff2') /* keep me */ format('woff2');\n}\n"
    )
    game_dir = _create_mv_game(tmp_path / "mv_comment", css_text=css)
    new_font = tmp_path / "CommentFont.otf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), sfnt_tag=b"OTTO", cmap_formats=(4,)))

    app_code, _ = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert app_code == 0
    updated_css = (game_dir / "www" / "fonts" / "gamefont.css").read_text(encoding="utf-8")
    assert "url('CommentFont.otf') /* keep me */ format('opentype')" in updated_css


def test_atomic_write_bytes_cleans_tmp_on_replace_error(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    game_dir = _create_mv_game(
        tmp_path / "mv_atomic",
        css_text="@font-face {\n  font-family: GameFont;\n  src: url('mplus-1m-regular.ttf');\n}\n",
    )
    new_font = tmp_path / "AtomicSC.otf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), sfnt_tag=b"OTTO", cmap_formats=(4,)))
    backup_dir = tmp_path / "backup"

    with patch.object(Path, "replace", side_effect=OSError("locked")):
        code, payload = _run_cli(
            [
                "apply",
                "--game-dir",
                str(game_dir),
                "--font",
                str(new_font),
                "--backup-dir",
                str(backup_dir),
                "--json",
            ],
            capsys,
        )
    assert code == 1
    assert payload["error"]["code"] == "io_error"
    assert list(backup_dir.rglob("*.tmp")) == []
    assert list(game_dir.rglob("*.tmp")) == []


def test_mz_missing_advanced_object_inspect_and_apply_dry_run(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    game_dir = tmp_path / "mz_no_advanced"
    (game_dir / "data").mkdir(parents=True, exist_ok=True)
    (game_dir / "fonts").mkdir(parents=True, exist_ok=True)
    (game_dir / "js").mkdir(parents=True, exist_ok=True)
    (game_dir / "css").mkdir(parents=True, exist_ok=True)

    (game_dir / "data" / "System.json").write_text(
        json.dumps({"gameTitle": "NoAdvancedMZ"}, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    (game_dir / "js" / "rmmz_core.js").write_text("// rmmz_core", encoding="utf-8")
    (game_dir / "package.json").write_text(json.dumps({"name": "mz", "main": "index.html"}), encoding="utf-8")
    (game_dir / "index.html").write_text(
        "<!doctype html><html><head></head><body></body></html>", encoding="utf-8"
    )

    new_font = tmp_path / "MzNoAdv.otf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), sfnt_tag=b"OTTO", cmap_formats=(4, 12)))

    ins_code, ins_payload = _run_cli(
        ["inspect", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert ins_code == 0
    assert ins_payload["data"]["flavor"] == "mz"
    assert ins_payload["data"]["references"] == []
    assert ins_payload["data"]["target_font"]["coverage_ok"] is True

    dry_code, dry_payload = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--dry-run", "--json"],
        capsys,
    )
    assert dry_code == 0
    assert dry_payload["data"]["dry_run"] is True
    assert dry_payload["data"]["flavor"] == "mz"
    assert dry_payload["data"]["number_font_preserved"] is False
    mutated = {m["relative_path"]: m["action"] for m in dry_payload["data"]["mutations"]}
    assert mutated == {"fonts/MzNoAdv.otf": "create", "data/System.json": "modify"}
    assert "advanced" not in json.loads((game_dir / "data" / "System.json").read_text(encoding="utf-8"))

    # Apply for real and verify `"advanced": {"mainFontFilename": "MzNoAdv.otf"}` is created cleanly.
    app_code, _ = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert app_code == 0
    sys_after = json.loads((game_dir / "data" / "System.json").read_text(encoding="utf-8"))
    assert sys_after["advanced"]["mainFontFilename"] == "MzNoAdv.otf"


def test_mv_gamefont_css_with_bom_local_and_multiple_urls(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    css_body = (
        "@font-face {\n"
        "  font-family: GameFont;\n"
        "  src: local('GameFont'), url('a.woff2') format('woff2'), url('a.ttf') format('truetype');\n"
        "}\n"
    )
    game_dir = _create_mv_game(tmp_path / "mv_bom_multi_url", css_text=css_body)
    css_path = game_dir / "www" / "fonts" / "gamefont.css"
    orig_css_bytes = b"\xef\xbb\xbf" + css_body.encode("utf-8")
    css_path.write_bytes(orig_css_bytes)

    new_font = tmp_path / "BomMulti.otf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), sfnt_tag=b"OTTO", cmap_formats=(4, 12)))

    ins_code, ins_payload = _run_cli(
        ["inspect", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert ins_code == 0
    assert ins_payload["data"]["flavor"] == "mv"
    css_refs = [r for r in ins_payload["data"]["references"] if r["source"] == "www/fonts/gamefont.css"]
    assert [(r["target"], r["format_hint"]) for r in css_refs] == [
        ("a.woff2", "woff2"),
        ("a.ttf", "truetype"),
    ]

    app_code, _ = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert app_code == 0
    updated_bytes = css_path.read_bytes()
    assert updated_bytes.startswith(b"\xef\xbb\xbf")
    updated_text = updated_bytes.decode("utf-8-sig")
    assert "local('GameFont')" in updated_text
    assert (
        "src: local('GameFont'), url('BomMulti.otf') format('opentype'), "
        "url('BomMulti.otf') format('opentype');"
    ) in updated_text

    res_code, _ = _run_cli(["restore", "--game-dir", str(game_dir), "--json"], capsys)
    assert res_code == 0
    assert css_path.read_bytes() == orig_css_bytes


def test_plugins_js_lexical_scanner_preserves_comments_and_decoys(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    plugins_payload = [
        {
            "name": "FontLoad",
            "status": True,
            "description": "Contains ] and var $plugins = []; inside JSON string",
            "parameters": {
                "FontName1": "OrigFont",
                "FontUrl1": "fonts/Orig.woff2",
            },
        },
        {
            "name": "YEP_LoadCustomFonts",
            "status": True,
            "description": "",
            "parameters": {
                "Font Filenames": "OldCustom.ttf",
                "Font Families": "OldCustom",
            },
        },
    ]
    leading_comments = (
        "// Example: var $plugins = [];\n"
        "/* Block header\n"
        ' * var $plugins = [{"name": "Fake", "status": true, "parameters": {}}];\n'
        " */\n"
        'var decoyStr = "var $plugins = [];";\n'
        "var decoyTpl = `var $plugins = [];`;\n"
        'var $plugins_backup = [{"name": "Backup", "status": true, "parameters": {}}];\n'
        "var /* kw */ $plugins /* id */ = /* inline */ "
    )
    trailing_comments = ";\n// generated\n/* trailing block */\n"
    plugins_js_text = (
        leading_comments + json.dumps(plugins_payload, ensure_ascii=False, indent=4) + trailing_comments
    )

    game_dir = _create_mv_game(
        tmp_path / "mv_commented_plugins",
        css_text="@font-face {\n  font-family: GameFont;\n  src: url('orig.woff2');\n}\n",
        plugins_js=plugins_js_text,
    )
    plugins_path = game_dir / "www" / "js" / "plugins.js"
    orig_plugins_bytes = plugins_path.read_bytes()

    ins_code, ins_payload = _run_cli(["inspect", "--game-dir", str(game_dir), "--json"], capsys)
    assert ins_code == 0
    plugin_refs = [r for r in ins_payload["data"]["references"] if r["source"] == "js/plugins.js"]
    assert {(r["kind"], r["target"]) for r in plugin_refs} == {
        ("plugin_FontLoad", "fonts/Orig.woff2"),
        ("plugin_YEP_LoadCustomFonts", "OldCustom.ttf"),
    }

    new_font = tmp_path / "CommentedSC.otf"
    new_font.write_bytes(build_synthetic_sfnt(_baseline_codepoints(), sfnt_tag=b"OTTO", cmap_formats=(4, 12)))

    app_code, app_payload = _run_cli(
        ["apply", "--game-dir", str(game_dir), "--font", str(new_font), "--json"],
        capsys,
    )
    assert app_code == 0
    assert app_payload["ok"] is True

    updated_plugins = plugins_path.read_text(encoding="utf-8")
    assert updated_plugins.startswith(leading_comments)
    assert updated_plugins.endswith(trailing_comments)
    assert '"FontUrl1": "fonts/CommentedSC.otf"' in updated_plugins
    assert '"Font Filenames": "CommentedSC.otf"' in updated_plugins

    res_code, res_payload = _run_cli(["restore", "--game-dir", str(game_dir), "--json"], capsys)
    assert res_code == 0
    assert res_payload["ok"] is True
    assert plugins_path.read_bytes() == orig_plugins_bytes
