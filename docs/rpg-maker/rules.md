# RPG Maker 规则文件规格与内建控制符

RPG Maker MV / MZ 支持四类声明式规则文件，均采用严格 UTF-8 TOML 格式，根表必须包含 `version = 2` 与 `rule` 数组（显式清空写为 `rule = []`），拒绝未知字段、空文件或仅含注释的文件（校验失败返回退出码 `2`）。

| 规则文件 | CLI 参数 | 职责范围 |
|---|---|---|
| `extract-rules.toml` | `att extract --rules <FILE>` | 自定义数据文件、活动插件参数及 `356`/`357` 等事件参数提取与写回边界 |
| `mv-dialogue.toml` | `att extract --dialogue-rules <FILE>` | 仅限 MV：从 `101 + 401*` 首行正则投影说话人（MZ 传入返回退出码 `2`） |
| `placeholders.toml` | `att extract --placeholders <FILE>` | 保护自定义不透明跨度（`⟪pN⟫`）与可译包装外壳（`⟪wN⟫...⟪/wN⟫`） |
| `layout-rules.toml` | `att write-back --layout-rules <FILE>` | 指定可安全断行单元的 `max_fullwidth_chars` 与标点/续行覆盖开关 |

## 1. PCRE2 与三层转义约定

规则正则使用 PCRE2（默认开启 UTF 与 UCP），支持内联标志（如 `(?i)`、`(?s)`），`.` 默认不匹配 LF。建议使用 TOML 单引号字面量书写正则与路径，使反斜杠原样传给解析器：

```toml
version = 2

[[rule]]
pattern = '\\SE\[[^]]+\]'
```

提取路径中的引号键叠加 TOML 字面量与 JSON 字符串转义，例如对象键为 `a"b` 时写作 `path = '["a\"b"]'`。

## 2. `mv-dialogue.toml` v2（MV 对话姓名投影）

仅面向 `adapter = "rpg_maker"` 且 `engine_flavor = "mv"` 项目生效。每条 `[[rule]]` **仅允许唯一必填键 `pattern`**（非空 PCRE2，必须恰好包含一个 `(?<speaker>...)` 命名捕获，禁止其他命名捕获）：

```toml
version = 2

[[rule]]
pattern = '\A\\N<(?<speaker>[^>]*)>'

[[rule]]
pattern = '\A【(?<speaker>[^】]+)】\z'
```

- 完整匹配须非零宽且落在 UTF-8 边界；`speaker` 捕获必须参与匹配并完全位于匹配内。
- `speaker.trim()` 为空时不生成 `speaker` Unit，匹配外壳冻结为写回前缀；非空时保留原始捕获字节作为 `role = "speaker"`，最后匹配之后若含非空白字符则整体作为首行正文。若首行仅含说话人/前缀且后续 `401` 全空白，写回首行后原样保留第 `2..N` 条空 `401` 指令。
- 同一首行 `401` 命中两条不同规则时立即冲突报错（退出码 `2`）；单条规则全项目命中数为 0 时输出 `mv_dialogue_rule_zero_matches` 告警。示例见 [`examples/mv-dialogue.toml`](examples/mv-dialogue.toml)。

## 3. `extract-rules.toml` v2（扩展提取规则）

| 字段 | 类型 | 必填与约束 |
|---|---|---|
| `version`（根表） | `integer` | **必填**，必须为 `2` |
| `file` | `string` | 与 `plugin`、`code` 三选一互斥；`data/` 下安全精确 `.json` 基名或 `"Map*.json"`（`path` 从文件根开始） |
| `plugin` | `string` | 三选一互斥；`js/plugins.js` 中 `status = true` 的活动插件精确名（`path` 从 `parameters` 对象开始） |
| `code` + `parameter` | `integer >= 0` | 三选一互斥；匹配规范 Map、`CommonEvents.json`、`Troops.json` 事件指令（`path` 从 `parameters[parameter]` 开始） |
| `path` | `string` | `file`/`plugin` 必填，`code` 可选（省略时直接取 `parameters[parameter]`） |
| `decode_json` | `boolean` | 可选，默认 `false`；终点字符串再执行一次 JSON 解码并要求结果为字符串 |
| `pattern` | `string` | 可选 PCRE2，须恰好包含一个 `(?<text>...)` 命名捕获；前后字节冻结为写回前后缀 |
| `kind` | `GroupKind` | 可选（默认：`file` 为 `"database"`，`plugin`/`code` 为 `"plugin"`） |
| `role` | `UnitRole` | 可选（默认 `"text"`） |

