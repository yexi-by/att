<p align="center">
  <img src="assets/logo.png" alt="ATT Logo" width="128" />
</p>

<h1 align="center">ATT 2.0</h1>

<p align="center">
  面向游戏本地化的命令行工具：<code>Scope -> Group -> Unit</code> IR · 6 表 SQLite · Structured Outputs · 自愈重试
</p>

<p align="center">
  <a href="https://github.com/yexi-by/att/releases/latest">下载发行版</a> ·
  <a href="#新手引导">新手引导</a> ·
  <a href="docs/README.md">使用文档</a> ·
  <a href="docs/architecture-and-cli.md">架构与 CLI 契约</a> ·
  <a href="docs/translation-kernel.md">翻译与排版内核</a> ·
  <a href="skills/translate-with-att/SKILL.md">Agent 技能说明</a> ·
  <a href="https://github.com/yexi-by/att/issues">反馈问题</a>
</p>

ATT（`att`）以统一的 `Scope -> Group -> Unit` 中间表示、6 表 SQLite 项目库和 Structured Outputs 翻译内核驱动游戏汉化：原生支持 RPG Maker MV / MZ，并通过 `jsonl` 适配器接入其他游戏引擎，完成从文本提取、术语与角色挖掘、批量翻译、核查修补到排版写回的完整流程。

日常使用支持两种方式：既可以交给 AI Coding Agent 按随包技能（[`skills/translate-with-att/SKILL.md`](skills/translate-with-att/SKILL.md)）主导侦察、规则编写、术语审校、人工补译与封包验收，也可以直接通过命令行分步执行。全程保持原版游戏目录只读，项目数据库与汉化成品均写入独立目录。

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
Phase 5 排版与验收     att write-back --out <输出目录> -> 字体替换与运行验证
```

## 新手引导

> 建议为每款游戏保留三个互相独立的目录：**原版游戏目录**（全程只读）、**工作目录**（存放 `.att/att.db`、规则、词表与补丁）和**输出目录**（汉化成品）。

### 准备工作

| 项目 | 是否必需 | 说明 |
|---|---|---|
| OpenAI 兼容模型接口 | **必需** | 用于 `att mine` / `att translate` 的接口地址、API 密钥与模型 ID（与 Agent 自身登录账号独立） |
| 操作系统 | **必需** | 官方预编译包为 Windows x64 静态链接版（零 VC++ 运行库依赖）；其他平台可从源码构建 |
| [`uv`](https://docs.astral.sh/uv/) | 可选（推荐） | 托管 Python 3.14+ 运行环境，用于执行 `scripts/` 下的侦察、字体、启动检查与 JSONL 校验脚本 |
| AI Coding Agent | 可选（推荐） | 如 Codex、Claude Code、Antigravity、Cursor 等；适合不想手写规则、审校词表或处理非 MV/MZ 引擎的用户 |
| Rust `stable`（Edition 2024） | 仅源码构建 | 直接下载发行包时无需安装 |

### 第 1 步：获取 ATT

**方式 A：下载预编译发行包（推荐）**

1. 前往 [Releases](https://github.com/yexi-by/att/releases/latest) 下载 `att-v<版本>-windows-x64.zip` 与 `SHA256SUMS.txt`。
2. 核对校验和后完整解压到本地目录（下文记作 `<ATT_DIR>`），保持 `att.exe`、`assets/`、`docs/`、`scripts/`、`skills/`、`pyproject.toml` 与 `uv.lock` 的相对结构完整：

```powershell
# 核对压缩包 SHA-256（与 SHA256SUMS.txt 中记录比对）
Get-FileHash -Algorithm SHA256 .\att-v2.0.0-windows-x64.zip

