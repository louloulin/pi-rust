# pi-rust 与 TS pi v1.3.0 完全兼容开发计划

日期: 2026-10-17
基线: 上游 TS pi v1.3.0 (`packages/`), pi-rust 分支 `feature/pi.rs20260929`
依据: 对当前代码的只读逐项对比。四份原始审计报告位于 `/tmp/parity2/` (core/part1-3, modes, ai_ext), 不在仓库内。
可信度: 全部结论来自读代码, 未运行对比。标注"需核对"的条目尚未验证。

## 1. 现状

没有整体不可用的问题。已对齐的部分:

- 会话格式 JSONL v3 (头、树、11 种 entry、`context_edit`、label、未知字段透传)。
- 41 个扩展事件及各上下文成员、RPC 的 37 个命令和 9 个 `extension_ui` 方法、24 个内置斜杠命令。
- `app.*` / `tui.*` 按键 id (含 59 个旧名重命名)、设置 id、56 个主题 token、7 个工具的 schema 与截断限制。
- 设置合并规则、迁移、目录锁; 模型目录 (1614 个模型, 41 个 provider)。
- skill 校验、prompt 模板替换、上下文文件发现、信任选项文案。

## 2. P0: 互操作性阻塞项

| # | 项 | 现象 | 位置 |
|---|---|---|---|
| 1 | `models.json` | 只读 `baseUrl`、`api` 和基础字段; 忽略 `apiKey`、`headers`、`authHeader`、`modelOverrides`、`reasoning`、`cost`、`compat`; 缺 `contextWindow`/`maxTokens` 会使整个文件失败; 不支持 JSON 注释 | `pi-ai` model config 加载 |
| 2 | `!command` 取值 | 故意不执行 `auth.json`/`models.json`/headers 中的 `!cmd`, 字面串被当成密钥发送; TS 执行(10 秒超时, 缓存) | `pi-ai/src/auth/file_store.rs:370` |
| 3 | 系统提示词 | Rust 为旧的平铺文本; TS 为 XML 分段, 带 `forceSystemPrompt`、分段更新、额外文档 | `pi-coding-agent` system prompt |
| 4 | 包管理器 | 只解析 extensions; 包内 skills/prompts/themes 不加载; 无包过滤; manifest 只读 `pi.extensions`; 资源加载器不取包资源 | `packages/manager.rs`, resource loader |
| 5 | `trust.json` | Rust 可写对象形式记录, TS 读到会抛错 | trust 存储 |
| 6 | 无统一 `AgentSession` | auto-compact、retry、队列、bash 记录在 interactive/rpc/print 三处各一份且已分叉; RPC 不传 retry、不触发扩展事件; print 无自动压缩 | `interactive/`, `rpc/`, `print_mode.rs` |

## 3. 分阶段计划

### 阶段 1: 兼容性 P0 (约 1-2 周)

1. 重写 `models.json` 加载器: 完整字段、宽松 schema、注释支持; 实现 `!cmd` 执行(10 秒超时、结果缓存)。
2. `trust.json` 只写 TS 可读形状, 读取时兼容两种。
3. 系统提示词改 XML 分段, 加 `forceSystemPrompt` 与分段更新。
4. 包管理器: 从 manifest 加载 skills/prompts/themes, 加包过滤、`-e` 临时安装、更新检查、npm 版本范围。
5. 抽取共享 `AgentSession` (压缩、重试、队列、bash 记录、扩展事件), 三个模式共用。这是阶段 2 的前提, 工作量最大。

验收: TS 与 Rust 互读对方写出的 `models.json`、`trust.json`、`settings.json`、会话 JSONL 无报错; 同一包在两边加载出相同资源集合。

### 阶段 2: 行为一致 (约 2 周)

1. 压缩补全: 请求前预压缩; overflow 后"移除失败消息、压缩、重试一次"; 压缩后续跑队列; `explicitOverflow`、`isRecoverableLength`、`estimateProjectedContextTokens`; 改用 `firstKeptEntryId`。
2. print 模式在 `stopReason` 为 error/aborted/length 时退出码为 1 (需核对现状)。
3. RPC: `get_session_stats` 的 cost 与 `contextUsage`; `switch_session` 后保留 usage; `bashExecution.timestamp` 改数字; bash 应用 `shellCommandPrefix`/`shellPath`; `bash_execution_update`; streaming 期间延迟写入会话。
4. 缺失模块: cache-warmer、cache-stats、crash-log、nested-tool-calls、usage-totals。
5. `/bug` 交互接线(底层逻辑已在 `commands/bug.rs`): 描述输入、三个确认对话框、模型摘要、loader。
6. 旧版本会话读取时回写迁移并转换 `firstKeptEntryIndex`; `write_branch` 重映射 `firstKeptEntryId`; 删除死代码 `session_log.rs`。
7. `enabledModels` 的 glob 与 `:level` 后缀在交互模式生效; 更新 `defaultModelPerProvider` (openai-codex、nvidia、xai、fireworks、together、opencode-go 不同, meta 缺失); detached HEAD 显示 `detached`。
8. 资源细节: skill 忽略规则改用 `.ignore`/`.fdignore` 并支持非 git 目录; `sourceInfo` 与结构化冲突诊断; prompt 模板保留带引号空串并上报读取/解析错误; `project_trust` 扩展钩子与上级目录信任继承; JSONL 导出头部与分支处理; `output-guard`。

