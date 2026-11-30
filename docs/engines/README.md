# 游戏引擎客观技术参考索引

本目录汇总从真实本地化工程提纯的游戏引擎数据结构、控制符拓扑、运行时显示消费者与封包陷阱，供配置 RPG Maker MV/MZ 规则或编写外部 `jsonl` 无状态转换脚本时查阅。

## RPG Maker MV / MZ 专题

- [RPG Maker 命令名称的真实消费者](rpg-maker-menu-consumers.md)：`makeCommandList` / `addCommand` 回溯、备注协议槽拆分与图片按钮排查
- [RPG Maker 动态消息的最终显示消费者](rpg-maker-rendered-messages.md)：`Game_Message.add -> Window_Message.startMessage -> Bitmap.drawText` 拦截点、子类覆写与 `ATT_NamePlate.js`
- [大型、插件密集的 RPG Maker MV 工程经验](rpg-maker-plugin-heavy-mv.md)：混合插件参数甄别、内联 `\N<...>` 姓名控制码、多源字面量偏移合并与高频 `review_flags` 排查

## 外部引擎专题（配合 `jsonl` 适配器）

- [RPG Maker VX Ace / RGSS3](rpg-maker-vx-ace.md)：Ruby 1.9.2 运行时约束、Marshal 无损往返、`Scripts.rvdata2`、`Font.exist?`、`Game.ini` 编码与 `Bitmap#text_size` 排版
- [Ren'Py](renpy.md)：`.rpa`/`.rpy`/`.rpyc` 加载顺序、原生对话块与 `old`/`new` 字符串表、`[--keep-orphan-rpyc]`、孤立 `.rpyc` 卸载陷阱与 `FontGroup`
- [Kirikiri / KAG / TJS](kirikiri-kag-tjs.md)：`.ks`/`.tjs` 解析、`archive.xp3>member.ks` 限定路径、KAG `[[` 转义与 TJS2 空键 `PropGet` 陷阱
- [RPG Developer Bakin](bakin.md)：`data.rbpack` 无损往返、`initialize(catalog)` 防丢子文件夹、`\$[key]` 命名变量、`GameSettings.name`、`bakinplayer.pak` 与 boxed `Vector2`
- [WOLF RPG Editor](wolf-rpg.md)：条件对话字段、单元格内嵌脚本、数据库按名查找 `-1` 陷阱、Backlog 双写、Picture 清除与 `\cdb[]`/`\cself[]`/`\udb[]`
- [TyranoScript / Electron ASAR](tyrano-electron-asar.md)：`glink.text`/`ptext.text`、`tb_start_text` 标记、UTF-16/UTF-8 偏移、ASAR Pickle 对齐与 Integrity 哈希校验
- [Unity / Naninovel / TextMeshPro](unity-naninovel-tmp.md)：`.nani`/UI Toolkit/`[ManagedText]` 与 `.cctor` 缓存陷阱、`as` 显示名与 ID、Addressables CRC、`Player.log` TMP 缺字、TypeTree 与 `m_FileID`
- [RealLive](reallive.md)：`【姓名键】` 引号外控制段、`#NAMAE` 参数段、编码映射与 SEEN 跳转偏移重定位
- [Escude](escude.md)：`ESC-ARC2` ANSI 二分查找排序一致、Shift-JIS 自绘字库格位映射与原生窗口接口
