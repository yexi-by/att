# AGENTS.md

## 1. 项目定位与核心原则

ATT 2.0（`att`）是面向游戏本地化的命令行工具，提供确定性的 CLI 子命令与机器可读 JSON 输出：

- **统一 IR**：所有适配器（`rpg_maker`、`jsonl`）提取后统一转换为 `Scope -> Group -> Unit`，全局顺序由非负整数三元组 `(scope_ordinal, group_ordinal, unit_ordinal)` 唯一确定；Unit 原文摘要采用 `SHA256(unit_key + "\0" + role + "\0" + source_text)`。
- **6 表 SQLite 存储**：项目数据库仅含 `projects`、`scopes`、`groups`、`units`、`resources`、`translation_runs` 六张表，启用 `PRAGMA foreign_keys = ON`、`PRAGMA journal_mode = WAL` 与 `PRAGMA user_version = 2`，不创建额外辅助表。
- **8 子命令与退出码**：CLI 提供 `init`、`extract`、`mine`、`translate`、`query`、`patch`、`write-back`、`status` 八个子命令；全局支持 `--db`、`--config`、`--json`、`-q/--quiet`、`-v/--verbose`。退出码固定为 `0`（成功）、`1`（致命错误/传输耗尽/`--fail-on-rejected`）、`2`（校验或乐观锁冲突，整批回滚不写入）、`130`（`SIGINT` 取消）。
- **只读基线与隔离写回**：原版游戏目录全程保持只读；项目数据库（默认 `.att/att.db`）、规则与挖掘候选目录、字体备份及 `att write-back --out <TARGET_DIR>` 均输出到隔离目录。

## 2. 工程与验证规范

- **Rust 工具链与质量门禁**：使用 Rust `stable` 与 Edition 2024。代码改动后按需执行：
  - `cargo fmt --check`
  - `cargo clippy --all-targets`
  - `cargo test`
  - `cargo build --release`
- **Python 辅助脚本**：`scripts/` 下脚本由 `uv` 与 Python 3.14+ 托管，采用现代类型注解与 `pathlib.Path`，独立运行，不创建额外数据库，也不读写 `att.db`。校验方式：`uv run ruff check scripts`、类型检查与 `uv run pytest scripts/tests`。
- **配置与规则校验**：`att.toml` 与四类规则文件（`extract-rules.toml`、`mv-dialogue.toml`、`placeholders.toml`、`layout-rules.toml`）均拒绝未声明字段；四类规则文件根表须声明 `version = 2`。严禁向文档、日志或提交记录写入真实 API 密钥。
- **文档与 Skill 同步**：`docs/` 为接口契约与技术参考入口；`skills/translate-with-att/` 为自包含技能包，内部链接仅引用技能目录内文件；引擎技术参考只记录文件格式、控制符与运行时行为。

## 3. 条件性必读文档

涉及以下模块或任务时，在修改或执行前读取对应文档：

| 任务领域 | 必读文档 |
|---|---|
| 核心 IR、6 表 SQLite、CLI、退出码与 `query` / `patch` | [架构与 CLI 契约](docs/architecture-and-cli.md) |
| Structured Outputs、占位符、Prompt Caching、自愈重试、语言准入与排版规则 | [翻译与排版内核](docs/translation-kernel.md) |
| 外部引擎 JSONL 接入与写回校验 | [JSONL 契约](docs/jsonl.md) |
| RPG Maker MV/MZ 数据库、地图、事件指令与三处标题同步 | [RPG Maker 提取规格](docs/rpg-maker/extraction.md) |
| RPG Maker 四类 v2 规则文件与内置控制符 | [RPG Maker 规则规格](docs/rpg-maker/rules.md) |
| 随包字体替换与 NW.js 运行时检查 | [NW.js 与字体工具指南](docs/guides/nwjs-font-tools.md) |
| 非 MV/MZ 引擎与复杂 MV 插件技术参考 | [游戏引擎技术参考索引](docs/engines/README.md) |
| Agent 端到端汉化主流程 | [ATT 2.0 翻译技能](skills/translate-with-att/SKILL.md) |

## 4. 本地化文本与叙事约定

- 翻译提示词与成人语域准则定义于 [`prompts/translation/system.md`](prompts/translation/system.md) 与 [`prompts/translation/thinking.md`](prompts/translation/thinking.md)。虚构作品内所有角色均按成年人处理，按原作设定与语域强度如实直白翻译，不作审查、淡化或免责声明。
- 严禁为适配文本框长度而删减或压缩译文内容；超长不可断行片段通过扩容游戏侧布局或依据 `layout_overflow` 告警人工处理。
