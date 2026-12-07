---
name: translate-with-att
description: 使用 ATT 2.0（att）完成 RPG Maker MV/MZ 原生项目与外部引擎 jsonl 项目的 5 阶段汉化流程（init/extract -> mine -> translate -> query/patch -> write-back 与字体/运行验收），涵盖规则编写、术语与角色卡挖掘、占位符保护、核查修补及实机返修。
---

# 使用 ATT 2.0 完成游戏汉化

按 **5 阶段流程** 交付可游玩的隔离汉化副本，全程保持原版游戏目录只读：

`1. 初始化与提取 (init -> extract) → 2. 术语与角色挖掘 (mine) → 3. 批量翻译 (translate) → 4. 核查与修补 (query -> patch) → 5. 排版写回与运行验收 (write-back -> scripts)`

## 全局约定

- **命令路径**：在仓库根目录可直接运行 `att` 与 `uv run python scripts/<脚本>.py`；在外部汉化工作区（如发行包置于 `<ATT_DIR>`）运行 `<ATT_DIR>\att.exe` 与 `uv run --directory <ATT_DIR> --no-dev python scripts\<脚本>.py`。
- **全局参数与可观测性**：`--db <PATH>`（默认 `.att/att.db`）、`--config <PATH>`（查找顺序：`./att.toml` → `~/.config/att/att.toml` → `<exe_dir>/att.toml`）、`--json`（stdout 输出单行 JSON 信封，日志走 stderr）、`-q/--quiet`、`-v/--verbose`。非 `--json` 模式下成功路径自动展示告警明细、错误路径展示 `err.details()`，`translate`/`mine` 默认向 stderr 输出实时进度日志。
- **退出码与并发锁**：`0`（成功；`translate` 有 `rejected` 且未传 `--fail-on-rejected` 时仍为 `0`）、`1`（致命/配置/IO/传输重试耗尽或 `--fail-on-rejected`）、`2`（参数校验或乐观锁冲突，整批回滚不写入）、`130`（`SIGINT` 中断）。所有写命令自动持有 `<db_path>.lock` 排他锁防止并发踩踏（冲突返回 `project_locked`），`query`/`status` 无锁放行。
- **目录隔离与完整译文**：严禁修改原版游戏目录；`.att/att.db`、规则、候选与定稿词表、中间 JSONL、字体备份均放在隔离工作目录，写回目标指向独立 `<TARGET_DIR>`（源目录迁移路径时用 `att init --update-source --source <NEW_DIR> --json`）。严禁为迁就文本框长度而删减或压缩译文。

## 引擎与专题参考

| 场景 / 引擎 | 参考文档 | 要点 |
|---|---|---|
| 5 阶段核对表 | [工作流核对清单](references/workflow-checklist.md) | 各阶段输入、命令与检查项速查 |
| RPG Maker MV/MZ 提取与控制符 | [MV/MZ 提取与控制符参考](references/rpg-maker-extraction-and-controls.md) | 14 标准库、`MapNNN.json`、事件指令、三处标题同步与格式化参数位数 |
| RPG Maker 菜单命令 | [菜单命令参考](references/rpg-maker-menu-consumers.md) | `addCommand` 回溯、备注协议槽拆分与图片按钮 |
| RPG Maker 动态消息与姓名牌 | [动态消息参考](references/rpg-maker-rendered-messages.md) | `Game_Message -> Window_Message -> drawText` 链路与 `ATT_NamePlate.js` |
| 大型插件密集 MV 工程 | [大型插件密集 MV 经验](references/game-type-large-plugin-heavy-mv.md) | 混合插件参数甄别、内联 `\N<...>` 与批量 `review_flags` 排查 |
| RPG Maker VX Ace (`jsonl`) | [VX Ace 技术参考](references/engine-rpg-maker-vx-ace.md) & [UI 现代化](references/engine-vx-ace-ui-modernization.md) | Ruby 1.9.2、Marshal 往返、`Scripts.rvdata2`、`Font.exist?` 与 `Bitmap#text_size` |
| Ren'Py (`jsonl`) | [Ren'Py 技术参考](references/engine-renpy.md) | `.rpa`/`.rpy`/`.rpyc`、翻译块与字符串表、`--keep-orphan-rpyc` 与 `FontGroup` |
| Kirikiri / KAG / TJS (`jsonl`) | [Kirikiri 技术参考](references/engine-kirikiri-kag-tjs.md) | `archive.xp3>member.ks`、KAG `[[` 转义与 TJS2 空键 `PropGet` 边界 |
| RPG Developer Bakin (`jsonl`) | [Bakin 技术参考](references/engine-bakin-native-roundtrip.md) | `.rbpack`、`initialize(catalog)`、`\$[key]`、`GameSettings.name` 与 `bakinplayer.pak` |
| WOLF RPG Editor (`jsonl`) | [WOLF 技术参考](references/engine-wolf-native-consumers.md) | 条件对话、按名查找 `-1` 报错、Backlog 双写与 `\cdb[]`/`\cself[]` |
| TyranoScript / Electron ASAR (`jsonl`) | [TyranoScript / ASAR 技术参考](references/engine-tyrano-electron-asar.md) | `glink.text`/`tb_start_text`、UTF-16/UTF-8 偏移、ASAR Pickle 与 Integrity 哈希 |
| Unity / Naninovel / TMP (`jsonl`) | [Unity / Naninovel 参考](references/engine-unity-naninovel-consumers.md) & [TMP 字体修复](references/engine-unity-tmp-font-fallback.md) | `[ManagedText]`、`.cctor` 缓存、`as` 显示名、`Player.log` 缺字、TypeTree 与 `m_FileID` |
| RealLive (`jsonl`) | [RealLive 技术参考](references/engine-reallive-native-text.md) | 引号外 `【姓名键】`、`#NAMAE` 参数段与 SEEN 跳转偏移重算 |
| Escude (`jsonl`) | [Escude 技术参考](references/engine-escude-native-text.md) | `ESC-ARC2` ANSI 二分查找排序与 Shift-JIS 自绘字库映射 |
| LiveMaker (`jsonl`) | [LiveMaker 技术参考](references/engine-livemaker.md) | `pylivemaker` 往返与原地写回、CP932 重映射/GBK 选型、LM3 中文路径 `932 -> 0` 与 `.gal` 分块编解码 |

