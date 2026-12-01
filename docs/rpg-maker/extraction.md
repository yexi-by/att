# RPG Maker MV / MZ 提取与写回规格

`rpg_maker` 适配器原生支持 RPG Maker MV（`engine_flavor = "mv"`）与 MZ（`engine_flavor = "mz"`），在**只读源游戏目录**与 ATT 2.0 IR（`Scope -> Group -> Unit`）之间执行确定性提取与隔离写回。

## 1. 目录探测与引擎差异

| 引擎 | 内容根探测顺序 | 核心脚本特征 | 写回输出目录 |
|---|---|---|---|
| **MV (`mv`)** | 优先 `<game_root>/www/`（`www/data/` 与 `www/js/plugins.js`）；若无 `www/` 且根部存在 `data/` 则取 `<game_root>/` | `js/rpg_core.js` | `att write-back --out <TARGET_DIR>` 隔离目录 |
| **MZ (`mz`)** | 直接取 `<game_root>/data/` 与 `<game_root>/js/plugins.js` | `js/rmmz_core.js` | `att write-back --out <TARGET_DIR>` 隔离目录 |

## 2. 无状态结构侦察（`scripts/inspect_rpg_maker.py`）

在执行正式提取前，如需排查自定义 `data/*.json`、插件参数或事件指令结构，可运行只读 Python 侦察脚本（不建库、不修改游戏目录）：

```powershell
uv run python scripts/inspect_rpg_maker.py --game-dir <GAME_DIR> --flavor mv --emit-rules-seed .\extract-rules.seed.toml --json
```

`scripts/inspect_rpg_maker.py` 侦察：
- `data/` 下全部 `.json` 文件，区分 14 个标准数据库文件与自定义数据文件，输出自然语言路径候选；
- `js/plugins.js` 中 `status === true` 的活动插件 `parameters`（自动递归展开嵌套 JSON 字符串并过滤纯技术键如 `switchId`、`variableId`、`se`、`bgm`、`image`、`color`、`opacity`、`x`、`y`、`width`、`height` 等）；
- 事件指令中的 `356`、`357`、`108/408`、`355/655` 文本参数，以及 MV 首行 `401` 常见姓名模式（`\N<...>`、`【...】`、`[...]`、`<...>`）；
- 传 `--emit-rules-seed <FILE>` 时生成带注释候选条目的合法 v2 `extract-rules.toml` 脚手架（不生成静态术语种子；术语与角色卡统一在 `att extract` 后通过全引擎 LLM 命令 `att mine` 挖掘）。

## 3. 14 个标准数据库文件与地图文件

`rpg_maker` 原生提取以下 11 个标准数据库/事件文件，跳过数组中 `null` 槽位；要求非 `null` 目标字段必须为字符串，空或纯空白字符串不建立 Unit（非空原文保留原样，不提前裁剪）：

| 文件 | 提取字段与位置 |
|---|---|
| `Actors.json[*]` | `name`、`nickname`、`profile` |
| `Classes.json[*]` | `name` |
| `Skills.json[*]` | `name`、`description`、`message1`、`message2` |
| `Items.json[*]` | `name`、`description` |
| `Weapons.json[*]` | `name`、`description` |
| `Armors.json[*]` | `name`、`description` |
| `Enemies.json[*]` | `name` |
| `States.json[*]` | `name`、`message1`、`message2`、`message3`、`message4` |
| `System.json` | 根字段 `gameTitle`、`currencyUnit`；`terms.basic[*]`、`terms.commands[*]`、`terms.params[*]`；`terms.messages.*` 全部字符串成员；根数组 `elements[*]`、`skillTypes[*]`、`weaponTypes[*]`、`armorTypes[*]`、`equipTypes[*]` |
| `CommonEvents.json[*]` | `list`（事件指令流） |
| `Troops.json[*]` | `pages[*].list`（事件指令流） |

另外 3 个标准数据库文件——`MapInfos.json`、`Animations.json`、`Tilesets.json`——默认视为只读结构文件（合计 14 个标准数据库文件），仅在用户通过 `extract-rules.toml` 显式指定规则时提取。

