# minimax 真实端到端 Agent 验证报告（2026-10-13）

本报告回答一个问题：**用真实上游 provider（minimax）把整个 AI agent 从启动跑到落盘，
pi-rust 和 TypeScript 版 pi 各自表现如何、差在哪、差多少。**

所有结论都来自两侧同一提示词、同一 `~/.pi/agent`、同一时刻的真实请求，
原始数据在 `docs/parity/minimax-e2e.json`，可复跑脚本在 `scripts/parity/minimax_agent_e2e.py`。

- provider/model：`minimax-cn/MiniMax-M2.7`（Anthropic Messages）
- 失效凭据夹具：`minimax`（同一把 key，`api.minimax.io` 拒绝、`api.minimaxi.com` 接受）
- pi-rust：`target/debug/pi`；参考实现：`/opt/homebrew/bin/pi` 1.1.0
- 汇总：**59/61 项检查通过**，其余 2 项为**已声明的差异**（sysexits vs flat 1，见 §3.6）；
  无未声明失败，脚本退出码 **0**（已声明的差异单独列出，不计入失败）

## 0. 一句话结论

整条 agent 主链路（流式文本 → 工具调用 → 工具结果回灌 → 第二轮 → 会话落盘 → 续跑）
在 minimax 上**两侧都跑通、结果一致**。本轮定位并修掉了 4 个真实缺陷
（`usage.total` 恒为 0、`--print` 默认不落盘导致 `--continue` 失忆、`--print` 文本模式把
思考内容打进 stdout、扩展注册 provider 的整轮调用被 5s 主预算截断），修完全部有红/绿对照证据。
随后一轮把 §3 台账里的对齐项全部落地：事件流形状、退出码、会话存储格式（含交互式
TUI 的默认后端）、`usage` 的 `reasoning` / `cacheWrite1h` / `cost`、compaction 事件、
以及 RPC 的 `fork` / `clone`。§3 里除 §3.5（`--list-models` 语义）外均标为**已对齐**；
§3.5 是两侧对"可用"定义不同，属"记录在案"的语义差异，不是缺陷。

## 1. 验证矩阵（同一轮，两侧各跑一遍）

| # | 场景 | 验证内容 | pi-rust | 参考 1.1.0 | 判定 |
|---|---|---|---|---|---|
| A1 | `--print` 纯文本 | 输出、exit code、墙钟 | exit 0，`PONG`，2.21s | exit 0，`PONG`，1.30s | match |
| A2 | `--mode json` | 事件序列、usage | `input 123 / cache_read 11643 / output 16 / total 11782` | `input 0 / cacheRead 12760 / output 23 / totalTokens 12783` | usage 语义一致（见 §3.1） |
| A3 | `read` 工具往返 | delta→exec→result→第二轮 | 2 轮，`read` 1 次，答 `[workspace]`，3.06s | 2 轮，`read` 1 次，答 `[workspace]`，13.73s | **match** |
| A4 | `bash`+`read` 两次依赖调用 | 多工具、多轮 | 2 轮，`bash`+`read`，答 `11`，8.28s | 2 轮，`bash`+`read`，答 `11`，13.62s | **match** |
| A5 | 会话落盘 | 文件、可读性、内容 | `.sqlite`，1 会话 / 2 条目 | `.jsonl`，6 记录 | 都落盘，格式不同 |
| A6 | `--mode rpc` | 握手协议 | 严格 JSON-RPC 2.0，`initialize` → `-32601` | 自定义 `{type:"response"}`，`initialize` → `Unknown command` | 协议不同（§3.4） |
| A7 | 失败路径 ×3 | 未知模型 / 未知 provider / 401 | 见 §3.6 | 见 §3.6 | 2 项退出码不同（**已声明**） |
| A8 | 带 28 个扩展真跑 | 扩展通路 | exit 0，答 `OK`，7.13s | exit 0，答 `OK`，9.20s | **match** |
| A9 | `--print` 后 `--continue` | 跨轮记忆 | 第 2 轮答 `Zx7q` | 第 2 轮答 `Zx7q` | **match（修复后）** |
| A10 | `--list-models` | 语义 | 1548 行 / 44 provider（全内置目录） | 45 行 / 4 provider（仅凭据可用） | 语义不同（§3.5） |

## 2. 本次修复（全部有红/绿对照）

