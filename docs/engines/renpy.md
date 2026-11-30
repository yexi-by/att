# Ren'Py 客观技术参考

Ren'Py 游戏在隔离副本中提取与部署，通过外部无状态脚本转换为 ATT 2.0 [`jsonl`](../jsonl.md) 进行翻译，再反向写回与编译。

## 1. 引擎加载与原生翻译模板

- 确认游戏的 Ren'Py 版本、实际游戏目录及 `.rpa`、`.rpy`、`.rpyc` 加载优先级，并使用匹配版本的引擎或兼容 SDK 编译。
- **对话翻译块**（参见 [Ren'Py 翻译文档](https://www.renpy.org/doc/html/translation.html#generating-translation-files)）：保留翻译块身份、说话者、属性、`voice` 等非正文结构；空目标模板从对应源节点或源注释恢复原文。
- **字符串表（`old` / `new`）**：保留 `old` 的准确值和上下文标签（如 `{#...}`），将译文写入 `new`，绝不修改作为查找键的 `old`。
- **语法解析与共享字符串**：使用词法或语法解析处理转义、引号、相邻字符串、多行值和注释，不对 `.rpy` 做无边界全文替换。相同源字符串在原生字符串表中共享查找结果；若不同场景需要不同译法，先确认显示位置是否支持上下文标签（`{#...}`），确实共用同一查找键时统一译法以免互相覆盖。

## 2. 模板之外的界面与占位符

原生生成器默认识别菜单及 `_()` 标记的字符串。下列位置常不在原生模板中，需从显示调用反查：

- `screen` 中的 `text` / `textbutton`；
- 脚本中的 `show text`、`Text(...)`；
- 角色名定义、Python 动态拼接字符串及自定义显示组件。

对缺少翻译查找接入的硬编码显示文本，可在保持变量、资源路径、按钮 `action` 与比较键不变的前提下补充 `_()` 标记或接入字符串表。

在 ATT 2.0 `placeholders.toml` 中保护 `[...]` 插值、`{...}` 文本标签及 `[[` / `{{` 转义，并核对恢复后的标签配对与顺序。

## 3. 编译、字体与独立补丁回退

- **保留孤立 `.rpyc`**：对包含无源码 `.rpyc` 的游戏，使用匹配 SDK 的 [Ren'Py CLI](https://www.renpy.org/doc/html/cli.html#translate) 编译前确认启用 `--keep-orphan-rpyc` 等保留机制，避免丢失必需脚本。
- **字体加载与 `FontGroup`**：排查缺字时核对默认字体、`gui.*_font`、样式 `font`、`{font=...}` 标签、`config.font_replacement_map` 与 `FontGroup`（[FontGroup](https://www.renpy.org/doc/html/text.html#font-groups) 采用第一个命中字符范围的字体，可将特殊符号或 emoji 路由到独立字体），同时保留用户的 `persistent` 偏好。
- **独立补丁与孤立 `.rpyc` 卸载陷阱**：Ren'Py 编译 `.rpy` 后会生成同名 `.rpyc`；若卸载补丁时只删除 `.rpy`，残留的孤立 `.rpyc` 仍会被引擎优先加载（参见 [Ren'Py 脚本加载规则](https://www.renpy.org/doc/html/language_basics.html#files)）。打包独立补丁时应备份将被覆盖的原版文件（含原版 `.rpyc`），并在卸载流程中同步清理新增 `.rpy` 及编译生成的 `.rpyc`、恢复原件。