### 阶段 3: ai 与扩展层 (约 2-3 周)

1. 快速项: `pi.getSettings`; Azure provider id 别名 `azure`; MCP 注册面; provider attribution headers。
2. `StreamOptions` 补 `transport`、`onPayload`、`env`、`fetch`、`timeoutMs`、`samplingParams`、`metadata`、`telemetryContext`。
3. `tool_execution_*` 事件加 `parentToolCallId`; 随后 `ctx.tools`/`ctx.executeTool`、`registerToolRenderer`。
4. 虚拟模型 (`registerVirtualModel`/`unregisterVirtualModel`)、远程目录刷新与 `models-store.json`、`websocketConnectTimeoutMs`。
5. classifier API 与 `CLASSIFIER_MODELS`、`typesafe` provider; `ProviderConfig` 的 `classifiers`/`promptCache`/`images`/`route`。
6. Codex WebSocket 传输; `CohereV2` 适配器。
7. 原生 `AssistantMessageEvent` 补 `*_start`/`*_end` 与 `partial` (目前仅在 `ext_bridge.rs` 转换)。
8. 扩展覆盖基线: 将 `extension_api_coverage_baseline.json` 从手选的 26 个 `pi.*` 成员扩展为 TS `types.ts` 的完整成员, 避免缺口再被隐藏。

### 阶段 4: 大块功能与收尾 (约 3 周以上)

1. `codemode` 包、内置 codemode 扩展、`codemode.*` 设置、llama.cpp 内置扩展。
2. `durable`、`env` 的 Rust 对应物 (TS coding-agent 不依赖它们, 优先级低)。
3. `evals` 补 CLI、docker、报告与四个套件; `chord` 补核心层以外部分。
4. `/share` 的 Radius 客户端 (目前仅 gist)。
5. OSC 9;4 终端进度条 (`terminalProgress` 设置已存在但不输出)。
6. 导出模板同步: `template.js`/`template.css` 约 165 行差异 (`context_edit`、H 键隐藏自定义消息、`aria-pressed`、read 行范围格式、`nestedCalls`)。
7. `editorPaddingX`、`outputPad`、`markdown.mermaid` 的实际生效。
8. `pi-tui` 自定义组件映射 (ratatui + `ts_compat.rs` 无法一一对应 TS 组件), 影响扩展 UI 兼容, 工作量大。
9. P2: `/arminsayshi`、`/dementedelves` 彩蛋与 3D logo、`--help` 差异、auth 锁目录形式、编程用 bash 输出 schema、多余的两个按键 id。

## 4. 验证方式

- 每阶段结束用本地 mock Anthropic SSE 服务器 + pty 驱动做端到端运行, 覆盖 print/json/rpc/interactive。
- 同一批脚本分别跑 TS 与 Rust, 比对会话 JSONL、RPC 输出、`-p --mode json` 事件流。
- 待核对项: `xhigh`/`max` 思考级别解析、JSON 事件(`session_before_*`、`session_compact*`、`summarization_retry_*`、`model_select`、`bash_execution_update`)是否输出、视觉渲染并排对比、`collectEntriesForBranchSummary`/`isReplayable`、`exec.ts` 超时与被杀行为。
- 静态检查: `cargo check --workspace --all-targets`。运行 Rust 测试需先更新约 300 条过时断言, 待用户批准。

## 5. 待决事项

1. 是否按阶段 1 顺序开工, 或先抽取 `AgentSession`。
2. 是否允许更新过时测试断言并运行 Rust 测试。
3. print 模式默认权限门禁: 保留 Rust 独有行为, 还是对齐 TS。
4. 是否删除 `pi-extensions` 约 6.5k 行测试专用死代码及孤立的 `pi-server`、`pi-client`、`pi-protocol::rpc` (未批准前不动)。
5. 真实模型验证需要有额度的 key。