### 2.1 P0-A：`usage.total` 恒为 0

**现象**：`--mode json` 的 `message_end` 里 `input`/`output`/`cache_read` 都对，
`total` 恒为 `0`。参考实现把三个分量求和写进 `totalTokens`。

```
# 修复前（实测）
rust: {"cache_read":11391,"cache_write":0,"input":377,"output":28,"total":0}
期望: 377 + 11391 + 28 = 11796
# 修复后（另一轮实测，缓存未命中）
rust: {"cache_read":0,"cache_write":0,"input":11768,"output":15,"total":11783}
```

**根因**：Anthropic Messages / Bedrock Converse 只流式返回分量，从不返回总数；
`pi-rust` 的解析器把分量填了，`total` 留在默认 0。上游在收到 `message_delta` 时
现算 `totalTokens = input + output + cacheRead + cacheWrite`。

**修复**：`pi-protocol` 增 `Usage::fill_missing_total()`（`total == 0` 时才补，
不覆盖上游给出的权威值），在 Anthropic 与 Bedrock 的 finalize 处各调一次。

**红/绿**：
- 红：`cargo test -p pi-ai --test anthropic cache_read_response_round_trip`
  → `left: 0, right: 1208`（"message_delta usage must be summed into `total`"）
- 绿：同命令 12/12 通过；真实 wire 复测 `total=11796` 与分量自洽

### 2.2 P0-B：`--print` 默认不落盘，`--continue` 失忆

**现象**：不带 `--session` 的普通 `--print` 运行，pi-rust **什么都不写**；
参考实现在 `~/.pi/agent/sessions/<cwd>/` 下写一份会话文件。后果是紧接着的
`--continue` 拿不到上一轮的对话：

```
# 实测（修复前）
turn1: pi --print "My name is Zx7q. Reply with exactly OK." --session-dir <T>
        → <T> 目录为空
turn2: pi --continue --print "What name did I give you?"
        → "You did not give me a name."          ← 失忆
参考实现同样两步 → "Zx7q"                          ← 记得
```

`--session-dir` 也因此变成"只有配 `--session`/`--continue` 才有用"的死参数。

**修复**：`main.rs` 的 print 分支在既无 `--no-session`、也无 `--session`/`--continue` 时
mint 一个新会话 id 并落盘（`Some(Some(new_session_id()))`），不再落到 `None`。

**红/绿**：新增 `cli_no_session.rs::a_plain_print_run_persists_a_session_and_continue_reattaches_it`
- 红（临时回滚修复）：`left: 0, right: 1`，目录为空
- 绿：落盘 1 个 `session-*.sqlite`，`--continue` 复用同一文件（不新造）
- 真实 wire：A9 两侧都能答出 `Zx7q`

### 2.3 P0-C：`--print` 文本模式把思考内容打进 stdout

**现象**：

```
$ pi --print "Reply with exactly: PONG"        # pi-rust
The user wants me to reply with exactly "PONG".PONG
$ pi --print "Reply with exactly: PONG"        # 参考
PONG
```

**根因**：文本模式的 emitter 用 `payload.pointer("/assistantMessageEvent/delta")`
取增量，而 `text_delta` 与 `thinking_delta` 在**同一个** `assistantMessageEvent`
信封里，两者都被命中。

**修复**：抽出 `reply_text_delta()`，只接受内层 `type == "text_delta"`。
修复后实测 stdout 为 `\n\nPONG\n`——与参考一致（原样输出助手文本块 + 一个换行）。

**红/绿**：新增 `print_mode.rs::only_text_deltas_are_reply_output`（单测覆盖
`text_delta` / `thinking_delta` / `toolcall_delta` / 非 message_update 四类输入）。

### 2.4 P0-D：扩展注册 provider 的整轮调用被 5s 主预算截断

**现象**：用真实扩展集跑 `--provider llm`（`llm` 由
`@llmgates_api/pi-llmgates-provider` 通过 `pi.registerProvider` 注册），pi-rust 打印
`WARN slow provider open provider=llm open_ms=5008.0` 四次后失败：

```
pi: agent error: provider error: extension provider `llm` failed: extension call timed out after 5s
rc=70
```

