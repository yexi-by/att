# ATT 2.1.0

ATT 2.1.0 将全量 LLM 协议交互统一重构为通用工具通道结构化请求范式，在零厂商特判的前提下显著提升 `att translate`、`att mine` 与 `att status --check-llm` 在各类 OpenAI 兼容网关及审核链路下的稳定性与通过率。

## 核心变更

- **统一工具通道结构化传输（`chat_completions` & `responses`）**：
  - 所有翻译、挖掘与连通性探测请求统一采用 `read_batch`（工具返回承载批次载荷）+ `submit_result`（函数调用参数承载目标 JSON Schema）协议形态，不再将大批次源文本直接暴露于普通 `user` 文本或流式助手纯文本中；
  - `chat_completions` 使用 `system` + 固定引导 `user` + 合成 `assistant.tool_calls(read_batch)` + `role: "tool"` 与 `tools` 声明；`responses` 对称映射为 `developer` + 固定引导 `user` + `function_call` + `function_call_output` 与扁平 `tools` 声明；
  - 静态前缀与固定引导轮次保持字节一致，继续完整命中 Prompt Caching；默认不强锁 `tool_choice`，避免与原生 `reasoning_effort` / 思考模式冲突。
- **流式与非流式工具响应解析及平滑兜底**：
  - SSE 与非流式解析同时支持 Chat Completions `tool_calls`、Responses API `function_call_arguments.delta/done` / `output_item.done` 及跨块多字节 UTF-8 拼接，并保留纯文本 JSON 兜底解析；
  - 将 `tool_calls` / `tool_use` / `function_call` 纳入 `healing` 正常 `finish_reason` 判定，避免误打 `abnormal_finish_reason` 审校标记；
  - `strict` 模式默认对工具声明 `strict: true`，若端点返回 HTTP 400 拒绝该字段则自动降级为标准工具 Schema 并立即重试；`repair_fallback` 模式支持工具 Schema 遇 HTTP 400 自动降级至纯文本 Schema 提示并启用 `att-json-repair`。
- **提示词与文档同步**：更新翻译与挖掘提示词、示例、内核规格文档及全套协议/管线/挖掘自动化测试；同时包含 `v2.0.0` 之后的 LiveMaker 引擎技术参考与文档完善。

发行包为 Windows x64 静态 Release（`att-v2.1.0-windows-x64.zip` 与 `SHA256SUMS.txt`），零 VC++ 运行库依赖，版本号 `2.1.0`。配置与数据库格式与 `2.0.0` 完全兼容，可直接平滑升级。
