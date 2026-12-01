# ATT 2.0 5 阶段工作流核对清单

> 注：外部汉化工作区调用脚本时使用 `uv run --directory <ATT_DIR> --no-dev python scripts\<脚本>.py`，调用主程序使用 `<ATT_DIR>\att.exe`。

| 阶段 | 常用命令 | 核对要点 |
|---|---|---|
| **1. Init & Extract** | `att status --check-llm --json`<br>`uv run python scripts/inspect_rpg_maker.py --game-dir ... --emit-rules-seed ... --json`（MV/MZ 可选）<br>`uv run python scripts/jsonl_tool.py validate --mode input --json`（外部引擎）<br>`att init ... --json`<br>`att extract [--rules ...] [--dialogue-rules ...] [--placeholders ...] --json` | 原版目录保持只读；确认 `adapter`（`rpg_maker` / `jsonl`）与 `flavor`（`mv` / `mz`）；TOML 规则均声明 `version = 2` 且无路径冲突（冲突返回退出码 `2`） |
| **2. Mine & Curate** | `att mine [--profile ...] --out .\mine --json`<br>`att query --unit-id <ID> --before 2 --after 2 --json`（按需查上下文） | 审校 `terms.candidates.json` 与 `characters.candidates.json` 的频次、译名分歧与角色合并结果，定稿为 `terms.json` 与 `character-cards.json`（`version: 1`） |
| **3. Translate** | `att translate [--terms ...] [--cards ...] [--retry-rejected] --json` | 确认模型配置档与词表已生效；核查 `translated` / `rejected` / `skipped` 数量 |
| **4. Query & Patch** | `att query --status rejected --before 2 --after 2 --json`<br>`att query --flag <FLAG> --json`<br>`att patch [--dry-run] ... --json` | 排查 `rejected` 与 5 类 `review_flags`；`patch` 填还原后的原始控制符文本并附 `expected_source_hash` |
| **5. Write-Back & Verify** | `att write-back --out <TARGET_DIR> [--layout-rules ...] --json`<br>`uv run python scripts/manage_rpg_maker_fonts.py inspect\|apply ...`<br>`uv run python scripts/inspect_nwjs_runtime.py inspect ...`<br>`uv run python scripts/jsonl_tool.py validate --mode output --json` | 写回隔离目录（字体备份放工作目录）；处理 `layout_overflow` 告警；完成中文字体覆盖与启动验证，整理实机检查项 |
