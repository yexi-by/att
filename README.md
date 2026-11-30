<p align="center">
  <img src="assets/logo.png" alt="ATT Logo" width="128" />
</p>

<h1 align="center">ATT 2.0</h1>

<p align="center">
  面向游戏本地化的单一内核 CLI 工具链：<code>Scope -> Group -> Unit</code> IR · 6 表 SQLite · 原生 Structured Outputs · 三级自愈
</p>

<p align="center">
  <a href="docs/README.md">使用文档</a> ·
  <a href="docs/architecture-and-cli.md">架构与 CLI 契约</a> ·
  <a href="docs/translation-kernel.md">翻译与排版内核</a> ·
  <a href="skills/translate-with-att/SKILL.md">Agent 技能说明</a>
</p>

ATT（`att`）采用 **单一内核 IR（`Scope -> Group -> Unit`）+ 唯一 6 表 SQLite + 原生 Structured Outputs 翻译内核**，原生支持 RPG Maker MV / MZ 并通过薄 `jsonl` 适配器覆盖外部引擎，内置全引擎 LLM 并发术语与角色卡挖掘（`att mine`），配合 Agent 完成从提取、语义挖掘、翻译、定点修补到排版写回的完整闭环。

## 核心特性

- **单一内核 IR 与 6 表 SQLite 存储**：以 `Scope -> Group -> Unit` 及非负整数全序三元组 `(scope_ordinal, group_ordinal, unit_ordinal)` 统一表达一切文本来源；使用 `WAL` 与外键约束的 6 表 `att.db`（默认 `.att/att.db`）管理断点续跑、两阶段正偏移重提取、增量挖掘快照与运行审计。
- **原生 `rpg_maker`（MV/MZ）与薄 `jsonl` 适配器**：内建 MV/MZ 14 个标准数据库、`MapNNN.json`、事件指令矩阵、`extract-rules.toml` v2、`mv-dialogue.toml` v2 与三处标题同步写回；其余引擎通过无状态转换脚本接入统一 `jsonl` 契约。
- **全引擎 LLM 并发术语与角色卡挖掘 `att mine`**：面向已入库的任意引擎（RPG Maker MV/MZ 与全部 `jsonl` 外部引擎），按同 Scope 完整 Group 自动分块并发调用 LLM（支持指定快速便宜的 `[mine]` Profile），经 Aho-Corasick 全库原文精确频次校验剔除模型幻觉并跨块归并角色画像，支持 `mine_state` 断点续跑与 Tier 1/2 拆块自愈，输出待审校的 `terms.candidates.json` 与 `characters.candidates.json`。
- **现代翻译内核**：支持 OpenAI 兼容 `chat_completions` / `responses` 原生 Structured Outputs 与 `att-json-repair` 保守降级、短语义占位符（`⟪vN⟫` / `⟪nN⟫` / `⟪cN⟫` / `⟪pN⟫` / `⟪wN⟫...⟪/wN⟫` / `⟪nl⟫` / `⟪lbr⟫` / `⟪rbr⟫`）、TaskBlock 装箱与同 Scope 跨块滑窗、角色卡与术语表静态前缀 Prompt Caching、HTTP `Retry-After` 限速重试与 Tier 1–3 语义自愈。
- **语言准入、Review 与安全排版**：提供日/英译前准入判定、非阻断译后 `review_flags`、保守标点配对修复 `symbol_repair`、`width_cjk` 降级断行与 11 组成对符号 `U+3000` 续行补全。
- **上下文查询与原子补丁**：通过 `att query` 读取同 Scope 前后上下文，使用 `att patch` 在单一事务与乐观锁校验下原子提交人工或 Agent 定稿。
- **无状态 Python 辅具**：基于 `uv` 与 Python 3.14+ 提供 RPG Maker MV/MZ 结构侦察（`scripts/inspect_rpg_maker.py`）、字体检查/替换（`scripts/manage_rpg_maker_fonts.py`）、非侵入式 NW.js 运行观察（`scripts/inspect_nwjs_runtime.py`）与 JSONL 契约校验（`scripts/jsonl_tool.py`）。

## 5 阶段工作流

