# pi-rust ↔ pi 对齐验证报告（2026-10-12）

> 目的：用可复现的证据回答"pi-rust 相对 TypeScript 版 pi 到底差在哪、差多少、是否完全复刻成功"。
> 方法：四层证据（L1 静态清单 diff、L2 双侧测试套件、L3 真实 wire、L4 性能）。每条结论都给出复现命令。
> 本轮**只测量 + 修 P0**；P1/P2 结构性差距如实记录，不粉饰。

## 0. 基线锁定（L0）

| 项 | 值 | 取证 |
|---|---|---|
| 仓库 | `lumosaigroup/pi`，分支 `feature/pi.rs20260929` | `git rev-parse --abbrev-ref HEAD` |
| pi-rust tip | `2734fb64a2d89654fcf10ada9e7ba6b7058297f9` | `git log -1 --format=%H` |
| `packages/` tip | `0d87bec530ac6ac76ebcf9be03ec8d1df304e338`（2026-10-11） | `git log -1 --format=%H -- packages/` |
| 工具链 | rustc 1.95.0 / rustfmt 1.9.0-stable | `rustc --version` |
| TS 参考实现 | `/opt/homebrew/bin/pi` = **1.1.0**（**不是**仓库内 `packages/`） | `pi --version` |
| 仓库内 TS 包版本 | `packages/coding-agent` = 0.85.1 | `node -e "require('./packages/coding-agent/package.json').version"` |
| agent dir | 现有 `~/.pi/agent`（不隔离）；`models-store.json` 已备份为 `models-store.json.pre-parity-verify-20261012` | — |

### 0.1 关于"TS 参考实现"的口径（重要）

仓库内的 `packages/coding-agent` 是 **0.85.1**，无法加载用户当前扩展集：
`packages/coding-agent/dist/` 是 09-15 的旧构建（`dist` 被 gitignore），加载当前扩展直接失败
`pi-subagents: (0, _piAi.toToolDeclaration) is not a function`。
因此 **L3/L4 的 A/B 一律以已安装的 `/opt/homebrew/bin/pi`（1.1.0）为参考**。
`packages/` 源码只用于 L1 的静态清单（provider/slash/CLI/扩展 API 面），因为它就是这些清单的地面真值。
本报告不修改 `packages/` 下任何 TS 源码。

## 1. 结论速览

| 层 | 结论 |
|---|---|
| L1 静态清单 | 扩展 API/事件/模块/生态/遥测/键位 **全部 100%**（123/123、36/36、55 wired、100.0% combined、12 spans/81 attrs、49/49 + 43/43）；**provider 目录 36/40、模型 349/1513（本报告写作时的值，已被 10-13 的目录接线取代：见 §11）**；CLI 多 8 个 flag、缺 1 个（`--name`）；slash 命令 23 共享、0 上游独有 |
| L2 测试 | Rust `cargo test --offline --workspace` **6067 passed / 0 failed**（1 例 `cli_tools` 在全量并发下偶发、单跑 5/5 绿，环境类） |
| L3 真实 wire（`llm`） | S1 纯文本、S2 read 工具往返 **两侧一致**（stdout + exit code）；S3 未知模型 **行为已对齐到同一文案**，仅退出码 70 vs 1 不同（见 §5 P1-1） |
| L3 真实 wire（`minimax-cn`，10-13 增补） | 全链路 10 场景 **59/61 检查通过**；工具往返/多工具/带扩展/续跑 **两侧逐字一致**；修掉 3 个真实缺陷（§11） |
| L4 性能 | 启动三项全部 **远优于**上游（比值 0.007–0.048，阈值 2×）；criterion 全绿；TUI 首帧 Rust 更快；**空闲重绘是唯一回退项**（Rust 持续发同字节序列、参考 0 字节） |

一句话：**扩展生态层面已经"完全复刻"（100%）；模型目录与多 API provider 是未完成的结构性差距；CLI/行为面基本对齐，残留差异已逐条定位。**

## 2. L1 静态清单 diff

全部由 `pi-rust/scripts/parity/` 下脚本机器生成，落 `pi-rust/docs/parity/`。

### 2.1 Provider × Model（`provider_catalog_diff.py`）

上游 **40 provider / 1513 model**；pi-rust **36 / 349**。

| provider | 上游 api | rust api | 上游模型 | rust 模型 | 缺失 | 多出 |
|---|---|---|---|---|---|---|
| `amazon-bedrock` | bedrock-converse-stream | bedrock-converse | 193 | 155 | 38 | 0 |
| `ant-ling` | openai-completions | openai-completions | 3 | 3 | 0 | 0 |
| `anthropic` | anthropic-messages | anthropic-messages | 17 | 3 | 14 | 0 |
| `azure-openai-responses` | azure-openai-responses | azure-openai-responses | 44 | 38 | 6 | 0 |
| `baseten` | openai-completions | openai-completions | 22 | 2 | 20 | 0 |
| `cerebras` | openai-completions | openai-completions | 2 | 1 | 1 | 0 |
| `deepseek` | openai-completions | openai-completions | 2 | 6 | 0 | 4 |
| `fireworks` | anthropic-messages+openai-completions | openai-completions | 22 | 4 | 21 | 3 |
| `github-copilot` | anthropic-messages+openai-completions+openai-responses | openai-completions | 35 | 0 | 35 | 0 |
| `google` | google-generative-ai | google-generative-ai | 22 | 3 | 19 | 0 |
| `groq` | openai-completions | openai-completions | 7 | 1 | 6 | 0 |
| `huggingface` | openai-completions | openai-completions | 78 | 1 | 77 | 0 |
| `kimi-coding` | anthropic-messages | anthropic-messages | 4 | 4 | 0 | 0 |
| `minimax` / `minimax-cn` | anthropic-messages | anthropic-messages | 3 / 3 | 3 / 3 | 0 | 0 |
| `mistral` | mistral-conversations | mistral-conversations | 40 | 32 | 9 | 1 |
| `moonshotai` / `-cn` | openai-completions | openai-completions | 4 / 4 | 2 / 2 | 3 | 1 |
| `nvidia` | openai-completions | openai-completions | 21 | 1 | 20 | 0 |
| `openai` | openai-responses | openai-completions | 44 | 1 | 43 | 0 |
| `openai-codex` | openai-codex-responses | openai-responses | 6 | 0 | 6 | 0 |
| `openrouter` | anthropic-messages+openai-completions | openai-completions | 392 | 0 | 392 | 0 |
| `qwen-token-plan` / `-cn` | openai-completions | openai-completions | 20 / 20 | 18 / 18 | 2 | 0 |
| `qwen-token-plan-individual` | openai-completions | openai-completions | 9 | 9 | 0 | 0 |
| `together` | openai-completions | openai-completions | 17 | 3 | 16 | 2 |
| `vercel-ai-gateway` | anthropic-messages | anthropic-messages | 245 | 14 | 232 | 1 |
| `xai` | openai-responses | openai-responses | 4 | 3 | 1 | 0 |
| `xiaomi` | openai-completions | openai-completions | 6 | 1 | 5 | 0 |
| `xiaomi-token-plan-{ams,cn,sgp}` | openai-completions | openai-completions | 4 each | 2 each | 2 | 0 |
| `zai` | openai-completions | openai-completions | 7 | 4 | 5 | 2 |
| `zai-coding-cn` | openai-completions | openai-completions | 4 | 4 | 2 | 2 |

