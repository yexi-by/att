---
name: translate-with-att
description: 使用 ATT 2.0（att）完成 RPG Maker MV/MZ 原生项目与外部引擎 jsonl 项目的 5 阶段本地化闭环（init/extract -> mine -> translate -> query/patch -> write-back/字体与运行验收），涵盖规则制作、全引擎 LLM 术语与角色卡挖掘、短占位符保护、Prompt Caching、核查修补及人工实机返修。
---

# 使用 ATT 2.0 完成游戏本地化

按照 ATT 2.0 的 **5 阶段闭环** 交付可直接游玩的汉化版本，保持原版游戏目录全程只读：

`Phase 1 初始化与提取 (init -> extract) → Phase 2 全引擎术语与角色挖掘 (mine) → Phase 3 内核翻译与自愈 (translate) → Phase 4 核查与原子修补 (query -> patch) → Phase 5 排版写回与运行验收 (write-back -> scripts)`

## 全局契约与执行原则

- **全局参数**：`--db <PATH>`（默认 `.att/att.db`）、`--config <PATH>`（按 `./att.toml` → `~/.config/att/att.toml` → `<exe_dir>/att.toml` 查找）、`--json`（stdout 单行 `JsonEnvelope`，诊断日志走 stderr）、`-q/--quiet`、`-v/--verbose`。
- **退出码**：`0`（成功；`translate` 存在 `rejected` 且未传 `--fail-on-rejected` 仍返回 `0`）、`1`（致命/配置/IO/传输耗尽或 `--fail-on-rejected`）、`2`（校验或乐观锁冲突，**整批零写入回滚**）、`130`（`SIGINT` 受控中断）。
- **只读基线与隔离输出**：原版游戏目录严禁修改；`.att/att.db`、规则与挖掘候选目录、JSONL 中间件、字体备份及 `att write-back --out <TARGET_DIR>` 全部置于隔离目录。
- **严禁删减译文**：不得为适配文本框长度而删改或压缩译文内容；超长不可断行片段通过扩容游戏侧布局或 `layout_overflow` 告警后人工处理。

## 引擎与专题参考索引

| 场景 / 引擎 | 参考文档 | 说明 |
|---|---|---|
| 5 阶段操作核对清单 | [工作流核对清单](references/workflow-checklist.md) | 各阶段输入/输出/命令快速检查表 |
| RPG Maker MV/MZ 提取与控制符 | [MV/MZ 提取与控制符参考](references/rpg-maker-extraction-and-controls.md) | 14 标准库、`MapNNN.json`、`101/401/102/402/105/405/320`、三处标题同步与 `_SYSTEM_FORMAT_ARITY` |
| RPG Maker 菜单与命令消费 | [菜单命令消费者参考](references/rpg-maker-menu-consumers.md) | `addCommand` 回溯、备注协议槽拆分与图片按钮 |
| RPG Maker 动态消息与姓名牌 | [动态消息消费者参考](references/rpg-maker-rendered-messages.md) | `Game_Message.add -> Window_Message -> drawText` 拦截与 `ATT_NamePlate.js` |
| 大型插件密集 MV 工程 | [大型插件密集 MV 经验](references/game-type-large-plugin-heavy-mv.md) | 混合插件参数甄别、内联 `\N<...>` 与高频 `review_flags` 排查 |
| RPG Maker VX Ace (`jsonl`) | [VX Ace 技术参考](references/engine-rpg-maker-vx-ace.md) & [UI 现代化](references/engine-vx-ace-ui-modernization.md) | Ruby 1.9.2、Marshal 往返、`Scripts.rvdata2`、`Font.exist?` 与 `Bitmap#text_size` |
| Ren'Py (`jsonl`) | [Ren'Py 技术参考](references/engine-renpy.md) | `.rpa`/`.rpy`/`.rpyc`、原生块与 `old`/`new`、`--keep-orphan-rpyc`、孤立 `.rpyc` 与 `FontGroup` |
| Kirikiri / KAG / TJS (`jsonl`) | [Kirikiri 技术参考](references/engine-kirikiri-kag-tjs.md) | `archive.xp3>member.ks`、KAG `[[` 转义与 TJS2 空键 `PropGet` 陷阱 |
| RPG Developer Bakin (`jsonl`) | [Bakin 技术参考](references/engine-bakin-native-roundtrip.md) | `.rbpack`、`initialize(catalog)`、`\$[key]`、`GameSettings.name` 与 `bakinplayer.pak` |
| WOLF RPG Editor (`jsonl`) | [WOLF 技术参考](references/engine-wolf-native-consumers.md) | 条件对话、按名查找 `-1` 陷阱、Backlog 双写与 `\cdb[]`/`\cself[]` |
| TyranoScript / Electron ASAR (`jsonl`) | [TyranoScript / ASAR 技术参考](references/engine-tyrano-electron-asar.md) | `glink.text`/`tb_start_text`、UTF-16/UTF-8 偏移、ASAR Pickle 与 Integrity 哈希 |
| Unity / Naninovel / TMP (`jsonl`) | [Unity / Naninovel 参考](references/engine-unity-naninovel-consumers.md) & [TMP 字体后备链](references/engine-unity-tmp-font-fallback.md) | `[ManagedText]`、`.cctor` 缓存、`as` 显示名、`Player.log` 缺字、TypeTree 与 `m_FileID` |
| RealLive (`jsonl`) | [RealLive 技术参考](references/engine-reallive-native-text.md) | 引号外 `【姓名键】`、`#NAMAE` 参数段与 SEEN 跳转偏移重算 |
| Escude (`jsonl`) | [Escude 技术参考](references/engine-escude-native-text.md) | `ESC-ARC2` ANSI 二分查找排序与 Shift-JIS 自绘字库映射 |

