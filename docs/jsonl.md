# ATT 2.0 `jsonl` 适配器契约

除 RPG Maker MV / MZ 外的其他引擎（VX Ace、Ren'Py、Kirikiri、Bakin、WOLF、TyranoScript、Unity、RealLive、Escude、LiveMaker 等）通过外部转换脚本生成本契约定义的 2.0 JSONL 输入，经 `att` 翻译与排版后，按同一输出契约由外部脚本回填封包。

## 1. 输入 JSONL Schema（每行一个 Group）

源路径可以是单个 `.jsonl` 文件或包含多个 `.jsonl` 文件的目录（UTF-8，每行一条紧凑 JSON 对象，严格禁止未声明属性）。

### 1.1 Group 级字段

| 字段 | 类型 | 必填 | 约束与说明 |
|---|---|---|---|
| `scope` | `string` | **是** | 非空 Scope 标识（如 `"chapter-01.ks"`），同一 `scope` 构成独立语境边界；提取至 IR 时映射为 `scope_key = "jsonl:<scope>"`（故 `placeholders.toml` / `layout-rules.toml` 的 `scopes` 选择器需使用 `jsonl:<scope>`） |
| `scope_title` | `string` | 否 | 人类/模型可读范围标题（如 `"第一章 序幕"`） |
| `group_id` | `string` | **是** | 非空 Group 标识（Scope 内唯一，如 `"scene-001"`） |
| `kind` | `string` | **是** | 必须为 2.0 `GroupKind` 之一：`dialogue`、`narration`、`choice`、`scrolling`、`ui`、`database`、`system`、`plugin`、`script`、`other` |
| `context_note` | `string` | 否 | 场景注记或前置条件提示 |
| `metadata` | `object` | 否 | 外部适配器透传的 Group 元数据对象 |
| `units` | `array` | **是** | 至少包含 1 个 Unit 对象 |

### 1.2 Unit 级字段（`units[i]`）

| 字段 | 类型 | 必填 | 约束与说明 |
|---|---|---|---|
| `unit_id` | `string` | **是** | 非空 Unit 标识（Group 内唯一，映射至 IR `unit_key`） |
| `role` | `string` | **是** | 必须为 2.0 `UnitRole` 之一：`speaker`、`body`、`choice`、`prompt`、`title`、`name`、`nickname`、`profile`、`description`、`message`、`term`、`label`、`text` |
| `text` | `string` | **是** | 原始待译或语境文本 |
| `meta` | `object` | 否 | 外部适配器透传的 Unit 元数据对象（如源文件行号、变量槽位等） |

### 1.3 输入示例

```jsonl
{"scope":"chapter-01.ks","scope_title":"第一章 序幕","group_id":"scene-001","kind":"dialogue","context_note":"主角初次进入房间","units":[{"unit_id":"speaker","role":"speaker","text":"アリス"},{"unit_id":"body","role":"body","text":"こんにちは。\n一緒に行きませんか？"}]}
{"scope":"chapter-01.ks","group_id":"choice-001","kind":"choice","units":[{"unit_id":"prompt","role":"prompt","text":"一緒に行きますか？"},{"unit_id":"c0","role":"choice","text":"はい"},{"unit_id":"c1","role":"choice","text":"いいえ"}]}
```

完整可校验示例见 [`docs/jsonl/examples/README.md`](jsonl/examples/README.md)。

## 2. `att write-back` 输出 JSONL 契约

执行 `att write-back --out <TARGET_DIR>` 后，适配器在 `<TARGET_DIR>` 按相同的相对文件路径与逐行顺序输出 JSONL：

- **Group 级原样保留**：`scope`、`scope_title`、`group_id`、`kind`、`context_note`、`metadata` 若在输入行中存在则原样保留。
- **Unit 级原样保留与附加**：每个 `units[i]` 对象原样保留输入的 `unit_id`、`role`、`text` 与 `meta`（若存在），并附加三个输出字段：
  - `translation`（`string`）：经过 `symbol_repair` 与 `text_layout` 处理后的最终写回文本；若该 Unit 处于 `pending` / `rejected` / `skipped`，则等于原 `text`。
  - `status`（`string`）：最终 Unit 状态（`pending` / `translated` / `patched` / `rejected` / `skipped`）。
  - `review_flags`（`array[string]`）：非阻断审校标记数组（如 `[]` 或 `["source_residual", "terminology_mismatch", "adjacent_overlap"]`）。

### 2.1 写回守卫与增量保留

- **源原文与译文双守卫**：写盘前在内存中逐条核验输入 JSONL 对应 `(rel_path, line_num, group_id, unit_id)` 的源原文与数据库一致，并对全部 `translated`/`patched` 单元执行排版前/后保护段与硬不变量（非空、无 `\r`/`\0`/BOM、单行角色无 `\n`）复验；任意不匹配均返回退出码 `2`（`write_back_source_mismatch` / `write_back_validation_failed`），目标目录零写入。
- **增量保留非修改静态文件**：首次写回空目标目录时完整写出所有文件；再次写回至已有 `<TARGET_DIR>` 时，跳过目标已存在的非修改静态文件，且无 `translated`/`patched` 变更的既有 `.jsonl` 文件不强行覆写。

## 3. 接入流程与校验脚本

1. **生成与校验输入 JSONL**：
   ```powershell
   uv run python scripts/jsonl_tool.py scaffold --out .\input\sample.jsonl --scope chapter-01.ks --kind dialogue --json
   uv run python scripts/jsonl_tool.py validate --input .\input\sample.jsonl --mode input --json
   ```
2. **初始化与提取**（源目录移动路径后可用 `att init --update-source --source <NEW_PATH> --json` 迁移）：
   ```powershell
   att init --name my-vn --adapter jsonl --source-lang ja --target-lang zh-Hans --source .\input --json
   att extract --placeholders .\placeholders.toml --json
   ```
3. **翻译、核查、局部返修与写回**：
   ```powershell
   att translate --terms .\terms.json --cards .\character-cards.json --json
   att query --status rejected --before 2 --after 2 --json
   att query --flag terminology_mismatch --source-file sample.jsonl --role body --all --json
   # 局部重置并定向重翻指定 Scope（先 --dry-run 预演）
   att patch --reset-to-pending --scope jsonl:chapter-01.ks --flag source_residual --dry-run --json
   att patch --reset-to-pending --scope jsonl:chapter-01.ks --flag source_residual --json
   att translate --scope jsonl:chapter-01.ks --json
   att write-back --out .\output --layout-rules .\layout-rules.toml --json
   ```
   单条修补支持 `--clear-review-flags` 显式清标旗（默认自动按当前词表重算 `review_flags`），批量 JSON/JSONL 补丁亦支持 `{"unit_id": <ID>, "action": "reset"}` 重置回 `pending`。
4. **校验写回输出并回填原引擎**：
   ```powershell
   uv run python scripts/jsonl_tool.py validate --input .\output\sample.jsonl --mode output --json
   ```

`scripts/jsonl_tool.py` 严格保持无状态（不读写 `att.db`），退出码与主程序一致（`0` 成功、`1` 致命/IO、`2` 契约校验失败、`130` 中断）。