**完全缺失的 6 个 provider**：

| provider | 模型数 | 上游 api |
|---|---|---|
| `cloudflare-ai-gateway` | 56 | anthropic-messages + openai-responses + openai-completions |
| `cloudflare-workers-ai` | 18 | openai-completions（`@cf/*` 命名空间） |
| `google-vertex` | 13 | google-vertex |
| `opencode` | 83 | openai-completions + anthropic-messages + google-generative-ai + openai-responses |
| `opencode-go` | 31 | anthropic-messages + openai-completions + openai-responses |
| `radius` | 0 | 动态目录（无 `data/radius.json`，运行时拉取） |

**pi-rust 多出的 2 个**：`faux`（测试桩）、`openai-responses`（上游把 `openai` 直接标 `openai-responses`，这里拆成独立 id）。

**根因（结构性）**：上游有 **6 个 multi-api provider**（一个 provider id 跨多个 wire family）：
`cloudflare-ai-gateway`(3)、`fireworks`(2)、`github-copilot`(3)、`opencode`(4)、`opencode-go`(3)、`openrouter`(2)。
而 `ProviderSpec` 只有一个 `api: Api` 字段（`crates/pi-ai/src/providers/registry.rs:180`），
**"一个 id 一张表"无法表达 multi-api**。这不是补数据能解决的，需要 per-model `api`（§5 P1-2）。

复现：
```sh
python3 pi-rust/scripts/parity/provider_catalog_diff.py            # 摘要
python3 pi-rust/scripts/parity/provider_catalog_diff.py --markdown # 全表
```

### 2.2 CLI flag 面（`cli_surface_diff.py`）

上游 40 个 flag / pi-rust 48 个。**"解析了但无人消费"的死字段**（非测试代码零引用）：

| flag | 状态 |
|---|---|
| `--no-themes` | 死字段（未接线） |
| `--tui-mode` | 死字段（未接线） |
| `--use-theme` | 死字段（未接线） |

- 上游有而 pi-rust 无：**`--name`**（唯一）。
- pi-rust 独有 9 个：`--clear-history` `--command` `--extensions-dir` `--max-turns` `--no-header` `--output-format` `--permission` `--rpc` `--yolo`。
- **本轮已修复的死字段**：`--list-models`（原来解析后什么都不做，实测落入交互模式）、`--no-session`（原来照样写 `<id>.sqlite`/`.jsonl`）。

`--no-themes`/`--tui-mode`/`--use-theme` 仍是死字段：Rust TUI 目前没有主题发现机制
（`ThemeController::init(None, ...)` 硬编码暗色），且没有 `--tui-mode` 的第二种模式可切换。
判定：**P2**（无功能影响；接线的前置条件是先有主题/多 TUI 模式，属于新增功能而非修复）。

复现：`python3 pi-rust/scripts/parity/cli_surface_diff.py`

### 2.3 Slash 命令（`slash_command_diff.py`）

共享 **23**，上游独有 **0**，pi-rust 多 6 个（`?` `clear` `exit` `extensions` `files` `help`）。
上游全部 slash 命令都已实现——`FEATURE_GAP_ANALYSIS.md` 说的 "slash 命令 stub" 已不成立。

复现：`python3 pi-rust/scripts/parity/slash_command_diff.py`

### 2.4 扩展生态覆盖（`existing-coverage-live.md`，实测重跑）

| 脚本 | 结果 |
|---|---|
| `extension_api_coverage.py --check` | **123/123 = 100.0%**（baseline 旧值 121/123 = 98.4% 已作废） |
| `extension_event_coverage.py --check` | 36 事件，in sync |
| `extension_module_coverage.py . --check` | 55 wired（baseline 旧值 31，24 个新增已重生成） |
| `extension_ecosystem_coverage.py --check` | combined **100.0%**（35168/35172），baseline 字节相同（无变化） |
| `telemetry_schema_parity.py` | 12 spans / 81 attrs，与 `packages/agent` 一致 |
| `keybinding_coverage.py pi-rust` | tui 49/49 + app 43/43，0 未消费 |

已知空洞（脚本自己打印，未隐藏）：
- Web globals 缺 5 个（`PerformanceResourceTiming` `ReadableByteStreamController` `ReadableStreamBYOBReader` `ReadableStreamBYOBRequest` `URLPattern`）——语料引用数 **0**。
- `node:` member 缺 2 个：`node:module.register`（3 处引用）、`node:async_hooks.createHook`（1 处）。

