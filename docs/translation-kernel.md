# ATT 2.0 翻译、占位符与排版内核规格

本文档说明 ATT 2.0 翻译请求协议、SSE 流式与超时熔断、短语义占位符、TaskBlock 滑窗与去重、角色卡与术语表、三级自愈、语言准入/审校以及 `symbol_repair` + `text_layout` 排版引擎。

## 1. 原生 Structured Outputs、SSE 流式与降级修复

ATT 2.0 所有翻译、挖掘与连通性探测请求统一采用**通用工具通道结构化契约**（`read_batch` 工具输入 + `submit_result` 工具提交，零厂商特判）：

- **`chat_completions`**：静态前缀置于 `system`，后接固定引导 `user` 消息、合成 `assistant.tool_calls`（调用 `read_batch`）及 `role: "tool"` 承载实际任务批次载荷；通过 `tools` 声明 `read_batch` 与 `submit_result`（`parameters` 为目标 JSON Schema，默认 `strict: true` 且不强锁 `tool_choice`）。若端点返回 HTTP 400 拒绝工具 `strict` 字段，客户端自动降级为标准工具 Schema 并立即重试。
- **`responses`**：将静态前缀置于 `developer`，后接固定引导 `user`、`function_call`（`read_batch`）与 `function_call_output`（任务批次载荷），并在顶层 `tools` 声明扁平函数工具 `read_batch` 与 `submit_result`。
- **响应提取与 `repair_fallback`**：流式与非流式均优先提取 `submit_result` 的工具调用参数（兼容 `finish_reason = "tool_calls"` 为正常结束），若模型直接以文本返回合规 JSON 则平滑兜底。在占位符还原前，内核对工具参数中偶发的模型换行双转义（仅在 `masked_source` 含真实换行且不含字面 `\n` 时，将非 `[` 前导的奇数反斜杠 `\n` / `\r\n` 还原为真实换行）执行保守规范化，同时完整保留受保护控制符与未掩码控制符拦截能力。当 Profile 设置 `structured_outputs = "repair_fallback"` 时，默认使用无 `strict` 的标准工具 Schema 并对响应启用 Markdown 围栏剥离与 `crates/att-json-repair` 保守修复；若老旧端点返回 HTTP 400 拒绝 `tools`，则自动降级为纯文本 `user` + 静态前缀 `## 输出 JSON Schema` 提示并当场重试。
- **SSE 流式传输与平滑回退**：Profile 默认 `stream = true`（过滤并拦截 `parameters["stream"]`、`tools` 与 `tool_choice` 防协议冲突），采用字节缓冲增量 UTF-8 解码，支持 Chat Completions SSE（`choices[0].delta.tool_calls` / `delta.content`、`choices[0].finish_reason`、`[DONE]`）与 Responses API SSE（`response.output_item.added/done`、`response.function_call_arguments.delta/done`、`response.output_text.delta/done`、`response.completed`、`response.incomplete` 及 `incomplete_details.reason`）。客户端发送 `"stream": true` 时若响应 `Content-Type` 为 `application/json` 等非 `text/event-stream`，则平滑回退普通 JSON 解析。
- **双超时模型**：`read_timeout_ms`（默认 `120000`）控制 SSE 帧间及正文读取的空闲读超时，防静默挂死；`request_timeout_ms`（默认 `600000`）控制单次请求总超时上限，避免长流式推理被提前切断。
- **`finish_reason` 检出**：流式与非流式均提取 `finish_reason`（Responses 的 `incomplete` 规范化为 `incomplete:<reason>`）。截断类结束（`length`、`max_tokens`、`incomplete*`）导致 JSON 解析失败时在诊断中写明原因；即使 JSON 经补全解析成功也拒绝静默放行，视作可重试截断进入自愈（单条仍失败则以 `truncated_output` 落库 Tier 3）。内容审查类结束（`content_filter` 等）在译文结构合法时为本批产出单元附加 `content_filtered` 审校标记，其他异常结束原因附加 `abnormal_finish_reason`。