### 3.1 文件名校验与路径 EBNF

- 精确 `file` 必须是单个 UTF-8 基名，以小写 `.json` 结尾，与磁盘文件名大小写完全一致，禁止路径分隔符、控制字符、`<>:"/\|?*` 及 Windows 保留设备名（`CON`/`PRN`/`AUX`/`NUL`/`CONIN$`/`CONOUT$`/`COM1`..`COM9`/`LPT1`..`LPT9` 等）。
- 规范 Map 为 `Map` + `1..u32::MAX`（至少 3 位、无多余前导零）+ `.json`；`"Map*.json"` 仅遍历规范 Map。
- 路径语法 EBNF：
  ```ebnf
  path          = segment, { (".", bare-key) | bracket-step } ;
  segment       = bare-key | bracket-step ;
  bracket-step  = "[]" | "[", index, "]" | "[", json-string, "]" ;
  bare-key      = (ASCII-letter | "_"), { ASCII-letter | ASCII-digit | "_" } ;
  index         = ASCII-digit, { ASCII-digit } ;
  json-string   = JSON string token, including its double quotes ;
  ```
- 路径中遇到字符串节点而后续仍有步骤时自动解码嵌套 JSON；同一终点字符串内多次 `pattern` 匹配按字节升序排列且不得重叠，形成同一 Group 下的多个有序 Unit。示例见 [`examples/extract-rules.toml`](examples/extract-rules.toml)。

### 3.2 稳定 `group_key`、容错跳过与提取告警

- **稳定物理 `group_key`（不含 `rule_index`）**：
  - `file` 规则：`file:<steps_id>[:pat:<sha256_12>]`
  - `plugin` 规则：`plugin:<plugin_name>[:p<idx>仅同名启用插件冲突时]:<steps_id>[:pat:<sha256_12>]`
  - `code` + `parameter` 规则：`<ev_prefix>:c<cmd_idx>:p<param_idx>:<steps_id>[:pat:<sha256_12>]`
  - 同一物理路径存在多条互不重叠的 `pattern` 规则时，通过正则文本 SHA-256 前 12 位区分；增删或重排规则不会改变其余规则的 `group_key`。
- **`code` 规则混合参数宽容跳过**：对 `code` + `parameter` 规则，当目标参数为非字符串或容器类型不匹配（如 `122` 变量操作、`111` 条件分支、异构 `357` 参数中的 `Number`/`Bool`/`Array`/`Object` 或无法 JSON 解码的中间串）时，宽容跳过该指令并按规则汇总输出 `code_rule_non_string_skipped` 告警，不以 `invalid_rule_target_type` 阻断提取。
- **`js/plugins.js` 按需解析与容错**：仅当存在 `plugin` 规则时才解析 `js/plugins.js`；允许已禁用或未命中插件的 `parameters` 缺失或非对象，仅对启用且被规则命中的插件强校验 `parameters` 为对象。命中已禁用目标插件时跳过并输出 `disabled_plugin_skipped` 告警。
- **零命中与缺失文件告警**：目标 `data/*.json` 不存在或无规范 `MapNNN.json` 时输出 `missing_rule_target_file` 告警；任意规则提取结果为 0 条 Unit 时输出 `extract_rule_zero_matches` 告警。

### 3.3 `rpgm_rule` 物理目标控制符契约继承

当 `extract-rules.toml`（`code` 或 `file` 规则）命中标准 RPG Maker 物理目标时，适配器在 `locator_json` 中自动写入对应的 `consumer` 与可选 `format_arity`，与内置控制符校验无缝接通：
- 事件指令：`401[0]` → `message_text`、`405[0]` / `102[0][*]` / `325[1]` → `extended_text`、`320[1]` → `message_text`、`324[1]` → `plain_text`、`101[4]` → MZ 为 `extended_text` / MV 为 `plain_text`；
- 标准数据库（8 个可提取数组库）与 `System.json` 各字段：继承 4.2 节对应引擎版本的 `consumer` 与 `format_arity`（其中已知纯文本槽如 `Actors.note`、`Classes.name`、`System.gameTitle` 显式写入 `consumer = "plain_text"`）；
- 自定义 `data/*.json`（如 `Quests.json`）、`js/plugins.js` 与非标准事件/插件指令（如 `code = 356` / `357`）不写入 `consumer` 字段，沿用 `placeholders` 默认内置控制符保护（保护 `\C[n]`、`\V[n]`、`\N[n]`、`\I[n]` 等）。