三个 checked-in baseline 原本是**过时**的，本轮 `--write-baseline` 重生成：
`extension_api_coverage_baseline.json`（98.4% → 100%）、`extension_module_coverage_baseline.json`（31 → 55）、
`extension_ecosystem_coverage_baseline.json`（字节相同，no-op）。

## 3. L2 双侧测试套件

### 3.1 Rust

```
$ cargo test --offline --workspace --no-fail-fast
373 个 test target：373 ok / 0 FAILED
passed: 6067  failed: 0  ignored: 4（4 个均为 doc-test 的 ignore 标注）
```

修复过程中出现过、并已归类的两条失败（保留记录，因为归因过程本身是证据）：

| 失败 | 归类 | 处理与证据 |
|---|---|---|
| `pi-ai providers::registry::tests::priced_models_have_positive_input_and_output_rates`（`kimi-coding/k3-256k`） | **真缺陷（本轮引入，已修）** | 上游该模型 `cost` 全 0；我原来的表写成 `Pricing::micro_usd(0,0,0,0)`，触发既有不变量。改为与上游一致（不加 `with_pricing`）后 `cargo test -p pi-ai --lib providers::registry` 20/20 绿 |
| `pi-coding-agent --test cli_tools print_mode_executes_the_bash_tool_and_feeds_the_result_back` | **环境类** | 原报错 `transport error: error sending request for url (http://127.0.0.1:.../chat/completions)`——loopback 脚本化 server 在整包并发下超时；同一轮另有其他会话在 worktree 里并发 `cargo clean`/改文件（见 §8.7）。单跑 5 次 **5/5 绿**；该文件本轮未改动 |

### 3.2 TypeScript

`./test.sh`（非 e2e）。**注意**：它测的是仓库内 0.85.1 的包，不是 1.1.0 参考实现，
所以 TS 套件数字只用于"实测覆盖面对比"，不作为 A/B 参考。

| 侧 | 覆盖 |
|---|---|
| Rust 有而 TS 无 | 扩展宿主（QuickJS）模块级测试族（~90 个 `pi-extensions/tests/*.rs`）、TUI 帧快照（`pi-tui/tests/*`）、criterion 基准 |
| TS 有而 Rust 无 | e2e/真实 provider 套件（`packages/coding-agent/test/suite` faux harness 之外的真实 API 测试）；Rust 侧的等价物是 L3 的 wire 探针 |

## 4. L3 真实 wire 验证（`llm` provider，`live_wire_probe.py`）

两侧同提示词、同一 agent dir、同一代理。原始 JSON：`docs/parity/live-wire.json`。

| 场景 | 命令 | pi-rust | 参考(1.1.0) | 判定 |
|---|---|---|---|---|
| S1 纯文本流 | `--print "Reply with exactly: OK" --provider llm --model glm-5.3-flash` | exit 0，stdout `OK\n`，23.6s | exit 0，stdout `OK\n`，12.3s | **match**（stderr 更有话是"话痨"，非答错） |
| S2 工具往返 | `--print "Use the read tool to read the first line of pi-rust/Cargo.toml, then reply with just that line." --provider llm --model glm-5.3-flash --tools read` | exit 0，stdout `[workspace]\n`，7.1s | exit 0，stdout `[workspace]\n`，10.2s | **match** |
| S3 未知模型 | `--print hi --provider llm --model definitely-not-a-real-model-xyz` | exit **70**，stderr `pi: agent error: provider error: provider returned 404: {...}` + `Warning: Model "..." not found ... Using custom model id.`，2.6s | exit **1**，stderr `404: {"message":"Model \"...\" is not supported ..."}` + **同一句** `Warning: ... Using custom model id.`，3.9s | **部分** |

要点：

- **S1/S2 两侧退出码与 stdout 完全一致**，`llm` provider 在扩展通路里真实可用（这正是 P0-3 修复前不成立的场景）。
- **S3 的"未知模型不再静默回退"已经对齐**：两侧都打印**逐字相同**的
  `Warning: Model "…" not found for provider "llm". Using custom model id.`，
  且**都不 panic、都不留半截 session**。这是本轮 `resolve_requested_model` 修复的直接效果
  （修复前 Rust 会静默回退到默认 provider、exit 0、返回一个用户没要的模型的答案）。
- **唯一残留差异是退出码 70 vs 1**（及错误文案前缀）——见 §5 P1-1，判为记录项。

局限（如实声明）：真实上游只覆盖 `llm` 的 3 个场景（用户已确认）；其余 provider 无凭据，**不做 wire 验证**，
其结论只来自 L1 静态核对与 L2 测试。

## 5. 问题排序（P0/P1/P2）

判定标准 = 崩溃 / 不可用 / 行为不一致 / 性能回退 > 2×。

### P0（已修，含反向红色证据）

| # | 问题 | 修复 | 复现证据 |
|---|---|---|---|
| P0-1 | `--list-models` 是死字段：实测不列模型也不退出，落入交互/打印 | `cli.rs` 改 `Option<String>`；`main.rs` 打印并 `return`；`packages/commands.rs` 支持模糊搜索 | `docs/parity/cli-red-green.md`：HEAD `--list-models` → 交互提示符；修复后 → 列表 + exit 0 |
| P0-2 | `--version` / `-v` 不存在 | 顶层补 clap version；`--verbose` 让出 `-v` | 同上：HEAD `--version` → `exit 2`；修复后 → `0.1.0` exit 0 |
| P0-3 | 扩展注册 provider 被跳过：`pi.registerProvider` 报 `provider id collision: llm` → `...has no api... skipping provider=llm` | `wiring.rs` 回退到进程目录；`host.rs` 的 `+` 连接订阅集合含 owner / 未归属调用不再 collision | `docs/parity/provider-red-green.md`：RED `left: []` / `right: ["llm"]`；GREEN 通过；真实 S1/S2 走通 |
| P0-4 | `--no-session` 被忽略，仍写 `<id>.sqlite`/`.jsonl` | `main.rs` 交互与 print 两条路径都按 `no_session` 跳过存储 | `provider-red-green.md`：RED 留下 `demo-id.sqlite`；GREEN 目录为空 |
| P0-5 | 未知模型静默回退到默认 provider（exit 0、答非所问） | 新增 `custom_model()`：按 `--provider` 的同类模型复制 wire 设置、原样发送 id；目录里没有则 stderr 警示 | L3 S3：两侧文案逐字相同 |
| P0-6 | kimi-coding 表零价触发不变量 | 去掉全零 `with_pricing` | `cargo test -p pi-ai --lib providers::registry` 20/20 绿（修前红） |