## 2. 短语义占位符与 `placeholders.toml` v2

翻译发送给模型的 `masked_source` 使用紧凑短占位符，减少抄写失误与 token 消耗：

| 短占位符 | 语义类别 | 覆盖来源示例 | 编号规则 |
|---|---|---|---|
| `⟪v1⟫`, `⟪v2⟫` | 变量 / 参数插值 | `\V[n]`, `\G`, `%1`, `%2`, `\{`, `\}` | 单 Unit 内从 `1` 递增 |
| `⟪n1⟫`, `⟪n2⟫` | 角色 / 队伍名称引用 | `\N[n]`, `\P[n]` | 单 Unit 内从 `1` 递增 |
| `⟪c1⟫`, `⟪c2⟫` | 颜色 / 图标 / 停顿 / 字号控制 | `\C[n]`, `\I[n]`, `\PX[n]`, `\PY[n]`, `\FS[n]`, `\.`, `\|`, `\!`, `\^`, `\$` | 单 Unit 内从 `1` 递增 |
| `⟪p1⟫`, `⟪p2⟫` | 自定义不透明保护段 | `placeholders.toml` 无命名捕获规则匹配项 | 单 Unit 内从 `1` 递增 |
| `⟪w1⟫...⟪/w1⟫` | 自定义可译 Wrapper 成对标签 | `placeholders.toml` 含 `(?<text>...)` 规则的外壳配对 | 单 Unit 内从 `1` 递增 |
| `⟪nl⟫` | 受保护硬换行 / 换页边界 | `ConsumerProfile::Message` 下的 `\u{000C}` 换页符 | 无编号，等量计数 |
| `⟪lbr⟫`, `⟪rbr⟫` | 源文字面 `⟪` / `⟫` 转义 | 裸文本中合法出现的 `U+27EA` / `U+27EB` | 无编号，等量计数 |

### 2.1 保护段编译与双向校验

- **不透明段（`opaque`）**：记录 `{"kind": "opaque", "token": "⟪v1⟫", "original": "\\V[12]", "start_byte": 4, "end_byte": 10}`；`U+000C` 仅在 `ConsumerProfile::Message` 下编译为 `⟪nl⟫`（不误伤 `Plain`/`Extended` 字段）；源文残余裸 `⟪`/`⟫` 自动编译为 `⟪lbr⟫`/`⟪rbr⟫`，确保 `masked_source` 不含未转义的 `⟪`/`⟫`。
- **包装标签（`wrapper`）**：规则含 `(?<text>...)` 时，捕获前字节为 `open_original`，捕获后字节为 `close_original`，内部文本正常翻译（内部仍可提取内置占位符），渲染为 `⟪w1⟫<text>⟪/w1⟫`。
- **LLM 返回校验**：
  - 全部不透明占位符多重集须与 `masked_source` 相等，且 RPG Maker 内置 `Opaque` 控制符（颜色、字号、停顿、变量/名称等）须保持相对顺序一致（仅豁免 `%N` 格式参数按语序重排）；
  - 每个 Wrapper 的 `⟪wN⟫` 与 `⟪/wN⟫` 各出现 1 次且成对闭合、正确嵌套，并校核内部形状（原文 Wrapper 内含非空自然文本时拒绝被掏空为 `⟪wN⟫⟪/wN⟫`，空壳原文亦不得填入正文）；
  - 还原为原始文本后重扫内置控制符，拒绝模型凭空编造的新内置控制符及孤立 `⟪`/`⟫`。
- **`att patch` 校验**：补丁直接提交还原文本（无 `⟪...⟫`），内核按 `protected_spans_json` 检查显式控制符严格多重集、新增内置控制符拦截与 Wrapper 成对嵌套；对纯空白/普通标点类自定义 `Opaque`（如行首全角空格）按 `>= expected_count` 且位置保留放行，避免误拒正文合法空格或标点。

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

## 3. TaskBlock 装箱、滑窗、去重与 Prompt Caching

