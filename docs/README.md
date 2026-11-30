# ATT 2.0 文档中心

本目录提供 ATT 2.0（`att`）的完整接口契约、内核规格、规则示例及剥离流程杂质的客观游戏引擎技术参考。

## 推荐阅读顺序

1. **总览与核心契约**：[架构与 CLI 契约](architecture-and-cli.md) — 5 阶段工作流、`Scope -> Group -> Unit` IR、6 表 SQLite 与状态机、8 个子命令、JSON 信封、`att.toml` 及 `query`/`patch` 接口。
2. **翻译、占位符与排版**：[翻译与排版内核](translation-kernel.md) — Structured Outputs 与降级修复、短语义占位符（`⟪...⟫`）与 `placeholders.toml` v2、TaskBlock 与滑窗、Prompt Caching、三级自愈、语言准入与 `review_flags`、`symbol_repair`、`text_layout` 与 `layout-rules.toml` v2。
3. **适配器契约与规则**：
   - RPG Maker MV / MZ：[提取与写回规格](rpg-maker/extraction.md)、[规则文件与内建控制符](rpg-maker/rules.md)、[2.0 配置与语料示例](rpg-maker/examples/README.md)
   - 外部引擎 JSONL：[JSONL 适配器契约](jsonl.md)、[JSONL 示例集](jsonl/examples/README.md)
4. **字体与运行验收**：[NW.js 运行观察与字体工具指南](guides/nwjs-font-tools.md)
5. **分引擎客观技术参考**：[游戏引擎技术参考索引](engines/README.md)（覆盖 RPG Maker 菜单/渲染/大型插件工程、VX Ace、Ren'Py、Kirikiri/KAG/TJS、Bakin、WOLF、TyranoScript/ASAR、Unity/Naninovel/TMP、RealLive 与 Escude）

## 相关仓库入口

- [仓库 README](../README.md)
- [工程与本地化规范](../AGENTS.md)
- [配置模板](../att.example.toml)
- [翻译提示词系统规范](../prompts/translation/system.md)
- [Agent 翻译技能](../skills/translate-with-att/SKILL.md)
