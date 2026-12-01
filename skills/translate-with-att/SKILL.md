---
name: translate-with-att
description: 使用 ATT 2.0（att）完成 RPG Maker MV/MZ 原生项目与外部引擎 jsonl 项目的 5 阶段汉化流程（init/extract -> mine -> translate -> query/patch -> write-back 与字体/运行验收），涵盖规则编写、术语与角色卡挖掘、占位符保护、核查修补及实机返修。
---

# 使用 ATT 2.0 完成游戏汉化

按 **5 阶段流程** 交付可游玩的隔离汉化副本，全程保持原版游戏目录只读：

`1. 初始化与提取 (init -> extract) → 2. 术语与角色挖掘 (mine) → 3. 批量翻译 (translate) → 4. 核查与修补 (query -> patch) → 5. 排版写回与运行验收 (write-back -> scripts)`

## 全局约定

- **命令路径**：在仓库根目录可直接运行 `att` 与 `uv run python scripts/<脚本>.py`；在外部汉化工作区（如发行包置于 `<ATT_DIR>`）运行 `<ATT_DIR>\att.exe` 与 `uv run --directory <ATT_DIR> --no-dev python scripts\<脚本>.py`。
- **全局参数**：`--db <PATH>`（默认 `.att/att.db`）、`--config <PATH>`（查找顺序：`./att.toml` → `~/.config/att/att.toml` → `<exe_dir>/att.toml`）、`--json`（stdout 输出单行 JSON 信封，日志走 stderr）、`-q/--quiet`、`-v/--verbose`。
- **退出码**：`0`（成功；`translate` 有 `rejected` 且未传 `--fail-on-rejected` 时仍为 `0`）、`1`（致命/配置/IO/传输重试耗尽或 `--fail-on-rejected`）、`2`（参数校验或乐观锁冲突，整批回滚不写入）、`130`（`SIGINT` 中断）。
- **目录隔离与完整译文**：严禁修改原版游戏目录；`.att/att.db`、规则、候选与定稿词表、中间 JSONL、字体备份均放在隔离工作目录，写回目标指向独立 `<TARGET_DIR>`。严禁为迁就文本框长度而删减或压缩译文。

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

---

## Phase 1: 初始化与提取（`att init` → `att extract`）

1. **检查配置与模型连通性**：确认 `att.toml` 已配置端点与密钥环境变量后执行：
   ```powershell
   att status --check-llm --json
   ```
2. **RPG Maker MV / MZ 项目**：
   如需排查自定义 `data/*.json`、活动插件参数、`356`/`357` 指令或 MV 首行 `401` 姓名格式，先运行只读侦察脚本：
   ```powershell
   uv run python scripts/inspect_rpg_maker.py --game-dir <ORIG_GAME_DIR> --emit-rules-seed .\extract-rules.seed.toml --json
   att init --name <NAME> --adapter rpg_maker --flavor <mv|mz> --source-lang ja --target-lang zh-Hans --source <ORIG_GAME_DIR> --json
   ```
   结合插件 JS 源码核对 `.\extract-rules.seed.toml`，只保留真正进入画面显示的字段，剔除内部键、开关名与资源路径后再用于提取。
3. **外部引擎项目（`jsonl` 适配器）**：
   用转换脚本将源文本导出为 2.0 JSONL（每行一个 Group：必填 `scope`、`group_id`、`kind`、`units[*].{unit_id, role, text}`，可选 `scope_title`/`context_note`/`metadata`/`meta`），校验后初始化：
   ```powershell
   uv run python scripts/jsonl_tool.py validate --input .\input\game.jsonl --mode input --json
   att init --name <NAME> --adapter jsonl --source-lang ja --target-lang zh-Hans --source .\input --json
   ```
4. **规则文件要点（根表均须声明 `version = 2`，清空写 `rule = []`）**：
   - `extract-rules.toml`：用 `file`、`plugin` 或 `code` + `parameter` 提取扩展文本，可选 `(?<text>...)` 截取局部文本；与内置提取路径重叠时返回退出码 `2`。
   - `mv-dialogue.toml`：仅用于 `flavor = "mv"`，每条规则仅含 `pattern` 且须带唯一 `(?<speaker>...)` 捕获（MZ 或 JSONL 传入返回退出码 `2`）。
   - `placeholders.toml`：支持 `scopes`（匹配 `scope_key`，JSONL 为 `jsonl:<scope>`）、`kinds`、`roles`、`unit_keys`、`unit_ids` 选择器；无命名捕获保护为不透明 `⟪pN⟫`，带 `(?<text>...)` 保护为成对包装 `⟪wN⟫...⟪/wN⟫`。