1. **TaskBlock 装箱与 `--scope` 限定**：按 `(scope_ordinal, group_ordinal, unit_ordinal)` 读取同一 Scope 内含待译 Unit 的完整 Group，累加 `masked_source` 字符数直至 `target_task_user_message_characters`（默认 `16000`）。完整 Group 不拆散、不跨 Scope 装箱；支持通过 `--scope <SCOPE_KEY>` 仅规划指定 Scope（不存在时在启动运行前返回校验错误 `unknown_scope`，退出码 `2`）。组内已为 `translated`/`patched`/`skipped` 的兄弟 Unit 作为无 `unit_id` 只读上下文发送。
2. **跨块滑动上文与上下文重掩码**：
   - 同 Scope 内后续块携带前文最近 `sliding_window_groups`（默认 `3` 个）完整 Group 到 `previous_context`（无 `unit_id`）；切换 Scope 时归零。
   - 当 `sliding_window_groups > 0` 时，遇到无待译 Unit 但含有效文本的已完成/已跳过 Group 也照常推进前文滑窗（批内若出现已完成间隔则先刷出前块再推进），确保断点续翻、`--limit` 与 `--retry-rejected` 紧邻已翻剧情的块始终保留连续前文。
   - 所有只读上下文单元（`previous_context`、同组兄弟单元及动态注入的 `translated_cache`）均经 `remask_context_translation` 按 `protected_spans` 精确重映射回短占位符空间并转义裸 `⟪`/`⟫` 为 `⟪lbr⟫`/`⟪rbr⟫`（无法安全重映射时省略该上下文译文），确保上下文的 `source_text` 与 `translated_text` 处于同一表示空间。
3. **非剧情 Scope 并发与安全同文去重**：
   - 仅当 Scope 含 `GroupKind::Dialogue` 且 `sliding_window_groups > 0` 时对该 Scope 施加块级串行；纯 `Database`/`Ui`/`System` 等非剧情 Scope 按 `max_concurrent_requests` 满并发执行。
   - 针对 `UnitRole::Speaker` 及 `GroupKind::Ui | GroupKind::Database` 的非剧情短单行字段，按键 `(role, source_text, spans_key)`（绝不跨 `Dialogue` 正文复用）先从非待译已完成单元建立无冲突复用表直接复用，再对本轮同键待译单元仅送首条给 LLM、成功后自动复用至其余条目，复用总数计入 `TranslateReport.units_reused`。
4. **术语与角色挖掘（`att mine`）及词表格式（`version: 1`）**：
   - `att mine` 适用于已入库的 `rpg_maker` 与 `jsonl` 项目：在同 Scope 内按 `mine.target_chunk_characters`（默认 `24000`）装箱完整 Group 并发调用 LLM（使用 [`prompts/mine.md`](../prompts/mine.md) 与 Schema `att_mine_batch`，支持 Tier 1 诊断重试与 Tier 2 二分拆块），在 `resources(resource_kind = 'mine_state')` 保存分块断点。
   - 若 Tier 2 二分发生单边失败，保留成功半块结果参与本轮候选聚合，但不再把父块记入 `completed_chunks`，递增 `chunks_failed` 并记录 `mine_chunk_partial_failed` 告警，确保续跑时自动重试缺失半块。
   - 汇总时用 Aho-Corasick 在全库原文中统计精确重叠频次以剔除幻觉词，并按角色 ID 或重叠别名归并角色信息，输出 `terms.candidates.json` 与 `characters.candidates.json` 供审校定稿。
   - `character-cards.json`：`{"version": 1, "characters": [{"id", "source_names", "zh_name", ...}]}`（可选 `gender`、`first_person`、`speech_style`、`personality`、`relationships`、`nsfw_register_notes`）。
   - `terms.json`：`{"version": 1, "terms": [{"source", "target", "note"}]}`。
   - 示例见 [`terms.json`](rpg-maker/examples/terms.json) 与 [`character-cards.json`](rpg-maker/examples/character-cards.json)。
