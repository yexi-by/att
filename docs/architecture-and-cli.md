# ATT 2.0 架构与 CLI 契约

本文档定义 ATT 2.0 的 5 阶段工作流、中间表示（IR）、6 表 SQLite 数据库 Schema、8 个 CLI 子命令、`att.toml` 配置格式及 `query`/`patch` 事务契约。

## 1. 5 阶段工作流

```text
Phase 1: 初始化与提取       att init -> att extract（rules / dialogue-rules / placeholders）
                           （RPG Maker 可先用 scripts/inspect_rpg_maker.py 侦察插件与自定义 JSON；
                             外部引擎由转换脚本导出并通过 scripts/jsonl_tool.py validate 校验）
   │
   ▼
Phase 2: 术语与角色挖掘     att mine --out .\mine（并发 LLM 挖掘 + 原文频次校验过滤幻觉词）
                           -> 审校定稿 terms.json 与 character-cards.json
   │
   ▼
Phase 3: 批量翻译与自愈     att translate（Structured Outputs + Prompt Caching + 滑窗 + Tier 1–3）
   │
   ▼
Phase 4: 核查与定点修补     att query（--status rejected / --flag ... --before/--after）-> att patch
   │
   ▼
Phase 5: 排版写回与验收     att write-back --out <TARGET_DIR> -> 字体替换与运行检查
```

## 2. 统一 IR（`Scope -> Group -> Unit`）

所有格式适配器（`rpg_maker` 与 `jsonl`）在提取后均将游戏资产规范化为三层中间表示（IR）：

```text
Project (1)
 └── Scope (N)   ── 独立语境边界（如 Map001.json、Actors.json、ch01.jsonl）；跨 Scope 清空滑窗上文
      └── Group (M)  ── 连续逻辑单元（如一段对话、一组选项、一个角色词条）
           └── Unit (K)  ── 最小可译或不可变位置单元（如 speaker、body、choice_0、description）
```

### 2.1 字段与枚举契约

- **Scope**：`scope_key`（非空且项目内唯一，如 `rpgm:data/Map001.json`、`jsonl:ch01.jsonl`）、`scope_ordinal`（`u32 >= 0`）、`title`、`source_file`（相对源根目录正斜杠路径）、`metadata_json`。
- **Group**：`group_key`（Scope 内唯一）、`group_ordinal`（`u32 >= 0`）、`context_note`、`metadata_json`、`kind`（合法枚举：`dialogue`、`narration`、`choice`、`scrolling`、`ui`、`database`、`system`、`plugin`、`script`、`other`）。
- **Unit**：`unit_key`（Group 内唯一）、`unit_ordinal`（`u32 >= 0`）、`role`（合法枚举：`speaker`、`body`、`choice`、`prompt`、`title`、`name`、`nickname`、`profile`、`description`、`message`、`term`、`label`、`text`）、`source_text`（不可变原文）、`source_hash`、`locator_json`、`protected_spans_json`。
- **全局全序**：由非负整数三元组 `(scope_ordinal, group_ordinal, unit_ordinal)` 严格确定。
- **规范 `source_hash`**：64 位小写十六进制 SHA-256，计算公式为 `SHA256(unit_key + "\0" + role + "\0" + source_text)`。

### 2.2 `locator_json` 形态

`locator_json` 必须为 JSON Object 且包含 `"kind"` 鉴别字段：