### 3.1 `System.json.gameTitle` 三处派生标题同步

非空 `System.json.gameTitle` 仅建立一个 IR Unit（`locator_json.derived_title_sync = true`）。当该条目处于 `translated` / `patched` 并写回译文时，适配器自动同步更新：
1. `System.json` 的 `gameTitle`；
2. NW.js `package.json` 的 `window.title`；
3. `package.json.main` 指向（或默认回退）的入口 HTML 中唯一有效 `<title ...>...</title>` 元素（兼容大小写 `<TITLE>` 并保留原标签大小写与属性；轻量词法扫描自动跳过 `<!-- ... -->`、`<![CDATA[...]]>`、`<script>`、`<style>`、`<textarea>`、`<template>`（含嵌套）及属性引号中的诱饵 `<title>`）。

- **非阻断降级告警**：若 `package.json` 损坏或 `window` 非对象，记录 `title_sync_package_skipped` 告警并跳过 `package.json` 同步；若 `package.json.main` 为远程 URL / 越界路径 / 指向缺失文件，或入口 HTML 缺失、非 UTF-8、无有效 `<title>` 或存在多个有效 `<title>`，记录 `title_sync_html_skipped` 告警并优雅跳过入口 HTML 标题同步，不阻断 `write-back` 其余文件写回。

### 3.2 规范地图文件（`MapNNN.json`）

- 规范命名：`Map` + `1..4294967295`（`u32::MAX`）十进制 ID（至少 3 位数字且无多余前导零，如 `Map001.json`、`Map1000.json`）+ `.json`。
- 提取根字段 `displayName` 与 `events[*].pages[*].list`。
- `Map000.json`、`Map01.json`、`Map0001.json` 等非规范名称若需提取，须通过 `extract-rules.toml` 的精确 `file` 规则指定。

## 4. 事件指令矩阵

`MapNNN.json`、`CommonEvents.json` 与 `Troops.json` 共用同一事件指令提取与写回矩阵（要求每条事件指令为包含整数 `code` 与数组 `parameters` 的 JSON Object）：

| 指令 `code` | 结构、提取语义与写回行为 |
|---|---|
| `101` + 连续 `401*` | **对话块**（`kind = "dialogue"`）：<br>- **MZ**：读取 `101.parameters[4]`；JSON 缺失或 JS falsy 值（`null`、`false`、`0`、`""`）及纯空白字符串视为无说话人；真值非字符串报校验错误；非空字符串建立 `role = "speaker"` Unit。<br>- **MV**：不读取 `101.parameters[4]`，而是当传入 `--dialogue-rules <mv-dialogue.toml>` 时按正则从首条 `401.parameters[0]` 投影 `speaker` 与 `body`。<br>- 连续 `401.parameters[0]` 合并为一个 `role = "body"` Unit（`\n` 分隔原始行）；写回时按行索引优先克隆对应原 `401` 模板（超出行数再回退首条模板），保留每行原 `indent` 与未知字段。<br>- **空 `401` 保留**：当存在说话人但正文 `401` 全为空白（`line_count > 0` 且无 `body` Unit）时，MZ 原样保留全部原空 `401` 指令，MV 写回第 1 行说话人/前缀后原样保留第 `2..N` 条空 `401` 指令，避免运行时跳过对话。<br>- 孤立 `401` 报结构错误（退出码 `2`）。 |
| `102` + 同缩进 `402` + `404` | **选项组**（`kind = "choice"`）：<br>- `102.parameters[0]` 为选项字符串数组，全部空白则跳过整体；只要存在非空项，即为各选项建立 `role = "choice"` Unit（含空白占位槽）。<br>- **不修改 `402`**：引擎运行时仅比对 `402.parameters[0]` 的整数选项下标，`402` 其余编辑器冗余字段不要求与 `102` 文案同步。`404` 结束该块。 |
| `105` + 连续 `405*` | **滚动文本块**（`kind = "scrolling"`、`role = "body"`）：每条 `405.parameters[0]` 为一行正文；写回时按行索引优先克隆对应原 `405` 模板（超出行数再回退首条模板），保留每行原 `indent` 与未知字段。孤立 `405` 报结构错误（退出码 `2`）。 |
| `320` / `324` / `325` | 分别提取 `parameters[1]` 作为角色新 `name` / `nickname` / `profile`（`role` 对应 `name` / `nickname` / `profile`）。 |