5. **Prompt Caching 确定性静态前缀与自动降级**：按固定顺序拼接系统提示词、按 `id` 升序的角色卡 JSON 与按 `source` 升序的术语表 JSON，生成稳定的 64 位十六进制 `prompt_cache_key`。Profile 默认 `send_prompt_cache_key = true`（可设为 `false` 或通过 `parameters.prompt_cache_key = false | "" | null` 关闭）；若携带 `prompt_cache_key` 收到 HTTP 400 且错误体指明不支持/未知，客户端自动禁用该字段并当场重试一次。

## 4. 传输层重试、熔断与 Tier 1–3 语义自愈

- **HTTP 传输层重试与熔断**：
  - 针对连接/超时、SSE 空闲读超时及 HTTP `408`/`429`/`500`/`502`/`503`/`504`/`520..=524`，遵循 `Retry-After` 共享冷却门与 `governor` RPM 限速执行指数退避重试（不修改 TaskBlock 内容）；耗尽后以退出码 `1` 中止。
  - 若 `Retry-After` 超过 `max_retry_after_ms`（默认 `120000`），立即返回 `llm_retry_after_exceeded` 致命错误不死等。
  - HTTP 429 解析错误体 `error.code`/`error.type`，命中 `insufficient_quota`/`account_deactivated`/`billing_hard_limit_reached`/`invalid_api_key` 等永久错误时立即熔断不重试。
  - `extra_headers` 拒绝覆写 `authorization`/`content-type`/`host`/`content-length`。
- **译文硬不变量校验**：所有翻译产出均强制校验非空（豁免含 `U+000C` 换页符原文）、不含 `\r`/`\0`/BOM (`\u{FEFF}`)，以及单行结构角色（`Speaker`/`Choice`/`Name`/`Title`/`Label` 且原文无 `\n`）不含 `\n`；不合规直接作为语义校验失败进入自愈闭环。
- **Tier 1（块级诊断重试）**：HTTP 200 但 JSON 无法修复、输出截断、`unit_id` 缺失/多余、占位符校验失败或硬不变量违例时，附加精确诊断消息重发原块（`tier1_max_retries`，默认 `1` 次）。
- **Tier 2（二分与单 Unit 隔离）**：Tier 1 仍失败时按 Group 边界二分拆分；单 Group 仍失败时将该 Group 内待译 Unit 逐一单独拆出（保留组内其余条目为无 `unit_id` 上下文）请求。当拆解到单条 Unit 首次失败且 `tier1_max_retries > 0` 时，对该单条 Unit 执行 1 次带精准错误反馈的诊断重试。
- **Tier 3（安全落库 `rejected`）**：单 Unit 仍失败则事务更新 `status = 'rejected'`、`retry_count += 1`、写入 `units.error_json` 并继续推进其余块；整体任务退出码仍为 `0`（传 `--fail-on-rejected` 时返回 `1`）。

## 5. 语言准入与非阻断译后 Review

语言 ID 按 BCP-47 规范化（如 `JA` → `ja`、`zh-hans` → `zh-Hans`）。

- **译前准入**：日语文本需含平假名、片假名或汉字（单独长音符 `ー`/`ｰ` 或标点不触发）；英语文本需含有效词片段。仅含空白、不可译符号或全被不透明占位符覆盖的 Unit 标为 `skipped`。
- **译后 Review 标记**：基于 `icu_properties` 对排除不透明保护段后的译文执行非阻断检查，命中的标记去重写入 `units.review_flags_json`（不将 `translated`/`patched` 降级为 `rejected`）：
  - `source_residual`：译文中残留未在允许词表中的连续源语字符/词段（覆盖 `ja`/`en` 及 `ko`/`ru`/`ar`/`th` 等源语脚本，目标汉字不按日语残留处理）。
  - `target_script_missing`：译文为空/纯空白，或存在其他书写系统字母但完全缺失目标语言预期书写系统字母。
  - `unexpected_script`：新出现了目标语言及原文均未包含的无关书写系统字母。
  - `replacement_character`：译文新引入了 `U+FFFD` 替换符（而原文无此字符）。
  - `terminology_mismatch`：按最长不重叠匹配检测原文命中 `terms.json` 术语时译文缺失对应目标译法（支持 `/`、`／` 多译法任一命中即通过）。
  - `adjacent_overlap`：同 Scope 内与前一条同流向已译/刚译 Unit 比对，在原文明显不同时检出译文照抄或串句吞并（排除短句与相似模板句误报）。
  - `content_filtered` / `abnormal_finish_reason`：响应以内容审查或其他非正常原因结束，虽通过结构校验但需人工复核。
  - `stale_patch_source_changed`：重提取时 `patched` 条目对应 `source_hash` 发生变化而保留旧定稿的提醒。

