# RPG Maker MV / MZ 提取与写回规格

`rpg_maker` 适配器原生支持 RPG Maker MV（`engine_flavor = "mv"`）与 MZ（`engine_flavor = "mz"`），负责在**只读源游戏目录**与 ATT 2.0 单一内核 IR（`Scope -> Group -> Unit`）之间执行确定性提取与隔离写回。

## 1. 目录探测与引擎差异

| 引擎 | 内容根探测顺序 | 核心脚本特征 | 写回输出目录 |
|---|---|---|---|
| **MV (`mv`)** | 优先 `<game_root>/www/`（`www/data/` 与 `www/js/plugins.js`）；若无 `www/` 且根部存在 `data/` 则取 `<game_root>/` | `js/rpg_core.js` | `att write-back --out <TARGET_DIR>` 隔离目录 |
| **MZ (`mz`)** | 直接取 `<game_root>/data/` 与 `<game_root>/js/plugins.js` | `js/rmmz_core.js` | `att write-back --out <TARGET_DIR>` 隔离目录 |

## 2. 内置扫描（`att scan`）

在执行正式提取前，可先运行内置确定性静态扫描排查自定义 JSON 与插件文本：

```powershell
att scan --source D:\games\my-game --flavor mv --emit-scaffold .\scaffold --json
```

已在初始化项目内运行时，可搭配 `--save-to-db` 省略 `--source` 与 `--flavor`（自动读取 `projects` 表元数据）。`att scan` 扫描：
- `data/` 下全部 `.json` 文件，区分 14 个标准数据库文件与自定义数据文件；
- `js/plugins.js` 中 `status === true` 的活动插件 `parameters`（自动过滤纯技术键如 `switchId`、`variableId`、`se`、`bgm`、`image`、`color`、`opacity`、`x`、`y`、`width`、`height` 等）；
- 事件指令中的 `356`、`357`、`108/408`、`355/655` 文本参数，以及 MV 首行 `401` 常见姓名模式（`\N<...>`、`【...】`、`[...]`）；
- 数据库与高频说话人中的专名候选，并在 `--emit-scaffold <DIR>` 生成 `extract-rules.seed.toml`（`version = 2`）、`terms.seed.json`（`version = 1`）与 `character-cards.seed.json`（`version = 1`）。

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

非空 `System.json.gameTitle` 仅建立一个 IR Unit（`locator_json.derived_title_sync = true`）。当该条目被写回译文时，适配器自动同步更新：
1. `System.json` 的 `gameTitle`；
2. NW.js `package.json` 的 `window.title`；
3. `package.json.main` 指向的入口 HTML 中实际且唯一的小写 `<title>...</title>` 元素。

### 3.2 规范地图文件（`MapNNN.json`）

- 规范命名：`Map` + `1..4294967295`（`u32::MAX`）十进制 ID（至少 3 位数字且无多余前导零，如 `Map001.json`、`Map1000.json`）+ `.json`。
- 提取根字段 `displayName` 与 `events[*].pages[*].list`。
- `Map000.json`、`Map01.json`、`Map0001.json` 等非规范名称若需提取，须通过 `extract-rules.toml` 的精确 `file` 规则指定。

## 4. 事件指令矩阵

`MapNNN.json`、`CommonEvents.json` 与 `Troops.json` 共用同一事件指令提取与写回矩阵（要求每条事件指令为包含整数 `code` 与数组 `parameters` 的 JSON Object）：

| 指令 `code` | 结构、提取语义与写回行为 |
|---|---|
| `101` + 连续 `401*` | **对话块**（`kind = "dialogue"`）：<br>- **MZ**：读取 `101.parameters[4]`；JSON 缺失或 JS falsy 值（`null`、`false`、`0`、`""`）及纯空白字符串视为无说话人；真值非字符串报校验错误；非空字符串建立 `role = "speaker"` Unit。<br>- **MV**：不读取 `101.parameters[4]`，而是当传入 `--dialogue-rules <mv-dialogue.toml>` 时按正则从首条 `401.parameters[0]` 投影 `speaker` 与 `body`。<br>- 连续 `401.parameters[0]` 合并为一个 `role = "body"` Unit（`\n` 分隔原始行）；写回时按 `text_layout` 后的行数组整表重建 `401` 指令（复制母指令 `indent` 与未知字段）。孤立 `401` 报结构错误（退出码 `2`）。 |
| `102` + 同缩进 `402` + `404` | **选项组**（`kind = "choice"`）：<br>- `102.parameters[0]` 为选项字符串数组，全部空白则跳过整体；只要存在非空项，即为各选项建立 `role = "choice"` Unit（含空白占位槽）。<br>- **严禁修改 `402`**：引擎运行时仅比对 `402.parameters[0]` 的整数选项下标，`402` 其余编辑器冗余字段不要求与 `102` 文案同步。`404` 结束该块。 |
| `105` + 连续 `405*` | **滚动文本块**（`kind = "scrolling"`、`role = "body"`）：每条 `405.parameters[0]` 为一行正文；写回时整表重建 `405` 行。孤立 `405` 报结构错误（退出码 `2`）。 |
| `320` / `324` / `325` | 分别提取 `parameters[1]` 作为角色新 `name` / `nickname` / `profile`（`role` 对应 `name` / `nickname` / `profile`）。 |

## 5. 提取规则、物理冲突防护与幂等重提取

```powershell
att extract [--rules extract-rules.toml] [--dialogue-rules mv-dialogue.toml] [--placeholders placeholders.toml] [--reset-changed-patched] --json
```

- **单轨扩展与冲突防护**：内置提取与 `extract-rules.toml`（`file` / `plugin` / `code`+`parameter`）在同一提取事务内联合运行，结果统一拉平为 `Scope -> Group -> Unit`。若内置路径与自定义规则命中同一物理 JSON 值或其祖先/后代路径，立即拒绝并退出码 `2`。
- **事务原子性与参数复用**：`--rules`、`--placeholders` 解析校验通过后原子写入数据库 `resources` 表（`--dialogue-rules` 写入 `projects.adapter_config_json`）；后续省略参数时自动复用已保存快照。
- **幂等重提取与 `patched` 保护**：
  - `source_hash` 未变：保留已有 `translated_text`、`status`、`review_flags_json` 与 `error_json`，并使用两阶段正偏移（`+1_000_000_000`）安全更新序号。
  - `source_hash` 变化：`translated` / `rejected` 重置为 `pending`；`patched` 人工定稿默认保留并写入 `stale_patch_source_changed` 标记，仅在传入 `--reset-changed-patched` 时重置为 `pending`。