| `locator_json.kind` | 适配器 | 必填字段 | 写回行为 |
|---|---|---|---|
| `rpgm_db` | `rpg_maker` | `file`, `entry_index`, `field` | 原地替换数据库数组对象的字符串字段 |
| `rpgm_system` | `rpg_maker` | `file`, `json_pointer`, `derived_title_sync` | 替换 `System.json` 指针；`derived_title_sync = true` 时同步写回 `package.json` 与 HTML `<title>` |
| `rpgm_map_display` | `rpg_maker` | `file`, `json_pointer` | 替换 `MapNNN.json` 根 `/displayName` |
| `rpgm_event_single` | `rpg_maker` | `file`, `event_id`, `page_index`, `cmd_index`, `code`, `param_index` | 替换 `parameters[param_index]`（`320`/`324`/`325`） |
| `rpgm_event_lines` | `rpg_maker` | `file`, `event_id`, `page_index`, `head_cmd_index`, `head_code`, `line_cmd_code`, `line_count`, `speaker_mode` | 整表重建事件指令数组，按换行拆分生成 `401`/`405` 行 |
| `rpgm_event_choice` | `rpg_maker` | `file`, `event_id`, `page_index`, `cmd_index`, `code`, `choice_index` | 替换 `102.parameters[0][choice_index]`，不修改 `402` |
| `rpgm_rule` | `rpg_maker` | `rule_index`, `source_type`, `file`, `path`, `decode_json`, `match_span`, `literal_prefix`, `literal_suffix` | 按 `path`（及可选 JSON 解码）写回，保留前后 `literal` |
| `jsonl` | `jsonl` | `file`, `line`, `group_id`, `unit_id` | 按原行序流式写回 JSONL 并保留扩展字段 |

## 3. 6 表 SQLite 存储与状态机

项目数据库默认位于 `.att/att.db`（或通过 `--db <PATH>` 指定），初始化时启用：

- `PRAGMA user_version = 2;`
- `PRAGMA foreign_keys = ON;`
- `PRAGMA journal_mode = WAL;`
- 仅包含 6 张用户表：`projects`、`scopes`、`groups`、`units`、`resources`、`translation_runs`（不使用 `AUTOINCREMENT`，无额外辅助表）。

### 3.1 `units.status` 状态机

`units.status` 严格限定为 5 个状态：

- `pending`：等待翻译（Extract 准入通过的新增条目、`source_hash` 变化后重置的 `translated`/`rejected` 条目，或经 `att patch --reset-to-pending` / 批量 `"action": "reset"` 重置回待译的条目）。
- `skipped`：Extract 译前语言准入判定无需翻译（纯空白、全占位符或非源语），作为同组只读上下文；`write-back` 原样输出 `source_text`。
- `translated`：LLM 翻译及占位符双向校验通过，等待写出或人工定稿。
- `patched`：经 `att patch` 写入的人工/Agent 定稿；常规 `att translate` 在 SQL 写入层默认附加 `AND status != 'patched'` 保护不覆写人工定稿（除非显式传入 `--overwrite-patched`）；重提取若 `source_hash` 变化，默认保留 `patched` 并追加 `stale_patch_source_changed` 标记（除非传入 `--reset-changed-patched`）。
- `rejected`：翻译内核 Tier 3 隔离后仍未通过校验，或重提取 `placeholders.toml` 变更导致既有译文不兼容新保护段（结构化错误记入 `units.error_json`），由 `att query --status rejected` 与 `att patch` 接管，或经 `att translate --retry-rejected` 重试。

### 3.2 幂等重提取、占位符规则联动与两阶段正偏移更新

重新运行 `att extract` 时按 `(scope_key, group_key, unit_key)` 匹配现有记录：
- `source_hash` 未变且 `protected_spans_json` 未变：保留已有 `translated_text`、`status`、`review_flags_json` 与 `error_json`，仅更新变化的序号或 `locator_json`。
- `source_hash` 未变但 `protected_spans_json` 发生变化（如调整 `placeholders.toml`）：
  - `pending`/`skipped` 单元同步更新为新的 `initial_status`；
  - `translated`/`patched` 单元按新 `protected_spans` 复验既有译文：兼容则保留原状态，不兼容则**保留原 `translated_text` 文本**并转为 `rejected`（向 `error_json` 写入 `placeholder_rules_changed_incompatible` 并上报告警），防止陈旧译文静默写回。
- 因 `CHECK (*_ordinal >= 0)` 与 `UNIQUE (..., *_ordinal)` 约束，重排或插入序号时在同一 SQLite 事务内先加上正偏移 `+1_000_000_000` 腾出非负区间，再写入归一化序号 `0..N-1`。

