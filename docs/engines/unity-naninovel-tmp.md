# Unity / Naninovel / TextMeshPro 客观技术参考

适用于 Unity 游戏（含 Naninovel 框架与 TextMeshPro 字体渲染）通过外部无状态脚本接入 ATT 2.0 [`jsonl`](../jsonl.md) 的场景。

## 1. 定位多源显示消费者

同一 Unity 游戏常混合使用 Naninovel 脚本（`.nani`）、`TextAsset`、`MonoBehaviour` 序列化字段、UI Toolkit `VisualTreeAsset`、TextMeshPro（TMP）、图片纹理和托管程序集（`Assembly-CSharp.dll`）硬编码字符串：

- 遇到漏翻时，按界面对象反查数据来源、注册赋值路径和最终显示调用。
- UI Toolkit 界面需同时检查序列化属性与运行时代码中的 `Label.text` / 按钮赋值覆盖。
- 核对语言管理器与设置界面的语言标识，确认引擎语言与自定义 UI 使用相同的语言切换恢复逻辑。

## 2. 托管缓存排查

- **ManagedText 绑定**：Naninovel 的 [Managed Text](https://naninovel.com/guide/managed-text#managed-text-variables) 通过带 `[ManagedText]` 属性的静态字符串字段或 `ManagedTextProvider` 组件更新文本。若资源已译而界面未变，检查目标类型是否已注册、资源路径是否被加载，以及语言切换后 UI 是否重新读取了该字段。
- **静态构造函数（`.cctor`）早期缓存**：在 Mono / IL2CPP 程序集中，若某个类的 `.cctor` 在启动时已将静态字段的原文复制到了静态数组或字典中，后续再由语言管理器更新静态字段将不会刷新已缓存的集合。需修改读取方法直接访问最新字段，或在字段更新后同步刷新缓存。

## 3. Naninovel 脚本、姓名与资源实例

- **保留脚本与表达式结构**：保护命令名、参数名、内部标识、插值及富文本外壳，只提取可见参数文本。例如官方 [Name Labels](https://naninovel.com/guide/characters#name-labels) 中 `as` 参数的显示姓名可本地化，而角色 ID、玩家自定义姓名变量和存档记录键必须保持原值。
- **有效资源实例与容器校验**：同名资源可能同时存在于松散文件、`sharedassets` 和 Addressables bundle 中，需沿实际加载链路定位生效的资产实例。修改 bundle 后，若目标构建的 Addressables catalog 校验文件大小或 CRC，需同步更新 catalog 元数据。

## 4. TextMeshPro（TMP）缺字修复与后备链

当 TMP 文本显示中文方框（缺字）时，按以下链路排查与修复：

1. **从日志与组件定位**：查看 `Player.log`，TMP 缺字警告会直接输出缺失字符的 Unicode 码点、目标 `TMP_FontAsset` 名称及所在文本对象名称；注意区分“字体缺少中文 glyph”与“文本本身仍是 `U+FFFD`”，同时菜单、标题和特效字可能各自使用不同的 `TMP_FontAsset` 与材质预设。
2. **检查后备字体链**（参见 [TMP_FontAsset](https://docs.unity3d.com/Packages/com.unity.textmeshpro@3.0/api/TMPro.TMP_FontAsset.html) 与 [TMP_Settings](https://docs.unity3d.com/Packages/com.unity.textmeshpro@3.0/api/TMPro.TMP_Settings.html)）：
   - 检查目标字体的 `fallbackFontAssetTable`、全局 `TMP_Settings` 与内置中文字体资产；
   - **静态 vs 动态字体**：静态 TMP 字体检查 `characterTable`、`glyphTable` 与图集纹理；动态 TMP 字体检查 `atlasPopulationMode`、`sourceFontFile` 字符覆盖及动态图集尺寸；关注 `matchMaterialPreset` 的描边、阴影与行高一致性。
3. **静态资产修补（UnityPy）**：
   - 不含完整 MonoBehaviour 类型树时恢复 TypeTree（Mono 构建读取 `Managed/` 程序集，Windows IL2CPP 使用 `GameAssembly.dll` + `global-metadata.dat`，参见 [TypeTreeGenerator](https://github.com/K0lb3/UnityPy/blob/master/UnityPy/helpers/TypeTreeGenerator.py)）；
   - 大型 bundle 先用 `parse_monobehaviour_head()` 筛选目标组件；
   - **`m_FileID` 局部索引**：`m_FileID` 是当前资产文件 `externals` 表的局部索引，跨文件引用必须核对当前文件外部引用表；修改后重新打开校验引用有效性。
4. **运行时字体插件（BepInEx）**：按 Unity 版本、Mono/IL2CPP 与加载器版本，在 TMP 初始化前将中文字体资产加入 `fallbackFontAssetTable`（防重与防循环）；晚于首屏加载的 bundle 需按需挂载并触发已显示文本的 `SetAllDirty()`。
