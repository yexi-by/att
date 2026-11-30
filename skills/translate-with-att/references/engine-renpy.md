# Ren'Py 游戏本地化参考

在隔离的游戏副本中完成 Ren'Py 提取和部署，通过无状态转换脚本接入 ATT 2.0 `jsonl` 适配器。

## 1. 原生模板与结构定位

确认游戏的 Ren'Py 版本、实际游戏目录及 `.rpy`、`.rpyc`、`.rpa` 分布，使用该游戏自带引擎或兼容 SDK 处理。原生对话翻译块和菜单/字符串表是两类主要来源（模板生成方式见 [Ren'Py 翻译文档](https://www.renpy.org/doc/html/translation.html#generating-translation-files)）：

- **对话翻译块**：保留翻译块身份、说话者、属性、`voice` 等非正文结构。空目标模板从对应源节点或源注释恢复原文。
- **字符串表**：保留 `old` 的准确值和上下文标签（如 `{#...}`），将 ATT 2.0 写回结果填入 `new`，不修改作为查找键的 `old`。
- **语法解析**：使用词法或语法解析处理转义、引号、相邻字符串、多行值和注释，不对 `.rpy` 做无边界全文替换。
- **共享字符串**：相同源字符串在原生字符串表中共享查找结果。若不同场景需要不同译法，先确认显示位置是否支持 [Ren'Py 上下文标签](https://www.renpy.org/doc/html/translation.html#menu-and-string-translations)；确实共用同一查找键时统一译法，避免反向转换按遍历顺序互相覆盖。

## 2. 模板之外的界面与占位符

原生生成器默认识别菜单及 `_()` 标记的字符串（见 [Ren'Py 字符串翻译函数](https://www.renpy.org/doc/html/translation.html)）。以下位置常不在原生模板中，需从显示调用反查：

- `screen` 中的 `text` / `textbutton`；
- 脚本中的 `show text`、`Text(...)`；
- 角色名定义、Python 动态拼接字符串及自定义显示组件。

对缺少翻译查找接入的硬编码显示文本，可在保持游戏逻辑（变量、资源路径、按钮 `action`、比较键不变）的前提下补充 `_()` 标记或接入字符串表。

- **JSONL 分组与续提取**：沿实际剧情将连续对话块、旁白与菜单选项归入完整语境 Group；补提取新来源时更新输入 JSONL 后重跑 `att extract`（按 `(scope_key, group_key, unit_key)` 匹配，保留未变 `source_hash` 的译文与 `patched` 定稿）。
- **占位符与标签**：在 `placeholders.toml`（`version = 2`）中保护 `[...]` 插值、`{...}` 文本标签及 `[[` / `{{` 转义，核对恢复后的标签配对与顺序。

## 3. 编译、字体与独立补丁回退

- **保留孤立 `.rpyc`**：使用匹配引擎执行 [Ren'Py CLI](https://www.renpy.org/doc/html/cli.html#translate) 编译。对包含无源码 `.rpyc` 的游戏，编译前确认保留孤立 `.rpyc`（如 `--keep-orphan-rpyc`），避免丢失必需脚本。同名 `screen` 或 `.rpa` 归档与松散脚本并存时，核对引擎实际加载优先级，移除测试钩子后再交付。
- **字体加载与 `FontGroup`**：核对默认字体、`gui.*_font`、直接样式 `font`、文本 `{font=...}` 标签、`config.font_replacement_map` 和 [FontGroup](https://www.renpy.org/doc/html/text.html#font-groups)（`FontGroup` 采用第一个命中字符范围的字体，可将特殊符号或 emoji 路由到专用字体）。保留用户 `persistent` 偏好并随交付保留字体许可证。
- **独立补丁与孤立 `.rpyc` 卸载陷阱**：Ren'Py 编译 `.rpy` 后会生成同名 `.rpyc`；若卸载时只删除 `.rpy`，残留的孤立 `.rpyc` 仍会被引擎加载（见 [Ren'Py 脚本加载规则](https://www.renpy.org/doc/html/language_basics.html#files)）。因此：
  1. 安装或首次编译前，备份会被覆盖的原版同名文件（含原版 `.rpyc`）；
  2. 卸载流程需同时清理本补丁新增的 `.rpy` 及其生成的 `.rpyc`，并恢复备份的原件，不误删游戏原有的其他 `.rpyc` 或用户存档；
  3. 排除无关本体资源、游戏 EXE、`.att` 数据库、配置、凭据、日志与缓存，并在干净副本上验证安装与卸载恢复。