回归测试：`cli_print_and_stop.rs`(12) + `cli_no_session.rs`(2) + `extension_provider_llm.rs`(2)
+ `model_catalog_generation.rs`(3) + `register_provider.rs`(13) + `host.rs` 内 4 例 = **36 例，全绿**。

### P1（未修，判定为需结构性改动，报告记录）

| # | 问题 | 为什么是 P1 而不是随手改 | 影响 |
|---|---|---|---|
| P1-1 | S3 退出码 70（sysexits AGENT）vs 上游 1；无 API key 78 vs 1；未知 flag 2 vs 1 | 改 70→1 会牵动 `print_mode.rs` 的 sysexits 设计（客户端错误 74 / 配置 78 / agent 70 是一套有意为之的语义），且 `cli_extensions.rs:924` 等既有断言依赖 70 | 脚本用退出码区分失败类型；上游只给 1 |
| ~~P1-2~~ | ~~模型目录 349/1513 + 6 provider 缺失（201 模型）~~ **已解决（2026-10-13）**：见 §11.1 | per-model `api` 已落地（`ModelSpec::api` + `model_apis()` 路由），目录改为从 TS 的 `providers/data/*.json` 生成 | 现状 **1515 模型 / 44 provider**，由 `model_catalog_generation.rs` 门禁守住 |
| P1-3 | `--name`（上游有）未实现 | 需要同时接线 print 与交互的 session 名 | 脚本无法在启动时命名会话 |

**P1-2 的已备料**：`scripts/parity/generate_model_catalog.py` 已能从 `packages/ai/src/providers/data/*.json`
生成 **39 静态 provider / 1513 模型** 的 Rust 表（`--check` 幂等，exit 0），产出物
`docs/parity/generated-model-catalog.rs` + `model-catalog.generated.json`。
它**故意不直接改 `registry.rs`**：替换手写表是另一次改动，因为 multi-api 需要先改 `ProviderSpec` 结构。
`radius` 被排除（动态目录，无静态 json）。

### P2

| # | 问题 | 说明 |
|---|---|---|
| P2-1 | 死 flag `--no-themes` / `--tui-mode` / `--use-theme` | Rust TUI 无主题发现（硬编码暗色）、无第二 TUI 模式；接线等于新增功能 |
| P2-2 | TUI 空闲重绘（见 §6.3） | 无功能影响、字节完全相同；空闲 CPU 与参考同量级（0.03s / 5s） |
| P2-3 | 过时文档 | `FEATURE_GAP_ANALYSIS.md`（09-24）与 `RUST_TS_PARITY_METRICS.md` 的旧百分比已失真，本轮已标注作废并指向本报告 |

## 6. L4 性能

### 6.1 启动墙钟 A/B（`startup_bench.py`，release vs node，warmup 3 / runs 20）

| 形态 | pi-rust 中位数 | 参考中位数 | 比值 | 判定 |
|---|---|---|---|---|
| `--version` | 0.0067s | 0.1386s | 0.048 | within 2×（Rust 快 ~20×） |
| `--list-models` | 0.0069s | 0.8578s | 0.008 | within 2×（Rust 快 ~124×） |
| `--print hi --provider no-such-provider` | 0.0059s | 0.8844s | 0.007 | within 2× |

原始数据：`docs/parity/perf-startup.json`。三项全部**远优于**上游，无回退。

### 6.2 criterion 基准（`crates/pi-bench`，`perf-criterion.json`）

| 基准 | 中位数 |
|---|---|
| `pi-ai/sse/parse_400_deltas` | 153.9 µs（162.9 MiB/s） |
| `pi-ai/json/parse_streaming_json_partial` | 1.95 µs |
| `pi-ai/json/parse_value_with_repair_control_char` | 605 ns |
| `pi-ai/retry/backoff_schedule` | 0.29 ns |
| `pi-session/jsonl/migrate_200_turns` | 3.66 ms |
| `pi-session/jsonl/render_200_turns` | 268 µs |
| `pi-tui/frames/render_200_messages` | 38.3 µs（100×30，200 轮） |
| `pi-tui/frames/render_incremental_diff` | 38.5 µs（无变化二次重绘） |
| `pi-agent-core/tools/dispatch_1_call` | 13.2 µs |
| `pi-agent-core/tools/dispatch_8_calls` | 40.1 µs |

复现：`cargo bench --offline -p pi-bench`。
四个 bench target：`stream_and_parse`、`session_jsonl`、`tui_frames`、`tool_dispatch`。
注意 `render_200_messages` 与 `render_incremental_diff` 耗时相同（38.3 vs 38.5 µs）——`render_to_buffer`
每次都全量重排，这正是 §6.3 空闲重绘的代价来源（一帧 ~39 µs，50 ms 节拍下 CPU 占用可忽略）。

### 6.3 TUI（`tui_latency.py` + `tui_idle_traffic.py`）

hermetic（`HOME=$(mktemp -d)`，100×30）：

| 指标 | pi-rust | 参考 |
|---|---|---|
| 启动到首字节 | 0.047–0.086s | 0.15–0.20s（比值 0.307，Rust 更快） |
| 按键到首字节 | 0.0005–0.0028s | 0.0013–0.0027s |

**空闲重绘（唯一回退项）**，100×30 / 5s 窗口：

