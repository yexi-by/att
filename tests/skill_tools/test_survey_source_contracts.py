from __future__ import annotations

import json
import subprocess
import sys
import unittest
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "skills" / "_shared"))
sys.path.insert(0, str(ROOT / "skills" / "translate-with-att" / "scripts"))

from att_skill_tools import ToolError
from att_toolbox.coverage import coverage_projection
from att_toolbox.js import scan_javascript, static_code_targets
from att_toolbox.rpg import discover_game, parse_plugins
from att_toolbox.survey_io import load_survey, verify_source_baseline
from att_toolbox.survey_projection import project_rule_units, read_rules_manifest
from att_toolbox.survey_sources import scan_game


def _write_json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False), encoding="utf-8")


def _write_mz_game(root: Path, *, with_bootstrap: bool = False) -> None:
    (root / "data").mkdir(parents=True)
    (root / "js").mkdir(parents=True)
    (root / "js" / "rmmz_core.js").write_text("// core\n", encoding="utf-8")
    (root / "js" / "plugins.js").write_text("var $plugins = [];\n", encoding="utf-8")
    _write_json(
        root / "data" / "System.json",
        {
            "gameTitle": "标题",
            "currencyUnit": "",
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}},
            "elements": [],
            "skillTypes": [],
            "weaponTypes": [],
            "armorTypes": [],
            "equipTypes": [],
        },
    )
    if with_bootstrap:
        _write_json(root / "package.json", {"name": "survey", "main": "index.html"})
        (root / "index.html").write_text(
            '<script src="js/rmmz_core.js"></script>\n<script src="js/main.js"></script>\n',
            encoding="utf-8",
        )


class PluginsEnvelopeTests(unittest.TestCase):
    def test_line_comment_declaration_decoy_does_not_hide_real_assignment(self) -> None:
        plugins = parse_plugins(
            '// var $plugins = [{"name":"Decoy"}];\r\n'
            "// generated\r\n"
            '  var $plugins = [{"name":"Real","status":true,"description":"","parameters":{}}];\r\n',
            "plugins.js",
        )

        self.assertEqual([plugin.name for plugin in plugins], ["Real"])

    def test_only_the_current_att_envelope_is_accepted(self) -> None:
        invalid = [
            "/* generated */\nvar $plugins = [];",
            "const $plugins = [];",
            "let $plugins = [];",
            "var $plugins = []",
            "var $plugins = []; trailing",
        ]

        for text in invalid:
            with self.subTest(text=text), self.assertRaises(ToolError):
                parse_plugins(text, "plugins.js")