# 进入解压目录并确认版本
Set-Location <ATT_DIR>
.\att.exe --version
```

**方式 B：从源码构建**

```powershell
git clone https://github.com/yexi-by/att.git
Set-Location att
cargo build --release
.\target\release\att.exe --version
```

> 若需 Windows 静态链接发行包构建参数，可参考 `.github/workflows/release.yml`。

### 第 2 步：配置 `att.toml` 并测试连通性

`att` 按以下优先级查找配置文件：`--config <PATH>` > `./att.toml` > `~/.config/att/att.toml` > `<att.exe 同目录>/att.toml`。

建议直接将 [`att.example.toml`](att.example.toml) 复制到 `<ATT_DIR>\att.toml`，这样在任意游戏工作目录运行 `<ATT_DIR>\att.exe` 都会自动加载。下面是一份最小可用配置（所有配置表均严格校验字段名，不支持未声明键）：

```toml
[translation]
default_profile = "primary"
model = "gpt-4o-mini"
# reasoning_effort = "low"   # 可选："none" | "minimal" | "low" | "medium" | "high" | "xhigh"

# 可选：为 att mine 单独指定挖掘模型与思考强度（省略时复用 [translation]）
[mine]
model = "gpt-4o-mini"
# reasoning_effort = "medium"

[llm.profiles.primary]
protocol = "chat_completions"      # 或 "responses"
url = "https://api.example.com/v1" # 仅填主机端口（如 http://127.0.0.1:8317）会自动补全 /v1
api_key_env = "ATT_LLM_API_KEY"    # 推荐通过环境变量提供；也可改用 api_key = "replace-with-api-key"
structured_outputs = "strict"      # 端点不支持工具调用或严格 Schema 时改为 "repair_fallback"
stream = true
max_concurrent_requests = 16
rpm_limit = 500
# proxy = "http://127.0.0.1:7890"  # 可选 HTTP/SOCKS 代理
```

> 切勿将包含真实 API 密钥的 `att.toml` 提交到仓库或随发行包分享。完整字段说明见 [`att.example.toml`](att.example.toml) 与[架构与 CLI 契约](docs/architecture-and-cli.md#4-atttoml-配置契约)。

设置密钥环境变量后执行连通性探测（`status --check-llm` 支持在**未初始化项目库**时单独运行）：

```powershell
Copy-Item att.example.toml att.toml
# 编辑 att.toml 填入接口地址与模型 ID
$env:ATT_LLM_API_KEY = "sk-..."

.\att.exe status --check-llm
```

如需验证其他配置档或临时指定模型，可附加 `--profile <ID>`、`--model <MODEL>`、`--reasoning-effort <LEVEL>`；所有子命令均支持 `--json`，在 `stdout` 输出单行机器可读 JSON 信封（进度与诊断日志走 `stderr`）。

### 第 3 步：选择使用方式

#### 方式 A：配合 AI Agent 自动汉化（推荐）

对于含大量插件的 RPG Maker 工程，或需要自行解包回填的其他引擎，推荐直接让 AI Agent 按内置技能包推进。

1. 确认 `<ATT_DIR>\att.toml` 已通过 `status --check-llm` 探测（若走环境变量提供密钥，请确保 Agent 所在终端环境已配置该变量）。
2. 在你的 Agent 工具（如 Codex、Claude Code、Antigravity、Cursor）中打开工作区，确认其可访问 `<ATT_DIR>` 及原版游戏目录（也可将 `<ATT_DIR>\skills\translate-with-att` 挂载为技能目录）。
3. 发送如下提示词（替换其中的尖括号占位内容与目标语言）：

```text
使用 <ATT_DIR>\att.exe 与配套脚本，将 <原版游戏目录> 中正常游玩可见的非图片日语文本翻译为简体中文。

先完整读取 <ATT_DIR>\skills\translate-with-att\SKILL.md，并按需查阅其 references/ 与 <ATT_DIR>\docs\。
保持原版游戏目录只读；将数据库、规则、词表与中间文件放在 <工作目录>，汉化成品输出到 <输出目录>。
按 5 阶段流程完成侦察与提取、术语/角色卡挖掘与审校、批量翻译、rejected 与 review_flags 核查补译（写回前 rejected 归零）、排版写回，以及字体适配与启动检查。