| 指标 | pi-rust | 参考 |
|---|---|---|
| 空闲字节 | 1862 B | **0 B** |
| chunks/s | 19.6 | 0 |
| distinct chunks | 1（98 次全同） | — |
| 空闲 CPU | 0.03 s | 0.03 s |

根因：`interactive/interactive_loop.rs:795` 的 `render_interval`（50 ms）无条件重绘，
未先查 `App::dirty()`（`pi-tui/src/app/mod.rs:2929`）。载荷是**字节完全相同**的
`ESC[m ESC[m ESC[m ESC[0m ESC[?25l`（同步刷新/后缓冲簿记），**无功能影响**，
且空闲 CPU 与参考同量级，**不构成 >2× 性能回退**。判定 P2：属可优化项，非缺陷。
（原始数据 `perf-tui-hermetic.json`、`tui-idle-traffic.json`；`perf-tui.json` 是未隔离 `$HOME` 的对照。）

## 7. Mesh 门禁状态

| 门禁 | 结果 |
|---|---|
| `cargo check --offline --workspace --all-targets` | 通过（0 error；既有 warning 见下） |
| `cargo fmt --all -- --check` | **红，但全部为既有**：仓库在 rustfmt 1.9.0 下已不干净（HEAD 单独 469 处，未钉工具链）——见 `docs/LUM1307_STARTUP_SETTINGS.md:153` 的既有结论。本轮改动 **零新增 fmt 违规**（逐文件 HEAD vs worktree 对比） |
| `cargo clippy --offline --workspace --all-targets` | 0 error；warning = 2 处（`tools/selection.rs:64,65` redundant_closure，**本轮未改该文件**）+ 上游 rebase 带入的 5 处（`pi-ai/src/models.rs` missing_docs ×3 + dead_code ×1；`session_transcript.rs` dead_code ×1） |
| `cargo test --offline --workspace` | passed 6067 / failed 0（kimi 修复后） |

## 8. 无法验证的事项（如实声明）

1. **5 类无凭据 provider 家族**：cloudflare-ai-gateway / cloudflare-workers-ai / google-vertex / opencode / opencode-go —— 无凭据，不做真实 wire；结论只来自 L1/L2。
2. **`radius`**：动态目录，运行时拉取，无静态 `data/radius.json`，无法静态比对。
3. **multi-api 重构**：尚未实现，`ProviderSpec` 仍是单 `api`，所以 §2.1 的 6 个 multi-api provider 只能标记不能修。
4. **TS 参考口径**：仓库内是 0.85.1 且 dist 失效；A/B 用已安装 1.1.0，**两者不同源**，结论需按此口径读。
5. **RPC 逐事件 diff**：计划要求"每个场景用 `--rpc` 跑一遍做事件流 diff"，本轮只做了 print 模式；`--rpc` 场景未跑。
6. **TS `./test.sh` 结果**：见 §3.2 口径说明（测的是 0.85.1 工作副本，非 1.1.0 参考）。
7. **worktree 被并发会话共享**：本轮期间其他 pi 会话在同一 checkout 里执行过 `cargo clean` 与文件改动，
   曾导致两次测试运行出现 `os error 2`（二进制被删）、编译错误等假失败。§3.1 的 6067/0 是在
   **无并发干扰时对 `2734fb64a` 的干净工作树**重跑得到；门禁数据（§7）同源。
   复现时若看到 `errno=28` / `could not execute process ... (never executed)`，是磁盘或并发问题，不是代码回归。

## 9. 复现清单

```sh
cd /Users/louloulin/appx/pi

# L1
python3 pi-rust/scripts/parity/provider_catalog_diff.py
python3 pi-rust/scripts/parity/cli_surface_diff.py
python3 pi-rust/scripts/parity/slash_command_diff.py
python3 pi-rust/scripts/extension_api_coverage.py --check
python3 pi-rust/scripts/extension_event_coverage.py --check
python3 pi-rust/scripts/extension_module_coverage.py . --check
python3 pi-rust/scripts/extension_ecosystem_coverage.py --check
python3 pi-rust/scripts/telemetry_schema_parity.py
python3 pi-rust/scripts/keybinding_coverage.py pi-rust
python3 pi-rust/scripts/parity/generate_model_catalog.py --check   # 39 providers / 1513 models, 幂等

# L2
(cd pi-rust && cargo test --offline --workspace --no-fail-fast)

# L3
python3 pi-rust/scripts/parity/live_wire_probe.py                    # 需要代理 + ~/.pi/agent 凭据

# L4
(cd pi-rust && cargo bench --offline -p pi-bench)
python3 pi-rust/scripts/parity/startup_bench.py
python3 pi-rust/scripts/parity/tui_latency.py
python3 pi-rust/scripts/parity/tui_idle_traffic.py

# 门禁
(cd pi-rust && cargo clippy --offline --workspace --all-targets)
```

## 11. 2026-10-13 增补：minimax 全链路验证与三个 P0 修复

本节是 §1–§10 之后新增的一轮验证，独立报告见
[`docs/MINIMAX_AGENT_E2E_2026-10-13.md`](MINIMAX_AGENT_E2E_2026-10-13.md)，
原始数据 `docs/parity/minimax-e2e.json`，驱动脚本 `scripts/parity/minimax_agent_e2e.py`。

### 11.1 目录接线（取代 §2.1 与 P1-2）

内置目录不再手写：`scripts/parity/generate_model_catalog.py` 读 TS 的
`packages/ai/src/providers/data/*.json`，产出 `crates/pi-ai/src/providers/generated_catalog.rs`
（39 张表、1513 上游行 + 4 条 port-only 行）。`ProviderSpec` 增 `base_url_by_api`，
`ModelSpec` 增 `api`，路由按 `model_apis()` 为每个 family 建适配器。
原先缺失的 5 个 provider（cloudflare-ai-gateway / cloudflare-workers-ai / google-vertex /
opencode / opencode-go）已内置。