## 4. `placeholders.toml` v2 与内置控制符

自定义占位符规则的公共字段契约见[翻译与排版内核](../../docs/translation-kernel.md#22-placeholderstoml-v2-契约)，示例见 [`examples/placeholders.toml`](examples/placeholders.toml)。

### 4.1 RPG Maker 内置控制符与解析模式

对于 RPG Maker 标准字段及命中标准事件参数的提取项，内核自动按引擎（`mv` / `mz`）与字段解析模式保护以下内建控制符：

| 语法族 | MV | MZ | 适用模式与说明 |
|---|:---:|:---:|---|
| `%[0-9]+` | 有 | 有 | `String.prototype.format` 参数槽（按对应字段的 `format_arity` 校验合法下标，允许译文调整参数顺序） |
| `\\`、`\V[n]`、`\N[n]`、`\P[n]`、`\G`、`\C[n]`、`\I[n]`、`\{`、`\}` | 有 | 有 | 扩展文字模式（`extended_text` / `message_text`） |
| `\PX[n]`、`\PY[n]`、`\FS[n]` | 无 | 有 | MZ 专用扩展文字控制符 |
| `\$`、`\.`、`\|`、`\!`、`\>`、`\<`、`\^`、`\f`（`U+000C`） | 有 | 有 | `message_text` 对话框控制符 |

- **反斜杠与 ESC（`U+001B`）成对转义**：按从左到右扫描，每对 `\\` / `\`+`\x1b` / `\x1b`+`\` / `\x1b\x1b` 保护为字面引导符，剩余单个引导符解析后续控制命令。
- **内联姓名控制码**：`\N<...>`、`\N1<...>`、`\NC<...>` 属于特定对话插件语法而非引擎通用内置；若通过 MV `--dialogue-rules` 投影则作为 `speaker` 独立提取，若保留在正文中则通过 `placeholders.toml` 的 `(?<text>...)` 规则保护外壳（如 `pattern = '\\N<(?<text>[^>]*)>'` -> `⟪w1⟫...⟪/w1⟫`）。

### 4.2 标准数据库解析模式与 `format_arity` 参数位数表

| 来源 | MV 解析模式与 `format_arity` | MZ 解析模式与 `format_arity` |
|---|---|---|
| `Actors/Enemies/Skills/Items/Weapons/Armors.json` 的 `name` | `message_text` | `message_text` |
| `Actors.profile`、`Skills/Items/Weapons/Armors.description` | `extended_text` | `extended_text` |
| `Skills.json` 的 `message1`、`message2` | `extended_text`，`format_arity = 1` | `extended_text`，`format_arity = 2` |
| `States.json` 的 `message1`、`message4` | `message_text`，无 `format_arity` | `message_text`，`format_arity = 1` |
| `States.json` 的 `message2`、`message3` | `extended_text`，无 `format_arity` | `extended_text`，`format_arity = 1` |

`System.json` `terms.messages.*` 标准格式参数位数（`_SYSTEM_FORMAT_ARITY`）：
- **1 参数（`arity = 1`）**：`expTotal`、`expNext`、`partyName`、`emerge`、`preemptive`、`surprise`、`escapeStart`、`victory`、`defeat`、`obtainGold`、`obtainItem`、`obtainSkill`、`actorNoDamage`、`actorNoHit`、`enemyNoDamage`、`enemyNoHit`、`evasion`、`magicEvasion`、`magicReflection`、`counterAttack`、`actionFailure`。
- **2 参数（`arity = 2`）**：`obtainExp`、`useItem`、`actorDamage`、`enemyDamage`、`substitute`、`buffAdd`、`debuffAdd`、`buffRemove`。
- **3 参数（`arity = 3`）**：`levelUp`、`actorRecovery`、`actorGain`、`actorLoss`、`actorDrain`、`enemyRecovery`、`enemyGain`、`enemyLoss`、`enemyDrain`。
- **其他消息键**：`saveMessage`、`loadMessage`、`criticalToEnemy`、`criticalToActor` 为 `extended_text`；`escapeFailure` 为 `message_text`。

## 5. `layout-rules.toml` v2

排版规则契约见[翻译与排版内核](../../docs/translation-kernel.md#61-layout-rulestoml-v2-契约)，示例见 [`examples/layout-rules.toml`](examples/layout-rules.toml)。
