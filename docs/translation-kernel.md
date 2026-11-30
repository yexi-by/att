# ATT 2.0 翻译、占位符与排版内核规格

本文档说明 ATT 2.0 翻译请求协议、短语义占位符、TaskBlock 与滑窗、角色卡与术语表、三级自愈、语言准入/审校以及 `symbol_repair` + `text_layout` 排版引擎。

## 1. 原生 Structured Outputs 与降级修复

ATT 2.0 所有翻译请求统一采用结构化 JSON 响应契约：

- **`chat_completions`**：通过 `response_format: { "type": "json_schema", "json_schema": { "name": "att_translation_batch", "strict": true, "schema": ... } }` 约束返回 `{"think": "<str>", "items": [{"unit_id": <int>, "translation": "<str>"}]}`。
- **`responses`**：将输入置于 `input`（`developer` + `user`），通过 `text.format` 发送同一严格 JSON Schema。
- **`repair_fallback`**：当 Profile 设置 `structured_outputs = "repair_fallback"`（或端点确认不支持 `json_schema` `strict: true`）时，降级为 `json_object` 或静态前缀 Schema 提示，接收响应后移除 Markdown 代码围栏，经 `crates/att-json-repair` 保守修复后再做强类型反序列化校验。

## 2. 短语义占位符与 `placeholders.toml` v2

翻译发送给模型的 `masked_source` 使用紧凑短占位符，减少抄写失误与 token 消耗：

| 短占位符 | 语义类别 | 覆盖来源示例 | 编号规则 |
|---|---|---|---|
| `⟪v1⟫`, `⟪v2⟫` | 变量 / 参数插值 | `\V[n]`, `\G`, `%1`, `%2`, `\{`, `\}` | 单 Unit 内从 `1` 递增 |
| `⟪n1⟫`, `⟪n2⟫` | 角色 / 队伍名称引用 | `\N[n]`, `\P[n]` | 单 Unit 内从 `1` 递增 |
| `⟪c1⟫`, `⟪c2⟫` | 颜色 / 图标 / 停顿 / 字号控制 | `\C[n]`, `\I[n]`, `\PX[n]`, `\PY[n]`, `\FS[n]`, `\.`, `\|`, `\!`, `\^`, `\$` | 单 Unit 内从 `1` 递增 |
| `⟪p1⟫`, `⟪p2⟫` | 自定义不透明保护段 | `placeholders.toml` 无命名捕获规则匹配项 | 单 Unit 内从 `1` 递增 |
| `⟪w1⟫...⟪/w1⟫` | 自定义可译 Wrapper 成对标签 | `placeholders.toml` 含 `(?<text>...)` 规则的外壳配对 | 单 Unit 内从 `1` 递增 |
| `⟪nl⟫` | 受保护硬换行 / 换页边界 | `\u{000C}` 换页符等 | 无编号，等量计数 |
| `⟪lbr⟫`, `⟪rbr⟫` | 源文字面 `⟪` / `⟫` 转义 | 裸文本中合法出现的 `U+27EA` / `U+27EB` | 无编号，等量计数 |

### 2.1 保护段编译与双向校验

- **不透明段（`opaque`）**：记录 `{"kind": "opaque", "token": "⟪v1⟫", "original": "\\V[12]", "start_byte": 4, "end_byte": 10}`；源文残余裸 `⟪`/`⟫` 自动编译为 `⟪lbr⟫`/`⟪rbr⟫`，确保 `masked_source` 不含未转义的 `⟪`/`⟫`。
- **包装标签（`wrapper`）**：规则含 `(?<text>...)` 时，捕获前字节为 `open_original`，捕获后字节为 `close_original`，内部文本正常翻译（内部仍可提取内置占位符），渲染为 `⟪w1⟫<text>⟪/w1⟫`。
- **LLM 返回校验**：全部不透明占位符 token 多重集必须与 `masked_source` 严格相等（允许因语序调整调换顺序），每个 Wrapper 的 `⟪wN⟫` 与 `⟪/wN⟫` 各出现 1 次且栈嵌套良构，禁止伪造 `⟪...⟫` 或孤立 `⟪`/`⟫`。
- **`att patch` 校验**：人工补丁直接提交还原文本（无 `⟪...⟫`），内核按 `protected_spans_json` 检查所有 `opaque` 原文多重集与 `wrapper` 原壳良构配对。

### 2.2 `placeholders.toml` v2 契约

严格 UTF-8 TOML，根表必须包含 `version = 2` 与 `rule` 数组（清空写 `rule = []`），拒绝未知键、空文件或空数组选择器：

