# NW.js 运行观察与 RPG Maker 辅助工具指南

ATT 2.0 在 `scripts/` 提供基于 `uv` 与 Python 3.14+（纯标准库、零外部运行时依赖）的 RPG Maker 侦察、字体替换与 NW.js 运行时巡检脚本，以及用于发包校验的 PowerShell 门禁脚本。所有 Python 脚本均独立运行，不读写 `.att/att.db`；统一退出码为 `0`（成功）、`1`（致命/IO/运行时错误）、`2`（CLI 或校验参数错误）、`130`（`SIGINT` 中断）。

字体与 NW.js 工具均按 **游戏根目录 → 内容根目录（MV 的 `www/`）** 的顺序解析 `package.json` 中的 `main` 本地 HTML 入口；两处配置共存时优先采用游戏根目录入口，与启动 `Game.exe` 的行为一致。

## 1. 字体检查、替换与恢复（`manage_rpg_maker_fonts.py`）

随仓 [`assets/fonts/`](../../assets/fonts/) 提供三款未修改的 SIL Open Font License 1.1 中文字体，对应预设名与文件如下：

| 预设名（`--preset`） | 字体文件（`assets/fonts/`） | 字体家族 |
|---|---|---|
| `noto-sans` | `NotoSansCJKsc-Regular.otf` | Noto Sans CJK SC Regular 2.004 |
| `noto-serif` | `NotoSerifCJKsc-Regular.otf` | Noto Serif CJK SC Regular 2.003 |
| `lxgw-wenkai` | `LXGWWenKaiGB-Regular.ttf` | LXGW WenKai GB Regular 1.522 |

许可原文与上游哈希记录在 [`licenses/fonts/`](../../licenses/fonts/SOURCES.json)。

### 1.1 CLI 用法

- **只读调查（`inspect`）**：扫描内容根、HTML 入口、字体引用、插件字体加载点与 Unicode `cmap` 覆盖情况（支持可重复 `--coverage-text` 与 `--coverage-game-data` 校验实际项目译文字符集）：
  ```powershell
  uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir <TARGET_DIR> --json
  uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir <TARGET_DIR> --font assets\fonts\NotoSansCJKsc-Regular.otf --coverage-game-data <TARGET_DIR> --coverage-text .\query.json --json
  ```
- **可逆替换（`apply`）**：支持 `--preset <noto-sans|noto-serif|lxgw-wenkai>` 或自定义 `--font <FONT_FILE>`，以及 `--backup-dir <DIR>`、`--coverage-text <PATH>`、`--coverage-game-data <DIR>`、`--all-font-faces` 与 `--dry-run`：
  ```powershell
  uv run python scripts/manage_rpg_maker_fonts.py apply --game-dir <TARGET_DIR> --preset noto-sans --coverage-game-data <TARGET_DIR> --json
  ```
- **恢复原状（`restore`）**：从 `--backup-dir`（默认 `<game-dir>.att-font-backup`）还原原始字体与配置文件：
  ```powershell
  uv run python scripts/manage_rpg_maker_fonts.py restore --game-dir <TARGET_DIR> --json
  ```

### 1.2 字体引用识别、安全改写、`cmap` 校验与容错回滚

- **MV 与 MZ 路径解析**：自动识别 MV（`www/` 优先，无 `www/` 则回退至根 `data/`）与 MZ（根 `data/`），并从 `package.json` 解析入口 HTML 与 CSS/JS 字体引用。
- **保留运行时别名与安全 CSS 改写**：
  - 保留 CSS `@font-face` 的 `font-family` 别名（例如 `GameFont`）与 MZ `System.json`（`advanced.mainFontFilename` / `numberFontFilename`）逻辑字体槽位名称不变，仅替换 CSS `url(...)`/`format(...)` 及对应字体资源文件。
  - CSS 读取优先按 `utf-8-sig` 解码，遇到非 UTF-8 编码时回退 `cp932` / `shift_jis` 并输出告警；均无法解码时返回结构化校验错误（退出码 `2`），保持 `--json` 输出契约。
  - 默认跳过图标与独立数字字体规则（如 `IconFont`、`FontAwesome`、`NumberFont`、`rmmz-numberfont`）；当同一 CSS 声明多组 `@font-face` 规则时，默认优先改写主字体（`GameFont` / `rmmz-mainfont` 及复用主字体资产的规则），其余规则保留原样并记入 `review_items` 与 `warnings`。如需显式替换全部规则，传入 `--all-font-faces`。