### 3.3 跨进程项目锁与精确取消

- **轻量排他项目锁**：全部写命令（`init`、`extract`、`mine`、`translate`、`patch`、`write-back`）基于 `<db_path>.lock` 与 OS 非阻塞排他文件锁防并发写库冲突；若项目已被其他写进程锁定，立即返回错误码 `project_locked`（退出码 `1`），进程退出时由操作系统自动释放。只读命令（`query`、`status`）不加排他锁，可在长任务运行期间并发检索。
- **精确取消**：进程内登记自身启动的活跃 `run_id`；收到 `SIGINT` 时仅将本进程尚未结束的活跃 `run_id` 标记为 `cancelled`，不误改其他进程或无关运行记录。

## 4. `att.toml` 配置契约

配置发现优先级：`--config <PATH>` > `./att.toml` > `~/.config/att/att.toml` > `<att 可执行文件同目录>/att.toml`。所有配置结构体均拒绝未声明字段（参见 [`att.example.toml`](../att.example.toml)）：

- `[translation]`：`default_profile`（默认 `"primary"`）、`model`（可选，独立指定翻译模型）、`reasoning_effort`（可选：`none` / `minimal` / `low` / `medium` / `high` / `xhigh`）、`target_task_user_message_characters`（默认 `16000`，须 `> 0`）、`sliding_window_groups`（默认 `3`）、`tier1_max_retries`（默认 `1`）。
- `[mine]`（可选）：`default_profile`（省略时回退到 `[translation].default_profile`）、`model`（可选，独立指定挖掘模型）、`reasoning_effort`（可选，独立覆盖 `att mine` 思考强度）、`target_chunk_characters`（默认 `24000`，须 `> 0`）。
- `[write_back]`：`repair_punctuation`（默认 `true`）、`complete_continuation_whitespace`（默认 `true`）。
- `[llm.profiles.<ID>]`：
  - 必填：`protocol`（`"chat_completions"` 或 `"responses"`）、`url`（仅含主机端口如 `http://127.0.0.1:8317` 时自动补全 `/v1`，已有路径或完整端点原样保留）。
  - 认证：`api_key_env`（优先环境变量）或 `api_key`。
  - 可选：`model`（默认模型 ID；共用中转连接时可省略并由 `[translation]`/`[mine].model` 或 CLI `--model` 指定；显式传入 `--profile <其他档>` 切换时优先使用目标配置档自带的 `model`/`reasoning_effort`）、`structured_outputs`（`"strict"` | `"repair_fallback"`，默认 `"strict"`）、`reasoning_effort`（思考强度，按协议自动映射：`chat_completions` → 顶层 `reasoning_effort`，`responses` → `reasoning.effort`；显式 `parameters` 优先）、`max_concurrent_requests`（默认 `16`）、`rpm_limit`（默认 `500`）、`max_transport_retries`（默认 `5`）、`request_timeout_ms`（默认 `120000`）、`proxy`（字符串 URL）、`extra_headers`（键值表）、`parameters`（附加 JSON 参数表）。

## 5. CLI 命令树、JSON 信封与退出码

全局选项：`--db <PATH>`、`--config <PATH>`、`--json`、`-q, --quiet`、`-v, --verbose`。