---

## Phase 1: 初始化与提取（`att init` → `att extract`）

1. **检查配置与模型连通性**：确认 `att.toml` 已配置端点与密钥环境变量后执行：
   ```powershell
   att status --check-llm --json
   ```
2. **RPG Maker MV / MZ 项目**：
   先运行只读侦察脚本，排查自定义 `data/*.json`、活动插件参数、`356`/`357` 指令、MV 首行 `401` 姓名格式，以及未注册自定义控制符候选（`placeholder_candidates` 含样例、频次与 `placeholders.toml` 规则建议）：
   ```powershell
   uv run python scripts/inspect_rpg_maker.py --game-dir <ORIG_GAME_DIR> --emit-rules-seed .\extract-rules.seed.toml --json
   att init --name <NAME> --adapter rpg_maker --flavor <mv|mz> --source-lang ja --target-lang zh-Hans --source <ORIG_GAME_DIR> --json
   ```
   结合插件 JS 源码核对 `.\extract-rules.seed.toml`，只保留真正进入画面显示的字段，剔除内部键、开关名与资源路径后再用于提取；同时核查 `placeholder_candidates` 补齐 `placeholders.toml`。
3. **外部引擎项目（`jsonl` 适配器）**：
   用转换脚本将源文本导出为 2.0 JSONL（每行一个 Group：必填 `scope`、`group_id`、`kind`、`units[*].{unit_id, role, text}`，可选 `scope_title`/`context_note`/`metadata`/`meta`），校验后初始化：
   ```powershell
   uv run python scripts/jsonl_tool.py validate --input .\input\game.jsonl --mode input --json
   att init --name <NAME> --adapter jsonl --source-lang ja --target-lang zh-Hans --source .\input --json
   ```
4. **规则文件要点（根表均须声明 `version = 2`，清空写 `rule = []`）**：
   - `extract-rules.toml`：用 `file`、`plugin` 或 `code` + `parameter` 提取扩展文本，可选 `(?<text>...)` 截取局部文本；`group_key` 仅由稳定物理位置构成，增删或重排靠前规则不会级联丢失后续译文；与内置提取路径重叠时返回退出码 `2`。
   - `mv-dialogue.toml`：仅用于 `flavor = "mv"`，每条规则仅含 `pattern` 且须带唯一 `(?<speaker>...)` 捕获（MZ 或 JSONL 传入返回退出码 `2`）。
   - `placeholders.toml`：支持 `scopes`（匹配 `scope_key`，JSONL 为 `jsonl:<scope>`）、`kinds`、`roles`、`unit_keys`、`unit_ids` 选择器；无命名捕获保护为不透明 `⟪pN⟫`，带 `(?<text>...)` 保护为成对包装 `⟪wN⟫...⟪/wN⟫`。
5. **执行提取**：
   ```powershell
   att extract [--rules extract-rules.toml] [--dialogue-rules mv-dialogue.toml] [--placeholders placeholders.toml] [--reset-changed-patched] --json
   ```
   重复提取时，原文未变且保护段未变的条目保留已有译文与状态；仅保护段规则变更时自动复验既有译文，不兼容条目保留原译文并转为 `rejected`（上报告警）；原文变更的 `translated`/`rejected` 重置为 `pending`，`patched` 默认保留并打上 `stale_patch_source_changed` 标记（传 `--reset-changed-patched` 才重置）。

