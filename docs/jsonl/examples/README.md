# JSONL 适配器 2.0 示例

本目录提供与 ATT 2.0 [`jsonl` 契约](../../jsonl.md)严格一致的输入示例与配套规则文件：

- [`sample.jsonl`](sample.jsonl)：含 `dialogue`、`choice`、`ui` 分组与扩展 `meta` 的标准 2.0 JSONL 输入
- [`placeholders.toml`](placeholders.toml)：面向 JSONL `scope_key`（`jsonl:<scope>`）、`kind` 与 `role` 的占位符规则（`version = 2`）
- [`terms.json`](terms.json)：术语表（`version: 1`）

使用 `uv run python scripts/jsonl_tool.py validate --input docs/jsonl/examples/sample.jsonl --mode input --json` 可直接校验。