完成后汇报输出目录路径、翻译与告警统计，以及需要我实机检查的场景。
```

运行期间 Agent 会在读取原版游戏、写入工作/输出目录和访问模型接口时请求确认，按需授权即可。

#### 方式 B：手动命令行分步执行（RPG Maker MV / MZ）

先确认游戏的引擎版本：

- **MV（`--flavor mv`）**：通常包含 `www/data/`，核心脚本为 `js/rpg_core.js`。
- **MZ（`--flavor mz`）**：根目录直接包含 `data/`，核心脚本为 `js/rmmz_core.js`。

新建并进入该游戏的独立工作目录（以下命令以 PowerShell 为例；将 `<ATT_DIR>` 替换为你的 ATT 路径，若路径含空格请加引号；如已将 `<ATT_DIR>` 加入 `PATH`，可直接写 `att`）：

```powershell
New-Item -ItemType Directory -Path .\work\my-game -Force | Out-Null
Set-Location .\work\my-game
```

**1. 侦察、初始化与提取**

```powershell
# 可选：只读侦察自定义 data/*.json、活动插件参数与非常规控制符候选（需要 uv）
uv run --project <ATT_DIR> --no-dev python <ATT_DIR>\scripts\inspect_rpg_maker.py `
  --game-dir <原版游戏目录> --emit-rules-seed .\extract-rules.seed.toml --json

# 初始化项目库（默认生成 .att/att.db；源语言常用 ja / en，简体中文为 zh-Hans）
<ATT_DIR>\att.exe init --name my-game --adapter rpg_maker --flavor mz `
  --source-lang ja --target-lang zh-Hans --source <原版游戏目录>

# 提取文本
<ATT_DIR>\att.exe extract
```

若游戏包含自定义数据、插件文本、MV 首行说话人格式或非常规控制符，先参照[规则文件规格](docs/rpg-maker/rules.md)核对 `.\extract-rules.seed.toml`（剔除内部键、开关名和资源路径，所有规则文件根表均须含 `version = 2`），再重新运行 `att extract --rules <FILE> --dialogue-rules <FILE> --placeholders <FILE>`。重复提取是幂等的，原文未变的译文会自动保留。

**2. 术语与角色卡挖掘**

```powershell
<ATT_DIR>\att.exe mine --out .\mine
```

> 默认读取 `att.toml` 中的 `[mine]`（未配置则回落到 `[translation]`）；也可临时传 `--model <MODEL>` 或 `--profile <ID>`（需先在 `att.toml` 定义对应 `[llm.profiles.<ID>]`）。

打开 `.\mine\terms.candidates.json` 与 `.\mine\characters.candidates.json`，结合频次与样例 `sample_unit_ids`（可用 `att query --unit-id <ID> --before 2 --after 2` 查看上下文）审校消歧，整理为定稿 `terms.json` 与 `character-cards.json`（格式参考 [`terms.json`](docs/rpg-maker/examples/terms.json) 与 [`character-cards.json`](docs/rpg-maker/examples/character-cards.json)）。小体量试跑也可先跳过此步直接翻译。

**3. 批量翻译**

```powershell
# 建议首次先小批量试翻，确认译风与控制符正常后再跑全量
<ATT_DIR>\att.exe translate --terms .\terms.json --cards .\character-cards.json --limit 20

# 全量翻译（首次传入的 terms / cards 会写入 att.db，后续续跑无需重复指定）
<ATT_DIR>\att.exe translate
```

长任务运行期间按 `Ctrl-C` 可安全中断（已提交批次会保留在 `.att/att.db`），直接重跑 `att translate` 即可从断点继续。

**4. 查看状态、核查与修补**

```powershell
# 查看整体进度、状态分布与审校标记统计
<ATT_DIR>\att.exe status

# 导出全部拒收条目（附带同 Scope 前后各 2 条上下文）
<ATT_DIR>\att.exe query --status rejected --before 2 --after 2 --all

# 按需排查常见审校标记（source_residual / terminology_mismatch / content_filtered 等）
<ATT_DIR>\att.exe query --flag source_residual --before 2 --after 2
```

修补译文时直接填写**还原后的原始控制符**（如 `\V[12]`），不要填写 `⟪v1⟫` 等内部临时占位符：

```powershell
# 单条修补（<SHA256> 取自 att query 返回的 source_hash）
<ATT_DIR>\att.exe patch --unit-id 1042 --text "恢复了\V[12]点HP！" --expected-source-hash <SHA256>

