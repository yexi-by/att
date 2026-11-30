# NW.js 运行观察与 RPG Maker 字体工具指南

ATT 2.0 在 `scripts/` 提供两项基于 `uv` 与 Python 3.14+ 的无状态物理事务辅具，用于 `att write-back` 后的 RPG Maker 字体检查/安全替换与 NW.js 运行时验证。两项工具均不维护本地 SQLite 状态，也不读写 `.att/att.db`；统一退出码为 `0`（成功）、`1`（致命/IO/运行时错误）、`2`（CLI 或校验参数错误）、`130`（`SIGINT` 中断）。

两项工具均按 **游戏根目录 → 内容根目录（MV 的 `www/`）** 的顺序解析 `package.json` 中的 `main` 本地 HTML 入口；两处配置共存时优先采用游戏根目录入口，与启动 `Game.exe` 的行为一致。

## 1. 无状态字体检查、替换与恢复（`manage_rpg_maker_fonts.py`）

随仓 [`assets/fonts/`](../../assets/fonts/) 提供三款未修改的 SIL Open Font License 1.1 中文字体，对应预设名与文件如下：

| 预设名（`--preset`） | 字体文件（`assets/fonts/`） | 字体家族 |
|---|---|---|
| `noto-sans` | `NotoSansCJKsc-Regular.otf` | Noto Sans CJK SC Regular 2.004 |
| `noto-serif` | `NotoSerifCJKsc-Regular.otf` | Noto Serif CJK SC Regular 2.003 |
| `lxgw-wenkai` | `LXGWWenKaiGB-Regular.ttf` | LXGW WenKai GB Regular 1.522 |

许可原文与上游哈希记录在 [`licenses/fonts/`](../../licenses/fonts/SOURCES.json)。

### 1.1 CLI 用法

- **只读调查（`inspect`）**：扫描内容根、HTML 入口、字体引用与 Unicode `cmap` 覆盖情况：
  ```powershell
  uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir D:\games\my-game-zh-Hans --json
  uv run python scripts/manage_rpg_maker_fonts.py inspect --game-dir D:\games\my-game-zh-Hans --font assets\fonts\NotoSansCJKsc-Regular.otf --json
  ```
- **可逆替换（`apply`）**：支持 `--preset <noto-sans|noto-serif|lxgw-wenkai>` 或自定义 `--font <FONT_FILE>`，支持 `--backup-dir <DIR>` 与 `--dry-run`：
  ```powershell
  uv run python scripts/manage_rpg_maker_fonts.py apply --game-dir D:\games\my-game-zh-Hans --preset noto-sans --backup-dir .\font-backup --json
  ```
- **恢复原状（`restore`）**：从 `--backup-dir` 还原原始字体与配置文件：
  ```powershell
  uv run python scripts/manage_rpg_maker_fonts.py restore --game-dir D:\games\my-game-zh-Hans --backup-dir .\font-backup --json
  ```

### 1.2 字体引用识别、别名保留与 `cmap` 校验

- **MV 与 MZ 路径解析**：自动识别 MV（`www/` 优先，无 `www/` 则回退至根 `data/`）与 MZ（根 `data/`），并从 `package.json` 解析入口 HTML 与 CSS/JS 字体引用。
- **保留运行时别名**：保留 CSS `@font-face` 的 `font-family` 别名（例如 `GameFont`）与 MZ `System.json`（`advanced.mainFontFilename` / `numberFontFilename`）逻辑字体槽位名称不变，仅替换 CSS `url(...)`/`format(...)` 及对应字体资源文件。
- **活动插件字体规则（`YEP_LoadCustomFonts` / `FontLoad`）**：若 `js/plugins.js` 中活动插件启用了 `YEP_LoadCustomFonts`（按逗号分隔逐项配对 `Font Filenames` 与 `Font Families`）或 `FontLoad`，保留其 family 名称与顺序，仅更新加载文件名参数。
- **`cmap` 覆盖检查**：应用前解析目标 TTF/OTF 的 Unicode `cmap`（支持 format 4/12/13），验证简体中文常用字符集覆盖，防止替换后出现方块缺字。

## 2. NW.js 非侵入式运行观察（`inspect_nwjs_runtime.py`）

用于在 `att write-back` 与字体替换后启动隔离副本并收集运行时健康信号：

```powershell
uv run python scripts/inspect_nwjs_runtime.py inspect --game-dir D:\games\my-game-zh-Hans --timeout 45 --screenshot .\smoke.png --json
```

常用参数：`--exe <PATH>`（显式指定可执行文件）、`--timeout <SEC>`（等待超时）、`--screenshot <PNG_PATH>`（保存首屏/运行截图）、`--in-place`（就地运行；**默认关闭**，默认先将 `--game-dir` 复制到隔离临时目录以免污染输入目录）、`--keep-temp`（保留临时观察目录供排查）、`--json`。

### 2.1 运行机制与检查项

- **隔离启动与回环 CDP**：以独立用户数据目录和 `--remote-debugging-port=<ephemeral_port>` 仅在 `127.0.0.1` 启动 `Game.exe`，不对外暴露调试端口。
- **采集指标**：
  - JavaScript 异常与控制台 `console.error` / `pageerror`；
  - `document.fonts` 加载状态，核对 `GameFont` 等声明字体是否实际就绪；
  - 视口尺寸、Canvas 尺寸与 DOM 视口溢出信号（`overflowX` / `overflowY`）；
  - 可选 PNG 截图留档，结束或收到 `SIGINT` 时清理子进程（`SIGINT` 返回退出码 `130`）。
- **自定义包装器回退**：若第三方定制 NW.js 包装器屏蔽了远程调试端口，工具会如实报告无法连接调试端口；此时应直接以玩家方式启动隔离副本，核对标题、新游戏、首段对话、菜单与存档界面无异常并留存截图。

## 3. 可选 MV 透明胶囊姓名牌插件（`ATT_NamePlate.js`）

对于使用 `TS_ADVsystem`（`[姓名]正文` 或 `F_SPACE` 前缀）或自定义姓名框的 RPG Maker MV 工程，仓库 [`assets/plugins/ATT_NamePlate.js`](../../assets/plugins/ATT_NamePlate.js) 提供了显示宽度自适应的透明胶囊人物姓名牌插件：

- 在隔离输出目录的 `js/plugins.js` 中将 `ATT_NamePlate` 挂载在当前消息插件之后，默认使用 `GameFont` 字体（可通过插件参数 `FontFace`、`FontSize`、`MinWidth`、`MaxWidth`、`PlateHeight` 调整）。
- 插件提供 `$gameMessage.setATTNamePlate('姓名')` API，并在检测到活跃 `$advSystem` 时自动连接 `[姓名]正文` 格式。
