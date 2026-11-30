# ATT 2.0 5 阶段工作流核对清单

| 阶段 | 核心命令 | 核对要点 |
|---|---|---|
| **1. Init & Extract** | `att status --check-llm --json`<br>`uv run python scripts/inspect_rpg_maker.py --game-dir ... --emit-rules-seed ... --json`（MV/MZ 可选）<br>`uv run python scripts/jsonl_tool.py validate --mode input --json`（外部引擎）<br>`att init ... --json`<br>`att extract [--rules ...] [--dialogue-rules ...] [--placeholders ...] --json` | 原版游戏只读；确认 `adapter`（`rpg_maker` / `jsonl`）与 `flavor`（`mv` / `mz`）；所有 TOML 规则带 `version = 2` 且无物理路径冲突（exit `2`） |
| **2. Mine & Curate** | `att mine [--profile fast] --out .\mine --json`<br>`att query --unit-id <ID> --before 2 --after 2 --json`（按需消歧） | 全引擎一致；核对 `terms.candidates.json` 与 `characters.candidates.json` 频次、译名分歧与角色合并结果，定稿为 `terms.json` 与 `character-cards.json`（`version: 1`） |
| **3. Translate** | `att translate [--terms ...] [--cards ...] [--retry-rejected] --json` | 确认静态前缀与目标 Profile；关注 `translated` / `rejected` / `skipped` 计数 |
| **4. Query & Patch** | `att query --status rejected --before 2 --after 2 --json`<br>`att query --flag <FLAG> --json`<br>`att patch [--dry-run] ... --json` | 排查 `rejected` 与 5 类 `review_flags`；`patch` 传还原后协议文本并附 `expected_source_hash` |
| **5. Write-Back & Verify** | `att write-back --out <TARGET_DIR> [--layout-rules ...] --json`<br>`uv run python scripts/manage_rpg_maker_fonts.py inspect\|apply ...`<br>`uv run python scripts/inspect_nwjs_runtime.py inspect ...`<br>`uv run python scripts/jsonl_tool.py validate --mode output --json` | 输出至隔离目录；核查 `layout_overflow` 告警；确认 CJK 字体加载与无运行报错；整理实机检查清单 |
