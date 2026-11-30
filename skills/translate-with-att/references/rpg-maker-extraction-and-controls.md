# RPG Maker MV / MZ 提取边界与控制符参考

本参考汇总 RPG Maker MV / MZ 的客观目录结构、14 个标准数据库、`MapNNN.json`、事件指令矩阵及内置控制符参数规范。

## 1. 目录探测与引擎特征

- **MV（`mv`）**：内容根优先探测 `<game_root>/www/`（`www/data/` 与 `www/js/plugins.js`），不存在 `www/` 且根部有 `data/` 时取 `<game_root>/`；核心脚本为 `js/rpg_core.js`。
- **MZ（`mz`）**：内容根直接为 `<game_root>/data/` 与 `<game_root>/js/plugins.js`；核心脚本为 `js/rmmz_core.js`。

## 2. 14 个标准数据库与地图文件

默认提取的 11 个标准数据库与事件文件（跳过 `null` 槽，要求目标字段为字符串；空或纯空白不建立 Unit）：

| 文件 | 字段 |
|---|---|
| `Actors.json[*]` | `name`、`nickname`、`profile` |
| `Classes.json[*]` | `name` |
| `Skills.json[*]` | `name`、`description`、`message1`、`message2` |
| `Items.json[*]` | `name`、`description` |
| `Weapons.json[*]` | `name`、`description` |
| `Armors.json[*]` | `name`、`description` |
| `Enemies.json[*]` | `name` |
| `States.json[*]` | `name`、`message1`、`message2`、`message3`、`message4` |
| `System.json` | 根 `gameTitle`、`currencyUnit`；`terms.basic[*]`、`terms.commands[*]`、`terms.params[*]`、`terms.messages.*`；`elements[*]`、`skillTypes[*]`、`weaponTypes[*]`、`armorTypes[*]`、`equipTypes[*]` |
| `CommonEvents.json[*]` | `list` |
| `Troops.json[*]` | `pages[*].list` |

其余 3 个标准数据库文件（`MapInfos.json`、`Animations.json`、`Tilesets.json`）默认视为只读结构文件，除非通过 `extract-rules.toml`（`version = 2`）显式规则指定。

- **三处标题同步**：非空 `System.json.gameTitle` 写回时同步更新 NW.js `package.json` 的 `window.title` 与 `package.json.main` 入口 HTML 中唯一小写 `<title>...</title>`。
- **规范 `MapNNN.json`**：`Map` + `1..u32::MAX` 十进制 ID（至少 3 位、无多余前导零）+ `.json`，提取根 `displayName` 与 `events[*].pages[*].list`。`Map000.json`、`Map01.json`、`Map0001.json` 等非规范文件需按自定义文件规则处理。

## 3. 事件指令矩阵

| 指令 `code` | 结构与处理 |
|---|---|
| `101` + 连续 `401*` | 对话块（`kind = "dialogue"`）。MZ 读取 `101.parameters[4]`（JS falsy `null`/`false`/`0`/`""`/纯空白视为无 Speaker；真值非字符串报错）；MV 不读取 `parameters[4]`，而是通过 `mv-dialogue.toml` 从首条 `401` 正则投影 `speaker`。`401` 合并为 `body`，写回时整表重建 `401` 行（复制母指令 `indent` 与未知字段）。孤立 `401` 返回校验错误。 |
| `102` + 同缩进 `402` + `404` | 选项组（`kind = "choice"`）。仅提取与写回 `102.parameters[0]` 非全空选项数组；**严禁**修改 `402`（引擎比对 `402.parameters[0]` 整数索引）。 |
| `105` + 连续 `405*` | 滚动文本块（`kind = "scrolling"`、`role = "body"`）；写回重建 `405` 行。孤立 `405` 报错。 |
| `320` / `324` / `325` | 分别提取 `parameters[1]` 作为角色 `name` / `nickname` / `profile`。 |

## 4. 内置控制符与 `_SYSTEM_FORMAT_ARITY`

### 4.1 引擎内置控制符

| 语法族 | MV | MZ | 消费者Profile |
|---|:---:|:---:|---|
| `%[0-9]+` | 有 | 有 | `String.prototype.format`（依据字段 `format_arity` 校验参数下标范围） |
| `\\`、`\V[n]`、`\N[n]`、`\P[n]`、`\G`、`\C[n]`、`\I[n]`、`\{`、`\}` | 有 | 有 | `extended_text` / `message_text` |
| `\PX[n]`、`\PY[n]`、`\FS[n]` | 无 | 有 | MZ `extended_text` / `message_text` |
| `\$`、`\.`、`\|`、`\!`、`\>`、`\<`、`\^`、`\f`（`U+000C`） | 有 | 有 | `message_text` |

- 反斜杠与 `U+001B` 按从左到右成对转义为字面引导符，剩余单个引导符触发控制符解析。
- `\N<...>`、`\N1<...>` 等内联姓名框属插件语法，使用 `mv-dialogue.toml` 投影或 `placeholders.toml` 含 `(?<text>...)` 规则包装保护。

### 4.2 标准字段消费者与格式参数位数

- **`Skills.json` `message1`/`message2`**：`extended_text`，MV `format_arity = 1`，MZ `format_arity = 2`。
- **`States.json` `message1`..`4`**：`message1`/`message4` 为 `message_text`，`message2`/`message3` 为 `extended_text`；MV 无 `format_arity`，MZ `format_arity = 1`。
- **`Actors/Enemies/Skills/Items/Weapons/Armors.name`**：`message_text`；**`Actors.profile`、`Skills/Items/Weapons/Armors.description`**：`extended_text`。
- **`System.terms.messages.*`（`_SYSTEM_FORMAT_ARITY`）**：
  - `1` 参数：`expTotal`、`expNext`、`partyName`、`emerge`、`preemptive`、`surprise`、`escapeStart`、`victory`、`defeat`、`obtainGold`、`obtainItem`、`obtainSkill`、`actorNoDamage`、`actorNoHit`、`enemyNoDamage`、`enemyNoHit`、`evasion`、`magicEvasion`、`magicReflection`、`counterAttack`、`actionFailure`。
  - `2` 参数：`obtainExp`、`useItem`、`actorDamage`、`enemyDamage`、`substitute`、`buffAdd`、`debuffAdd`、`buffRemove`。
  - `3` 参数：`levelUp`、`actorRecovery`、`actorGain`、`actorLoss`、`actorDrain`、`enemyRecovery`、`enemyGain`、`enemyLoss`、`enemyDrain`。
  - 其余消息键：`saveMessage`、`loadMessage`、`criticalToEnemy`、`criticalToActor` 为 `extended_text`；`escapeFailure` 为 `message_text`。