```text
Phase 1 初始化与提取   att init -> [可选 scripts/inspect_rpg_maker.py 侦察规则 / jsonl_tool.py 校验] -> att extract
Phase 2 术语与角色挖掘 att mine --out .\mine -> 人工/Agent 审校定稿 terms.json 与 character-cards.json
Phase 3 翻译与自愈     att translate（Structured Outputs + Prompt Caching + 滑窗 + Tier 1–3）
Phase 4 查询与修补     att query（rejected / review_flags + 同 Scope 上下文）-> att patch
Phase 5 排版与验收     att write-back --out <TARGET_DIR> -> Python 无状态字体/NW.js 运行验收
```

## 快速开始

### 1. 构建二进制与配置 `att.toml`

使用 Rust 2024 工具链构建：

```powershell
cargo build --release
```

复制 [`att.example.toml`](att.example.toml) 为工作目录 `./att.toml`（或 `~/.config/att/att.toml`、可执行文件同目录 `att.toml`），配置模型端点与环境变量密钥：

```powershell
Copy-Item att.example.toml att.toml
$env:ATT_LLM_API_KEY = "sk-..."
```

检查配置与模型端点连通性：

```powershell
att status --check-llm --json
```

### 2. 初始化、提取与全引擎术语/角色卡挖掘

原版游戏目录全程保持只读，项目状态默认写入当前工作目录的 `.att/att.db`：

```powershell
# RPG Maker MV/MZ：可选先用无状态脚本侦察自定义 JSON / 插件参数并生成规则脚手架
uv run python scripts/inspect_rpg_maker.py --game-dir D:\games\my-game-orig --emit-rules-seed .\extract-rules.seed.toml --json

att init --name my-game --adapter rpg_maker --flavor mz --source-lang ja --target-lang zh-Hans --source D:\games\my-game-orig --json
att extract --json

# 全引擎通用（MV/MZ 与全部 jsonl 游戏流程一致）：并发调用 LLM 挖掘术语与角色卡候选
att mine --profile fast --out .\mine --json
```

若存在自定义数据文件或插件文本，按[规则文件规格](docs/rpg-maker/rules.md)审校 `.\extract-rules.seed.toml` 后以 `--rules` 传入 `att extract`。审校 `.\mine\terms.candidates.json` 与 `.\mine\characters.candidates.json` 后整理为定稿 `terms.json` 与 `character-cards.json`。

### 3. 翻译、核查、修补与写回

```powershell
att translate --terms .\terms.json --cards .\character-cards.json --json
att query --status rejected --before 2 --after 2 --json
att patch --unit-id 1042 --text "恢复了\V[12]点HP！" --expected-source-hash <SHA256> --json
att write-back --out D:\games\my-game-zh-Hans --json
```

### 4. 无状态字体替换与 NW.js 启动观察

随仓自带三款 SIL OFL 1.1 开源中文字体（`assets/fonts/`）与可选 MV 透明胶囊姓名牌插件（`assets/plugins/ATT_NamePlate.js`）。使用 `uv` 运行无状态检查与字体应用：

```powershell
uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir D:\games\my-game-zh-Hans --json
uv run python scripts/manage_rpg_maker_fonts.py apply --game-dir D:\games\my-game-zh-Hans --preset noto-sans --backup-dir .\font-backup --json
uv run python scripts/inspect_nwjs_runtime.py inspect --game-dir D:\games\my-game-zh-Hans --screenshot .\smoke.png --json
```

对于外部引擎，使用 `uv run python scripts/jsonl_tool.py validate` 校验[JSONL 契约](docs/jsonl.md)的输入与写回输出。

## 仓库目录结构

- `src/`、`crates/att-json-repair/`：ATT 2.0 Rust 核心与保守 JSON 修复库
- `prompts/`：2.0 翻译系统提示词、思考准则、结构化示例与 `att mine` 术语/角色挖掘提示词（`prompts/mine.md`）
- `docs/`：2.0 架构与 CLI 手册、翻译内核规范、JSONL 契约、RPG Maker 规则与各引擎客观技术参考
- `skills/translate-with-att/`：自包含 2.0 Agent 技能包
- `scripts/`：基于 `uv` 的无状态 Python 辅具
- `assets/`：项目图标（`assets/logo.png`、`assets/att.ico`）、随仓开源字体（`assets/fonts/`）与 MV 姓名牌插件（`assets/plugins/ATT_NamePlate.js`）
- `licenses/`：上游组件与字体许可说明

## 许可

ATT 以 [AGPL-3.0-only](LICENSE) 发布。第三方字体与依赖许可声明见 `licenses/`。