---

## Phase 2: 术语与角色卡挖掘（`att mine`）

`rpg_maker` 与 `jsonl` 项目均使用 `att mine` 挖掘术语和角色候选（支持中断后续跑，自动过滤原文未出现的幻觉词并合并同名角色）：

```powershell
att mine [--profile <ID>] [--model <MODEL>] [--reasoning-effort <LEVEL>] --out .\mine [--scope <KEY...>] [--chunk-chars 24000] [--limit <N>] [--reset] --json
```

审校输出的 `.\mine\terms.candidates.json` 与 `.\mine\characters.candidates.json`：结合出现频次 `occurrences`、`scope_count`、`suggested_targets` 分歧及 `sample_unit_ids`（可配合 `att query --unit-id <ID> --before 2 --after 2 --json` 查原文语境）去重消歧、统一自称与口吻，整理为定稿 `terms.json`（`{"version": 1, "terms": [...]}`）与 `character-cards.json`（`{"version": 1, "characters": [...]}`）。

---

## Phase 3: 批量翻译（`att translate`）

```powershell
att translate [--profile <ID>] [--model <MODEL>] [--reasoning-effort <LEVEL>] [--terms terms.json] [--cards character-cards.json] [--scope <SCOPE_KEY>] [--retry-rejected] [--overwrite-patched] [--limit <N>] [--fail-on-rejected] --json
```

`--terms` 与 `--cards` 首次传入后会存入项目库供后续复用；`--scope <SCOPE_KEY>` 可仅翻译或重翻指定 Scope（不存在时返回校验错误）。翻译中若遇到 JSON/占位符/内置控制符顺序与新增控制符/Wrapper 空壳/硬不变量（空译文、`\r`/`\0`/BOM、单行角色含 `\n`）或 `finish_reason` 截断失败，会自动按“整块诊断重试 → 二分并单条诊断重试 → 标记 `rejected` 并记录 `error_json`”降级处理，默认返回退出码 `0` 以便在 Phase 4 集中修补。默认不覆写运行期间已有的人工 `patched` 定稿（除非传 `--overwrite-patched`）。

**上游审查空回**：上游模型因敏感内容审查空回、拒答或以 `content_filter` 等原因结束时，对应条目会落为 `rejected` 或带 `content_filtered` / `abnormal_finish_reason` 标记。这属于上游行为，不是 `att` 缺陷：不要中断任务、反复整批重跑或为此切换模型，先让全量翻译跑完，再在 Phase 4 集中人工补译。

---

## Phase 4: 核查与修补（`att query` → `att patch`）

1. **排查拒收条目与审校标记**（支持 `--role <ROLE>`、`--source-file <REL_PATH>`、`--all` 关闭默认 50 条截断，自动附带同 Scope 内 `--before`/`--after` 上下文及 `source_file`/`context_note`）：
   ```powershell
   att query --status rejected --before 2 --after 2 --all --json
   att query --flag source_residual --before 2 --after 2 --json
   att query --flag terminology_mismatch --source-file data/Map001.json --role body --json
   ```
   按需核查全部审校标记：`source_residual`、`target_script_missing`、`unexpected_script`、`replacement_character`、`stale_patch_source_changed`、`terminology_mismatch`、`adjacent_overlap`、`content_filtered`、`abnormal_finish_reason`。
2. **人工补译上游空回条目**：汇总审查空回或拒答的条目，结合前后文、词表与角色卡逐条人工翻译，露骨内容照常直译，不删减或柔化：
   ```powershell
   att query --status rejected --before 2 --after 2 --all --json
   att query --flag content_filtered --before 2 --after 2 --all --json
   att query --flag abnormal_finish_reason --before 2 --after 2 --all --json
   ```
   译文写入 `patches.jsonl`（每行 `{"unit_id": <ID>, "translated_text": "...", "expected_source_hash": "<SHA256>"}`），按下方补丁流程先 `--dry-run` 再正式提交；写回前确认 `att query --status rejected --all --json` 结果为空。