---

## Phase 1: 初始化与提取（`att init` → `att extract`）

1. **前置连通性核验**：确保工作目录或默认位置存在有效 `att.toml`（可从 `att.example.toml` 复制并设置环境变量密钥如 `ATT_LLM_API_KEY`），执行：
   ```powershell
   att status --check-llm --json
   ```
2. **RPG Maker MV / MZ 原生接入与结构侦察**：
   如需排查自定义 `data/*.json`、活动 `js/plugins.js` 参数、事件指令 `356`/`357` 或 MV 首行 `401` 说话人格式，先运行无状态只读脚本侦察：
   ```powershell
   uv run python scripts/inspect_rpg_maker.py --game-dir <ORIG_GAME_DIR> --emit-rules-seed .\extract-rules.seed.toml --json
   att init --name <NAME> --adapter rpg_maker --flavor <mv|mz> --source-lang ja --target-lang zh-Hans --source <ORIG_GAME_DIR> --json
   ```
   顺着插件 JS 读取/绘制链核对 `.\extract-rules.seed.toml`（`version = 2`），确认显示文案与内部协议键，删除或修正未确认条目后再用于提取。
3. **外部引擎（`jsonl` 适配器）**：
   编写无状态脚本将外部资源提取为 2.0 JSONL（每行一个 Group：`scope`、`group_id`、`kind`、`units[*].{unit_id, role, text}`，可选 `scope_title`/`context_note`/`metadata`/`meta`），校验后初始化：
   ```powershell
   uv run python scripts/jsonl_tool.py validate --input .\input\game.jsonl --mode input --json
   att init --name <NAME> --adapter jsonl --source-lang ja --target-lang zh-Hans --source .\input --json
   ```
4. **规则文件契约（均须声明 `version = 2`，清空写 `rule = []`）**：
   - `extract-rules.toml`：通过 `file`、`plugin` 或 `code` + `parameter` 提取自定义数据，须指定 `(?<text>...)`（可选）与 `kind`/`role`，不得与内置提取发生物理路径冲突（冲突返回退出码 `2`）。
   - `mv-dialogue.toml`：仅限 `flavor = "mv"` 项目；每条规则仅含 `pattern` 且必须恰好含 `(?<speaker>...)`（传入 MZ 或 JSONL 项目直接退出码 `2`）。
   - `placeholders.toml`：使用 `scopes`（匹配 `scope_key`）、`kinds`、`roles`、`unit_keys`、`unit_ids` 选择器；无命名捕获编译为不透明 `⟪pN⟫`，含 `(?<text>...)` 编译为成对可译包装 `⟪wN⟫...⟪/wN⟫`。
5. **执行提取**：
   ```powershell
   att extract [--rules extract-rules.toml] [--dialogue-rules mv-dialogue.toml] [--placeholders placeholders.toml] [--reset-changed-patched] --json
   ```
   重提取时，未变更 `source_hash` 的条目保留原有译文与状态（两阶段 `+1_000_000_000` 正偏移安全重排序号）；变更的 `translated`/`rejected` 重置为 `pending`，`patched` 默认保留并附加 `stale_patch_source_changed` 标记。

---

## Phase 2: 全引擎 LLM 术语与角色卡挖掘（`att mine`）

无论 `rpg_maker` 还是任意 `jsonl` 外部引擎，入库后均统一执行 `att mine` 并发挖掘术语与角色画像：

```powershell
att mine [--profile <ID>] [--model <MODEL>] [--reasoning-effort <LEVEL>] --out .\mine [--scope <KEY...>] [--chunk-chars 24000] [--limit <N>] [--reset] --json
```

- `att mine` 按同 Scope 完整 Group 自动装箱并发调用 LLM，在 `resources(resource_kind = 'mine_state')` 持久化分块断点缓存（中断后重跑自动复用已完成块），并用 Aho-Corasick 对全库原文做精确频次与 Scope 覆盖校验、自动剔除幻觉词、跨块归并角色画像，最终原子写出 `.\mine\terms.candidates.json` 与 `.\mine\characters.candidates.json`。
- **审校与定稿**：结合 `occurrences`、`scope_count`、`suggested_targets`（含跨块译名分歧）及 `sample_unit_ids`（必要时配合 `att query --unit-id <ID> --before 2 --after 2 --json` 回查原文上下文）执行去重、消歧与人称/口吻统一，定稿为 `terms.json`（`{"version": 1, "terms": [...]}`）与 `character-cards.json`（`{"version": 1, "characters": [...]}`）。