## 6. `symbol_repair`、`text_layout` 与 `layout-rules.toml` v2

写回阶段在提交适配器前依次执行纯算法标点修复与降级断行：

1. **`symbol_repair`**：默认仅作用于 `status = 'translated'`（跳过 `patched`，除非另行配置；传 `--no-symbol-repair` 强制关闭）。保留正常中文标点（`“……”`、`（……）`、`，。！？……`）；仅当译文存在错配/写反或兼容字符（如 `／`/`/`、`＝`/`=`）且可与原文唯一一一对应时执行幂等修复，不触碰占位符与控制符。
2. **`text_layout`**：
   - 使用 `unicode_width::UnicodeWidthStr::width_cjk` 计算显示宽度（全角 2 cells、半角 1 cell；所有受保护控制符按 `0` cells 处理）。
   - **信任落库 `protected_spans`**：传入落库 `protected_spans` 时优先完全信任提取阶段按 `ConsumerProfile` + `EngineFlavor` 编译的保护段，不再无条件盲扫未声明 RPG Maker 控制码（仅无落库 spans 的兼容调用回退内置扫描），避免 MV 或 `Plain` 字段被误按 0 宽控制符处理。
   - **全文单次切分**：`layout_text` 入口基于整段译文完成一次受保护段切分，再按 `\n` 切分为各硬行切片供折行、括号栈、续行缩进与溢出统计复用，消除按行重复赋予全文保护段配额的问题。
   - **禁止角色与局部槽默认豁免**：无论是否命中 `LayoutRule`，默认路径对 `UnitRole::Speaker`、`UnitRole::Choice`、`rpgm_event_choice` 以及 `rpgm_rule` 局部/嵌套槽均直接跳过 `layout_text`，防止误插 `U+3000` 续行缩进。
   - 保留原有 `\n` 作为硬行边界；按 `max_fullwidth_chars * 2` cells 在空白或安全断行标点（`，。！？；：、…` 及带后继空白/闭符号的英文 `, . ! ? ; :`）后换行，遵守行首禁则与行尾禁则。
   - **11 组配对符号续行补全**：跟踪 `()`、`「」`、`『』`、`“”`、`（）`、`【】`、`《》`、`〈〉`、`〔〕`、`［］`、`｛｝`；若自动或硬续行仍处于未闭合符号栈内且行首无半角/全角/NBSP 空格，则在行首零宽控制符之后插入 1 个 `U+3000` 全角空格（`--no-continuation-indent` 可关闭）。
   - **不可断行优雅降级（严禁截断或删减译文）**：若超长连续片段（如 URL 或长英文词）在安全标点处无法换行，先尝试在不透明控制符边界或 CJK/ASCII 交界处软断行；仍无法拆分时将该词完整保留在独立行输出，并在报告中追加非阻断 `layout_overflow` 告警（退出码保持 `0`）。

### 6.1 `layout-rules.toml` v2 契约

严格 UTF-8 TOML，拒绝未知键与空文件；必须声明 `version = 2` 与 `rule` 数组（`rule = []` 清空）。正选择器组内 OR、跨字段 AND，再减去 `exclude_kinds` / `exclude_unit_ids`；每条非空规则须至少命中 1 个 Unit，不可多条规则重叠命中同一 Unit，且不可命中 `role = 'speaker'` / `'choice'` 或 `rpgm_rule` 嵌套局部槽（违规返回退出码 `2`）：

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
