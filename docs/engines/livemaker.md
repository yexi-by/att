# LiveMaker 技术参考

适用于通过 `pylivemaker` 等工具将 LiveMaker（1.x / 2.x / 3.x）归档与 `.lsb` 脚本导出为 ATT 2.0 [`jsonl`](../jsonl.md) 的任务。下文提及的单 EXE `vff` 封包与 `ノベルシステム` 目录为常见模板形态，动手前须以目标构建的实际文件与反汇编为准。

推荐通过临时隔离依赖执行辅助脚本（不侵入 ATT `pyproject.toml`）：`uv run --with pylivemaker --with fonttools --with pefile --with pillow python <脚本>.py`（如需反汇编校验汇编桩可加 `--with capstone`）。

## 1. 容器结构、版本核查与 `pylivemaker` 约定

- **单 EXE 封包与校验**：常见单文件发布在 PE 末尾附加 `vff` 归档，文件最后 6 字节为 `<I2s`（小端 `uint32` 归档起始偏移 + `b"lv"`）；重建 EXE 后该偏移必须等于新 PE 字节长度。
- **松散文件覆盖优先级**：游戏目录中的外置 `.lsb` 等散文件会在运行时覆盖归档内同名成员。建立只读原版基线时，先检查目录是否夹带旧版第三方外置 `.lsb` 补丁，避免污染源文本。
- **先做字节级无损往返**：批量提取前，对全量 `.lsb` 验证 `LMScript.from_lsb(raw, call_name=name).to_lsb() == raw`。
- **`pylivemaker` 常用 API 边界**：
  - 使用 `LMScript.from_lsb(lm.read(name), call_name=name)`（不存在 `LMScript.from_bytes`）。
  - `LMArchive` 使用 `lm.read(name)` 或 `lm.read(info, decompress=False)`（无 `.open()`）；`LMArchiveInfo` 属性为 `info.name`、`info.compressed_size`（非 `.filename` / `.uncompressed_size` / `.offset`）。
  - `lsb.text_scenarios()` 返回三元组 `(lineno, label_name, tp)`。
  - `TpWord.body` 与 `TpWord.decorators` 无 setter，必须原地切片赋值（`tp.body[:] = new_body`），随后按剩余含 `.decorator` 属性的节点重新统计每个 `TDecorate.count`。
  - `lsb.replace_menu_choices(items)` 接收 `[(TextMenuIdentifier, new_text), ...]` 列表，不接收 `dict`。
  - `Call.Params` 等命令字段可能为嵌套 `list`/`tuple` of `LiveParser`，替换 `ParamType.Str` 操作数时须递归遍历。
- **零重压流式回封**：`LMArchive(tmp_exe, mode="w", exe=pe_path, version=src.version)` 写出时，未修改成员用 `src.read(info, decompress=False)` 配合 `dst.writebytes(info, raw_comp, skip_checksum=True)` 直接透传；已修改成员按 `LMCompressType.ZLIB` / `NONE` 写入并显式传 `skip_checksum=False` 重算校验和（`writebytes` 默认 `skip_checksum=True`）。先写临时文件再原子替换目标 EXE。

## 2. 文本提取、选项同步与系统界面

- **`TpWord` 节点拆分**：
  - 按 `TWdOpeReturn` 切分页面（注意区分 `break_type == 1` 换页与 `break_type == 0` 页内换行，如首行说话人与正文行之间的换行）。
  - `TWdChar` 持单字、`decorator` 与 `text_speed`；`TWdOpeVar`（如主角姓名变量）与行内图标 `TWdImg`（如爱心图标）应转为占位符纳入 `placeholders.toml`（`version = 2`），避免把完整句子切碎；语音重播类图标按原位保留，不混入译文。
  - 句中 `TWdOpeEvent`（等待/演出/语音）以不透明占位符保留原位；`NAMELABEL\r\n<name>` 与 `MESEND`/`MESOFF` 可用于跟踪说话人写入 `context_note`。
  - 注音位于 `TDecorate.ruby`，可提取为语境提示而不拆句；单页存在多种 `decorator` 或 `text_speed` 时，以主导样式为基准，仅对异样片段包裹成对标签。
  - 回填同一 `TextIns` 内的多页切片时按索引倒序替换，或整表重建 `new_body` 后再原地赋值。