- **全量插件字体扫描与自动改写**：
  - 保留 `YEP_LoadCustomFonts`（按逗号分隔逐项配对 `Font Filenames` 与 `Font Families`）与 `FontLoad` 的自动改写。
  - 通用扫描 `js/plugins.js` 中所有 `status = true` 插件参数（含嵌套 JSON）里对 `.ttf`/`.otf`/`.woff`/`.woff2` 的引用，以及活动 `js/plugins/**/*.js` 中的 `Graphics.loadFont`、`FontManager.load` 与 `new FontFace` 调用，在 `review_items` 与 `warnings` 中标注未自动改写的加载点。
- **基准与实际译文 `cmap` 校验**：
  - 解析目标 TTF/OTF 的 Unicode `cmap`（format 4/12/13），验证简体中文基准字符集覆盖。
  - 通过可重复参数 `--coverage-text <PATH>`（自动识别 UTF-8 纯文本、JSON 如 `att query --json` 输出、ATT 2.0 JSONL 并仅提取译文字段）与 `--coverage-game-data <DIR>`（扫描写回后的 `data/*.json` 与活动 `js/plugins.js` 译文字符串）校验项目实际译文字符集；分项报告 `baseline_missing_characters`、`extra_missing_characters`、`missing_count` 与 `coverage_complete`，缺字时输出明确告警。
- **隔离默认备份与可靠回滚状态**：
  - 默认备份目录位于游戏目录外部同级路径 `<game-dir>.att-font-backup`（避免在游戏目录内生成隐藏备份目录污染发行副本）；显式传入 `--backup-dir` 时按指定路径执行。
  - 写入中途失败并触发回滚时记录全部回滚失败明细：全部回滚成功写为 `status = "rolled_back"`；任意一项回滚失败则将 `manifest.json` 标记为 `status = "recovery_required"`、返回致命错误明细并阻止后续 `apply` 覆盖未恢复备份。

## 2. NW.js 非侵入式运行观察（`inspect_nwjs_runtime.py`）

用于在 `att write-back` 与字体替换后启动隔离副本并收集运行时健康信号：

```powershell
uv run python scripts/inspect_nwjs_runtime.py inspect --game-dir <TARGET_DIR> --timeout 45 --settle-ms 900 --screenshot .\smoke.png --json
```

常用参数：`--exe <PATH>`（显式指定可执行文件；默认优先查找 `Game.exe` 并在唯一候选时自动探测非 `Game.exe` 主程序）、`--timeout <SEC>`（等待超时，默认 `75.0`）、`--settle-ms <MS>`（离开 `Scene_Boot` 后等待首帧渲染稳定的毫秒数，默认 `900`）、`--screenshot <PNG_PATH>`（保存校验过 CRC 与尺寸的 PNG 截图）、`--in-place`（就地运行；**默认关闭**，默认先通过硬链接/复制构建隔离临时副本并自动在临时副本的 `package.json` 中剥离 `--disable-devtools`）、`--keep-temp`（保留临时观察目录供排查）、`--json`。

### 2.1 运行机制与检查项

- **隔离启动、回环 CDP 与稳定等待**：以独立用户数据目录和 `--remote-debugging-port=<ephemeral_port>` 仅在 `127.0.0.1` 启动游戏进程；离开 `Scene_Boot` 后等待 `--settle-ms` 并重新采样后再截屏，避免截出未绘制的首帧黑屏。结束或收到 `SIGINT` 时递归终止进程树并清理临时目录（`SIGINT` 返回退出码 `130`）。
- **Canvas 渲染 Hook 与采集指标**（兼容 MV 与 MZ，轮询挂载只读 Hook）：
  - 挂载 `Bitmap.prototype.drawText`、`Window_Base.prototype.drawText`、`Window_Base.prototype.drawTextEx`、`Graphics.loadFont`、`FontManager.load`、`Graphics.printError` 与 `Graphics.printLoadingError`（结果中通过 `hooks_installed` 汇报挂载状态）；
  - 输出真实 `loaded_fonts`（融合引擎字体加载调用与 `document.fonts` 就绪状态）及 `font_checks`（核对 `GameFont`、`rmmz-mainfont`、`rmmz-numberfont`）；
  - 输出去重抽样的 `drawn_text_samples` 与基于 `measureTextWidth` / `textWidth` 对比 `maxWidth` / 窗口 `contentsWidth` 检出的 `pixel_overflows` 像素级越界候选（存在越界候选时同步在 `warnings` 提示）；
  - 采集 `runtime_errors`、`console_errors` 与 `graphics_errors`（任一非空均返回退出码 `1`）；
  - 输出视口与 Canvas 实际像素尺寸（`viewport.canvasWidth` / `canvasHeight`）及可选 PNG 截图信息。