- 实测：`pi --list-models` → **1548 行 / 44 provider**（原 349 / 36）
- 门禁：`cargo test -p pi-coding-agent --test model_catalog_generation` 5/5
  （逐 provider、逐 model 字段与上游 JSON 比对）

### 11.2 本轮新增 P0（均含红/绿对照）

| # | 问题 | 修复 | 红/绿证据 |
|---|---|---|---|
| P0-7 | Anthropic/Bedrock 的 `usage.total` 恒为 0（上游 `totalTokens = input + output + cacheRead + cacheWrite`） | `pi-protocol` 增 `Usage::fill_missing_total()`，两个 finalize 处调用 | 红：`cargo test -p pi-ai --test anthropic cache_read_response_round_trip` → `left 0 / right 1208`；绿：12/12；真实 wire `total=11796` 自洽 |
| P0-8 | 普通 `--print` 不落盘 → 紧随其后的 `--continue` 失忆；`--session-dir` 变成死参数 | `main.rs` print 分支在无 `--no-session`/`--session`/`--continue` 时 mint 新会话并落盘 | 红：`cli_no_session::a_plain_print_run_persists_a_session…` → `left 0 / right 1`；绿：3/3；真实 wire 两侧都答出上一轮给的名字 |
| P0-9 | `--print` 文本模式把 `thinking_delta` 当回复打进 stdout（`text_delta`/`thinking_delta` 共用 `assistantMessageEvent.delta`） | 抽出 `reply_text_delta()` 只认 `type == "text_delta"` | 红：实测 stdout `The user wants … "PONG".PONG`；绿：`\n\nPONG\n`（与上游一致）；新增单测 `only_text_deltas_are_reply_output` |
| P0-10 | `usage_to_js` 的总量回退漏掉 cache 分量（`input + output`） | 回退改为四项相加，与上游公式一致 | `pi_ai_runner::real_provider_stream_reaches_the_upstream_event_shape` 断言改为 `3+2+1+2` |
| P0-11 | 扩展注册 provider 的 `streamSimple` 由 shim 收完整条流才 resolve（一次调用=一整轮），却被套上 headless 默认 5s 预算 → 任何 >5s 的合法回合都被 `extension call timed out after 5s` 杀掉（rc 70） | `pi-extensions/src/host.rs` 的 `invoke_provider_stream_simple` 改 `arm_deadline_for(PI_AI_STREAM_TIMEOUT)`，与内置 pi-ai 通路同上限 | 红：真实 `llm` 运行打印 4×`slow provider open open_ms=5008` 后 `extension provider \`llm\` failed: extension call timed out after 5s`；绿：新增单测 `provider_stream_budget_tests::a_provider_turn_outlives_the_default_host_budget`（默认 250ms / handler 750ms）通过 |

### 11.3 门禁（2026-10-13 全量重跑）

> 注意：本轮 `pi-rust/target/` 被同机其它进程清空过两次，全量测试因此有假失败；
> 下列数字是在**独立 target 目录**（`CARGO_TARGET_DIR=~/.cache/pi-parity-target`）下取得，
> 不受清扫影响。

| 门禁 | 命令 | 结果 |
|---|---|---|
| 测试（P0-7/8/9 后） | `cargo test --offline --workspace --no-fail-fast` | **6077 passed / 0 failed / 4 ignored**，exit 0 |
| 测试（P0-11 后，连续两次） | 同上 | 第 1 次 **exit 0 全绿**；第 2 次 **6071 passed / 1 failed / 4 ignored**——唯一失败是下述既有偶发，非本轮改动 |
| 格式化 | `rustfmt --edition 2021 --check`（本轮改动的文件） | 本轮 6 个改动文件 **0 处**（HEAD 既有 17 处 host.rs 基线 diff 等，均不在改动行内，见 §7） |
| Clippy | `cargo clippy --offline -p pi-extensions --all-targets` | **0 告警**（整仓 `--workspace` 另有 3 条既有告警，均不在改动文件内） |

**既有偶发（未修，非本轮引入）**：`at_file_expansion::expands_an_at_file_token_into_a_named_block`
在整仓并发下偶发失败。根因是测试的 `write_temp()` 用 `pid + SystemTime::now().as_nanos()`
拼临时目录名，同一进程内两个并行测试撞到同一微秒就共享了 `file.txt`，后写者覆盖先写者。
证据：单独跑该测试文件 **5/5 绿**；整仓跑两次分别 0 / 1 次失败。与 provider/扩展无关，
按"不修无关测试"原则仅记录。

### 11.4 性能门禁重跑（P0-11 后，release 重建）

`pi-rust/target/` 被外部清空过，故先 `cargo build --release -p pi-coding-agent --bin pi`
重建（5m10s，exit 0），再跑启动 A/B：

| shape | pi-rust 中位/p95 | 参考 中位/p95 | 比值 | 判定 |
|---|---|---|---|---|
| `--version` | 0.0053s / 0.0074s | 0.1200s / 0.1242s | **0.044×** | within 2× |
| `--list-models` | 0.0069s / 0.0074s | 0.7509s / 0.7819s | **0.009×** | within 2× |
| `unknown-provider` | 0.0044s / 0.0050s | 0.7382s / 0.7910s | **0.006×** | within 2× |

命令：`python3 scripts/parity/startup_bench.py --runs 20 --json-out docs/parity/perf-startup.json`，
exit 0（工具自身即"任一 shape 劣于 2× 就非零"的门禁）。原始数据见 `docs/parity/perf-startup.json`。

criterion 基准（`crates/pi-bench/benches/` 4 个 target）重跑：
`cargo bench --offline -p pi-bench -- --measurement-time 0.3 --sample-size 10` → **exit 0，50 个基准全部跑通**
（本轮用短测量时间仅为确认可跑通；全精度数据仍是 `docs/parity/perf-criterion.json`）。

> TUI 帧时与长会话 RSS 曲线（`docs/parity/perf-tui.json`、`perf-tui-hermetic.json`、`tui-idle-traffic.json`）
> 仍是 2026-10-12 的数据——TUI 渲染路径本轮未改动，未重跑。