- **分支选项双处同步**：菜单选项通常同时存在于菜单数组（显示）与条件跳转比较（如 `選択値 == "<选项>"`）。CP932 写回调用 `replace_menu_choices` 后须断言对应跳转命令已同步；GBK 二进制替换按带类型前缀的字面量 `0x04 + <u32 len> + <bytes>` 成对替换并断言命中次数。
- **系统脚本与混合协议串**：除剧情脚本外，核查 `live.lpb`（窗口标题、换盘与退出提示）、`変数初期化.lsb`（主角默认姓名）与 `ノベルシステム\` 下的菜单/存档/弹窗脚本（`■初期化.lsb` 常含逗号分隔的菜单项列表）。遇到 `メモ,1,34,__セーブメモ`、`名前,0,0,主人公の名前,3` 这类混合参数串时，只改前缀显示标签，末尾变量名严格保留原 CP932 字节。

## 3. 中文编码与字体渲染路线

先在中文 Windows 下静音试跑干净原版 EXE，确认其路径解码、窗口标题与 GDI 绘字行为后再选定路线（免外挂转区）：

| 路线 | 适用场景 | 核心做法 | 主要注意点 |
| --- | --- | --- | --- |
| **A. CP932 空槽重映射 + 私有字体 + `.zh` PE 节** | LiveMaker 3（内部强制 CP932 切分）及需完全复用 `pylivemaker` CP932 写回的版本 | 将非 CP932 字符映射到未用 JIS 汉字位，随包附带重映射 `.otf`（含许可证），追加 `.zh` PE 节加载私有字体并 hook `CreateFontIndirectA` / `CreateFontA` | 需提示玩家姓名输入建议使用默认名；解耦 `@Title` 编码冲突 |
| **B. 原生 GBK 直写 + 可选 PUA 符号洞** | 实测按系统 `CP_ACP` 解码文本与标题且无需外置字体的早期版本（如部分 LM2） | 覆写 `_TWdCharAdapter._encode` 写大端 16 位 GBK，缺字直接报错中止；缺失符号映射至 GBK PUA 并转发 `W` 版 GDI API | 仅改显示文本，内部键保持 CP932；排查残留 `0x8140` 全角空格 |

- **路线 A 关键约束**：
  - 用本机 Windows `kernel32.MultiByteToWideChar(932, MB_ERR_INVALID_CHARS)` 与 Python `cp932` 双重校验原生保留字符；**强制重映射尾字节为 `0x5C`、`0x22`、`0x7F` 的双字节字符**，防止影响脚本字面量解析。
  - 空槽优先选用 JIS X 0208 CJK 统一表意文字区（`0x4E00..0x9FFF`，先 Level-2 `0xE040..0xEAA4` / `0x989F..0x9FFC`，后未用 Level-1），确保引擎按全角汉字宽度与禁则断行。
  - 生成私有字体时，同步更新**全部** Unicode `cmap` 子表（format 4 与 format 12），将 `name` 表 ID `1/2/4/6`（移除 `16/17`）及 `CFF` 内部名改为唯一短 ASCII 族名，并开启 `OS/2.ulCodePageRange1` 的 Latin-1（bit 0）、JIS（bit 17）与简体中文（bit 18）。
  - `.zh` PE 节采用无重定位 PIC x86-32 代码：入口用 `GetModuleFileNameW` + `AddFontResourceExW(..., FR_PRIVATE=0x10, 0)` 注册同目录字体，改写 IAT 中的 `CreateFontIndirectA`（栈上拷贝 60 字节 `LOGFONTA`，`lfCharSet +0x17 = 0x80`、`lfFaceName +0x1C = 族名`）与 `CreateFontA`，再跳回原 `AddressOfEntryPoint`；同步更新 `NumberOfSections` 与 `SizeOfImage`。
  - `live.lpb` 的 `@Title` 若同时用于系统窗口标题（GBK）与游戏内退出确认弹窗（重映射字体），需将退出弹窗表达式改为独立重映射常量串。
- **路线 B 关键约束**：
  - 未修改系统脚本（如空存档位填充）中残留的 CP932 全角空格 `0x8140` 在 GBK 下会渲染为 `丂`（GBK 全角空格为 `0xA1A1`），须全量核查并转换可见系统脚本中的全角空格与标点。
  - GBK 缺失的高频符号（如 `♪♫♡♥`）可映射至 PUA 码位（如 `0xAAA1..0xAAA4`），在 `.CODE` 节尾零填充洞写入 PIC 桩（保持 PE 长度不变），拦截 `GetGlyphOutlineA` 与 `GetCharABCWidthsA` 并转发至 `GetGlyphOutlineW` / `GetCharABCWidthsW`。
  - 同步替换 `live.lpb`、系统 `.lsb`、`save.dat`（`StatusFontName`）及 PE 内默认回退字体（如 `ＭＳ ゴシック`）；修改 PE 内 Delphi `AnsiString`（`[refcnt=-1][u32 len][bytes\0]`）时必须同步更新长度前缀。

## 4. LiveMaker 3 中文目录启动报错

部分 LiveMaker 3 构建在任何含非 ASCII 字符的目录路径下启动（包括未修改原版）均会弹出 `Install game again.`：

- **根因**：Delphi 运行库在调用 `FindFirstFileW` / `SetWindowTextW` 前，使用 `DATA` 段中硬编码为 `932` 的全局代码页变量解码 `GetModuleFileNameA` 返回的本地 ANSI 路径。
- **优先修复**：定位 `FindFirstFileW` 与 `MultiByteToWideChar` 调用链，核对全部交叉引用——确认该全局变量仅负责路径与窗口标题的宽窄字符转换后将其由 `932` 改为 `0`（`CP_ACP`）；**另一处负责脚本/封包内 Shift-JIS 字节切分的 `932` 全局变量必须保持不变**。修补后可直接在中文目录启动，且 `SetWindowTextW` 能正常显示 GBK 窗口标题。
- **回退方案**：若目标构建无法安全修补该代码页变量，在启动脚本中用 `subst` 将游戏目录临时挂载到空闲 ASCII 盘符启动，进程退出后自动卸载（无需管理员权限，存档仍落盘在原目录）。

## 5. `.gal` 图像解码与写回

- **强制按分块标志解码**：`Gale105` / `Gale106` / `GaleX200` 启用分块压缩（`BlockWidth > 0 && BlockHeight > 0`）时，像素/Alpha 平面前部含 `nx * ny` 个 `<ii` 块引用项（`-1` 顺序读入原始块、`-2` 复用前序块、`>= 0` 跨帧引用）。当所有分块互不重复时，解压字节数为 `nt * 8 + w * h * bypp`，**大于**逐行扫描大小 `stride * h`。切勿以长度小于 `stride * h` 判断是否分块，须显式判断 `BlockWidth > 0 && BlockHeight > 0` 并断言解包后精确消耗到末尾（`dpos == len(raw)`），否则会出现横条纹花屏。
- **图片文字写回（如姓名牌）**：从零构造 `Gale106` 容器易因遗漏头部标志或尾部字节被引擎静默跳过。优先复用原版同名 `.gal` 的精确头部、Alpha 通道与尾部字节模板，仅替换 RGB 像素块，并在实机引擎内截屏确认。

## 6. 存档容器与非侵入式验收

- **存档格式**：`save.dat` 本身通常也是 `vff` 格式 `LMArchive`，内含 zlib 压缩的 `STATUSSAVEDATA`（含 `StatusFontName` 及 CP932 命名的通关/回想变量数组）；若通过修改回想脚本放开解锁条件（如将 `>= 0` 改为 `>= -1`），须保持命令索引与行号不变。
- **字形与实机渲染验证**：
  - 路线 A 可先用离屏 Windows GDI `GetGlyphOutlineA`（`SHIFTJIS_CHARSET = 0x80` + 私有字体族名）对全部写回唯一字符做零失败检查。
  - LiveMaker 标题与菜单按钮通常轮询硬件光标/前台焦点，后台 `PostMessage` 点击往往无效，且启动含数秒引擎/社团 Logo 淡入。为避免干扰键鼠，可在交付目录临时放置外置入口 `.lsb` 跳转脚本，单进程静音启动并等待开屏结束后截取对话、特殊符号、选项、姓名输入、读档列表（排查 `丂`）、系统菜单与回想页实机画面；在 `finally` 中立即删除临时 `.lsb` 并确认无残留进程。