# 或批量修补（patches.jsonl 每行 {"unit_id": 1042, "translated_text": "...", "expected_source_hash": "<SHA256>"}）
<ATT_DIR>\att.exe patch --input .\patches.jsonl --dry-run
<ATT_DIR>\att.exe patch --input .\patches.jsonl

# 如调整了词表需局部重翻，先重置目标 Scope 内的相关条目，再定向重翻
<ATT_DIR>\att.exe patch --reset-to-pending --scope rpgm:data/Map001.json --flag terminology_mismatch --dry-run
<ATT_DIR>\att.exe patch --reset-to-pending --scope rpgm:data/Map001.json --flag terminology_mismatch
<ATT_DIR>\att.exe translate --scope rpgm:data/Map001.json --terms .\terms.json
```

**5. 写回、字体替换与启动检查**

确认 `rejected` 均已处理后，将译文写回到独立输出目录（重复写回同一目录会自动保留已替换的字体与插件等非修改文件）：

```powershell
<ATT_DIR>\att.exe write-back --out <输出目录>
```

仓库自带三款 SIL OFL 1.1 开源中文字体预设（`noto-sans`、`noto-serif`、`lxgw-wenkai`，位于 `assets/fonts/`）与可选 MV 透明胶囊姓名牌插件（[`assets/plugins/ATT_NamePlate.js`](assets/plugins/ATT_NamePlate.js)）：

```powershell
# 1）检查字体与实际译文字形覆盖
uv run --project <ATT_DIR> --no-dev python <ATT_DIR>\scripts\manage_rpg_maker_fonts.py inspect `
  --game-dir <输出目录> --coverage-game-data <输出目录> --json

# 2）应用内置中文字体（默认备份到同级 <输出目录>.att-font-backup，可用 restore 还原）
uv run --project <ATT_DIR> --no-dev python <ATT_DIR>\scripts\manage_rpg_maker_fonts.py apply `
  --game-dir <输出目录> --preset noto-sans --coverage-game-data <输出目录> --json

# 3）非侵入式启动检查并截取首帧画面（自动隔离临时副本运行）
uv run --project <ATT_DIR> --no-dev python <ATT_DIR>\scripts\inspect_nwjs_runtime.py inspect `
  --game-dir <输出目录> --settle-ms 900 --screenshot .\smoke.png --json
```

#### 其他引擎（`jsonl` 适配器）

除 RPG Maker MV / MZ 外，VX Ace、Ren'Py、Kirikiri/KAG/TJS、Bakin、WOLF、TyranoScript/ASAR、Unity/Naninovel、RealLive、Escude 等引擎均可先用外部脚本导出 2.0 JSONL，经 `att` 完成挖掘、翻译、修补与排版后再回填封包：

```powershell
# 校验输入 JSONL（可用 scaffold 子命令生成样例）
uv run --project <ATT_DIR> --no-dev python <ATT_DIR>\scripts\jsonl_tool.py validate --input .\input\game.jsonl --mode input --json

<ATT_DIR>\att.exe init --name my-vn --adapter jsonl --source-lang ja --target-lang zh-Hans --source .\input
<ATT_DIR>\att.exe extract
<ATT_DIR>\att.exe mine --out .\mine
<ATT_DIR>\att.exe translate --terms .\terms.json --cards .\character-cards.json
<ATT_DIR>\att.exe write-back --out .\output

# 校验写回输出 JSONL
uv run --project <ATT_DIR> --no-dev python <ATT_DIR>\scripts\jsonl_tool.py validate --input .\output\game.jsonl --mode output --json
```

字段格式见 [JSONL 适配器契约](docs/jsonl.md)，分引擎解包与字体要点见[游戏引擎技术参考索引](docs/engines/README.md)。

### 第 4 步：实机验收与返修

直接启动 `<输出目录>` 中的游戏，重点核对标题栏、主菜单、首段对话、选项、字体缺字与模糊、文本换行溢出及存档读写。