### 11.5 TS 侧非 e2e 套件实跑（L2 的另一半）

`./test.sh`（仓库根，非 e2e，vitest）：

| 指标 | 值 |
|---|---|
| 结果 | **Test Files 2 failed / 264 passed / 6 skipped（272）**；**Tests 4 failed / 2234 passed / 50 skipped（2288）**；exit 1 |
| 失败位置 | `packages/coding-agent/test/model-registry.test.ts`（`modelOverrides` ×3）、`packages/coding-agent/test/model-resolver.test.ts`（fireworks 默认模型 `accounts/fireworks/models/kimi-k2p6` 不在生成目录里 ×1） |
| 与本轮关系 | **无关且先于本轮存在**：本轮未改动 `packages/` 下任何文件（`git status` 干净），这些失败是 TS 参考实现自身 0.85.1 的测试/生成数据漂移（`kimi-k2p6` 既不在 `packages/ai/src/models.generated.ts` 也不在 `providers/data/*.json`）。按"不修无关测试"仅记录，不修。 |

结论：TS 侧 2234/2288 通过；4 个失败集中在 `packages/coding-agent` 自身，不由 pi-rust 侧改动引入。

### 11.6 本轮仍未修（记录项）

`minimax-e2e.md` 里 61 项检查中 59 项通过，其余 2 项为**退出码语义**，已由驱动脚本声明为
`declared_divergence`（不再是"失败"，脚本退出码 0）：未知 provider `78`（EX_CONFIG）
vs 上游 `1`、上游 401 `70`（EX_SOFTWARE）vs 上游 `1`。错误文案已逐字对齐，仅数字不同；
改动会牵动既有的 sysexits 断言族（§5 P1-1）。

其它已记录的差异：事件流形状（`--mode json` / `--rpc` 信封）、会话存储格式与路径
（`.sqlite` + `~/.pi/sessions` vs `.jsonl` + `~/.pi/agent/sessions/<cwd>`）、
`--list-models` 语义（全内置目录 vs 仅可用凭据）。逐条见
[`docs/MINIMAX_AGENT_E2E_2026-10-13.md`](MINIMAX_AGENT_E2E_2026-10-13.md) §3。

## 10. 产出物索引

| 路径 | 内容 |
|---|---|
| `docs/PARITY_VERIFICATION_2026-10-12.md` | 本报告 |
| `docs/parity/provider-catalog-diff.{md,json}` | provider × model 缺失/多出表 |
| `docs/parity/cli-surface-diff.{md,json}` | 死字段 + 上下游 flag 差 |
| `docs/parity/slash-command-diff.{md,json}` | slash 命令差 |
| `docs/parity/existing-coverage-live.md` | 5 个既有覆盖脚本的实跑记录 |
| `docs/parity/live-wire.json` | S1/S2/S3 两侧原始 stdout/stderr/exit/耗时 |
| `docs/parity/perf-{startup,criterion,tui,tui-hermetic}.json`、`tui-idle-traffic.json` | 性能原始数据 |
| `docs/parity/cli-red-green.md`、`provider-red-green.md` | 每个 P0 的反向（红）证据 |
| `docs/parity/generated-model-catalog.rs`、`model-catalog.generated.json` | 目录生成物（P1-2 备料） |
| `scripts/parity/*.py` | 全部对比/探针/生成工具 |
| `docs/MINIMAX_AGENT_E2E_2026-10-13.md` | minimax 全链路验证报告（本轮，见 §11） |
| `docs/parity/minimax-e2e.{json,md}` | 10 场景两侧原始输出 + 61 项逐条检查 |
| `scripts/parity/minimax_agent_e2e.py` | minimax 端到端 A/B 驱动脚本 |
| `crates/pi-bench/` | criterion 基准 |

### 11.7 分支与交付物

计划要求的 `codex/pi-rust-p0-parity` 分支已建，指向含全部 P0 修复的 commit
HEAD（`git rev-parse codex/pi-rust-p0-parity`）。**未切换** HEAD：本仓的活跃工作分支
仍是 `feature/pi.rs20260929`，且该 worktree 与其它会话/自动提交进程共享，切分支会打断它们，
故用 `git branch <name> HEAD` 只建引用、不动工作区。P0 修复、回归测试、报告与工具都在该分支的
commit 图里可达。

## 12. 2026-10-14 增补：`openai` provider id 互通（修正 §2.1 的 `openai` 行）

### 12.1 问题

上游 `packages/ai/src/providers/openai.ts` 把 `openai` 这个 id 绑在 **Responses** family 上
（`api: openAIResponsesApi()`，44 个模型，含 `gpt-4o-mini`）。pi-rust 把这份目录登记成
`openai-responses`，把 `openai` 留在 Chat Completions 且只挂 1 个 `gpt-4o-mini`。
后果是任何写死 `provider: "openai"` 的脚本 / 配置两侧语义不同：

| 命令 | 上游 | pi-rust（改前） |
|---|---|---|
| `--provider openai --model gpt-5.4` | 正常发 `/responses` | 落到 "custom model id" 警告 |
| `provider_catalog_diff.py` 的 `openai` 行 | 44 模型 | 1 模型 / **缺 43** |

另外 `DEFAULT_MODEL_PER_PROVIDER`（照抄上游 `model-resolver.ts`）含 `("openai", "gpt-5.5")`，
而 `gpt-5.5` 只存在于被改名的 `openai-responses` 表里——端口自己的默认模型表解析不到自己抄的默认值。

### 12.2 修复

1. `scripts/parity/generate_model_catalog.py` 删掉 `PROVIDER_RENAMES`（provider id 1:1 转写）。
   生成的 `crates/pi-ai/src/providers/generated_catalog.rs` 里 `OPENAI_RESPONSES_MODELS`
   改回 `OPENAI_MODELS`，`// PORT RENAME` 注释消失。
