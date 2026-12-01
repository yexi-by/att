<p align="center">
  <img src="assets/logo.png" alt="ATT Logo" width="128" />
</p>

<h1 align="center">ATT 2.0</h1>

<p align="center">
  面向游戏本地化的命令行工具：<code>Scope -> Group -> Unit</code> IR · 6 表 SQLite · Structured Outputs · 自愈重试
</p>

<p align="center">
  <a href="docs/README.md">使用文档</a> ·
  <a href="docs/architecture-and-cli.md">架构与 CLI 契约</a> ·
  <a href="docs/translation-kernel.md">翻译与排版内核</a> ·
  <a href="skills/translate-with-att/SKILL.md">Agent 技能说明</a>
</p>

ATT（`att`）以统一的 `Scope -> Group -> Unit` 中间表示、6 表 SQLite 项目库和 Structured Outputs 翻译内核驱动游戏汉化：原生支持 RPG Maker MV / MZ，并通过 `jsonl` 适配器接入其他游戏引擎，完成从文本提取、术语与角色挖掘、批量翻译、核查修补到排版写回的完整流程。

## 主要特性

- **统一 IR 与 6 表 SQLite 存储**：以 `Scope -> Group -> Unit` 及全序三元组 `(scope_ordinal, group_ordinal, unit_ordinal)` 统一表达不同引擎文本；使用开启 `WAL` 与外键约束的 6 表 `att.db`（默认 `.att/att.db`）管理增量重提取、挖掘断点与运行记录。
- **RPG Maker MV/MZ 原生支持与通用 `jsonl` 适配器**：内建 MV/MZ 14 个标准数据库、`MapNNN.json`、事件指令、`extract-rules.toml` v2、`mv-dialogue.toml` v2 与三处标题同步写回；其他引擎通过外部转换脚本对接统一的 `jsonl` 输入输出契约。
- **术语与角色卡挖掘（`att mine`）**：按同 Scope 完整 Group 分块并发调用 LLM 提取专有名词与角色线索，支持断点续跑与拆块重试，自动在全库原文中核对词频、剔除未出现的幻觉词并归并同名角色，输出 `terms.candidates.json` 与 `characters.candidates.json`。
- **结构化翻译与自愈**：支持 OpenAI 兼容 `chat_completions` / `responses` 原生 Structured Outputs 及 `att-json-repair` 降级修复、短占位符保护（`⟪vN⟫` / `⟪nN⟫` / `⟪cN⟫` / `⟪pN⟫` / `⟪wN⟫...⟪/wN⟫` / `⟪nl⟫` / `⟪lbr⟫` / `⟪rbr⟫`）、同 Scope 前文滑窗、静态前缀 Prompt Caching、HTTP `Retry-After` 限速重试与三级自愈隔离。
- **语言准入、审校标记与自动排版**：提供日/英译前准入过滤、非阻断译后 `review_flags`、保守标点配对修复 `symbol_repair`、按全角等效宽度断行及 11 组未闭合引号/括号续行补全角空格（`U+3000`）。
- **上下文查询与事务修补**：`att query` 自动携带同 Scope 前后文，`att patch` 在单一事务与乐观锁校验下提交修补译文。
- **Python 辅助脚本**：基于 `uv` 与 Python 3.14+ 提供 RPG Maker 结构侦察（`scripts/inspect_rpg_maker.py`）、字体检查与替换（`scripts/manage_rpg_maker_fonts.py`）、NW.js 启动巡检（`scripts/inspect_nwjs_runtime.py`）和 JSONL 契约校验（`scripts/jsonl_tool.py`）。

## 5 阶段工作流

```text
Phase 1 初始化与提取   att init -> [可选 inspect_rpg_maker.py 侦察 / jsonl_tool.py 校验] -> att extract
Phase 2 术语与角色挖掘 att mine --out .\mine -> 审校定稿 terms.json 与 character-cards.json
Phase 3 批量翻译       att translate（Structured Outputs + Prompt Caching + 滑窗 + 三级自愈）
Phase 4 查询与修补     att query（rejected / review_flags + 同 Scope 上下文）-> att patch
Phase 5 排版与验收     att write-back --out <TARGET_DIR> -> 字体替换与运行验证
```

## 快速开始

### 1. 构建二进制与配置 `att.toml`

使用 Rust 2024 工具链构建：

```powershell
cargo build --release
```

复制 [`att.example.toml`](att.example.toml) 为 `./att.toml`（或 `~/.config/att/att.toml`、可执行文件同目录 `att.toml`），配置模型端点与环境变量密钥：

```powershell
Copy-Item att.example.toml att.toml
$env:ATT_LLM_API_KEY = "sk-..."
att status --check-llm --json
```

### 2. 初始化、提取与术语/角色挖掘

原版游戏目录保持只读，项目状态默认写入 `.att/att.db`：

```powershell
# RPG Maker MV/MZ：可选先侦察自定义 JSON / 插件参数并生成规则脚手架
uv run python scripts/inspect_rpg_maker.py --game-dir D:\games\my-game-orig --emit-rules-seed .\extract-rules.seed.toml --json

att init --name my-game --adapter rpg_maker --flavor mz --source-lang ja --target-lang zh-Hans --source D:\games\my-game-orig --json
att extract --json
att mine --profile fast --out .\mine --json
```

存在自定义数据或插件文本时，按[规则文件规格](docs/rpg-maker/rules.md)核对 `.\extract-rules.seed.toml` 后传给 `att extract --rules`。审校 `.\mine\terms.candidates.json` 与 `.\mine\characters.candidates.json` 后整理为 `terms.json` 与 `character-cards.json`。

### 3. 翻译、核查、修补与写回

```powershell
att translate --terms .\terms.json --cards .\character-cards.json --json
att query --status rejected --before 2 --after 2 --json
att patch --unit-id 1042 --text "恢复了\V[12]点HP！" --expected-source-hash <SHA256> --json
att write-back --out D:\games\my-game-zh-Hans --json
```

### 4. 字体替换与运行检查

仓库自带三款 SIL OFL 1.1 开源中文字体（`assets/fonts/`）与可选 MV 透明胶囊姓名牌插件（`assets/plugins/ATT_NamePlate.js`）：

```powershell
uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir D:\games\my-game-zh-Hans --json
uv run python scripts/manage_rpg_maker_fonts.py apply --game-dir D:\games\my-game-zh-Hans --preset noto-sans --backup-dir .\font-backup --json
uv run python scripts/inspect_nwjs_runtime.py inspect --game-dir D:\games\my-game-zh-Hans --screenshot .\smoke.png --json
```

外部引擎使用 `uv run python scripts/jsonl_tool.py validate` 校验 [JSONL 契约](docs/jsonl.md) 的输入与写回输出。

## 仓库目录结构

- `src/`、`crates/att-json-repair/`：ATT 2.0 Rust 主程序与保守 JSON 修复库
- `prompts/`：翻译提示词、思考规则、结构化示例与 `att mine` 提示词
- `docs/`：架构与 CLI 契约、翻译内核规格、JSONL 契约、RPG Maker 规则与分引擎技术参考
- `skills/translate-with-att/`：Agent 汉化技能包
- `scripts/`：基于 `uv` 的 Python 辅助脚本
- `assets/`：项目图标、内置开源字体（`assets/fonts/`）与 MV 姓名牌插件（`assets/plugins/ATT_NamePlate.js`）
- `licenses/`：上游组件与字体许可证

## 许可

ATT 以 [AGPL-3.0-only](LICENSE) 发布。第三方字体与依赖许可声明见 `licenses/`。