| 子命令 | 参数契约 | 核心职责 |
|---|---|---|
| `att init` | `--name <NAME> --adapter <rpg_maker\|jsonl> [--flavor <mv\|mz>] --source-lang <BCP47> --target-lang <BCP47> --source <DIR>`；或 `--update-source --source <NEW_DIR>` | 初始化 6 表 `att.db` 并冻结项目元数据；传入 `--update-source` 时在源目录移动后安全更新已有项目的 `source_root`（免重复填必填元数据，若显式传入则校验与既有冻结元数据一致） |
| `att extract` | `[--rules <FILE>] [--dialogue-rules <FILE>] [--placeholders <FILE>] [--reset-changed-patched]` | 提取 IR、执行占位符保护与语言准入判定，汇总适配器与规则变更告警 |
| `att mine` | `[--profile <ID>] [--model <MODEL>] [--reasoning-effort <LEVEL>] [--out <DIR>] [--scope <KEY...>] [--chunk-chars <N>] [--limit <N>] [--reset]` | 全引擎并发 LLM 挖掘术语与角色卡候选、Aho-Corasick 反幻觉频次校验、`mine_state` 断点续跑并写出 `terms.candidates.json` 与 `characters.candidates.json` |
| `att translate` | `[--profile <ID>] [--model <MODEL>] [--reasoning-effort <LEVEL>] [--terms <FILE>] [--cards <FILE>] [--scope <KEY>] [--retry-rejected] [--overwrite-patched] [--limit <N>] [--fail-on-rejected]` | 装箱 TaskBlock、Prompt Caching、并发请求与三级自愈；`--scope` 限定仅翻译指定 Scope |
| `att query` | `[--status <STATUS...>] [--scope <KEY>] [--kind <KIND>] [--role <ROLE>] [--source-file <REL_PATH>] [--unit-id <ID...>] [--search <SUBSTR>] [--flag <FLAG>] [--before <N>] [--after <N>] [--limit <N> \| --all] [--offset <N>]` | 检索状态与诊断（返回 `source_file`、`context_note` 及同 Scope 内前后各 `N` 条只读上下文，跨 Scope 自动截断） |
| `att patch` | `[--unit-id <ID> --text <STR> [--expected-source-hash <SHA256>] [--clear-review-flags]]` \| `[--input <FILE\|->]` \| `[--reset-to-pending (--unit-id <ID...> \| --scope <KEY> \| --flag <FLAG> \| --status <translated\|patched\|rejected>...)]` `[--dry-run]` | 单条/批量 JSON/JSONL 原子修补与按条件重置回 `pending`（`BEGIN IMMEDIATE`，校验乐观锁、译文硬不变量与保护段还原） |
| `att write-back` | `--out <TARGET_DIR> [--layout-rules <FILE>] [--no-symbol-repair] [--no-continuation-indent]` | 排版前后复验全部 `translated`/`patched` 单元的占位符完整性与译文硬不变量，执行 `symbol_repair`、`text_layout` 并输出到隔离目标目录 |
| `att status` | `[--check-llm] [--profile <ID>] [--model <MODEL>] [--reasoning-effort <LEVEL>]` | 汇总 6 表计数、Review 分布与运行记录；`--check-llm` 支持未初始化 DB 时直接探测指定配置档端点与结构化输出 |

### 5.1 `--json` 全局输出信封、人类模式与日志详细度

启用 `--json` 时，`stdout` 输出单行 JSON（诊断日志走 `stderr`）：

```json
{
  "ok": true,
  "command": "status",
  "exit_code": 0,
  "data": {},
  "warnings": [],
  "error": null
}
```

- **人类可读模式（未传 `--json`）**：
  - 成功路径（未传 `--quiet`）：在人类摘要输出后，若存在 `warnings`，于 `stderr` 输出告警总数与前 20 条明细（`warning [<code>]: <message>`），超出 20 条时提示总数与 `--json` 查看全量。
  - 错误路径：在 `error [<code>]: <message>` 之后，若存在结构化 `details`，于 `stderr` 格式化输出可读详情（包括 `patch` 冲突清单、`write-back` 违例清单、`llm_http_error` 状态码/重试次数/响应摘录等）。
- **默认日志级别（`stderr`）**：长耗时子命令 `translate` 与 `mine` 在未传 `--quiet` 且 `verbose == 0` 时默认启用 `att=info,warn` 输出实时进度与降级日志（不写入 `stdout`，保持 `--json` 单行输出纯净）；其余短命令默认保持 `warn`，可通过 `-v`/`-vv`/`-vvv` 提升至 `info`/`debug`/`trace`，`-q/--quiet` 降至 `error`。

### 5.2 退出码表