2. `registry.rs`：`openai` 的 `api` 从 `OpenAiChatCompletions` 改成 `OpenAiResponses`，
   目录指向 44 行的 `OPENAI_MODELS`；`openai-responses` **删除**，不做别名。
3. `models.rs::infer_api`：`openai` → `Api::OpenAiResponses`（显式 `api` hint 仍然优先）。
4. `provider_catalog_diff.py::api_family` 补 `OpenAiCodexResponses` / `GoogleVertex` 两条映射
   （此前报告里这两行打的是 Rust 变体名而非上游 wire id）。

**被一并删掉的能力**：改前 `openai` 还兼做 Chat Completions 入口，`OPENAI_BASE_URL`
可以指向只说 `/chat/completions` 的网关（LiteLLM / vLLM / 内部代理）。上游没有这条路径，
1:1 对齐就意味着 pi-rust 也没有了——`OPENAI_BASE_URL` 只能配 Responses 协议的网关，
Chat Completions 走兼容家族（`deepseek` / `groq` / `openrouter` / …）。
这是"与上游一致"换来的功能删减，按 AGENTS.md「删功能前先问」已在实现前确认。

### 12.3 证据

| 项 | 改前 | 改后 |
|---|---|---|
| `provider_catalog_diff.py` 汇总 | `missing model ids on shared providers: 43`（全在 `openai`） | **`0`** |
| `openai` 行（`docs/parity/provider-catalog-diff.md`） | `44 / 1 / missing 43` | **`44 / 44 / missing 0`** |
| 两侧共享 provider 的模型缺口 | 仅 `openai` 有 | **一个都没有** |
| `openai_model_dials_the_responses_endpoint` | 不存在 | 新增，`POST /responses` |
| `registry.rs::openai_is_a_first_party_provider_on_the_responses_api` | 断言 `openai-responses` | 断言 `openai` 且 `gpt-5.4` 必须在目录里 |
| `provider.rs::an_openai_key_registers_the_responses_adapter` | 不存在 | 新增，并断言 `openai` + Chat Completions **解析失败**（上游也没有这条路径） |
| 回环测试（`cli_tools` / `cli_extensions` / `cli_extension_exec` / `tool_hooks`，7 处） | `openai/gpt-4o-mini` + `OPENAI_*` | `deepseek/deepseek-v4-pro` + `DEEPSEEK_*`（mock 本来就是 Chat Completions SSE 形状） |

### 12.4 顺带修掉的静默回退

改名让旧配置（`--model openai-responses/gpt-5.5`）变得可达，而这条路径上有个既有缺陷：
`resolve_requested_model` 在没有 `--provider` 且模型解析不出时返回 `Ok(None)`，被当成
"没指定模型"，于是落到 `default_model()`。在干净环境里就是 faux——**exit 0、一句像样的回复、
没有任何提示说这是另一个模型写的**。上游 `resolveCliModel`（`model-resolver.ts:604`）在这里
是报错。已改为报错，并补两条回归测试（`an_unresolvable_model_does_not_fall_back_to_the_default_provider`、
`an_unknown_provider_prefix_in_the_model_string_is_reported`），都断言 stdout 为空。

`radius` 仍是唯一缺失 provider（动态目录，无静态 `data/radius.json`，无法静态比对）；
`faux` 是 pi-rust 唯一多出的 id（离线测试桩）。

## 13. 2026-10-14 增补：TUI 空闲重绘（修正 §1 L4 的"唯一回退项"）

### 13.1 问题

交互循环每 50 ms 过一次 render gate，**无条件**把 App 渲进 frame 再交给 ratatui。
空闲时这一帧和上一帧逐格相同，ratatui 的 cell diff 确实不写单元格了，但每帧仍然发
`CSI m` ×3 + `CSI 0m` + `CSI ?25l` = 19 字节。5 秒窗口实测：

| | 字节 | chunk/s | chunk 内容 |
|---|---|---|---|
| pi-rust（改前） | 1862 | 19.6 | 全部相同（`1b5b6d` ×3 + `1b5b306d` + `1b5b3f32356c`） |
| 参考实现 | 0 | 0 | — |

CPU 两侧都是 0.03s，所以这是 §1 L4 里"空闲重绘是唯一回退项"的全部内容：
**没有功能影响，差别只在终端流量**。

### 13.2 修复

`interactive_loop::run_loop` 现在先把 App 渲进自有的 `Buffer`，和"已经在屏上的那一帧"
逐格比较，不同才交给终端（相同则整帧跳过）。用拷贝而不是在 `draw` 的闭包里重渲，
是为了不让**变化**的那一帧渲两次——那正是 50 ms gate 要避免的成本。

不需要额外的失效机制：窗口大小变了 area 就不同，比较自然判为"变了"；第一帧没有
prev，必然画。`drain_diagnostics()` 每 tick 独立于 `draw` 运行，跳过绘制不会吞掉
任何诊断输出。

### 13.3 证据

| 项 | 改前 | 改后 |
|---|---|---|
| `tui_idle_traffic.py`（debug 构建，100x30，5 s） | 1862 B / 98 chunk / 19.6 chunk/s | **0 B / 0 chunk**（连跑 5 次全 0） |
| 参考实现同机同参数 | 0 B（本次连跑偶发 1147 B / 2 chunk） | 同左 |
| 新增回归测试 `interactive_frame_reuse` | — | 4/4：空闲两帧逐格相同（跳过的前提）、敲键后帧变化（不会卡住）、拷贝无损（含样式与 modifier）、resize 走整体拷贝分支 |

`docs/parity/tui-idle-traffic.json` 已按 debug 构建重测，并给每条记录加了 `binary`
字段——原先那份是 release 构建测的，裸数字无法区分两者。

### 13.4 没变的

L4 其余三项（`--version` / `--list-models` / `unknown-provider` 启动耗时比值
0.006–0.044×）本轮未重测，`docs/parity/perf-startup.json` 仍是 release 构建的数据。