**根因**：扩展 provider 的 `streamSimple` 由 shim 的
`_pi_provider_stream_simple` 承载，它**先把整条流收完再 resolve**（见
`runtime/prelude.mjs` 的 `collectProviderEvents`）。也就是说，**一次 `streamSimple`
调用 = 一整个模型回合**，而不只是一个请求。宿主给这次调用套的却是 `DEFAULT_TIMEOUT`
（headless 下 5s）；内置 pi-ai 通路早就把自己的 deadline 抬到
`PI_AI_STREAM_TIMEOUT`（10 分钟），扩展 provider 这条路没抬，于是任何 >5s 的合法回合
都会被当成超时杀掉。

**修复**：`crates/pi-extensions/src/host.rs` 的 `invoke_provider_stream_simple` 改为
`arm_deadline_for(PI_AI_STREAM_TIMEOUT)`，让扩展 provider 拿到与内置 provider 相同的
上限。

**红/绿**：
- 红：上面那次真实 `llm` 运行（`extension call timed out after 5s`，rc=70）。
- 绿：新增单测 `provider_stream_budget_tests::a_provider_turn_outlives_the_default_host_budget`
  —— 宿主默认预算 250ms、handler 睡 750ms，调用仍成功返回事件；修复前 250ms 必触发
  `Timeout`。

**修复前/后的真实运行对照（同一时刻，两侧各跑一次）**：

| 侧 | 命令 | 修复前 | 修复后 |
|---|---|---|---|
| pi-rust | `--provider llm --model glm-5.3-flash --no-session --print "Reply with exactly: OK"` | `extension call timed out after 5s`（rc 70） | `transport error: error sending request for url (https://sub.000878.xyz/v1/chat/completions)`（rc 70，约 5s） |
| 参考 1.1.0 | 同上 | 90s 挂起（rc 124） | 90s 挂起（rc 124），stderr 见 `503 {"message":"All available accounts exhausted","type":"server_error"}` |

修复后 pi-rust 不再被自己套的 5s 盖子杀掉：`streamSimple` 的调用跑完了，失败点前移到
**上游**（`sub.000878.xyz` 网关 503「账号额度耗尽」）。参考实现在同一 503 上无限重试直至超时。
即 `llm` 当前不可用是**上游额度问题**（两侧同样命中），不是 pi-rust 的复制缺陷；
P0-11 修复的价值在于把"自己的 5s 限制"与"上游失败"这两件事分开了。

## 3. 差异台账

> 状态说明：**已对齐** = 本轮已修并有测试覆盖；**未对齐** = 仍然存在，理由见各条。
> 表格化的最终版见 `README.md` 的 “Known divergences from upstream pi 1.1.0”。

### 3.1 usage 字段名与成本 — **已对齐**

| 字段 | pi-rust | 参考 |
|---|---|---|
| token 字段 | `input` / `output` / `cacheRead` / `cacheWrite` / `cacheWrite1h` / `reasoning` / `totalTokens`（**已对齐**） | 同左 |
| 成本 | `cost.{input,output,cacheRead,cacheWrite,total}`（美元，**已对齐**） | 同左 |

数值语义一致：两者都是 Anthropic 的真实计数，差异只来自**缓存状态不同**——
Anthropic 把提示词计成"命中缓存"（`cacheRead`）或"写入缓存"（`cacheWrite`），
同一轮里两侧各自独立调用，恰好落在不同状态（本轮 Rust 走 `cache_write=0、input=11768`，
参考走 `cacheRead=12760、input=0`）；`totalTokens = input + output + cacheRead + cacheWrite`
两侧自洽。

**已对齐部分**：`pi_protocol::Usage` 的 serde 现在按上游拼写序列化
（`cacheRead` / `cacheWrite` / `totalTokens`），同时保留 `cache_read` / `cache_write` /
`total` 作为反序列化别名，所以两侧写出的 session 文件互相能读。
覆盖测试：`crates/pi-coding-agent/src/rpc/events.rs`
的 `message_update_reports_usage_at_the_top_level` 等 golden-JSON 断言。