5. **执行提取**：
   ```powershell
   att extract [--rules extract-rules.toml] [--dialogue-rules mv-dialogue.toml] [--placeholders placeholders.toml] [--reset-changed-patched] --json
   ```
   重复提取时，原文未变的条目保留已有译文与状态；原文变更的 `translated`/`rejected` 重置为 `pending`，`patched` 默认保留并打上 `stale_patch_source_changed` 标记（传 `--reset-changed-patched` 才重置）。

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
att translate [--profile <ID>] [--model <MODEL>] [--reasoning-effort <LEVEL>] [--terms terms.json] [--cards character-cards.json] [--retry-rejected] [--overwrite-patched] [--limit <N>] [--fail-on-rejected] --json
```

`--terms` 与 `--cards` 首次传入后会存入项目库供后续复用。翻译中遇到校验失败会自动按“整块诊断重试 → 二分至单条重试 → 标记 `rejected` 并记录 `error_json`”降级处理，默认返回退出码 `0` 以便在 Phase 4 集中修补。

---

## Phase 4: 核查与修补（`att query` → `att patch`）

1. **排查拒收条目与审校标记**（自动附带同 Scope 内 `--before`/`--after` 上下文）：
   ```powershell
   att query --status rejected --before 2 --after 2 --json
   att query --flag source_residual --before 2 --after 2 --json
   att query --flag target_script_missing --before 2 --after 2 --json
   ```
   按需核查全部 5 类标记：`source_residual`、`target_script_missing`、`unexpected_script`、`replacement_character`、`stale_patch_source_changed`。
2. **提交补丁**：
   - 补丁内容必须写**还原后的原始控制符与外壳**（如 `\V[12]`、`<msg>...</msg>`、字面 `⟪`/`⟫`），不可写 `⟪v1⟫` 等内部临时占位符。
   - 批量修补先用 `--dry-run` 预检；遇到 `expected_source_hash` 不匹配或保护控制符缺失时整批回滚并返回退出码 `2`：
     ```powershell
     att patch --unit-id 1042 --text "恢复了\V[12]点HP！" --expected-source-hash <SHA256> --json
     att patch --input .\patches.jsonl --dry-run --json
     att patch --input .\patches.jsonl --json
     ```

---

## Phase 5: 排版写回与运行验收（`att write-back` → `scripts/`）

1. **配置 `layout-rules.toml`（`version = 2`）**：按各文本区域的实际可用宽度设置 `max_fullwidth_chars` 与不重叠选择器（不可匹配 `speaker`/`choice` 或 `rpgm_rule` 局部截取槽，否则返回退出码 `2`）。
2. **写回到隔离目录**：
   ```powershell
   att write-back --out <TARGET_DIR> [--layout-rules layout-rules.toml] [--no-symbol-repair] [--no-continuation-indent] --json
   ```
   写回时默认对 `translated` 条目做保守标点配对修复、按 `max_fullwidth_chars` 断行并在 11 组未闭合引号/括号续行补 `U+3000`；无法拆分的超长词保留原样并报告 `layout_overflow` 告警。RPG Maker 的 `System.json.gameTitle` 会同步写回 `package.json` 与入口 HTML `<title>`。
3. **RPG Maker 字体替换与 NW.js 启动检查**：
   ```powershell
   uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir <TARGET_DIR> --json
   uv run python scripts/manage_rpg_maker_fonts.py apply --game-dir <TARGET_DIR> --preset noto-sans --backup-dir .\font-backup --json
   uv run python scripts/inspect_nwjs_runtime.py inspect --game-dir <TARGET_DIR> --screenshot .\smoke.png --json
   ```
   内置字体预设：`noto-sans`、`noto-serif`、`lxgw-wenkai`（位于 `assets/fonts/`）；MV 如需透明姓名牌插件可使用 `assets/plugins/ATT_NamePlate.js`。
4. **外部引擎（`jsonl`）写回校验与封包**：
   ```powershell
   uv run python scripts/jsonl_tool.py validate --input <TARGET_DIR>\<file>.jsonl --mode output --json
   ```
   确认输出 JSONL 校验通过后，按对应引擎技术参考执行回填、字体配置、封包与启动验证。
5. **交付与实机返修**：向用户说明 `<TARGET_DIR>` 路径、翻译统计、告警处理结果与待实机确认场景；收到反馈后用 `att query --search <TEXT> --json` 定位词条，经 `att patch` 或更新规则重提后再运行 `att write-back --out <TARGET_DIR>`。