## 5. 提取规则、物理冲突防护与幂等重提取

```powershell
att extract [--rules extract-rules.toml] [--dialogue-rules mv-dialogue.toml] [--placeholders placeholders.toml] [--reset-changed-patched] --json
```

- **内置提取与规则冲突检查**：内置提取与 `extract-rules.toml`（`file` / `plugin` / `code`+`parameter`）在同一提取事务内联合运行，结果统一归入 `Scope -> Group -> Unit`。若内置路径与自定义规则命中同一 JSON 值或其祖先/后代路径，直接拒绝并返回退出码 `2`。
- **稳定物理 `group_key`**：规则提取的 `group_key` 仅由稳定物理位置构成（不含 `rule_index`），并在带 `pattern` 时附加基于正则文本 SHA-256 前缀的区分符；增删或重排靠前规则以及调整 `js/plugins.js` 插件顺序，均不会导致其余规则既有译文或 `patched` 定稿丢失。
- **`js/plugins.js` 按需解析与容错**：仅当 `extract-rules.toml` 存在 `plugin` 规则时才解析 `js/plugins.js`；解析时允许已禁用（`status != true`）或未命中插件的 `parameters` 缺失或非对象，仅对启用且命中规则的插件强校验 `parameters` 为对象。
- **提取阶段非阻断告警**：通过 `ExtractOutput.warnings` 上报规则零命中（`extract_rule_zero_matches`）、缺失目标文件（`missing_rule_target_file`）、已禁用插件跳过（`disabled_plugin_skipped`）、MV 对话规则零捕获（`mv_dialogue_rule_zero_matches`）与事件 `code` 规则非字符串参数跳过（`code_rule_non_string_skipped`）。
- **事务原子性与参数复用**：`--rules`、`--placeholders` 解析校验通过后原子写入数据库 `resources` 表（`--dialogue-rules` 写入 `projects.adapter_config_json`）；后续省略参数时自动复用已保存快照。
- **幂等重提取与 `patched` 保护**：
  - `source_hash` 未变：保留已有 `translated_text`、`status`、`review_flags_json` 与 `error_json`，并使用两阶段正偏移（`+1_000_000_000`）安全更新序号。
  - `source_hash` 变化：`translated` / `rejected` 重置为 `pending`；`patched` 人工定稿默认保留并写入 `stale_patch_source_changed` 标记，仅在传入 `--reset-changed-patched` 时重置为 `pending`。

## 6. 隔离写回、增量保留与源核验

- **增量保留目标已有文件**：首次写回空 `--out` 目录时完整拷贝所有静态文件与数据文件输出可运行副本；再次写回同一 `--out` 目录时，跳过拷贝目标已存在的非修改静态文件（如已替换的 `fonts/`、`css/`、插件 `js/`、`audio/`、`img/`、`movies/`），且对本次没有任何 `translated`/`patched` 改动（且不涉及标题同步）的目标已有 `data/*.json` 与 `js/plugins.js` 不强行覆盖。
- **写盘前全量源原文与结构核验**：写盘前先在内存中逐项核验数据库字段、`System.json`、事件指令码（`101`/`401`/`102`/`105`/`405`/`320`/`324`/`325`）与连续 `401`/`405` 结构、`js/plugins.js` 对应索引插件名及 `rpgm_rule` 整串/`match_span` 磁盘原文是否与提取时的 `source_text` 一致；任意不匹配均立即返回 `write_back_source_mismatch`（退出码 `2`），拒绝错位覆盖且不写入目标目录。