---

## Phase 3: 内核翻译与三级自愈（`att translate`）

```powershell
att translate [--profile <ID>] [--model <MODEL>] [--reasoning-effort <LEVEL>] [--terms terms.json] [--cards character-cards.json] [--retry-rejected] [--overwrite-patched] [--limit <N>] [--fail-on-rejected] --json
```

- 内核按 `(scope_ordinal, group_ordinal, unit_ordinal)` 以完整 Group 在同 Scope 内装箱 TaskBlock，注入同 Scope 前块末尾 `sliding_window_groups`（跨 Scope 自动清空），并按固定字典序序列化静态前缀以最大化 Prompt Caching 命中率。
- 内建与自定义保护跨度在请求中渲染为短语义占位符（`⟪vN⟫`、`⟪nN⟫`、`⟪cN⟫`、`⟪pN⟫`、`⟪wN⟫...⟪/wN⟫`、`⟪nl⟫`、`⟪lbr⟫`、`⟪rbr⟫`）。
- 传输层对 408/429/5xx 遵循 `Retry-After` 冷却重试；语义层按 **Tier 1（块级诊断）→ Tier 2（二分与单 Unit 隔离）→ Tier 3（落库 `rejected` 与 `error_json`）** 自动恢复。默认返回退出码 `0` 以便进入 Phase 4。

---

## Phase 4: 上下文核查与原子修补（`att query` → `att patch`）

1. **查询异常与审校标记**（同 Scope 内自动携带 `--before`/`--after` 只读上下文，跨 Scope 自动截断）：
   ```powershell
   att query --status rejected --before 2 --after 2 --json
   att query --flag source_residual --before 2 --after 2 --json
   att query --flag target_script_missing --before 2 --after 2 --json
   ```
   关注全部 5 类非阻断标记：`source_residual`、`target_script_missing`、`unexpected_script`、`replacement_character`、`stale_patch_source_changed`。
2. **原子提交补丁**：
   - 补丁文本必须书写**还原后的最终协议文本**（如 `\V[12]`、`<msg>...</msg>`、字面 `⟪`/`⟫`），严禁写入临时 `⟪v1⟫` 等短 token。
   - 建议先 `--dry-run` 预检，任何 `expected_source_hash` 乐观锁冲突或保护段破坏均整批回滚并返回退出码 `2`：
     ```powershell
     att patch --unit-id 1042 --text "恢复了\V[12]点HP！" --expected-source-hash <SHA256> --json
     att patch --input .\patches.jsonl --dry-run --json
     att patch --input .\patches.jsonl --json
     ```

---

## Phase 5: 排版写回与无状态运行验收（`att write-back` → `scripts/`）

1. **准备 `layout-rules.toml`（`version = 2`）**：按窗口等效宽度配置 `max_fullwidth_chars` 与不重叠选择器（严禁匹配 `speaker`/`choice` 或 `rpgm_rule` 嵌套局部槽）。
2. **写回到隔离目录**：
   ```powershell
   att write-back --out <TARGET_DIR> [--layout-rules layout-rules.toml] [--no-symbol-repair] [--no-continuation-indent] --json
   ```
   写回阶段先对 `translated` 执行保守 `symbol_repair`，再按 `width_cjk` 降级断行并在 11 组成对符号内续行插入 `U+3000`。不可断行超长词会完整保留并触发非阻断 `layout_overflow` 告警（退出码仍为 `0`）。RPG Maker `System.json.gameTitle` 同步更新 `package.json` 与入口 HTML `<title>`。
3. **RPG Maker 字体替换与 NW.js 运行检查**（通过 `uv` 调用无状态脚本）：
   ```powershell
   uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir <TARGET_DIR> --json
   uv run python scripts/manage_rpg_maker_fonts.py apply --game-dir <TARGET_DIR> --preset noto-sans --backup-dir .\font-backup --json
   uv run python scripts/inspect_nwjs_runtime.py inspect --game-dir <TARGET_DIR> --screenshot .\smoke.png --json
   ```
   可用预设为 `noto-sans`、`noto-serif`、`lxgw-wenkai`（对应仓库 `assets/fonts/`）。如需 MV 透明姓名框插件，可参考 `assets/plugins/ATT_NamePlate.js`。
4. **外部引擎（`jsonl`）写回校验与封包**：
   ```powershell
   uv run python scripts/jsonl_tool.py validate --input <TARGET_DIR>\<file>.jsonl --mode output --json
   ```
   核对输出中保留的 Group/Unit 扩展字段及附加的 `translation`/`status`/`review_flags` 后，按对应引擎参考执行反向转换、字体处理与封包校验。
5. **实机验收与返修闭环**：向用户交付 `<TARGET_DIR>` 路径、状态统计、告警摘要与待实机核对场景清单；收到问题反馈后通过 `att query --search <TEXT> --json` 定位原词条，使用 `att patch` 或更新规则重提，再重新执行 `att write-back --out <TARGET_DIR>` 验证。