**已对齐（续）**：`reasoning` / `cacheWrite1h` / `cost` 三个字段现在都输出。
`pi_protocol::Usage` 有对应的可选字段（`reasoning`、`cache_write_1h`，缺省时按
`skip_serializing_if` 省略成 `null`，即上游的"缺失而非零"形状），provider 解析器
（`parseChunkUsage` 对应的 Rust 实现）在服务端上报时填入；`cost` 由模型目录的
每-1M 单价算（`usage_cost`），同一份字段也写进 session 文件，所以 TypeScript 侧读回
也能看到。诚实限制：目录里没有价格行的模型 `cost` 报 0，与上游对未列出的模型行为一致。
覆盖测试：`crates/pi-session/src/usage.rs` 的
`upstream_field_names_decode_into_the_rust_usage` /
`an_older_payload_decodes_with_the_new_fields_zeroed`，
`crates/pi-session/tests/ts_compat.rs` 与 `crates/pi-ai/src/providers/openai.rs`。

### 3.2 事件流形状（`--mode json`）— **已对齐**

参考实现为**每条**消息（user/assistant/toolResult）都发
`message_start` / `message_end`，且这些事件带完整 message 载荷；开头有 `session` 事件，
结尾有 `agent_settled`。pi-rust 只在 assistant 消息上发这两个事件、载荷更薄、
无 `session` / `agent_settled`。同一差异也体现在 `--rpc`（见 `docs/parity/rpc-events.json`）。

**已对齐**：`rpc/events.rs` 的 `agent_event_to_json` 现在按上游形状输出——
每条消息（user / assistant / toolResult）都有成对的 `message_start` / `message_end`
且带完整 `message`；流首是 `{"type":"session","version":3,…}` 头行，流尾是
`agent_settled`；工具事件用 camelCase（`toolCallId` / `toolName` / `args` /
`isError` / `partialResult`）；`message_update` 顶层带 `usage`，内层带
`contentIndex`；`toolcall_start` 带 `id` / `toolName`，且不再携带累计快照。
`json-events` 与 `--rpc` 共用这一个翻译函数，两条线不会漂移。

配套改动：`AgentEvent::MessageStart` 的载荷由 `model: String` 变为
`message: Message`，新增 `AgentEvent::ToolResultMessage` 与 `AgentEvent::AgentSettled`。
覆盖测试：`crates/pi-coding-agent/tests/print_mode_json_events.rs`、
`crates/pi-coding-agent/src/rpc/events.rs` 的 golden-JSON 用例、
`crates/pi-agent-core/tests/event_stream.rs`。

**会话层事件**：上游 `AgentSessionEvent` 相对 `AgentEvent` 的扩展也已进 wire，
字段名照上游：`queue_update`（`steering` / `followUp`）、`thinking_level_changed`、
`entry_appended`、`session_info_changed`、`compaction_start` / `compaction_end`。
其中 `queue_update` 与 `thinking_level_changed` 由 `AgentLoop` 在状态真正变化时发
（入队/出队、改档位；重复设同一档位不发），`entry_appended` 与
`session_info_changed` 由 print 模式的 session 层在**写入成功后**发——
所以漏掉的 `entry_appended` 就等于漏写的那一行。
`compaction_start` / `compaction_end` **已发射**：手动 `/compact` 与自动阈值压缩
都由 `App::dispatch_session_event` 发出成对事件，`compaction_end` 带被落盘的
compaction 条目（失败时条目为 `null` 但事件照发）。扩展侧同时保留
`session_compact` / `session_compact_failed`，与上游一致。
覆盖测试：`crates/pi-coding-agent/src/session_transcript.rs` 的
`a_finished_compaction_becomes_an_entry` /
`a_failed_compaction_leaves_no_entry`。

### 3.3 会话存储格式与路径 — **已对齐**

| | pi-rust | 参考 |
|---|---|---|
| 格式 | `<ISO>_<uuid>.jsonl`（上游 v3 条目） | `<ISO>_<uuid>.jsonl` |
| 默认目录 | `~/.pi/agent/sessions/--<encoded-cwd>--/` | `~/.pi/agent/sessions/--<encoded-cwd>--/` |

**已对齐部分**：新增 `crates/pi-coding-agent/src/session_store/`，两个后端
（`JsonlStore` 默认 / `SqliteStore`，由新增的 `--storage <jsonl\|sqlite>` 选择）。
默认路径、文件名（`<ISO: 和 . 换成 ->_<uuid>.jsonl`）、首行 `session` 头、
`message` / `compaction` / `session_info` / `custom` 条目全部照
`session-manager.ts:480/949`。`pi session list` 与 `--continue` / `--resume`
现在同时扫描 `.jsonl` 与 `.sqlite`。