| 字段 | 类型与必填性 | 说明 |
|---|---|---|
| `version`（根表） | `integer`，**必填** | 必须为 `2` |
| `pattern`（`[[rule]]`） | `string`，**必填** | 非空 PCRE2（UTF+UCP）；无命名捕获编译为 `⟪pN⟫`；含唯一 `(?<text>...)` 编译为 `⟪wN⟫...⟪/wN⟫` |
| `scopes` | `array[string]`，可选 | 匹配 `scopes.scope_key` |
| `kinds` | `array[GroupKind]`，可选 | 匹配 `groups.kind` |
| `roles` | `array[UnitRole]`，可选 | 匹配 `units.role` |
| `unit_keys` | `array[string]`，可选 | 匹配 `units.unit_key` |
| `unit_ids` | `array[integer]`，可选 | 匹配 `units.unit_id` |

多个选择器字段间取交集（AND），同一数组内取并集（OR）。示例见 [RPG Maker placeholders.toml](rpg-maker/examples/placeholders.toml) 与 [JSONL placeholders.toml](jsonl/examples/placeholders.toml)。

## 3. TaskBlock 装箱、滑窗与 Prompt Caching

1. **TaskBlock 装箱**：按 `(scope_ordinal, group_ordinal, unit_ordinal)` 读取同一 Scope 内含 `pending` Unit 的完整 Group，累加 `masked_source` 字符数直至 `target_task_user_message_characters`（默认 `16000`）。完整 Group 不可拆散，严禁跨 Scope 装箱；组内已为 `translated`/`patched`/`skipped` 的兄弟 Unit 作为无 `unit_id` 只读上下文发送。
2. **跨块滑动上文**：同 Scope 内后续块携带前一块末尾 `sliding_window_groups`（默认 `3` 个）完整 Group 到 `previous_context`（无 `unit_id`）；切换 Scope 时立即归零。
3. **全引擎语义挖掘（`att mine`）与角色卡/术语表（`version: 1`）**：
   - `att mine` 面向已提取入库的所有引擎（`rpg_maker` 与 `jsonl`），在同 Scope 内按 `mine.target_chunk_characters`（默认 `24000`）装箱完整 Group，并发调用 LLM（使用 [`prompts/mine.md`](../prompts/mine.md) 与结构化输出 Schema `att_mine_batch`，支持 Tier 1 诊断重试与 Tier 2 二分拆块），在 SQLite `resources(resource_kind = 'mine_state')` 持久化分块断点缓存；汇总阶段用 Aho-Corasick 自动机对全库原文执行精确重叠子串计数以剔除模型幻觉，并按角色 ID / 重叠别名跨块归并角色画像，输出 `terms.candidates.json` 与 `characters.candidates.json` 供审校定稿。
   - `character-cards.json`：`{"version": 1, "characters": [{"id", "source_names", "zh_name", ...}]}`（可选 `gender`、`first_person`、`speech_style`、`personality`、`relationships`、`nsfw_register_notes`）。
   - `terms.json`：`{"version": 1, "terms": [{"source", "target", "note"}]}`。
   - 示例见 [`terms.json`](rpg-maker/examples/terms.json) 与 [`character-cards.json`](rpg-maker/examples/character-cards.json)。
4. **Prompt Caching 确定性静态前缀**：按固定顺序序列化 `System Prompt` → 按 `id` 升序的 `Character Cards JSON` → 按 `source` 升序的 `Terms JSON`；支持时传入 `prompt_cache_key = SHA256(project_id + static_prefix_bytes)`。

## 4. 传输层重试与 Tier 1–3 语义自愈

- **HTTP 传输层重试**：针对连接/超时及 HTTP `408`/`429`/`500`/`502`/`503`/`504`，遵循 `Retry-After` 共享冷却门与 `governor` RPM 限速执行指数退避重试（不修改 TaskBlock 内容）；耗尽后以退出码 `1` 中止。
- **Tier 1（块级诊断重试）**：HTTP 200 但 JSON 无法修复、`unit_id` 缺失/多余或占位符校验失败时，附加精确诊断消息重发原块（`tier1_max_retries`，默认 `1` 次）。
- **Tier 2（二分与单 Unit 隔离）**：Tier 1 仍失败时按 Group 边界二分拆分；单 Group 仍失败时将该 Group 内待译 Unit 逐一单独拆出（保留组内其余条目为无 `unit_id` 上下文）请求。
- **Tier 3（安全落库 `rejected`）**：单 Unit 仍失败则事务更新 `status = 'rejected'`、`retry_count += 1`、写入 `units.error_json` 并继续推进其余块；整体任务退出码仍为 `0`（传 `--fail-on-rejected` 时返回 `1`）。

## 5. 语言准入与非阻断译后 Review

语言 ID 按 BCP-47 规范化（如 `JA` → `ja`、`zh-hans` → `zh-Hans`）。