| 退出码 | 名称 | 触发条件与事务语义 |
|---:|---|---|
| `0` | `SUCCESS` | 命令成功完成；`att translate` 存在 `rejected` 且未传 `--fail-on-rejected` 时仍返回 `0`；`--dry-run` 无冲突返回 `0` |
| `1` | `FATAL_ERROR` | 数据库未初始化/非 v2 Schema、项目被并发写锁占用（`project_locked`）、配置无效、IO 错误、往返失败、LLM 传输耗尽或 `--fail-on-rejected` 命中 `rejected` |
| `2` | `VALIDATION_OR_CONFLICT` | CLI 参数错误、TOML/JSONL 校验失败、规则路径冲突、`att patch` 乐观锁/硬不变量/保护段校验冲突（**整批零写入回滚**）、`att write-back` 排版前后强不变量或保护段复验失败（`write_back_validation_failed`，**零文件写出**） |
| `130` | `CANCELLED` | 收到 `SIGINT` / `Ctrl-C` / `Ctrl-Break`：停止派发新请求，已提交原子批次保留，进行中任务回滚并仅将本进程活跃 `run_id` 写入 `translation_runs.status = 'cancelled'` |

## 6. `att query`、`att patch` 与 `att write-back` 契约要点

- **`att query`**：默认 `--before 2 --after 2`、`--limit 50 --offset 0`。支持 `--role`、`--source-file`（自动将 `\` 规范化为 `/`）及 `--all`（关闭默认 50 条截断导出全量，与 `--limit` 互斥）；每条结果暴露 `source_file` 与 `context_note`。上下文严格沿 `(scope_ordinal, group_ordinal, unit_ordinal)` 在同一 Scope 内切片，不混入其他 Scope 文本。
- **`att patch`**：
  - 接收**还原后的最终目标文本**（直接书写 `\V[12]`、`<msg>...</msg>` 或字面量 `⟪`/`⟫`，不可使用临时 `⟪v1⟫` 等短占位符）。
  - 强校验译文硬不变量（非空原文不得产出空/纯空白译文，豁免含 `\u{000c}`；禁止 `\r`/`\0`/BOM `\u{FEFF}`；`speaker`/`choice`/`name`/`title`/`label` 在原文无 `\n` 时禁止含 `\n`）与单元级保护段还原（含 RPG Maker 新增内置控制符拦截）。
  - 审校标记重算：单条传 `--clear-review-flags` 或批量置 `"clear_review_flags": true` 时清空 `review_flags_json = '[]'`；否则按项目语言、数据库已存术语/角色卡 `allowed_terms` 与 `terminology_mismatch` 自动重算最新 `review_flags_json`。
  - 批量模式支持 JSON 数组或 JSONL 每行对象：
    - 修补：`{"unit_id": 1042, "translated_text": "...", "expected_source_hash": "<64-hex>", "clear_review_flags": true}`（`"action": "patch"` 可省略）；
    - 重置：`{"unit_id": 1042, "action": "reset", "expected_source_hash": "<64-hex>"}`（不可传 `translated_text`，将单元重置为 `status = 'pending', translated_text = NULL, review_flags_json = '[]', error_json = NULL, retry_count = 0`）。
  - 条件重置模式：`--reset-to-pending` 须至少指定 `--unit-id`、`--scope`、`--flag` 或 `--status <translated|patched|rejected>` 之一（防误清全库；未指定 `--status` 时默认仅命中 `translated`/`patched`/`rejected`，不触碰 `skipped`），支持 `--dry-run` 返回受影响总数与最多 20 条样例。
  - 任意一条存在 `unit_id` 缺失、`expected_source_hash` 不匹配、硬不变量违规或破坏保护段结构时，整批事务立即回滚并返回退出码 `2`。
- **`att write-back`**：在排版前（`pre_layout`）与排版后（`post_layout`）两阶段对全部 `translated`/`patched` 单元复验保护段完整性与译文硬不变量；任何违例均以 `write_back_validation_failed`（退出码 `2`）中止，不写入任何目标文件。
