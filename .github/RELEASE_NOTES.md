# ATT 2.0.0

ATT 2.0 是一次面向本地化工作流的完整架构重写，以统一 `Scope -> Group -> Unit` 中间表示、6 表 SQLite 项目库和 Structured Outputs 翻译内核替代 1.x 管线与独立 Formic 工具。

- **统一 IR 与 6 表 SQLite 存储**：以 `(scope_ordinal, group_ordinal, unit_ordinal)` 全局全序管理不同引擎文本；项目状态收敛至 `projects`、`scopes`、`groups`、`units`、`resources`、`translation_runs` 六张表（`WAL` 模式与外键约束），支持幂等增量重提取、跨进程排他锁与精确 `SIGINT` 取消。
- **8 个确定性 CLI 子命令**：提供 `init`、`extract`、`mine`、`translate`、`query`、`patch`、`write-back`、`status`，全局支持 `--json` 稳定信封输出与固定退出码（`0`/`1`/`2`/`130`）。
- **RPG Maker MV/MZ 原生支持与通用 JSONL 适配器**：内建 MV/MZ 14 个标准数据库、`MapNNN.json`、事件指令、v2 规则文件（`extract-rules.toml`、`mv-dialogue.toml`、`placeholders.toml`、`layout-rules.toml`）及三处标题同步写回；外部引擎通过统一的 `jsonl` 契约接入。
- **全引擎 LLM 术语与角色挖掘（`att mine`）**：按同 Scope 完整 Group 分块并发挖掘专有名词与角色线索，支持断点续跑、拆块重试与 Aho-Corasick 原文频次核验过滤幻觉词，输出 `terms.candidates.json` 与 `characters.candidates.json`。
- **结构化翻译与三级自愈**：支持 OpenAI 兼容 `chat_completions` / `responses` 原生 Structured Outputs 及 `att-json-repair` 降级修复、短占位符双向校验、原生 `reasoning_effort` 协议映射、Prompt Caching、同 Scope 前文滑窗、HTTP `Retry-After` 限速重试与 Tier 1–3 自愈隔离。
- **语言准入、审校标记、排版与配套工具**：提供译前语言准入与译后非阻断 `review_flags`、保守标点配对修复、按全角宽度断行与 11 组未闭合引号/括号续行补全角空格（`U+3000`）；随包附带基于 `uv`（Python 3.14+）的侦察/字体/NW.js 运行检查/JSONL 校验脚本、三款 SIL OFL 1.1 开源中文字体、可选 MV 姓名牌插件 `ATT_NamePlate.js` 与新版 Agent 翻译技能。

发行包为 Windows x64 静态 Release（`att-v2.0.0-windows-x64.zip` 与 `SHA256SUMS.txt`），零 VC++ 运行库依赖，版本号 `2.0.0`。

## 升级说明

ATT 2.0 与 1.x 的配置格式、项目数据库与规则文件不兼容，不提供自动迁移。原有 1.x 最终代码归档于标签 `v1.3.11-final`。新项目请从 `att.example.toml` 重新配置 `att.toml` 并按 2.0 流程初始化（已有 1.x 任务建议沿用 1.3.11 完成后再切换）。
