# pi-rust vs TS 全模块对照审计（2026-10-17）

方法：按 TS 包逐模块读代码、grep 符号，不采信旧文档的百分比。"full" 表示按符号名与关键文件没有发现缺口，
不等于逐行为等价；未运行 TS/Rust 测试。测试数为 grep 估算（Rust 宏生成的用例会被低估）。

## 1. 包级对应

| TS 包 | Rust crate | 对应度 | 备注 |
|---|---|---|---|
| ai | pi-ai (+pi-protocol) | 高 | provider 逻辑在 Rust 里是一个 provider 一个文件，不是 1:1 文件映射 |
| agent | pi-agent-core | 中 | 缺 AgentConfig 的 transform/convert/getApiKey/onPayload 钩子、proxy、默认 stream fn |
| tui | pi-tui | 中 | 架构不同（ratatui），功能面基本覆盖，细节行为未证明 |
| coding-agent | pi-coding-agent + pi-session/client/server | 高 | 无 P0；无统一 AgentSession |
| coding-agent 扩展层 | pi-extensions（嵌入 QuickJS 直接跑 TS 扩展）+ pi-native-loader | 高 | 79/80 个官方示例可加载 |
| env | pi-env | 全 | |
| telemetry | pi-telemetry | 全 | |
| evals | pi-evals | 中高 | 缺可运行的 coding-agent harness |
| codemode | pi-codemode | 引擎全，集成缺 | wasm/cloudflare 为有意跳过 |
| mcp | pi-coding-agent/src/mcp | 高 | 测试 11 vs 44 |
| durable | pi-durable | 中 | session/storage/env 全；harness 进行中（他人未提交）；tools/images/search/codemode 无 |
| chord | pi-chord | 低 | 只移植了旧 facet/service 模型 + delta/context/json/state |

## 2. 关键差距

P0
- chord 重写版未移植：contract/object/cell/cluster/connection/link/remote/manager/reload/schema/output/publish/declare/websocket/wire/ChordError。体量为项目级，需先决定移植还是声明冻结。
- durable harness 的 view/events/task-graph/watch 缺失，且依赖 chord replicated state（他人进行中）。
- pi-ai：Bedrock 凭证链（profile/SSO/AssumeRole/ECS/IMDS）未支持；Codex 仅 SSE 无 WebSocket。

P1
- agent-core：`AgentConfig` 缺 `transformContext` / `convertToLlm` / `getApiKey` / `onPayload` / `sessionId`；缺 `streamProxy`。
- 扩展事件 `provider_stream_event` 有变体和名字，但无生产构造点，`pi.on("provider_stream_event")` 永不触发。
- `CodemodeExtension` 已实现但未注册进 agent，MCP `codemode` 暴露模式回退为 deferred；嵌套调用不经过 agent 循环（校验/hook/权限）。
- session 文件无"重写为 v3"的迁移步骤；安装遥测 ping 与 `PI_TELEMETRY` 未实现；4 个设置键无同名项（anthropicExtraUsage、inlineBudget、timeoutMs、websocketConnectTimeoutMs）。
- pi-tui：`ProgramStatus` 缺失；overlay/stdin-buffer/keys 测试深度远低于 TS（约 9/70、6/66、8/61）。
- pi-ai：constrained sampling、classifier 系列、Cloudflare AI binding、legacy API 别名、Anthropic federation 缺失。
- 主题 fs.watch 热重载缺失；无示例扩展的端到端行为测试（只有加载测试）。

P2
- durable tools/tool-search/images/search 层、chord delta 的 immutable-trusted/revision-validator、faux provider 能力（131 vs 727 行）、Windows 终端测试、agent e2e、`ts_api_parity` 仅结构校验、装饰组件（armin/pi-logo 等）。

有意不同（不算缺口）：wasm/cloudflare 目标、Node SQLite 门面、`jiti` 加载、`find`/`grep` 用进程内 crate 而非 fd/rg、Rust 独有的 rpc/yolo/storage/server/client/native 扩展。

## 3. 计划

| 序 | 项 | 范围 | 状态 |
|---|---|---|---|
| 1 | provider_stream_event 构造点 | pi-ai 流选项 + 各 provider 解析器 | 未做：TS 里是 pi-ai 的原始 SSE 回调，需改每个 provider，非小改动 |
| 2 | codemode 接入 agent（含嵌套调用走权限） | pi-coding-agent | 本轮评估 |
| 3 | agent-core 钩子 transformContext/getApiKey | pi-agent-core | 待定 |
| 4 | ProgramStatus（OSC 7501 编码与回复识别，6 个测试） | pi-tui `terminal/program_status.rs` | 已完成；interactive 模式的 reporter 接线未做 |
| 5 | chord 重写 | pi-chord `runtime/` | 基础层已移植并验证（errors/schema/contract/wire/publish/registry/types/cell/link/output，73 个测试，契约指纹与 TS 逐字节一致）；object/host（本地部分，12 个集成测试）已做；connection/remote/reload/cluster 未做，见 `CHORD_PORT.md`。durable harness 仍等其他会话提交 |
| 6 | Bedrock 凭证链、Codex WebSocket | pi-ai | 独立大项 |
| 7 | 测试补齐：tui overlay/stdin/keys、mcp、provider 回归 | 多处 | 持续 |

pi-durable 与 pi-chord 目前有其他会话的未提交修改，本轮不触碰。