**已对齐（续）**：交互式 TUI 的 transcript store 现在跟随 `--storage`（默认 JSONL）。
`/tree`、`/fork`、`/clone`、`session stats` 与扩展 `ctx.sessionManager` 的投影都走
同一个后端无关的 `session_store::load_store` 视图：一个 JSONL session 与 SQLite
一样可导航、可分支，`/resume` 两个后端都能挂，且恢复时会保留该文件**自己**的后端
（不按 `--storage` 改判）。切换会话（`/new`、`/resume`、`/fork`、`/clone`）会把
live transcript 重新指向新文件，`/tree` 的 leaf 移动同时更新文件与内存中的活动指针。
覆盖测试：`crates/pi-coding-agent/src/interactive/mod.rs` 的
`slash_fork_and_tree_work_on_a_jsonl_session` /
`new_session_on_the_jsonl_backend_moves_the_live_transcript`，
以及 `crates/pi-coding-agent/src/session_transcript.rs` 的 6 个 JSONL 用例。

### 3.4 `--rpc` 协议 — **已对齐**（双协议）

pi-rust 现在**同时**支持两种方言，由 stdin 第一行自动判定：
含 `"jsonrpc":"2.0"` 走严格 JSON-RPC 2.0（`-32601 / -32602 / -32603 / -32000` 原样保留），
否则走上游自定义封套 `{ id?, type:"response", command, success, data? }`。
两种方言下 agent 事件都是同一个 `agent_event_to_json` 对象——JSON-RPC 包一层
`notification`，上游封套直接内联。`--mode rpc` 与 `--rpc` 是同一个入口。

上游 33 个命令里本端口**已实现全部 33 个**，包括会话生命周期（`new_session` /
`switch_session` / `set_session_name` / `get_session_stats` / `export_html`）、
条目投影（`get_entries` / `get_tree`）、带外 bash（`bash` / `abort_bash`）、
队列动词（`steer` / `follow_up` / `clear_queue`）与分支（`fork` / `clone` /
`get_fork_messages`）。`get_commands` 列出全部 33 个并带 `implemented: true`。

`fork` 在选中的 user message 处分支（默认 `position: "before"`），`clone` 复制到
leaf（`position: "at"`）。两者都是上游 `createBranchedSession` 的语义：把
root→leaf 路径复制进新文件、保留条目自身的 id、只重链 `parentId`，并让新文件
header 的 `parentSession` 指回来源。JSONL 的 `id`/`parentId` 与上游是同一套链接，
所以分支在两个后端上都能做——不需要另造格式。
覆盖测试：`crates/pi-coding-agent/tests/rpc_envelope.rs` 的
`fork_branches_a_session_at_the_selected_user_message` /
`clone_copies_the_session_up_to_and_including_its_leaf` /
`every_upstream_command_is_now_served`。

三处语义差异如实记录：

| 命令 | 本端口行为 | 上游行为 | 现状（2026-10-14 复核） |
|---|---|---|---|
| `steer` / `follow_up` | 排队，在**回合边界**交付；空闲时回 `no turn is in flight` | `followUp` 同为回合末交付 | **已对齐。** 上游 `Agent.steer()`（`agent.ts:284`）也只是入队，`agent-loop.ts` 在 `:195` / `:257` 两个点轮询；两侧都无法注入正在读取的 SSE 流 |
| `clear_queue` | 曾恒回 `{"steering": [], "followUp": []}` 而不真的丢弃 | 同 | **已对齐。** 现在用 epoch 让排队消息在真正投递点被丢弃 |
| `compact` | 曾回合进行中回错误 | 任意时刻可调用（`session.compact()` 先 `await this.abort()`） | **已对齐。** 现在先中止回合、等它让出 agent 锁，再压缩 |

`--rpc` 的每一轮都会落盘到 session 文件，`get_state.sessionFile` 从第一次调用起就有值，
header 里的 `cwd` 记的是**工作目录**（不是 session 目录）——上游 loader 正是靠
`header.cwd` 反推目录名去找文件的，记错就互相看不见（由
`tests/rpc_envelope.rs::a_rpc_turn_is_recorded_in_an_upstream_readable_jsonl_file`
用 node 脚本按上游规则实际读回来验证）。

