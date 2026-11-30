# 大型、插件密集的 RPG Maker MV 工程经验

整理数万翻译单元、多插件 MV 项目中常见的混合插件参数、内联姓名控制码、同文件组合写回和批量审校处理方法。

## 1. 插件参数混合玩家文字与协议值

同一嵌套插件参数或自定义 JSON 文件中，界面标题、说明常与内部编号、资源路径并存：

1. 先运行 `uv run python scripts/inspect_rpg_maker.py --game-dir <ORIG_GAME_DIR> --emit-rules-seed .\extract-rules.seed.toml --json` 获取候选结构，再核对各字段在插件源码中实际由哪些读取、绘制或查找操作使用。
2. 确认属于纯显示文本的参数通过 [`extract-rules.toml`](../rpg-maker/rules.md#3-extract-rulestoml-v2扩展提取规则) 精确提取，内部键、开关名与资源路径一律排除；需要复杂动态拆分的结构交给外部脚本转换为 [`jsonl`](../jsonl.md)。

## 2. 姓名藏在内联控制码中

原文含 `\N<...>`、`\NC<...>` 等内联姓名控制码时：

1. 追踪活动消息插件的解析逻辑，确认尖括号内确为显示姓名。
2. 若首行模式固定，优先在 [`mv-dialogue.toml`](../rpg-maker/rules.md#2-mv-dialoguetoml-v2mv-对话姓名投影) 中编写 `(?<speaker>...)` 规则投影为独立 `speaker` Unit；若出现在正文中部或其它字段，在 [`placeholders.toml`](../translation-kernel.md#22-placeholderstoml-v2-契约) 中编写含 `(?<text>...)` 的包装规则，生成成对 `⟪wN⟫...⟪/wN⟫` 以冻结前后外壳并开放内部姓名翻译。

## 3. 组合写回后字面量位置变化

当原生 `rpg_maker` 写回与自定义 JS 源码字面量替换作用于同一文件（或同一脚本集合）的不同位置时，前序译文长度变化会改变后续字面量的绝对字符偏移：

- 合并时结合文件、AST 字面量位置、原文、引号和上下文唯一确定替换点，按固定顺序合入隔离副本，并校验最终 JSON 或 JavaScript 语法。

## 4. 高体量工程的 `review_flags` 排查

运行 `att translate` 后，使用 `att query` 集中排查 `rejected` 与各类非阻断审校标记：

```powershell
att query --status rejected --before 2 --after 2 --json
att query --flag source_residual --before 2 --after 2 --json
```

- 区分合理保留的拟声词/专名、误提取的协议值与真实漏译；
- 确认为误提取的协议值应修订 `extract-rules.toml` 后重新 `att extract`；需人工修正或补译的正文通过 `att patch` 原子提交。