- **译前准入**：日语文本需含平假名、片假名或汉字（单独长音符 `ー`/`ｰ` 或标点不触发）；英语文本需含有效词片段。仅含空白、不可译符号或全被不透明占位符覆盖的 Unit 标为 `skipped`。
- **译后 Review 标记**：基于 `icu_properties` 对排除不透明保护段后的译文执行非阻断检查，命中的标记写入 `units.review_flags_json`（不将 `translated`/`patched` 降级为 `rejected`）：
  - `source_residual`：译文中残留未在允许词表中的连续源语字符/词段（目标汉字不按日语残留处理）。
  - `target_script_missing`：存在其他书写系统字母但完全缺失目标语言预期书写系统字母。
  - `unexpected_script`：新出现了目标语言及原文均未包含的无关书写系统字母。
  - `replacement_character`：译文新引入了 `U+FFFD` 替换符（而原文无此字符）。
  - `stale_patch_source_changed`：重提取时 `patched` 条目对应 `source_hash` 发生变化而保留旧定稿的提醒。

## 6. `symbol_repair`、`text_layout` 与 `layout-rules.toml` v2

写回阶段在提交适配器前依次执行纯算法标点修复与降级断行：

1. **`symbol_repair`**：默认仅作用于 `status = 'translated'`（跳过 `patched`，除非另行配置；传 `--no-symbol-repair` 强制关闭）。保留正常中文标点（`“……”`、`（……）`、`，。！？……`）；仅当译文存在错配/写反或兼容字符（如 `／`/`/`、`＝`/`=`）且可与原文唯一一一对应时执行幂等修复，不触碰占位符与控制符。
2. **`text_layout`**：
   - 使用 `unicode_width::UnicodeWidthStr::width_cjk` 计算显示宽度（全角 2 cells、半角 1 cell；所有短占位符及受保护 RPG Maker 控制符按 `0` cells 处理）。
   - 保留原有 `\n` 作为硬行边界；按 `max_fullwidth_chars * 2` cells 在空白或安全断行标点（`，。！？；：、…` 及带后继空白/闭符号的英文 `, . ! ? ; :`）后换行，遵守行首禁则与行尾禁则。
   - **11 组配对符号续行补全**：跟踪 `()`、`「」`、`『』`、`“”`、`（）`、`【】`、`《》`、`〈〉`、`〔〕`、`［］`、`｛｝`；若自动或硬续行仍处于未闭合符号栈内且行首无半角/全角/NBSP 空格，则在行首零宽控制符之后插入 1 个 `U+3000` 全角空格（`--no-continuation-indent` 可关闭）。
   - **不可断行优雅降级（严禁截断或删减译文）**：若超长连续片段（如 URL 或长英文词）在安全标点处无法换行，先尝试在不透明控制符边界或 CJK/ASCII 交界处软断行；仍无法拆分时将该词完整保留在独立行输出，并在报告中追加非阻断 `layout_overflow` 告警（退出码保持 `0`）。

### 6.1 `layout-rules.toml` v2 契约

严格 UTF-8 TOML，拒绝未知键与空文件；必须声明 `version = 2` 与 `rule` 数组（`rule = []` 清空）。正选择器组内 OR、跨字段 AND，再减去 `exclude_kinds` / `exclude_unit_ids`；每条非空规则必须至少命中 1 个 Unit，严禁多条规则重叠命中同一 Unit，且严禁命中 `role = 'speaker'` / `'choice'` 或 `rpgm_rule` 嵌套局部槽（否则返回退出码 `2`）：

| 层级与字段 | 类型与必填性 | 说明 |
|---|---|---|
| `version`（根表） | `integer`，**必填** | 必须为 `2` |
| `[defaults].repair_punctuation` | `boolean`，可选 | 覆盖 `att.toml [write_back].repair_punctuation` |
| `[defaults].continuation_indent` | `boolean`，可选 | 覆盖 `att.toml [write_back].complete_continuation_whitespace` |
| `[[rule]].max_fullwidth_chars` | `integer > 0`，**必填** | 允许最大全角等效行宽（总上限 `max_fullwidth_chars * 2` cells） |
| `[[rule]].repair_punctuation` | `boolean`，可选 | 覆盖本规则命中 Unit 的标点配对修复开关 |
| `[[rule]].continuation_indent` | `boolean`，可选 | 覆盖本规则命中 Unit 的 `U+3000` 续行补全开关 |
| `[[rule]].scopes` / `source_files` | `array[string]`，可选 | 匹配 `scopes.scope_key` / `scopes.source_file` |
| `[[rule]].kinds` / `exclude_kinds` | `array[GroupKind]`，可选 | 正/反向匹配 `groups.kind` |
| `[[rule]].roles` | `array[UnitRole]`，可选 | 匹配 `units.role`（禁止 `speaker`/`choice`） |
| `[[rule]].group_keys` / `unit_keys` | `array[string]`，可选 | 匹配 `groups.group_key` / `units.unit_key` |
| `[[rule]].unit_ids` / `exclude_unit_ids` | `array[integer]`，可选 | 正/反向匹配 `units.unit_id` |

完整示例见 [`layout-rules.toml`](rpg-maker/examples/layout-rules.toml)。