- **使用 Agent**：将异常场景、截图与触发步骤发回同一会话继续返修。
- **使用 CLI**：用 `att query --search <关键词>` 定位条目，经 `att patch` 修改（或 `--reset-to-pending` 配合 `att translate --scope` 局部重翻）后，重新执行 `att write-back --out <输出目录>`。

更细的各阶段检查项见[5 阶段工作流核对清单](skills/translate-with-att/references/workflow-checklist.md)与 [NW.js 与字体工具指南](docs/guides/nwjs-font-tools.md)。

## 常见问题

- **原版游戏目录移动了路径怎么办？**  
  无需重建数据库，在工作目录执行 `att init --update-source --source <新原版游戏目录>` 即可安全更新源路径。
- **翻译中途断开、限流或超时怎么办？**  
  已提交批次已写入 `.att/att.db`，`att mine` 与 `att translate` 均支持直接原参数重跑续上（不要传 `--reset`）。频繁遇到 HTTP `429` 时，可调低 `att.toml` 中的 `max_concurrent_requests` 与 `rpm_limit`。
- **模型接口报错不支持工具调用（`tools`）或 `prompt_cache_key`？**  
  默认模式会对 `submit_result` 声明 `strict: true`（遇 400 自动降级为标准工具 Schema）；若老旧端点完全不支持 `tools`，将对应 Profile 的 `structured_outputs` 改为 `"repair_fallback"`（遇 400 自动降级为纯文本 Schema 提示并启用修复）；若端点不识别 `prompt_cache_key`，可设 `send_prompt_cache_key = false`（遇 HTTP 400 时客户端也会自动禁用该字段并重试一次）。
- **出现 `rejected` 或 `content_filtered` 需要中断重跑吗？**  
  不需要。遇到单条校验失败或上游模型内容审查空回/拒答时，`att translate` 会隔离记录并继续翻译其余条目（未传 `--fail-on-rejected` 时退出码仍为 `0`）。待全量跑完后，在 Phase 4 用 `att query --status rejected --all` 与 `--flag content_filtered` 统一导出并通过 `att patch` 人工补译，确认 `rejected` 归零后再执行 `write-back`。
- **报错 `project_locked` 或退出码 `2` 是什么意思？**  
  所有写命令会自动持有 `<db_path>.lock` 排他锁防止并发写库（`query` / `status` 可并发运行），等待前一个写任务结束即可。退出码 `2` 表示参数、TOML 规则、乐观锁或保护段校验未通过，事务会整批回滚且不写出脏文件。
- **能直接沿用 ATT 1.x 的配置或数据库吗？**  
  不能。ATT 2.0 与 1.x 的配置格式、项目数据库与规则文件不兼容，不提供自动迁移；1.x 最终代码归档于标签 `v1.3.11-final`，新项目请从 `att.example.toml` 重新配置。

## 仓库目录结构

- `src/`、`crates/att-json-repair/`：ATT 2.0 Rust 主程序与保守 JSON 修复库
- `prompts/`：翻译提示词、思考规则、结构化示例与 `att mine` 提示词（编译时内嵌至 `att`）
- `docs/`：架构与 CLI 契约、翻译内核规格、JSONL 契约、RPG Maker 规则与分引擎技术参考
- `skills/translate-with-att/`：自包含 Agent 汉化技能包
- `scripts/`：基于 `uv` 的 Python 辅助脚本与发行包校验脚本
- `assets/`：项目图标、内置开源字体（`assets/fonts/`）与 MV 姓名牌插件（`assets/plugins/ATT_NamePlate.js`）
- `licenses/`：上游组件与字体许可证

> 预编译发行包包含 `att.exe`、`att.example.toml`、`README.md`、`LICENSE`、`pyproject.toml`、`uv.lock` 以及 `assets/`、`docs/`、`licenses/`、`prompts/`、`scripts/`、`skills/`。

## 许可

ATT 以 [AGPL-3.0-only](LICENSE) 发布。第三方字体与依赖许可声明见 `licenses/`。