- **自定义包装器回退**：若第三方定制 NW.js 包装器屏蔽了远程调试端口，工具会如实报告无法连接调试端口；此时应直接以玩家方式启动隔离副本，核对标题、新游戏、首段对话、菜单与存档界面无异常并留存截图。

## 3. RPG Maker 结构与自定义控制符侦察（`inspect_rpg_maker.py`）

用于 `att extract` 前只读侦察游戏目录中的自定义 `data/*.json`、活动 `js/plugins.js` 参数、事件指令（`356`/`357`/注释/脚本/MV 首行 `401` 说话人）及未注册的自定义控制符候选：

```powershell
uv run python scripts/inspect_rpg_maker.py --game-dir <ORIG_GAME_DIR> --emit-rules-seed .\extract-rules.seed.toml --json
```

- **词法级 `$plugins` 解析**：解析 `js/plugins.js` 时跳过 JS 注释与字符串字面量并按括号深度精确匹配 `$plugins = [...]`，兼容 `var`/`let`/`const`、注释诱饵与文件尾部的其他数组脚本。
- **自定义控制符候选扫描（`placeholder_candidates`）**：扫描标准数据库可译字段（跳过 `note` 备注）、标准事件文本、自定义 JSON 与活动插件参数，自动排除按引擎版本（MV / MZ）区分的内置控制符及 `\\` 转义，检出 `<tag:...>`、`<tag>...</tag>`、`\CMD[...]`、`\CMD<...>`、`{{...}}`、`${...}`、`%VAR%` 等非常规控制符形态，输出样例、频次、来源及 `placeholders.toml` v2 规则建议。

## 4. 发行包安全门禁（`verify-release-package.ps1`）

用于发包前对发行目录执行只读安全与完整性校验（需要 PowerShell 7+）：

```powershell
pwsh -NoProfile -File scripts/verify-release-package.ps1 -DistDir dist
```

校验包含四项门禁：
1. **必需发行资产齐全且非空**：核查 `att.exe`、`att.example.toml`、`README.md`、`assets/plugins/ATT_NamePlate.js`、`skills/translate-with-att/SKILL.md` 及 `scripts/`、`assets/fonts/`、`docs/` 目录非空。
2. **防凭据与工程数据泄露**：拒绝包含 `att.toml`、`work/`、`.att/`、`att.db`、`.env*`，并扫描配置文件与文本资产中的未脱敏 `api_key` 及常见密钥格式。
3. **可执行自检**：运行 `att.exe --version` 验证退出码为 `0` 且输出非空版本号。
4. **PE 运行依赖检查**：若本机安装有 `llvm-objdump` 或 `dumpbin`，校验 `att.exe` 仅依赖 Windows 系统 DLL（未检测到上述工具时显式跳过并提示）。

## 5. 可选 MV 透明胶囊姓名牌插件（`ATT_NamePlate.js`）

对于使用 `TS_ADVsystem`（`[姓名]正文` 或 `F_SPACE` 前缀）或自定义姓名框的 RPG Maker MV 工程，仓库 [`assets/plugins/ATT_NamePlate.js`](../../assets/plugins/ATT_NamePlate.js) 提供了显示宽度自适应的透明胶囊人物姓名牌插件：

- 在隔离输出目录的 `js/plugins.js` 中将 `ATT_NamePlate` 挂载在当前消息插件之后，默认使用 `GameFont` 字体（可通过插件参数 `FontFace`、`FontSize`、`MinWidth`、`MaxWidth`、`PlateHeight` 调整）。
- 插件提供 `$gameMessage.setATTNamePlate('姓名')` API，并在检测到活跃 `$advSystem` 时自动连接 `[姓名]正文` 格式。