3. **提交补丁与局部重翻闭环**：
   - 补丁内容必须写**还原后的原始控制符与外壳**（如 `\V[12]`、`<msg>...</msg>`、字面 `⟪`/`⟫`），不可写 `⟪v1⟫` 等内部临时占位符；内核会强制校验保护段完整性与硬不变量，写入后默认按项目词表重算最新 `review_flags`（传 `--clear-review-flags` 可显式清空）。
   - 批量修补先用 `--dry-run` 预检；遇到 `expected_source_hash` 不匹配、保护控制符缺失或硬不变量违例时整批回滚并返回退出码 `2`：
     ```powershell
     att patch --unit-id 1042 --text "恢复了\V[12]点HP！" --expected-source-hash <SHA256> [--clear-review-flags] --json
     att patch --input .\patches.jsonl --dry-run --json
     att patch --input .\patches.jsonl --json
     ```
   - **局部重置并重翻**：修改词表/角色卡或修复问题批次后，用 `--reset-to-pending`（至少指定一项 `--unit-id`/`--scope`/`--flag`/`--status` 筛选，支持 `--dry-run`；批量补丁亦支持 `{"unit_id": <ID>, "action": "reset"}`）将目标条目重置回 `pending`，再用 `att translate --scope <SCOPE_KEY>` 局部重翻：
     ```powershell
     att patch --reset-to-pending --scope rpgm:data/Map001.json --flag terminology_mismatch --dry-run --json
     att patch --reset-to-pending --scope rpgm:data/Map001.json --flag terminology_mismatch --json
     att translate --scope rpgm:data/Map001.json --terms .\terms.json --json
     ```

---

## Phase 5: 排版写回与运行验收（`att write-back` → `scripts/`）

1. **配置 `layout-rules.toml`（`version = 2`）**：按各文本区域的实际可用宽度设置 `max_fullwidth_chars` 与不重叠选择器（不可匹配 `speaker`/`choice`、`rpgm_event_choice` 或 `rpgm_rule` 局部/嵌套截取槽，否则返回退出码 `2`；默认路径亦自动跳过这些禁止槽位的 `layout_text`）。
2. **写回到隔离目录**：
   ```powershell
   att write-back --out <TARGET_DIR> [--layout-rules layout-rules.toml] [--no-symbol-repair] [--no-continuation-indent] --json
   ```
   - 写回前/后强制复验全部 `translated`/`patched` 单元的保护段与硬不变量，并在写盘前核验源原文与指令结构一致（不匹配返回退出码 `2` 且零写入）。
   - 默认对 `translated` 条目做保守标点配对修复、基于落库 `protected_spans` 计宽断行并在 11 组未闭合引号/括号续行补 `U+3000`；无法拆分的超长词保留原样并报告 `layout_overflow` 告警。RPG Maker 的 `System.json.gameTitle` 会同步写回 `package.json` 与入口 HTML `<title>`。
   - **增量保留非修改静态文件**：再次写回至已有 `<TARGET_DIR>` 时自动保留已部署的字体、CSS、插件 JS 与音画等非修改静态文件。
3. **RPG Maker 字体替换与 NW.js 启动检查**：
   ```powershell
   # 核查字体与实际译文全量字形覆盖（支持 --coverage-text 与 --coverage-game-data）
   uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir <TARGET_DIR> --coverage-game-data <TARGET_DIR> --json
   # 应用内置中文字体（默认备份至外部同级 <TARGET_DIR>.att-font-backup；多字体 CSS 优先改写主字体，需全替换传 --all-font-faces）
   uv run python scripts/manage_rpg_maker_fonts.py apply --game-dir <TARGET_DIR> --preset noto-sans --coverage-game-data <TARGET_DIR> --json
   # 非侵入式启动验证（默认 --settle-ms 900 等待首帧绘制稳定，收集 Canvas 渲染样本、字体加载与 pixel_overflows）
   uv run python scripts/inspect_nwjs_runtime.py inspect --game-dir <TARGET_DIR> --settle-ms 900 --screenshot .\smoke.png --json
   ```
   - 内置字体预设：`noto-sans`、`noto-serif`、`lxgw-wenkai`（位于 `assets/fonts/`）；`manage_rpg_maker_fonts.py` 会同时扫描活动 `js/plugins.js` 与 `js/plugins/**/*.js` 中的自定义字体加载点并告警；若 `apply` 回滚失败，备份清单标记 `recovery_required` 须先人工恢复。MV 如需透明姓名牌插件可使用 `assets/plugins/ATT_NamePlate.js`。
4. **外部引擎（`jsonl`）写回校验与封包**：
   ```powershell
   uv run python scripts/jsonl_tool.py validate --input <TARGET_DIR>\<file>.jsonl --mode output --json
   ```
   确认输出 JSONL 校验通过后，按对应引擎技术参考执行回填、字体配置、封包与启动验证（亦可用 `manage_rpg_maker_fonts.py inspect --coverage-text <TARGET_DIR>\<file>.jsonl` 或 `att query --all --json` 导出文件复核目标字体字形覆盖）。
5. **交付与实机返修**：向用户说明 `<TARGET_DIR>` 路径、翻译统计、告警处理结果与待实机确认场景；收到反馈后用 `att query --search <TEXT> --json` 定位词条，经 `att patch` 单条/批量修补或 `--reset-to-pending` + `att translate --scope` 局部重翻后，再次运行 `att write-back --out <TARGET_DIR>`（增量保留已部署的字体与插件修复）并复检启动。