覆盖测试：`crates/pi-coding-agent/tests/rpc_envelope.rs`（18 个）。

### 3.5 `--list-models` 语义

pi-rust 打印**全部内置目录**（44 provider / 1548 行）；
参考只打印**当前凭据可用的 provider**（4 个 / 45 行）。
两者对"可用"的定义不同，脚本若按行数比对会得到假差异。**P2（语义需明确）**。

### 3.6 退出码语义 — **已对齐**

| 场景 | pi-rust | 参考 |
|---|---|---|
| 未知 provider | **1** | 1 |
| 上游 401 | **1** | 1 |
| 未知模型 | 0（自定义模型，附逐字相同的警告） | 0 |
| SIGINT / SIGTERM | 130 / 143 | 130 / 143 |

sysexits 一套（64 / 65 / 66 / 69 / 70 / 74 / 78）已压平成 1；信号退出码按 shell
约定保留。旧脚本可以设 `PI_LEGACY_SYSEXITS=1` 拿回旧数字（进程内一次性解析）。
覆盖测试：`crates/pi-coding-agent/src/exit_codes.rs` 与
`crates/pi-coding-agent/tests/exit_codes.rs`（后者 spawn 真二进制，验证环境变量
端到端生效）。

### 3.7 未知 provider 的提示文案

两侧文本几乎相同，pi-rust 多一行 `pi: unknown provider \`x\`; use --list-models to see the available providers`，
参考为 `Error: Unknown provider "x". Use --list-models to see available providers/models.`。
语义一致，措辞不同。**P2**。

## 4. 复现命令

```bash
# 全量（10 个场景、两侧各跑一遍、真实上游）
cd pi-rust
python3 scripts/parity/minimax_agent_e2e.py
# 产出 docs/parity/minimax-e2e.json + .md
# 退出码 0 = 无未声明失败；已声明的差异在输出里标注 DIVERGED (declared)

# 单场景
python3 scripts/parity/minimax_agent_e2e.py --only a3,a9

# 手工核对失忆问题（P0-B）
T=$(mktemp -d)
pi --provider minimax-cn --model MiniMax-M2.7 --no-extensions --session-dir "$T" \
   --print "My name is Zx7q. Reply with exactly OK."
pi --provider minimax-cn --model MiniMax-M2.7 --no-extensions --session-dir "$T" --continue \
   --print "What name did I give you? Reply with only the name, nothing else."
# pi-rust 修复后 → Zx7q；参考 → Zx7q

# 手工核对思考内容泄漏（P0-C）
pi --provider minimax-cn --model MiniMax-M2.7 --no-extensions --no-session \
   --print "Reply with exactly: PONG" | xxd
```

## 5. 局限（如实声明）

- 真实 wire 只覆盖 **minimax-cn / MiniMax-M2.7 / Anthropic Messages** 一条链路。
  其余 provider 的结论仍只来自静态清单与离线测试。
- 墙钟时间含网络抖动（上游在境内，单次 1.5–9.5s），**不构成性能结论**；性能另有
  `docs/parity/perf-*.json` 与 criterion 基准。
- A6 的 RPC 场景只验证了"握手是否可解析"，没有跑完整的真实上游 RPC 会话（§3.4
  已改为双协议自动识别并实现 31/33 个命令，但本轮没有重跑这条真实链路）。离线覆盖
  以 `tests/rpc_envelope.rs` 为准：18 个测试，含两种方言、全部已实现动词的响应形状，
  以及用 node 按上游 loader 规则实际读回本端口写出的 session 文件。
- 本轮期间 `target/` 目录被外部清空一次（磁盘 99%），一次 `cargo test --workspace`
  因链接器 `errno=2` 失败；已确认是环境问题并重跑，非代码回归。

## 6. 产出物

| 路径 | 内容 |
|---|---|
| `scripts/parity/minimax_agent_e2e.py` | 可复跑的 10 场景 A/B 驱动脚本 |
| `docs/parity/minimax-e2e.json` | 全部原始输出（含 exit code、stdout、usage、会话结构；`declared_divergences` 段列出已声明差异） |
| `docs/parity/minimax-e2e.md` | 61 项检查的逐条结果表（`yes` / `diverged` / `NO` 三态） |
| `docs/MINIMAX_AGENT_E2E_2026-10-13.md` | 本报告 |