class JavaScriptSourceTests(unittest.TestCase):
    def test_utf16_escape_pairs_become_scalars_and_lone_surrogates_stay_serializable(self) -> None:
        source = r'const pair = "\uD83D\uDE00"; const lone = "\uD83D";'
        scan = scan_javascript(source)

        self.assertEqual([literal.value for literal in scan.literals], ["😀", "�"])
        self.assertEqual(
            [source[literal.start : literal.end] for literal in scan.literals],
            [r'"\uD83D\uDE00"', r'"\uD83D"'],
        )
        json.dumps([literal.value for literal in scan.literals], ensure_ascii=False).encode("utf-8")

    def test_extensionless_static_targets_include_node_style_javascript_candidates(self) -> None:
        self.assertEqual(
            set(static_code_targets("./helper", "js/main.js")),
            {
                "js/helper.js",
                "js/helper.mjs",
                "js/helper/index.js",
                "js/helper/index.mjs",
                "helper.js",
                "helper.mjs",
                "helper/index.js",
                "helper/index.mjs",
            },
        )

    def test_html_main_and_its_extensionless_dependency_are_scanned(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            _write_mz_game(game, with_bootstrap=True)
            (game / "js" / "main.js").write_text(
                'require("./helper");\ndrawText("主入口正文");\n',
                encoding="utf-8",
            )
            (game / "js" / "Helper.js").write_text('drawText("依赖正文");\n', encoding="utf-8")

            locations = scan_game(game).locations

            self.assertTrue(
                any(
                    item["physical_file"] == "js/main.js" and item["source_text"] == "主入口正文"
                    for item in locations
                )
            )
            self.assertTrue(
                any(
                    item["physical_file"] == "js/Helper.js" and item["source_text"] == "依赖正文"
                    for item in locations
                )
            )

    def test_survey_serializes_utf16_escape_pairs_and_lone_surrogates(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            _write_mz_game(game, with_bootstrap=True)
            (game / "js" / "main.js").write_text(
                r'drawText("\uD83D\uDE00"); drawText("\uD83D");' + "\n",
                encoding="utf-8",
            )

            bundle = scan_game(game)

            self.assertTrue(any(item["source_text"] == "😀" for item in bundle.locations))
            self.assertTrue(any(item["source_text"] == "�" for item in bundle.locations))
            json.dumps(bundle.locations, ensure_ascii=False).encode("utf-8")

    def test_display_literal_does_not_activate_an_extensionless_namesake_script(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            _write_mz_game(game, with_bootstrap=True)
            (game / "js" / "main.js").write_text(
                'require("./helper"); drawText("menu");\n',
                encoding="utf-8",
            )
            (game / "js" / "helper.js").write_text('drawText("正确依赖");\n', encoding="utf-8")
            (game / "js" / "menu.js").write_text('drawText("不应扫描");\n', encoding="utf-8")

            locations = scan_game(game).locations

            self.assertTrue(any(item["source_text"] == "正确依赖" for item in locations))
            self.assertFalse(any(item["source_text"] == "不应扫描" for item in locations))

    def test_multiline_loader_literal_activates_its_script(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            _write_mz_game(game, with_bootstrap=True)
            (game / "js" / "main.js").write_text(
                'require(\n  "./helper"\n);\n',
                encoding="utf-8",
            )
            (game / "js" / "helper.js").write_text('drawText("多行依赖");\n', encoding="utf-8")

            locations = scan_game(game).locations

            self.assertTrue(any(item["source_text"] == "多行依赖" for item in locations))


class SurveySourceSelectionTests(unittest.TestCase):
    def test_uppercase_json_remains_a_generic_candidate_without_rules_projection(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            _write_mz_game(game)
            _write_json(game / "data" / "Custom.JSON", {"text": "外部正文"})

            fact = next(item for item in scan_game(game).locations if item["source_text"] == "外部正文")

            self.assertEqual(fact["physical_file"], "data/Custom.JSON")
            self.assertEqual(fact["generic_kind"], "json_string")
            self.assertNotIn("rule", fact)
            self.assertNotIn("expected_manual_id", fact)

    def test_adding_a_javascript_candidate_invalidates_the_scan_baseline(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            _write_mz_game(game, with_bootstrap=True)
            (game / "js" / "main.js").write_text('require("./late");\n', encoding="utf-8")
            bundle = scan_game(game)

            (game / "js" / "late.js").write_text('drawText("新增正文");\n', encoding="utf-8")

            with self.assertRaises(ToolError):
                verify_source_baseline(bundle.summary, bundle.source_baseline)

    def test_a_direct_data_and_js_content_root_is_a_complete_scan_scope(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "content"
            _write_mz_game(game)

            discovered = discover_game(game)

            self.assertEqual(discovered.content_root, game.resolve())
            self.assertEqual(discovered.game_root, game.resolve())
            self.assertEqual(scan_game(game).summary["game_root"], str(game.resolve()))

    def test_mv_baseline_ignores_javascript_outside_the_content_root(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            content = game / "www"
            (content / "data").mkdir(parents=True)
            (content / "js").mkdir(parents=True)
            (content / "js" / "rpg_core.js").write_text("// core\n", encoding="utf-8")
            (content / "js" / "plugins.js").write_text("var $plugins = [];\n", encoding="utf-8")
            _write_json(
                content / "data" / "System.json",
                {
                    "gameTitle": "标题",
                    "currencyUnit": "",
                    "terms": {"basic": [], "commands": [], "params": [], "messages": {}},
                    "elements": [],
                    "skillTypes": [],
                    "weaponTypes": [],
                    "armorTypes": [],
                    "equipTypes": [],
                },
            )
            (game / "launcher.js").write_text("// launcher\n", encoding="utf-8")

            bundle = scan_game(game)
            selected = bundle.source_baseline["selection"]
            self.assertIsInstance(selected, dict)
            self.assertNotIn("launcher.js", selected["paths"])

            (game / "later-launcher.js").write_text("// later launcher\n", encoding="utf-8")
            verify_source_baseline(bundle.summary, bundle.source_baseline)


class CoverageProjectionTests(unittest.TestCase):
    def test_mixed_ownership_keeps_quest_title_and_description_in_one_generic_group(self) -> None:
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            game = root / "game"
            _write_mz_game(game, with_bootstrap=True)
            (game / "js/main.js").write_text(
                'const quest = { id: "quest_key", title: "Her Last Wish", description: "Bring it back to her." };\n'
                "window.currentQuest = quest;\n",
                encoding="utf-8",
            )
            survey_root = root / "survey"
            plan = root / "plan"
            script = ROOT / "skills/translate-with-att/scripts/rpg_maker_survey.py"

            def run(*arguments: str | Path) -> None:
                result = subprocess.run(
                    [sys.executable, "-B", str(script), *map(str, arguments)],
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    check=False,
                )
                self.assertEqual(result.returncode, 0, result.stderr)

            run("scan", "--game", game, "--output", survey_root)
            survey, locations, groups, _baseline = load_survey(survey_root)
            quest = [item for item in locations if item.get("physical_file") == "js/main.js"]
            self.assertEqual(len({item["review_group_id"] for item in quest}), 1)
            members_path = root / "members.jsonl"
            run(
                "members",
                "--survey",
                survey_root,
                "--group-id",
                quest[0]["review_group_id"],
                "--output",
                members_path,
            )
            rows = [json.loads(line) for line in members_path.read_text(encoding="utf-8").splitlines()]
            expected_candidates = []
            for row in rows:
                member = row["members"][0]
                if member["source_text"] == "quest_key":
                    row.update(owner="exclude")
                    continue
                candidate = member["candidate_id"]
                expected_candidates.append(candidate)
                row.update(
                    owner="generic",
                    groups=[{"id": "quest-entry", "kind": "quest", "candidate_ids": [candidate]}],
                )
            for row in (
                json.loads(line)
                for line in (survey_root / "ownership-decisions.jsonl")
                .read_text(encoding="utf-8")
                .splitlines()
            ):
                if row["target"] != "group:" + quest[0]["review_group_id"]:
                    row.update(owner="exclude")
                    rows.append(row)
            members_path.write_text(
                "".join(json.dumps(row) + "\n" for row in reversed(rows)), encoding="utf-8"
            )
            run("finalize", "--survey", survey_root, "--decisions", members_path, "--output", plan)

            generated = [
                json.loads(line)
                for line in (plan / "generic/input/js/main.js.jsonl").read_text(encoding="utf-8").splitlines()
            ]
            self.assertEqual(
                generated,
                [
                    {
                        "id": "quest-entry",
                        "kind": "quest",
                        "units": [
                            {"id": expected_candidates[0], "text": "Her Last Wish"},
                            {"id": expected_candidates[1], "text": "Bring it back to her."},
                        ],
                    }
                ],
            )
            _projection, candidates, complete, _plans = coverage_projection(
                plan / "coverage.json",
                survey,
                locations,
                groups,
                read_rules_manifest(plan / "rules-manifest.json"),
            )
            self.assertTrue(complete)
            self.assertEqual(candidates, set(expected_candidates))

    def test_unresolved_target_covers_all_members_when_detail_names_only_unsupported_subset(self) -> None:
        locations = [
            {
                "candidate_id": f"location-{number:06d}",
                "classification": "review",
                "review_group_id": "group-000001",
                "source": "data/Custom.json",
                "source_text": text,
                "physical_file": "data/Custom.json",
            }
            for number, text in ((1, "普通正文"), (2, "含\r回车"))
        ]
        coverage = {
            "complete": False,
            "engine": "mz",
            "builtin_candidate_ids": [],
            "resource_reference_candidate_ids": [],
            "structural_whitespace_candidate_ids": [],
            "dispositions": [],
            "unresolved": [
                {
                    "target": "group:group-000001",
                    "reason": "generic_roundtrip_not_supported",
                    "candidate_ids": ["location-000002"],
                }
            ],
            "missing_targets": [],
            "expected_ownership": [],
            "unit_projection": [],
            "counts": {
                "locations": 2,
                "review_groups": 1,
                "decisions": 1,
                "rules": 0,
                "generic_groups": 0,
                "unresolved": 1,
            },
        }
        with TemporaryDirectory() as temporary:
            path = Path(temporary) / "coverage.json"
            _write_json(path, coverage)

            _projection, _generic, complete, _plans = coverage_projection(
                path,
                {"engine": "mz"},
                locations,
                [{"group_id": "group-000001"}],
                [],
            )

            self.assertFalse(complete)


class SurveyRuleScopeTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.game = self.root / "game"
        self.survey = self.root / "survey"
        self.plan = self.root / "plan"
        self.mixed_note = "<HP表示条件:false>\n<desc:第一段说明>\n<desc:第二段说明>"
        _write_mz_game(self.game)
        for name in ("Actors", "Armors", "Classes", "Items", "Skills", "States", "Troops", "Weapons"):
            _write_json(self.game / f"data/{name}.json", [None])
        _write_json(
            self.game / "data/Enemies.json",
            [
                None,
                {"name": "敌人甲", "note": self.mixed_note},
                {"name": "敌人乙", "note": "独立说明"},
                {"name": "敌人丙", "note": "不应进入提取的备注"},
            ],
        )
        _write_json(
            self.game / "data/CommonEvents.json",
            [
                None,
                {
                    "list": [
                        {"code": 111, "parameters": [4, 1, 1, "阿莉丝"]},
                        {"code": 111, "parameters": [4, 2, 0]},
                        {"code": 111, "parameters": [0, 1, 0]},
                        {"code": 111, "parameters": [4, 3, 1, "不应进入提取的姓名"]},
                        {"code": 357, "parameters": [{"title": "任务标题", "key": "任务内部键"}]},
                    ]
                },
            ],
        )
        plugins = [
            {
                "name": "MenuLabels",
                "status": True,
                "description": "",
                "parameters": {"Buttons": json.dumps(["确认！", "取消", "内部标识"], ensure_ascii=False)},
            }
        ]
        (self.game / "js/plugins.js").write_text(
            "var $plugins = " + json.dumps(plugins, ensure_ascii=False) + ";\n", encoding="utf-8"
        )
        (self.game / "js/plugins").mkdir()
        (self.game / "js/plugins/MenuLabels.js").write_text(
            "/*:\n * @param Buttons\n * @type string[]\n */\n", encoding="utf-8"
        )
        result = self._run("scan", "--game", self.game, "--output", self.survey)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.metadata, self.locations, _groups, _baseline = load_survey(self.survey)

    def _run(self, *arguments: str | Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                sys.executable,
                "-B",
                str(ROOT / "skills/translate-with-att/scripts/rpg_maker_survey.py"),
                *map(str, arguments),
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
        )

    def _finalize(self, selected: dict[str, str | None]) -> subprocess.CompletedProcess[str]:
        rows = []
        for location in self.locations:
            if location["classification"] != "review":
                continue
            text = location["source_text"]
            row = {
                "target": f"candidate:{location['candidate_id']}",
                "game_root": self.metadata["game_root"],
                "owner": "rules" if text in selected else "exclude",
            }
            if selected.get(text) is not None:
                row["pattern"] = selected[text]
            rows.append(row)
        decisions = self.root / "decisions.jsonl"
        decisions.write_text(
            "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8"
        )
        return self._run("finalize", "--survey", self.survey, "--decisions", decisions, "--output", self.plan)

    def test_generated_rules_keep_selected_event_data_and_plugin_positions(self) -> None:
        result = self._finalize(
            {
                self.mixed_note: r"<desc:(?<text>[^<>]+)>",
                "独立说明": None,
                "阿莉丝": None,
                "确认！": None,
                "取消": None,
            }
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = read_rules_manifest(self.plan / "rules-manifest.json")
        self.assertEqual(
            {(row["rule"].get("file", row["rule"].get("plugin")), row["rule"]["path"]) for row in manifest},
            {
                ("Enemies.json", "[1].note"),
                ("Enemies.json", "[2].note"),
                ("CommonEvents.json", "[1].list[0].parameters[3]"),
                ("MenuLabels", "Buttons[0]"),
                ("MenuLabels", "Buttons[1]"),
            },
        )
        projected = project_rule_units(manifest, {row["candidate_id"]: row for row in self.locations})
        self.assertCountEqual(
            [row["source_text"] for row in projected],
            ["第一段说明", "第二段说明", "独立说明", "阿莉丝", "确认", "取消"],
        )
        self.assertTrue(
            any(row["manual_id"] == 'CommonEvents.json:1:list:1:parameters:4:"text[0]"' for row in projected)
        )
        nested_fields = [row for row in self.locations if row["source"] == "event-command:357:parameter:0"]
        self.assertEqual(len({row["review_group_id"] for row in nested_fields}), 2)

    def test_projection_rejects_broadened_selectors_even_when_proposals_agree(self) -> None:
        result = self._finalize({"独立说明": None, "阿莉丝": None})
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = read_rules_manifest(self.plan / "rules-manifest.json")
        replacements = {
            "Enemies.json": {"file": "Enemies.json", "path": "[].note"},
            "CommonEvents.json": {"code": 111, "parameter": 3},
        }
        for source, replacement in replacements.items():
            with self.subTest(source=source):
                altered = deepcopy(manifest)
                locations = {row["candidate_id"]: deepcopy(row) for row in self.locations}
                for row in altered:
                    if row["rule"].get("file") == source:
                        row["rule"] = replacement
                        for candidate_id in row["candidate_ids"]:
                            locations[candidate_id]["rule"] = replacement
                with self.assertRaisesRegex(ToolError, "实际来源范围与审核位置不一致"):
                    project_rule_units(altered, locations)

    def test_mixed_tags_require_reviewed_text_boundaries_before_publication(self) -> None:
        result = self._finalize({self.mixed_note: None})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("缺少明确的正文捕获", result.stderr)
        self.assertFalse(self.plan.exists())

    def test_invalid_capture_does_not_publish_a_plan(self) -> None:
        for pattern in ["", "正文", "(?<other>.+)", "(?<text>)", "(?=(?<text>.+))", "(?<text>不存在)"]:
            with self.subTest(pattern=pattern):
                result = self._finalize({"独立说明": pattern})
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.plan.exists())


class MzSpeakerTests(unittest.TestCase):
    def test_falsy_speakers_follow_mz_normalization_and_speaker_only_dialogue_is_kept(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            _write_mz_game(game)
            commands: list[dict[str, object]] = []
            for falsy in [None, False, 0, 0.0, ""]:
                commands.extend(
                    [
                        {"code": 101, "parameters": ["", 0, 0, 2, falsy]},
                        {"code": 401, "parameters": ["正文"]},
                    ]
                )
            commands.extend(
                [
                    {"code": 101, "parameters": ["", 0, 0, 2, "名字"]},
                    {"code": 0, "parameters": []},
                ]
            )
            _write_json(game / "data" / "CommonEvents.json", [None, {"list": commands}])

            locations = scan_game(game).locations

            self.assertEqual(
                sum(
                    item["source_text"] == "正文" and isinstance(item.get("expected_manual_id"), str)
                    for item in locations
                ),
                5,
            )
            speakers = [
                item
                for item in locations
                if item.get("expected_manual_id") and str(item["expected_manual_id"]).endswith(":speaker")
            ]
            self.assertEqual([item["source_text"] for item in speakers], ["名字"])
            dialogue = [
                item for item in locations if item.get("expected_manual_id") and item["source_text"] == "正文"
            ]
            self.assertEqual(len(dialogue), 5)
            self.assertTrue(all(item["content_kind"] == "lines" for item in dialogue))
            self.assertTrue(all(item["content_kind"] == "value" for item in speakers))

    def test_speaker_only_truthy_non_string_is_rejected(self) -> None:
        with TemporaryDirectory() as temporary:
            game = Path(temporary) / "game"
            _write_mz_game(game)
            _write_json(
                game / "data" / "CommonEvents.json",
                [None, {"list": [{"code": 101, "parameters": ["", 0, 0, 2, True]}]}],
            )

            with self.assertRaises(ToolError):
                scan_game(game)


if __name__ == "__main__":
    unittest.main()
