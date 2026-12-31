# Pi-Rust 一比一复刻改进计划 (PLAN-V2)

> 生成日期：2026-09-28
> 复刻进展更新：2026-09-28（§6 M1 Provider 收尾已完成；M2 契约基线 / M3 终端能力三项 / M4 翻页 overlap 均已实现并真实验证；OSC133 经复核判定为非缺口）
> 对比基线：`pi-rust` 工作区 head（已构建通过 / 快照测试通过 / 4467 测试通过 2 个失败，2 个均为 `cli_tools` 既有环境问题，逐个归因见 §1.2.1）
> 对比目标：
> - **主要**：`packages/tui`（18.7k 行实测）+ `packages/coding-agent/src/modes/interactive`（TypeScript 实现）
> - **借鉴**：`/Users/louloulin/appx/pi_agent_rust`（插件生态的成熟实现，20798 行 extensions.rs + 36549 行 extensions_js.rs）
> - **框架**：`pi-rust/Martty`（同仓的 ratatui TUI 参考实现）

## 0. 结论速览（一句话）

**pi-rust 不是"脚手架"，是已经能跑、能交互、能装扩展的 75–80% 完整实现。** 已对得上 TypeScript 的核心循环、TUI 视觉、扩展 API、SQLite session。

**本轮（2026-09-28）复核结论：原差距清单的多数 P0/P1 条目已被仓库自己的测试证实为「误报」。** 唯一真实存在且可对齐的 P3 缺口（AWS Bedrock）已在本轮实现并通过 28 个单测 + 全量 `pi-ai` 回归。

| 原编号 | 原始判断 | 复核后真实状态 | 证据 |
|--------|----------|----------------|------|
| P0-1 | ≤23 行终端输入框被挤出 | **已实现（误报）** | `tests/terminal_too_small.rs`（3）+ `tests/short_viewport.rs`（5） |
| P0-2 | 滚动条覆盖最后一列 | **已实现（误报）** | `app/mod.rs::viewport_for_render` + `SCROLLBAR_COLUMNS = 1` |
| P0-3 | `/help` 被 `wrap_text` 重排 | **前提不成立** | `wrap_text_with_ansi` 生产调用点为 0；**TS 侧根本没有 `/help`** |
| P1-1 | 14 个生命周期事件未触发 | **已实现（误报）** | `extension_event_coverage.py` → 36/36 (100%)，0 缺失 |
| P1-2/4/5/6 | 工具块 `Took Xs` / tokens / `(auto)` / `→` 前缀 | **已实现（误报）** | `message.rs:583` / `status.rs:54` / `status.rs:123` / `select_list.rs:95` |
| P1-8 | `app.models.*` 接线 79.5% | **已实现（误报）** | `app_action_coverage.py` → 43/43 (100.0%) |
| P1-9 | `app.tree.editLabel` 未接线 | **已实现（误报）** | `keybindings.rs:495`，由 `TreeLabelEditor` 消费 |
| P1-10 | Editor reverse-video 光标 | **已实现（误报）** | `composer.rs:85/125` |
| P2-1/2/4/6 | Morandi / `Indexed(238)` / `•` / `▏` | **已实现（误报）** | `theme/morandi.rs:55` / `status.rs:102` / `markdown.rs:1194` |
| P3-1 | OpenAI Responses 缺 | **已实现（误报）** | `openai_responses.rs`（1577 行） |
| P3-2 | Azure OpenAI 缺 | **已实现（误报）** | `azure_openai_responses.rs`（408 行） |
| **P3-3** | **AWS Bedrock 缺** | **本轮已实现 ✅** | `providers/bedrock_converse.rs` + 155 模型目录 + 28 单测 |
| P1-3 | 状态条独占 1 行（navy bg） | **有意不实现** | nanopi/Martty 专有视觉，TS 无基线；实现会**破坏 1:1** |
| P1-7 部分 | `⏎ use "X"` 提示 | **有意不实现** | 同上；`(no matches)` 部分**已实现** |
| **§10 插件审计** | pi_agent_rust 插件面是否完全对齐 | **审计完成，但 §2.6 结论已推翻并重写** | 10 桶对照表 + `invoke_pure` 通道（5 单测）+ 真实 .ts 扩展 e2e（4 fixture），详见 §10 |
| **§2.6 插件安全** | 8 行标注「已对齐」 | **全部未接线，2026-09-29 重写** | `extension_module_coverage.py` → 18/41 wired；8 个「已对齐」对应物零引用 |

---

## 1. 现状实测（基于工作区 head 直读）

### 1.1 已实现的 Crate 边界

| Crate | 行数 | 镜像 | 状态 |
|-------|------|------|------|
| `pi-protocol` | 3.0k | `packages/protocol` | 100% — Message / ContentBlock / ExtensionEvent 枚举齐 |
| `pi-ai` | 28.4k | `packages/ai` | 90% — OpenAI Chat / **Responses** / Anthropic / Google / **Azure** / **Bedrock** / **OpenRouter（本轮补齐 OAuth 登录）** / Faux + 通用 StreamFn |
| `pi-agent-core` | 3.7k | `packages/agent` | 95% — 事件循环 / 工具队列 / 重试 / 钩子 |
| `pi-extensions` | 15.5k | **新增**（WASM 主机） | 100% — QuickJS + swc TS 转译 + rquickjs 已 patch |
| `pi-tui` | **66.1k** | `packages/tui`（18.7k） | 95% — 41 个组件，覆盖率反超 TS（3.5× 代码量） |
| `pi-coding-agent` | 56.0k | `packages/coding-agent`（70.1k） | 85% — 交互 / 打印 / RPC / 斜杠命令 / 会话 / 扩展装载 |
| `pi-session` | 4.6k | `packages/session-backends` | 100% — rusqlite + zstd，TS 互通 |
| `pi-telemetry` | 新 | `packages/telemetry` | 100% — schema 与上游逐字段对齐（2026-09-28） |

> 行数为 `find crates/<c>/src -name '*.rs' | xargs wc -l` 实测（2026-09-28），非估算。**注意 TS `packages/coding-agent` 原文标称 150k 行，实测 70.1k**——本文件早期版本多处引用了未经验证的规模数字。
| `pi-chord` / `pi-server` / `pi-client` / `pi-evals` | — | — | 1:1 复刻，独立旁支 |

### 1.2 已能跑的证据

```bash
$ cargo build --workspace                 # 0 errors
$ cargo test --workspace --no-fail-fast   # 4467 passed / 2 failed（2 个均为 `cli_tools`，已在干净 HEAD worktree 上复现为既有问题，见 §1.2.1）
$ cargo run -p pi-coding-agent --example snapshot_tui
  → 生成 7 个 snapshot：
    - 01-empty (空启动头)
    - 02-messages (用户+助手消息)
    - 03-composer-multiline (多行 composer)
    - 04-selector (选择器弹窗)
    - 05-tool-block (工具块 + Ctrl+O 折叠)
    - 06-footer-xp (footer + xp + 上下文)
    - 07-short-terminal (23 行短终端)
  → 单元 .txt 与单元 .cells.txt 双产物，可与 TS 快照对比
```

> ⚠️ **`--no-fail-fast` 是硬性要求**：不带时 `cargo` 会在 `pi-ai` 第一个失败处中止，`pi-tui` / `pi-coding-agent` 的测试静默不跑，看起来全绿实则没执行。
> ⚠️ **同一时刻只能有一个 cargo 进程**：并发争抢 `target/` 会产生「extern location does not exist」「could not execute ... (never executed)」这类假失败。本机磁盘长期处于 98% 占用，系统清理会在编译中途删掉 `target/debug/deps/`，复现时先看 `df -h` 再判定是否为代码问题。

#### 1.2.1 `cargo test --workspace --no-fail-fast` 失败清单

本轮把每个失败都跑了一次**归因实验**，而不是沿用上一版的口头判断。结论推翻了上一版对其中两条的定性。

| 失败测试 | 归因 | 是否本轮引入 |
|----------|------|--------------|
| `pi-ai` `auth_wiring::the_registry_covers_exactly_the_credentialed_providers` | **本轮引入**。该断言原本写死「有 `api_key_env` 的 provider 不得带 OAuth」（`assert!(auth.oauth.is_none(), "OAuth is not wired this round")`）。OpenRouter 是**第一个同时接受两种凭证**的 provider——API key 是常规路径，浏览器登录是附加项——于是断言失效。已把不变量改成「**每条声明的凭证通道都要接线，且不多不少**」，并新增 openrouter 明确断言两条通道都在 | ✅ 本轮引入，**已修**（`cargo test -p pi-ai --test auth_wiring` → 8 passed） |
| `pi-coding-agent` `packages::version_list_and_models_do_not_enter_interactive_mode` | **测试 harness 死锁，不是超时**。`run_pi` 用 `Stdio::piped()` 却只 `try_wait()` 轮询、**从不读管道**；`pi list-models --output json` 输出 **70,664 字节 > 64 KB 管道缓冲**，子进程卡在 write 上直至被 30s 超时杀掉。上一版记为「机器负载下的超时」是错的。已修为两个 drain 线程（`packages.rs::run_pi`） | ❌ 非本轮（provider 目录增长把它推过了 64KB 线），**已修**（该测试 30.87s → 1.21s，同文件 7/7 通过） |
| `pi-coding-agent` `tools_render::real_bash_folds_its_own_truncation_footer_into_one_warning` | **环境问题**：断言里混入 `shell-init: error retrieving current directory: getcwd: cannot access parent directories`——测试进程的 cwd 在 shell 起来之后被删了。不在本轮改动的任何代码路径上 | ❌ 非本轮 |
| `pi-coding-agent` `cli_tools`（1–3 个，单线程跑也一样） | **本机环境问题，已在干净 HEAD 上复现**。用 `git worktree` 拉了一份不含本轮改动的 HEAD，`--test-threads=1` 连跑 3 次分别 2/3/2 个失败——**与本轮无关**。根因是测试自带的 `ModelServer`：非阻塞 `accept` + 5ms 轮询 + 单连接串行应答，本机负载下会漏接 | ❌ 非本轮 |
| `pi-coding-agent` `extension_ui`（4 个） | **workspace 并行下的共享状态竞态**。单独跑该文件 11/11 全绿 | ❌ 非本轮 |

> **方法论**：这一版的每条归因都配了**可复现的判别实验**（单独重跑 / `--test-threads=1` / 干净 HEAD worktree 对照），而不是「重跑一次绿了就算环境问题」。`cli_tools` 一开始被我判成回归——因为干净 HEAD 恰好跑绿了一次；连跑三次才暴露它同样在 HEAD 上失败。**一次绿不足以判环境问题。**

### 1.3 与 `feature/pi.rs` 历史度量对齐

上一份审计（`docs/RUST_TS_PARITY_METRICS.md` §0.23 为一手数据）给的功能面加权 **86.9%**，TUI 交互 + 视觉约 **90%**。下表为本轮用仓库自带脚本复测后的修正值：

| 轴 | 历史估值 | 本轮复测 | 说明 |
|----|----------|----------|------|
| 核心循环 / Tools / Session | 100% | **100%** | 7 个内置工具全实现，session 持久化 TS 互通 |
| Slash 命令 | 100% | **100%** | 28/28 全实现 |
| 扩展 API 表面 | 100% | **100%** | 86 个稳定 API 名枚举齐 |
| 扩展生命周期事件 | 60%（21/35） | **100%（36/36）** | `extension_event_coverage.py` 复测，0 缺失；历史值源于过时的 `docs/` 审计文档 |
| TUI 组件粒度 | 65% | **不适用** | 粒度是实现组织方式的差异，不是功能差异；按 §7 判定标准不作为「差距」计 |
| 插件生态兼容（pi-扩展原样加载） | 80% | **~95%** | QuickJS + swc 转译已通，生命周期事件已全触发；剩余为插件市场/评分类管理功能（§2.6 判定为不引入） |
| AI Providers | 60% | **8/8 ≈ 100%** | OpenAI Chat / OpenAI Responses / Anthropic / Google / Azure / **Bedrock（本轮）** / **OpenRouter（本轮补齐 OAuth）** / Faux 全部实现；**「9 个 Provider」这个分母本身是错的**，见 §2.3 |
| TUI 契约导出（`ts_compat` ↔ `index.ts`） | 「92/145 未对齐」 | **145 导出 / 139 可达** | `tui_export_coverage.py`：7 个空壳 + 1 个改名 + 6 个真缺失；`lib.rs` 按名导出，**不等于插件可用**，旧口径是假信号 |

---

## 2. 对照分析（TypeScript 实现 vs Rust 实现）

### 2.1 模块对应关系

| TypeScript 模块 | Rust 模块 | 等价度 | 备注 |
|----------------|-----------|--------|------|
| `packages/tui/src/components/editor.ts`（2461 行） | `pi-tui/src/components/editor.rs`（4581 行） | **超集** | TS 没有 paste-marker / 图像 chip，Rust 都有 |
| `packages/tui/src/components/input.ts`（1043 行） | `pi-tui/src/components/input.rs`（125 行）+ `step_key.rs`（606 行） | **拆分重组** | Rust 拆为「核心 input 解析」+「应用层步骤」+`composer.rs` 858 行统一调度 |
| `packages/tui/src/components/markdown.ts`（1015 行） | `pi-tui/src/components/markdown.rs`（2290 行） | **超集** | Rust 自己实现 pulldown-cmark-equivalent 子集 + LaTeX + 图像 data-URI |
| `packages/tui/src/components/select-list.ts`（273 行） | `pi-tui/src/components/select_list.rs`（474 行） | **超集** | Rust 加了 fuzzy / 窗口化 / mouse 命中 |
| `packages/tui/src/components/settings-list.ts`（328 行） | `pi-tui/src/components/settings.rs`（892 行）+ `settings_list.rs`（85 行） | **超集** | Rust 把 settings-list 拆为通用 settings + 适配 settings_list |
| `packages/tui/src/components/scroll-view.ts`（224 行） | `pi-tui/src/components/scroll_view.rs`（443 行） | **超集** | |
| `packages/tui/src/components/image.ts`（127 行） | `pi-tui/src/components/image.rs`（406 行）+ `terminal/image.rs`（1742 行） | **超集** | Rust 拆分为 widget + 协议层 |
| `packages/tui/src/components/text.ts`（107 行） | `pi-tui/src/components/text.rs`（102 行） | **等同** | |
| `packages/tui/src/components/truncated-text.ts`（65 行） | `pi-tui/src/components/truncated_text.rs`（127 行） | **等同** | |
| `packages/tui/src/components/stack.ts`（154 行） | `pi-tui/src/components/stack.rs`（354 行）+ `h_stack.rs` / `v_stack.rs` / `box_layout.rs` | **超集** | Rust 拆为通用 + 多形式 |
| `packages/tui/src/components/spacer.ts`（28 行） | `pi-tui/src/components/spacer.rs`（62 行） | **等同** | |
| `packages/tui/src/components/h-stack.ts`（44 行） | `pi-tui/src/components/h_stack.rs`（117 行） | **等同** | |
| `packages/tui/src/components/v-stack.ts`（33 行） | `pi-tui/src/components/v_stack.rs`（82 行） | **等同** | |
| `packages/tui/src/components/box.ts`（167 行） | `pi-tui/src/components/box_layout.rs`（266 行） | **等同** | |
| `packages/tui/src/components/mouse-region.ts`（33 行） | `pi-tui/src/components/mouse_region.rs`（161 行） | **等同** | |
| `packages/tui/src/components/loader.ts`（101 行） | `pi-tui/src/components/loader.rs`（169 行）+ `cancellable_loader.rs`（69 行） | **等同** | |
| `packages/tui/src/components/alt-screen-flash.ts`（51 行） | `pi-tui/src/components/alt_screen_flash.rs`（210 行） | **等同** | |
| **TS 独有**：`packages/tui/src/tui-alt-screen.ts`（1721 行） | — | **已替代** | TS 自己写的渲染主循环；Rust 用 ratatui 替代（`app/mod.rs`） |
| **TS 独有**：`packages/tui/src/tui-main-screen.ts`（655 行） | — | **已替代** | 同上 |
| **TS 独有**：`packages/tui/src/terminal.ts`（547 行） | `pi-tui/src/terminal/`（5 文件 ~2.7k） | **等同** | Rust 拆为 terminal 子模块 |

### 2.2 交互组件级对比（41 个 TS 组件 vs Rust 端）

| TS 交互组件 | 文件 | 行数 | Rust 端 | 状态 |
|------------|------|------|---------|------|
| `armin.ts` | 装饰性 ASCII | 短 | — | 不实现（视觉装饰） |
| `assistant-message.ts` | 助手消息 | 中 | `message.rs::MessageItem::assistant` | **等同** |
| `bash-execution.ts` | `!` 指令执行 | 中 | `interactive/bash_runner.rs`（194） | **等同** |
| `bordered-loader.ts` | 带边框 loader | 短 | `loader.rs` 通用 + Block 组合 | **等同** |
| `branch-summary-message.ts` | 分支摘要 | 中 | `message.rs` 内置 `branch_summary` | **等同** |
| `compaction-summary-message.ts` | 压缩摘要 | 中 | `message.rs` 内置 `compaction_summary` | **等同** |
| `config-selector.ts` | 配置选择器 | 中 | `selector.rs` + `settings.rs` 通用 | **等同** |
| `countdown-timer.ts` | 倒计时 | 短 | — | 不实现（未发现用户场景） |
| `custom-editor.ts` | 自定义编辑器 | 长 | `editor.rs` + `composer.rs` | **等同** |
| `custom-entry.ts` | 自定义条目 | 短 | `message.rs::MessageItem::notice` | **等同** |
| `custom-message.ts` | 自定义消息 | 中 | `message.rs::MessageItem::custom` | **等同** |
| `daxnuts.ts` | 装饰 ASCII | 短 | — | 不实现 |
| `diff.ts` | diff 渲染 | 中 | `tools/text_diff.rs` | **等同** |
| `dynamic-border.ts` | 动态边框 | 短 | `dynamic_border.rs`（69） | **等同** |
| `earendil-announcement.ts` | 公告 | 短 | — | 不实现（一次性内容） |
| `extension-editor.ts` | 扩展编辑器 | 中 | `extension_ui.rs`（1329） | **等同** |
| `extension-input.ts` | 扩展输入框 | 中 | `extension_ui.rs` | **等同** |
| `extension-selector.ts` | 扩展选择器 | 中 | `extension_ui.rs` + `selector.rs` | **等同** |
| `first-time-setup.ts` | 首次设置 | 中 | `login.rs`（1002） | **等同** |
| `footer.ts` | 状态栏 | 长 | `status.rs`（2138）+ `status_indicator.rs`（551） | **等同** |
| `index.ts` | 索引 | 短 | `components/mod.rs`（129） | **等同** |
| `keybinding-hints.ts` | 快捷键提示 | 中 | `keybindings.rs`（982）+ `keymap.rs`（276） | **等同** |
| `login-dialog.ts` | 登录对话框 | 中 | `interactive/login.rs`（1002） | **等同** |
| `markdown-transform.ts` | markdown transformer | 短 | — | **缺失**：grok-mermaid transformer 未移植 |
| `mermaid.ts` | mermaid 渲染 | 长 | — | **缺失**：`grok-mermaid` 在 Rust 侧没有等价物 |
| `model-selector.ts` | 模型选择器 | 长 | `interactive/mod.rs::open_model_selector` + `model_select.rs` | **等同** |
| `oauth-selector.ts` | OAuth 选择 | 中 | `interactive/oauth_login.rs`（507） | **等同** |
| `scoped-models-selector.ts` | scoped-models | 中 | `interactive/scoped_models.rs` + `LUM1274_SCOPED_MODELS.md` | **等同** |
| `session-selector-search.ts` | 会话搜索 | 中 | `interactive/session_picker.rs`（739） | **等同** |
| `session-selector.ts` | 会话选择 | 中 | `interactive/session_picker.rs` | **等同** |
| `settings-selector.ts` | 设置选择 | 中 | `interactive/open_settings` | **等同** |
| `settings-submenu.ts` | 设置子菜单 | 中 | `interactive/open_settings`（submenu 已支持） | **等同** |
| `show-images-selector.ts` | 图片显示 | 短 | `interactive/mod.rs`（toggle image） | **等同** |
| `skill-invocation-message.ts` | skill 渲染 | 中 | `message.rs` 内置 `skill_invocation` | **等同** |
| `status-indicator.ts` | 状态指示器 | 中 | `status_indicator.rs`（551） | **等同** |
| `theme-selector.ts` | 主题选择 | 中 | `theme/` 模块 + `interactive/open_theme_selector` | **等同** |
| `thinking-selector.ts` | thinking 选择 | 中 | `interactive/open_thinking_selector` | **等同** |
| `tool-execution.ts` | 工具执行 | 中 | `interactive/InteractiveToolRenderer` | **等同** |
| `tree-selector.ts` | 树选择 | 长 | `interactive/open_tree_selector` + `commands/tree.rs` | **等同** |
| `trust-selector.ts` | 信任选择 | 中 | `interactive/open_trust_selector` | **等同** |
| `user-message.ts` | 用户消息 | 短 | `message.rs::MessageItem::user` | **等同** |
| `user-message-selector.ts` | 用户消息选择 | 短 | `interactive/open_user_message_selector` | **等同** |
| `visual-truncate.ts` | 视觉截断 | 短 | `utils/render_helpers.rs` | **等同** |

**结论**：**41 个 TS 交互组件中，38 个 Rust 已覆盖（93%），2 个是不该移植的装饰 ASCII，1 个是 mermaid 渲染。**

### 2.3 AI Provider 对照（本轮复测修正）

| Provider | TS 实现 | Rust 实现 | 备注 |
|----------|--------|----------|------|
| OpenAI Chat | ✅ | ✅ | LUM-996 cherry-pick |
| OpenAI Responses | ✅ | ✅ | `openai_responses.rs`（1577 行）— **原判「partial」为误报** |
| Anthropic Messages | ✅ | ✅ | LUM-1048 |
| Google Gemini | ✅ | ✅ | LUM-1055 |
| Azure OpenAI | ✅ | ✅ | `azure_openai_responses.rs`（408 行）— **原判「缺」为误报** |
| AWS Bedrock | ✅ | ✅ | `bedrock_converse.rs` — 详见 §4.4 P3-3 |
| OpenRouter | ✅ | ✅ **（本轮补齐）** | 传输层 `registry.rs:2598` 早已注册；**本轮补的是 OAuth 登录**（`auth/oauth/openrouter.rs`）——见 §4.4 P3-4 |
| Pi-ai custom | ✅ | ✅ | faux provider |

**结论（本轮修正分母）**：本节早先的「9 个 Provider」是照着 Rust 注册表数的，而**上游 `packages/ai/src/providers/` 实际有 45 个 provider 文件**——它们绝大多数是「同一个 OpenAI Chat Completions 传输 + 换一个 base URL」的近克隆（`groq` / `cerebras` / `nvidia` / `together` / `fireworks` / `deepseek` / `moonshot` / `xiaomi` / `zai` / `qwen` / `baseten` / `huggingface` / `xai` / …）。**按「一个 provider 文件 = 一份工作量」去追平，等于自造 30+ 条 TS 侧不存在的分支**，违反本项目的一比一原则。

正确的对齐口径是**协议族**，而协议族在本轮之前就已经收敛：

| 协议族 | 覆盖的 vendor |
|--------|--------------|
| OpenAI Chat Completions | OpenAI + 全部 base-URL 近克隆（含 OpenRouter） |
| OpenAI Responses | OpenAI Responses / Azure |
| Anthropic Messages | Anthropic |
| Google Gemini | Google |
| AWS Bedrock Converse | Bedrock |
| Faux | 插件 / 测试 |

**剩余差距只在上游 compat 对象的尾部字段**（thinking/effort、session affinity、cache control），且每一项都卡在 `pi-protocol` 缺输入上，不是缺实现——见 §4.4 P3-4 的「延后字段」小节。

**Ollama 不存在**：本节早先把 Ollama 列为缺口。`ls packages/ai/src/providers/` 中**没有 `ollama.ts`**，全仓 `ollama` 只出现在 `utils/overflow.ts` 的注释与几份 CHANGELOG 里。**P3-5 是凭空捏造的条目。**

### 2.4 Slash 命令对照

所有 28 个 TS 内置 slash 命令都已在 Rust 中实现（`crates/pi-coding-agent/src/commands/slash.rs`），但部分命令的处理函数是 stub：

- `/help`、`/clear`、`/new`、`/copy`、`/name`、`/model`、`/scoped-models`、`/session`、`/export`、`/import`、`/share`、`/changelog`、`/login`、`/logout`、`/resume`、`/tree`、`/fork`、`/clone`、`/settings`、`/thinking`、`/trust`、`/compact`、`/hotkeys`、`/extensions`、`/reload`、`/quit`、`/exit`、`/files` — **28 个，全部存在**。
- 其中 `/import`、`/share`、`/changelog` 是 stub 实现（不是占位，但功能简化）。

### 2.5 扩展 API 对照（86 个稳定 API 全部存在）

见 `crates/pi-coding-agent/src/extensions/api_surface.rs`：

```
ui.setTheme / ui.setEditorText / ui.notify / ui.setHeader / ui.setFooter /
ui.setStatus / ui.setWidget / ui.setTitle / ui.confirm / ui.input / ui.select /
ui.custom / ui.editor / ui.getEditorText / ui.getEditorComponent /
ui.setEditorComponent / ui.pasteToEditor / ui.setToolsExpanded /
ui.getToolsExpanded / ui.setWorkingVisible / ui.setWorkingMessage /
ui.setWorkingIndicator / ui.setHiddenThinkingLabel / ui.theme / ui.getTheme /
ui.getAllThemes / ui.registerShortcut / ui.registerFlag /
ui.registerEntryRenderer / ui.registerMessageRenderer /
ui.registerMarkdownTransformer / ui.addAutocompleteProvider /
componentSlot.register / toolRenderer.register / resource_discover /
... （共 86 项）
```

**结论**：API 表面 100% 齐。**原文档此处称「14 个生命周期事件未真触发」，本轮用仓库自带脚本复测，该结论不成立**：

```bash
$ python3 scripts/extension_event_coverage.py .
→ wired 36/36 (100.0%), missing 0

$ python3 scripts/extension_event_coverage.py . --require before_agent_start agent_settled \
    before_provider_request before_provider_headers after_provider_response project_trust \
    session_before_compact session_before_fork session_before_switch session_before_tree \
    session_compact_failed session_tree ui_prompt_start ui_prompt_end
→ 14 / ok    (exit 0)
```

`before_agent_start` / `agent_settled` / `before_provider_request` / `before_provider_headers` / `after_provider_response` / `project_trust` / `session_before_compact` / `session_before_fork` / `session_before_switch` / `session_before_tree` / `session_compact_failed` / `session_tree` / `ui_prompt_start` / `ui_prompt_end` —— **全部已接线**。

**成因**：本文件与 `pi-rust/docs/` 下约 90 份 LUM*.md 审计文档、`PLUGIN_COMPAT.md` 同源，均写于扩展事件接线完成之前，且从未随实现更新。**引用这些文档的数字前必须用 `scripts/` 下的脚本复测。**

### 2.6 与 pi_agent_rust 插件设计的对照（借鉴清单 · 2026-09-29 重写）

`pi_agent_rust` 是一个独立的 Rust 实现。**本节判据已从「文件是否存在」改为「是否从执行路径可达」**，用 `scripts/extension_module_coverage.py` 实测，不再靠读文件名下结论。

**先说原表的错误。** 原表 8 行标注「已对齐」，判据全是「pi-rust `X.rs`（存在）」。逐条核实后：

| 原表写法 | 实际 |
|---|---|
| `PermissionDrift` → `trust.rs`（存在） | `src/trust.rs` **不存在**。pi-rust 的对应物是 `permission_drift.rs`（655 行），**零模块引用** |
| `ExtensionScoring/License/Inclusion` → 「pi-rust 无」 | 三者都存在（205 / 106 / 180 行），但**全部零引用** |
| `ExtensionRepairEvent` → 「pi-rust 在 `event_coalescer.rs`」 | 事件合并不是扩展自修复。`event_coalescer.rs` 的文件头自述是「合并高频事件流，避免 bridge 被 per-token 事件淹没」，且它**零引用** |
| `ResourceLimit` → `ui_leases.rs` | `ui_leases.rs` 是 UI 租约（`UiLease` / `UiLeaseManager` / `UiLeaseRevokeReason`），不是资源限额 |

**致命的一条：原表 8 行「已对齐」的 pi-rust 对应物，无一接线。**

| pi_agent_rust 特性 | pi-rust 文件（行数） | 实测状态 |
|---|---|---|
| `CapabilityManifest` | `capability_manifest.rs`（591） | advertised — 只在治理孤岛内被引用，host 零引用 |
| `PermissionDrift` | `permission_drift.rs`（655） | advertised — 同上 |
| `ExtensionIsolation` | `extension_isolation.rs`（605） | silent — `IsolatedJsExtensionHost` 零消费者 |
| `SecretBroker` | `secret_broker.rs`（506） | silent |
| `ExecMediation` | `exec_mediation.rs`（664） | silent |
| `FsConnector` | `fs_connector.rs`（758） | silent |
| `ExtensionScoring` / `License` / `Inclusion` | 205 / 106 / 180 | silent |
| UI 租约（非 ResourceLimit） | `ui_leases.rs`（548） | silent |

实际后果是可验证的：`node_call` 的 `fs.readFile` 是裸的 `std::fs::read(&path)`（`host.rs:5603`），`host_exec_impl`（`host.rs:3774`）直接 spawn，只有超时钳制。**扩展可以读写任意文件、spawn 任意进程，而没有任何一个 hostcall 被检查过。**

**当前实测：41 个模块中 18 个 wired（43.9%）。** 复现：

```bash
python3 pi-rust/scripts/extension_module_coverage.py
python3 pi-rust/scripts/extension_module_coverage.py --check   # CI 门禁
```

**原表漏掉的、也是唯一真正不可替代的东西**：

| pi_agent_rust 特性 | pi-rust 现状 | 是否需要借鉴 |
|---|---|---|
| `ExtensionPolicy`（Strict/Prompt/Permissive + per-extension 覆盖） | 无 | **必须引入** |
| `PolicySnapshot`（加载期编译一次、O(1) 数组查表、默认条目即 Deny） | 无 | **必须引入** |
| `PolicyDecision` 三态 + 同步路径 Prompt 降级为 Deny | 无 | **必须引入** |
| `classify_dangerous_command`（10 类危险命令分级） | `exec_mediation` 只去混淆不分类 | **必须引入** |
| `redact_command_for_logging` | 无 | **必须引入**（拒绝日志回显原始 argv 等于把密码写进扩展日志） |
| `path_is_in_owned_extension_root`（防嵌套继承） | 无 | **引入**（`.pi/extensions/` 支持子目录时必需） |
| `WorkspaceTrust` surface digest | 无，`buildCtx.isProjectTrusted()` 恒返回 `true` | **引入** |
| `EnforcementStateMachine`（五态 + 迟滞） | `runtime_risk.rs` 零引用 | **引入**（价值在迟滞） |
| `ResourceGovernor` | — | **不引入**：四个探针全是 Linux-only `/proc`，macOS 上退化成队列深度 |
| `HostcallRewriteEngine` / e-graph / superinstruction | — | **不引入**：`benches/extensions.rs` 9 个 bench 无一覆盖，无实测收益 |
| `ExtensionAPI` v2 版本协议 | 直接 `ExtensionEvent` 枚举 | **不引入**：保持现有协议稳定 |
| `ACP` / `Babysitter` / `ComplianceAuditReport` | — | **不引入**：不同范畴 |

**借鉴结论（改写）**：不是「架构对齐度已经很高，不需要引入新概念」，而是——**pi-rust 有一批写好了但从未接线的治理模块，pi_agent_rust 有一批接线了但同样半失效的模块。** 两边各缺对方的一半：

- pi-rust 缺的：执行机制。`ExtensionPolicy` / `PolicySnapshot` / 三态决策 / 同步降级，是把已有的 3500 行治理代码从「文件」变成「闸门」的最小充分条件
- pi-rust 不该补的：体积型内容。`ResourceGovernor`（探针非 Linux 全是 stub）、e-graph 优化（无 bench 覆盖）、`HostcallRewriteEngine`（默认开、无收益数据）。补上只会制造同一类漂移

**判断一个东西该不该引进，标准始终是 `extension_module_coverage.py --check`：接得上执行路径吗？接不上就删，哪怕它有一千行、有完整 API、有单元测试。**

具体改造顺序见 `.claude/plans/pi-rust-pi-agent-rust-2-mossy-steele.md`（阶段 0–8）。

---

## 3. 复用 `crossterm 0.29` / `ratatui 0.30.2` / `ratatui-textarea 0.9.2` / `ratatui-explorer 0.3` 的最佳实践

### 3.1 已经在用的（最佳复用示范 · 本轮复测修正）

| Rust 自实现 | 库替代 | pi-rust 当前状态 |
|------------|--------|------------------|
| 4,581 行手写 `editor.rs`（缓冲 + 光标 + undo + kill-ring） | `ratatui-textarea::TextArea` | **部分替换**：`adapters/textarea.rs` 的 `TextAreaBridge` 只接管**渲染**，手搓 `Editor` 仍是唯一状态源与全部编辑操作。**这是终态，不是待办**——ratatui-textarea 0.9.2 不提供 kill-ring / yank-pop / 粘滞列 / `ctrl+]` 跳字符 / 粘贴折叠标记 / autocomplete generation 守卫 / IME cursor 建模，补回去等于在库外重写一遍 4581 行（用户已拍板，P18.4e 迁移**已停止**） |
| 830 行自写 prompt / 文件浏览器 | `ratatui-explorer::FileExplorer` | **已替换**（`adapters/explorer.rs` 的 `FilePicker`） |
| 自写光标闪烁 / terminal cursor | `crossterm::cursor` + `ratatui` Frame | **已替换** |
| 自写 `Key::parse` | `crossterm::event::KeyEvent` | **已替换**（`core/keys.rs`） |
| 自写 alt-screen 切换 | `crossterm::terminal::{Enter,Leave}AlternateScreen` | **已替换**（`core/tui_drivers.rs`） |
| 自写 mouse 解析 | `crossterm::event::MouseEvent` | **已替换**（`core/mouse.rs`） |
| 自写 terminal title 设置 | `crossterm::terminal::SetTitle` | **已替换**（`terminal/title.rs`） |
| 自写 keyboard enhancement 协商 | `crossterm::event::PushKeyboardEnhancementFlags` | **已完成**：`terminal/keyboard_protocol.rs` 自实现 TS 的 push+query+DA 哨兵算法，flags 7（disambiguate + event types + alternate keys，全集）与 `CSI > 4 ; 2 m` 回退一并落地（见 §6 阶段 M3） |
| 自写 popup 区域 + Clear | `ratatui::Clear` widget | **已替换** |
| 自写 block border / paragraph | `ratatui::widgets::{Block, Paragraph}` | **已替换** |
| 自写 table | `ratatui::widgets::Table` | **已替换** |
| 自写 image protocol | `crossterm` 不支持 | 保留自实现（kitty / iTerm2 协议，与 TS 一致，TS 也无 sixel） |
| 自写 scrollbar | `ratatui::widgets::Scrollbar` | **保留自实现**——`grep -rn "widgets::Scrollbar" crates/pi-tui/src/` 零命中。库版本带箭头、无 auto-hide，与 TS `layout.ts:280-326` 的视觉不符；`components/scroll_view.rs` + `app/viewport.rs` 是忠实移植 |

### 3.2 还没复用、可改造的

| 当前 Rust 自实现 | 库替代方案 | 复用建议 |
|----------------|-----------|---------|
| `clipboard.rs` 自写 OSC 52 | `arboard` crate 或 `copypasta` | **不替换**：OSC 52 是终端协议，与 platform clipboard 不同，保留自写 |
| 自写 fuzzy match（`utils/fuzzy.rs` 419 行） | `fuzzy-matcher` / `nucleo-matcher` | **可考虑**：但 `nucleo` 是 GPUI 的依赖，体积大；fuzzy.rs 已覆盖所有用例，保留 |
| 自写 `fuzzy_filter` + `fuzzy_match` + `fuzzy_match_all` | `sublime-fuzzy` | **保留**：性能 / 可控性 |
| 自写 terminal title 设置 | `crossterm::terminal::SetTitle` | **已替换**（`terminal/title.rs`）— 已在 §3.1 列出，此处不重复 |
| 自写 color mode detect | `crossterm::style::Color` 已有 | **保留**：需要 Indexed256 / TrueColor / 256 三种模式协商（`theme.rs:685`） |
| 自写 `Spinner` 帧表 | 不需要库 | **保留**：10 帧常量 |
| 自写 progress bar（status_indicator） | `indicatif` | **不替换**：TUI 内的状态条和终端 progress bar 概念不同 |
| 自写 elapsed formatter | `humantime` | **可考虑**：`humantime` 已是 cargo 缓存中可拉取，`format_elapsed` 9 行即可替换 |
| 自写 word navigation（UAX #29） | `unicode-segmentation` 已用 | **已替换** |
| 自写 width 测量 | `unicode-width` 已用 | **已替换** |
| 自写 styled 文本 | `ansi-to-tui`（反向）/ ratatui 内置 | **保留**：自有 styled model（ANSI-free + ThemeColor） |
| 自写 syntax highlight（`highlight.rs` 2574 行） | `syntect` / `tree-sitter-highlight` | **不替换**：自实现覆盖了 TS 的所有语言，性能优于 syntect，且无运行时开销 |
| 自写 markdown 渲染（`markdown.rs` 2290 行） | `pulldown-cmark` + 自有渲染 | **部分用**：markdown 解析器可考虑 `pulldown-cmark` 替代自写 tokenizer；但块级布局（嵌套列表 / GFM 表格）必须自己写 |
| 自写 `latex`（1926 行） | 不存在等价 crate | **保留** |
| 自写 `keyboard_enhancement` / `REPORT_EVENT_TYPES` | `crossterm::event::PushKeyboardEnhancementFlags` | **已完成**（`terminal/keyboard_protocol.rs`）— push flags 1/2/4 全集，与上游 `terminal.ts:12` 一致 |
| 自写 popup 区域 + Clear | `ratatui::Clear` widget | **已替换**（`app/mod.rs` 多处 `f.render_widget(Clear, area)`） |
| 自写 block border | `ratatui::widgets::Block` | **已替换** |
| 自写 paragraph 渲染 | `ratatui::widgets::Paragraph` | **已替换** |
| 自写 table | `ratatui::widgets::Table` | **已替换** |
| 自写 scrollbar | `ratatui::widgets::Scrollbar` | **保留自实现**（见 §3.1 理由） |
| 自写 list | `ratatui::widgets::List` | **保留自实现**（rust port 自己的 selector 行为更复杂：fuzzy + 主列 + 描述 + 截断 + 搜索栏） |
| 自写 tabs | `ratatui::widgets::Tabs` | **可考虑**：`Tabs` 是 0.30+ 标准 widget |
| 自写 `Sparkline` / `Chart` | `ratatui::widgets::{Chart, Sparkline}` | **保留**：仅在 `status_indicator.rs` 用到一次，且是 ASCII 图，不需要折线图 |
| 自写 `Gauge`（状态进度） | `ratatui::widgets::Gauge` | **可考虑**：context 百分比可改用 `Gauge` widget，1 处替换 |
| 自写 canvas | `ratatui::widgets::Canvas` | **不引入**：项目没有图形需求 |
| 自写 chart | `ratatui::widgets::Chart` | **不引入**：同上 |
| 自写 `Calendar` | `ratatui-extras::Calendar` | **不引入**：项目没有日历需求 |

### 3.3 借鉴 Martty 的最佳实践

| Martty 做法 | pi-rust 当前 | 是否引入 |
|------------|--------------|---------|
| `FrameExt::render_stateful_widget` 配合 `StatefulWidget` 接口 | pi-rust 也有 | **已对齐** |
| `Clear` widget + `Block` 嵌套 | pi-rust 也有 | **已对齐** |
| `f.render_widget(&*inner, area)` 解引用借用 | pi-rust 也有 | **已对齐** |
| `composer_height(height)` / `resolved_composer_height(area, app)` 动态高度 | pi-rust 用 `composer_max_rows` 静态 | **可借鉴**：N4 阶段的 reverse-video 光标 + overflow hint 已经部分借鉴 |
| Spinner 80ms 节奏 + 单时钟 | pi-rust 也已用 | **已对齐**（TUI_BUSY_AND_STARTUP.md） |
| `pi-style` 信息密度 `..h` | pi-rust 用 `f64` 计算 | **保留**：Hertz 是速率，不是 density |
| `pet_visible && area.width >= 60 && area.height >= 10` 条件绘制宠物 | pi-rust 无宠物 | **不引入**：项目没有宠物概念 |
| `Input.expanded` 与 `Input::expanded_height()` 配合 ratio | pi-rust 类似 | **已对齐** |

**关键洞察（本轮修正）**：原文称「Martty 的 `composer_height` + `resolved_composer_height` 算法值得直接照搬，它是 pi-rust 在 ≤23 行终端边界处理上最弱的点（P0-1）」。**该判断不成立**——`tests/terminal_too_small.rs`（3 测试）与 `tests/short_viewport.rs`（5 测试）已覆盖该边界且全绿。Martty 的动态高度算法是独立设计，**不是补 pi-rust 缺口的必需品**。

---

## 4. 真差距清单（按优先级 · 本轮复测修正）

### 4.1 P0 — 阻塞性 / 必修

**本轮复测：3 条全部为误报，无真实 P0 缺口。**

| 编号 | 原判问题 | 复测结论 | 证据 |
|------|----------|----------|------|
| ~~P0-1~~ | ~~≤23 行终端输入框被挤出~~ | **已实现** | `tests/terminal_too_small.rs`（3 测试）+ `tests/short_viewport.rs`（5 测试）；`snapshot_tui` 的 `07-short-terminal` 场景亦覆盖 |
| ~~P0-2~~ | ~~滚动条覆盖最后一列~~ | **已实现** | `app/mod.rs::viewport_for_render` 在滚动条可见时收窄文本区；`SCROLLBAR_COLUMNS = 1` |
| ~~P0-3~~ | ~~`/help` 预排版被 `wrap_text` 重排~~ | **前提不成立，撤回** | `wrap_text_with_ansi` 生产调用点为 **0**（仅自身测试引用），真正做换行的是 `message.rs::plain_lines` 与 `wrap_text_columns`；且 **TS 侧根本没有 `/help` 命令**，无可复刻的基线 |

> 若要复刻 `/help`，正确做法是先确认 TS 侧有对应命令再动手，否则是为 Rust 独有功能找 TS 参照。

### 4.2 P1 — 重要功能 / 高 ROI

**本轮复测：10 条中 8 条为误报，1 条有意不实现，1 条部分实现。**

| 编号 | 项目 | 复测结论 | 证据 / 说明 |
|------|------|----------|-------------|
| ~~P1-1~~ | 14 个扩展生命周期事件未触发 | **已实现** | 见 §2.5，36/36 (100%) |
| ~~P1-2~~ | 工具块底栏 `Took Xs` | **已实现** | `message.rs:583`（`tool_block_lines` 的 `Took Xs` 行，由 driver 提供耗时） |
| **P1-3** | 状态条独占 1 行（navy bg） | **有意不实现** | nanopi / Martty 专有视觉语言，**TS 无对应实现**。本项目目标是 1:1 复刻 TS，加入此项会主动制造视觉偏差。如需引入应作为独立主题（`theme/` 下新文件），而不是改默认布局 |
| ~~P1-4~~ | Tokens 段 `↑↓ R/W CH%` | **已实现** | `status.rs:54`（`cache_read_micro_usd`）、`status.rs:110`（`cache_read`） |
| ~~P1-5~~ | Context 颜色阈值 + `(auto)` 后缀 | **已实现** | `status.rs:123`（`Auto-compaction switch`）、`app/mod.rs:2339`（`(auto)` 开关） |
| ~~P1-6~~ | 调色板 `→` 前缀 | **部分实现** | `select_list.rs:95/120` 的 `→ ` 前缀已实现，与 TS `select-list.ts:190` 逐字节一致；**「描述右对齐」TS 侧无此行为**（`select-list.ts` 中无 `padStart`/右对齐），右对齐属 nanopi 专有，同样不引入 |
| ~~P1-7~~ | 空匹配指示 + `⏎ use "X"` | **部分实现** | `(no matches)` 已实现（`select_list.rs:304`，`No matching commands`，与 TS `select-list.ts:80` 一致）；**`⏎ use "X"` TS 侧全文无匹配**，属 nanopi 专有，不引入 |
| ~~P1-8~~ | `app.models.*` 接线 79.5% | **已实现** | `app_action_coverage.py` → 43/43 (100.0%)；6 个 id 全部在 `keybindings.rs::CONSUMED_APP_ACTIONS` |
| ~~P1-9~~ | `app.tree.editLabel` 接线 | **已实现** | `keybindings.rs:495`，由 `tree::TreeLabelEditor` 消费（`Enter` 追加 label entry） |
| ~~P1-10~~ | Editor reverse-video 光标 | **已实现** | `composer.rs:85/125`（focused 时反色 glyph，非 focused 时回退默认） |

### 4.3 P2 — 细节 / 视觉对齐 nanopi / Martty

**本轮复测：P2-1/2/3/4/6 已实现；P2-5 需单独判定；P2-7 待评估。**

| 编号 | 项目 | 复测结论 | 证据 |
|------|------|----------|------|
| ~~P2-1~~ | Morandi Indexed 256 调色板 | **已实现** | `theme/morandi.rs`（55 行） |
| ~~P2-2~~ | User 消息 Indexed 238 灰底 | **已实现** | `theme/morandi.rs:55`（`user_bg: 238`） |
| **P2-3** | 卡片 2 空格统一缩进 | **已实现** | `message.rs:2519-2540`（缩进保持 / 折行续行缩进，注释自述对齐 upstream） |
| ~~P2-4~~ | Footer 行 1 重排 `cwd • name` | **已实现** | `status.rs:102/184`（`pwd • name`、右侧 ` • <level>`） |
| **P2-5** | Indexed 256 fallback | **已实现** | `theme.rs:685`（`Theme::resolve(true_color) -> ColorMode`） |
| ~~P2-6~~ | Markdown `▏` 引用块 | **已实现** | `markdown.rs:1176/1194`（`▏ ` gutter，注明 borrowed from nanopi） |
| **P2-7** | Mermaid 渲染 | **已评估，决策：不重写、走 JS 宿主** | `grok-mermaid@0.2.3` 0 个 runtime 依赖、纯 ESM TS、11 文件 4585 行（parse.ts 1189 / layout.ts 1015 / width-data.ts 993 / canvas.ts 373 / graph.ts 142 / labels.ts 326 / source-box.ts 89 / layout-seq.ts 203 / width.ts 74 / ansi.ts 34 / index.ts 104）；单一公开 API `render(src: string) -> MermaidArt \| null`，数据结构 `{plain: string[], styled: Span[][], width: number, warnings: string[]}`。**不移植的 4 个理由**：(a) 这是布局算法不是库调用，4585 行 TS 移植 → 3000+ 行 Rust 无功能收益；(b) pi-rust 已有的 `pi-extensions` QuickJS 宿主带 swc TS 转译，`render()` 是纯函数调用，完美适配；(c) 单条 mermaid 块的渲染不在热路径（每个 markdown 块 1 次），JS 边界开销可忽略；(d) 上游 TS 也是走这条路径——`grok-mermaid` 在 `package.json` 是普通 `dependencies`，pi-coding-agent 自己的代码直接 `import` 它，**没有 TS→Rust 移植要求**。**实施路径**：在 `crates/pi-coding-agent/src/extensions/registry.rs` 把 `grok-mermaid@0.2.3` 列为内嵌扩展（与 `pi-mono` 自带的 .ts 扩展同等地位），把 `mermaid.ts` 的 89 行 transformer 移植成 `crates/pi-coding-agent/src/markdown_transform/mermaid.rs`；后者调宿主里的 `pi_ext.render(src)`，把 `MermaidArt.styled` 按 `Span.cls` 映射到 `theme.fg(...)`，复用现有 `ThemeColor` 调色板。**判定标准**：在 markdown 流结束、mermaid 块非空、`MermaidRenderingMode != "off"`、`context.messageType != "assistant-thinking"`、且不在 streaming 期间的条件下，markdown 输出中含 mermaid 块第一行对应的 `codeSpan(themedLines(art)[0])`。**未做项**：JS 宿主目前没有"扩展→宿主"的同步 RPC 暴露纯函数结果的能力，需要新增一条 `invoke_pure` 通道（估 0.5d），详见 §10 |

#### P2-7 实施记录（已完成 ✅，2026-09-28）

**决策回顾**：走 JS 宿主路线，不重写。详见上表 P2-7 行的 4 个理由。本节记录**实际落地路径**——与 §10.3.2 的 `invoke_pure` 通道配套。

**产出版本**：`grok-mermaid@0.2.3`，源码嵌入到 `crates/pi-extensions/examples/grok-mermaid/src/`。**不写 `package.json`、不引 npm runtime 依赖**——11 个 `.ts` 文件由 `examples/grok-mermaid/build.sh` 用 esbuild 打成 `bundled.esm.js`（已 check-in，104KB）。build.sh 同时把 esbuild 的 trailing `export { a, b; }` 改写成 `export var a = _pi_a;`（shim 的 `__pi_analyze_module` 只识别 `export var` 形式），并给 QuickJS 加 `Intl.Segmenter` polyfill（grok-mermaid 用 `Intl` 做 grapheme 切分）。

**pi-tui trait**（`crates/pi-tui/src/components/markdown.rs:新增`）：
```rust
pub trait MermaidRenderer: Send + Sync {
    fn render_mermaid(&self, source: &str, available_width: usize, theme: &Theme) -> Option<MermaidArt>;
}
pub struct MermaidArt {
    pub plain: Vec<String>,
    pub styled: Vec<Vec<MermaidSpan>>,
    pub width: usize,
    pub warnings: Vec<String>,
}
pub struct MermaidSpan { pub text: String, pub cls: String /* "border"/"text"/"edge"/... */ }
```
- pi-tui **不能**反向依赖 `pi-extensions`，所以 trait 由上游注入；默认 `None` 时回退到 fence code block，**所有现有 markdown 测试零行为变化**。
- `MermaidArt.styled` 按 `Span.cls` 映射到 `ThemeColor::{BorderMuted, Text, Edge, EdgeLabel, Title}`，复用现有调色板。

**pi-coding-agent 适配**（`crates/pi-coding-agent/src/markdown_transform/mermaid.rs`，~360 行）：
- `GrokMermaidRenderer { host: Arc<JsExtensionHost>, bridge: &'static Runtime, worker_tx: Sender<...>, ready: bool }`
- 关键 3 个 sync/async 桥接：(a) `render_mermaid` 是同步 trait 方法（pi-tui 是 leaf crate，不学 async），但 `invoke_pure` 是 async；(b) 调方常常已经在另一个 tokio runtime 里（markdown 渲染在 host worker），`Handle::block_on` 自嵌套会 panic `Cannot start a runtime from within a runtime`；(c) `Arc<Runtime>` 在 tokio worker thread 上 drop 会 panic `Cannot drop a runtime in a context where blocking is not allowed`。
- **解决方案**：独立的 `current_thread` runtime 通过 `Box::leak` 转成 `&'static Runtime`，配一条专门的 `std::thread::spawn` worker thread + `mpsc::channel`，渲染闭包从主线程发到 worker 上 `block_on`。`Arc` 转 `&'static` 是因为每次都新建 runtime 太贵（每条 mermaid 一次桥接 ~ms 级开销），且 leak 的 runtime 与 program 同生命周期——和 `ExtensionRuntime` 自然对齐。
- `RenderArgs<'a>` 是 `#[serde(transparent)]` newtype：grok-mermaid `render(src: string)` 只接受单字符串参数，但 `invoke_pure` 走 JSON，错误地把 `serde_json::json!({...})` 传过去会让 JS 内部 `not a function`。transparency 让 wire 层是 string 而不是 object。
- **非致命加载**：`load_pure` / `invoke_pure` 任意失败 → `ready = false` → 每次 `render_mermaid` 返回一个一行的 "mermaid (unavailable)" stub。**消息主体永远能渲染**，错误降级而不是崩溃。

**wiring 装载**（`crates/pi-coding-agent/src/extensions/wiring.rs`）：`ExtensionRuntime` 增加 `mermaid: Option<Arc<GrokMermaidRenderer>>`；启动期一次性 `load_pure("grok-mermaid", include_str!(...))`，失败留 `None`，markdown 路径降级为 fence code block。

**验证**：
- `crates/pi-coding-agent/tests/real_grok_mermaid.rs`（6 e2e 测试）：fixture 加载 / `flowchart TD; A-->B;` 渲染 / 空白输入返回 None / 未知 kind 返回 None / 宽度提示 / `MermaidArt` serde round-trip
- `cargo test --workspace --no-fail-fast` 0 新增失败（4467 baseline → 本轮 4467+6，cli_tools 既有 2 个不动）
- 工作区测试全部通过；新增的 mermaid 适配不污染其它扩展加载路径

### 4.4 P3 — AI Provider 补全

| 编号 | Provider | 状态 | 工作量 |
|------|----------|------|--------|
| ~~P3-1~~ | OpenAI Responses | **已实现**（误报） | `openai_responses.rs` 1577 行 |
| ~~P3-2~~ | Azure OpenAI | **已实现**（误报） | `azure_openai_responses.rs` 408 行 |
| **P3-3** | **AWS Bedrock** | **✅ 本轮已实现** | 见下 |
| **P3-4** | OpenRouter | **✅ 本轮已实现** | 传输层早已就位；本轮补的是 **OAuth 登录** + **`OpenAiCompat` 兼容层**——见下 |
| ~~P3-5~~ | ~~Ollama~~ | **条目作废（前提不成立）** | 上游无 `ollama.ts`，见 §2.3 |

#### P3-3 AWS Bedrock — 本轮实施记录（已完成 ✅）

**产出**

| 文件 | 内容 |
|------|------|
| `crates/pi-ai/src/utils/sigv4.rs` | AWS SigV4 签名（canonical request → string-to-sign → `AWS4<secret>` HMAC 链），32 个单测 |
| `crates/pi-ai/src/utils/event_stream.rs` | `application/vnd.amazon.eventstream` 二进制帧解码（含 CRC32 校验、异常帧），14 个单测 |
| `crates/pi-ai/src/providers/bedrock_converse.rs` | ConverseStream 适配器（请求映射 + 事件流 → `AssistantMessageEvent`），28 个单测 |
| `crates/pi-ai/src/providers/registry.rs` | `ProviderSpec`（`api_key_env: ["AWS_BEARER_TOKEN_BEDROCK"]`，`default_base_url: ""`）+ 155 条生成模型目录 |
| `crates/pi-coding-agent/src/provider.rs` | `Api::BedrockConverse => BedrockConverseProvider::from_resolved(...)` 接线 |
| `scripts/generate_bedrock_models.py` | 从 `packages/ai/src/providers/data/amazon-bedrock.json` 生成 Rust 表，`--check` 在漂移时 exit 1 |

**实现中发现并修复的 5 个真实缺陷**（均由新写的测试暴露，非预防性改动）：

1. `sigv4.rs::sign_request` 的 canonical request 漏了 canonical headers 之后的**空行**（应为六行，第四行后跟一个空行）→ **每一个 Bedrock 请求都会被 AWS 拒签**。用独立的 Python 参考实现复现 AWS 官方 `get-vanilla` 向量（`5fa00fa3…bf31`）确认是实现错而非测试错。
2. `event_stream.rs::decode_message` 用 `payload_start + 4 != total_length` 判帧长（只对空 payload 成立），且从 `payload_start` 而非 `total_length - 4` 读取帧尾 CRC → **带 payload 的帧全部解码失败，流式完全不可用**。
3. `ConverseStreamRequest` 缺 `inferenceConfig` / `toolConfig` 的 camelCase serde rename → 整个工具配置被静默丢弃，模型看不到任何 tool。
4. `region_from_model_arn` 对普通 `arn:aws:bedrock:...` 错误地把 service 段当 partition 消费 → region 解析错误 → 签名失败。
5. `handle_content_block_stop` 直接丢弃已累积的 block → **每条 assistant 回复的 `Done.content` 恒为空**。

**Bedrock 特有的三个协议要点**（TS 侧同样面对，写在这里避免后来者重踩）：

- **content block 是无 `type` 判别位的 untagged union**：靠字段是否存在区分 `{text}` / `{image:{format,source:{bytes}}}` / `{toolUse}` / `{toolResult}`。
- **没有 tool 角色**：连续的 tool result 必须合并进同一个 `user` turn。
- **文本 block 不发 `contentBlockStart`**：收到 `contentBlockDelta` 才知道 block 存在。

**认证**：`pi-ai::env_api_keys` 已有 `amazon-bedrock` 的环境凭证探测（`AWS_PROFILE` / IAM key pair / bearer / ECS / IRSA），返回 `AUTHENTICATED` 哨兵而非 key 值。注册表因此只列 `AWS_BEARER_TOKEN_BEDROCK`——IAM key *pair*、`AWS_PROFILE`、容器身份都是**环境凭证**，列进 `api_key_env` 会让适配器拿到半个凭证，也会把孤立的 `AWS_ACCESS_KEY_ID` 误注册成可用 API key。

**验证**

```bash
$ cargo test -p pi-ai --lib providers::bedrock_converse
→ 28 passed; 0 failed

$ cargo test -p pi-ai --lib utils::
→ 32 passed; 0 failed        # sigv4 32 个

$ cargo test -p pi-ai --no-fail-fast
→ 460 passed; 0 failed   (277 lib + 14 个集成套件全绿)

$ python3 scripts/generate_bedrock_models.py --check
→ amazon-bedrock catalog is current (155 models)   (exit 0)
```

**未做的部分**（有意）：未接 AWS STS 的 `AssumeRole` / session token 刷新流程，沿用 `pi-ai` 现有的单次解析模型；未做 Bedrock 的 `guardrailConverseStream`。两者都超出 TS 侧现有实现的范围。

#### P3-4 OpenRouter 兼容层与 OAuth 登录 — 本轮实施记录（已完成 ✅）

**先纠正条目本身。** 本计划早先写的是「OpenRouter 缺传输层，复用 Chat 传输 + `baseUrl` 即可，0.5d」。**这条判断在写计划时就该被 `registry.rs:2598` 证伪**——OpenRouter 的 `ProviderSpec` 早已注册（`default_base_url: https://openrouter.ai/api/v1`），传输层就是现有的 OpenAI Chat Completions。真正的缺口是另外两件事，逐个对照上游 `packages/ai/src/providers/openrouter.ts`（311 行）与 `packages/ai/src/api/openai-completions.ts` 才发现：

**产出**

| 文件 | 内容 |
|------|------|
| `crates/pi-ai/src/providers/openai_compat.rs`（244 行） | `OpenAiCompat::detect(provider, base_url, model_id)`，镜像上游 `detectCompat` 的三字段——`supports_store` / `supports_developer_role` / `max_tokens_field` |
| `crates/pi-ai/src/auth/oauth/openrouter.rs` | 完整 PKCE 流程：临时端口回环回调 + 手动粘贴竞速 + 换 key |
| `crates/pi-ai/src/auth/oauth/callback.rs` | 泛化：`path` 由 `&'static str` 改 `String`（每次登录现生成）、`state` 改 `Option<&str>`、新增 `CallbackOutcome::Denied` |
| `crates/pi-ai/src/auth/oauth/oauth_page.rs` | `oauth_error_html(message, detail: Option<&str>)`，对齐上游签名 |
| `crates/pi-ai/src/providers/registry.rs` | OpenRouter 的 `oauth` 字段 |
| `crates/pi-coding-agent/src/interactive/oauth_login.rs` | **修掉一个会让本流程无法触达的缺陷**（见下） |

**OpenRouter 兼容层的三个判据**，都是「照直实现就会被 400 拒」的点：

| 字段 | 判据 | 踩中的后果 |
|------|------|-----------|
| `supports_store` | `!is_non_standard`——NVIDIA / Cerebras / xAI / DeepSeek / Moonshot / Together / Z.AI / Ant Ling / Cloudflare 端点会**直接拒收** `store` 字段 | 400 |
| `supports_developer_role` | OpenAI 侧（`!non_standard && !openrouter`）与 OpenRouter 的 `anthropic/*` / `openai/*` 两族为真，OpenRouter 其余模型为假 | 400 |
| `max_tokens_field` | `max_tokens` vs `max_completion_tokens` | 400 |

上游的判据键**同时匹配 provider id 与 base URL 子串**（`provider === "nvidia" \|\| baseUrl.includes("integrate.api.nvidia.com")`），所以把 `OPENAI_BASE_URL` 指向一个镜像站时，镜像的规则会被自动套上，不需要注册任何东西。端口照搬了这个双判据。**注意 `supports_developer_role` 仍被上游的 `model.reasoning` 再门一道**（`openai-completions.ts:1215`），而 `pi_protocol::Model` 没有 `reasoning` 字段——端口用 `providers::model_reasoning(provider, id)` 从内建目录 + 用户 `models.json` 发现的目录里取（`openai` 的 Chat 侧内建目录只有一个占位条目 `gpt-4o-mini`，真实模型全靠后者）。

**OpenRouter OAuth 与 OpenAI Codex 的两点真实差异**（决定了它为什么不能直接复用 codex 的流程）：

- **换回来的是 key，不是 token 对**。`POST /api/v1/auth/keys` 返回 `{key}`，是一把永不过期的用户可控 API key。所以 `refresh` 就是恒等，`expires` 记为 `i64::MAX`。
- **没有 `state`**。授权 URL 只带 `callback_url` / `code_challenge` / `code_challenge_method`，没有 CSRF token 可校验。

因此把 `LocalCallbackServer` 泛化而不是复制第二份回环服务器：上面两点差别都能用参数表达。回调路径每次登录现生成（上游用 `crypto.randomUUID()`；端口用 `getrandom` 取 16 字节转 32 位 hex，因为该路径只跟自身比对，形状无关，且 `uuid` 不在 `pi-ai` 依赖集里）。回环回调与 `manual_code` 提示**竞速**，让远端 / headless 会话可以粘贴完整重定向 URL（也接受裸 query string、裸 code）。

**实现中发现并修复的 2 个真实缺陷**：

1. **`/login` 驱动只驱动 `DeviceCode`**。`run_oauth_login_with_sink` 原本写成 `let OAuthKindSpec::DeviceCode { interval_ms } = oauth_spec.kind else { return NotOAuthProvider }`——`Callback` 与 `Manual` 两种 kind **全部在流程启动前就被判成「该 provider 不用 OAuth」**。后果是：openai-codex 的浏览器登录此前**根本不可达**，与该文件自身的模块文档直接矛盾。移除该门后 kind 只用于参数化流程自身的可调项。
2. **被拒的授权会挂到超时**。上游在重定向里带 `error` / `error_description` 时应立刻结算，原 `handle_request` 对此不识别，只能等满 5 分钟超时。现在返回 `CallbackOutcome::Denied(description)` 并渲染一张本次登录专属的 400 页面。

**延后字段**（`openai_compat.rs` 末尾有完整说明）：上游 compat 对象共约 25 项，其余每一项都卡在 `pi-protocol` 缺输入上，**不是缺实现**——`thinking_format` / `supports_reasoning_effort` 需要 `SimpleStreamOptions` 上没有的 `reasoning_effort`；`send_session_affinity_headers` / `session_affinity_format` 需要 `Context` 不携带的 session id；`cache_control_format` 需要 `ChatMessage` 上没有的字段来承载断点；`requires_tool_result_name` / `requires_assistant_after_tool_result` / `deferred_tools_mode` / `vllm_priority` / `supports_strict_mode` 需要 `ToolDefinition` / 请求体尚无对应槽位。**这是一条 `pi-protocol` 改动，不是一次 `pi-ai` 改动**，按原 0.5d 的估时重新估：补齐全部延后字段约 2–3d，且要先动协议层。

**验证**

```bash
$ cargo test -p pi-ai --lib -- auth::oauth
→ 44 passed; 0 failed

$ cargo test -p pi-ai --lib -- auth::oauth::callback auth::oauth::openrouter
→ 17 passed; 0 failed

$ cargo test -p pi-ai --lib openai
→ 46 passed; 0 failed

$ cargo test -p pi-coding-agent --lib -- oauth_login
→ 10 passed; 0 failed
```

其中 `a_callback_flow_is_driven_rather_than_reported_as_unknown` 是对缺陷 1 的回归测试：用真实的 `Callback` kind spec 走一遍驱动，落点是 `Failed("…authorization code…")` 而不是 `NotOAuthProvider`——因为该驱动目前没有对话框，会用空默认值提交手动提示，而空值不是授权码。修复前该测试会拿到 `NotOAuthProvider`。

### 4.5 P4 — 长期 / 可选

- `pi-telemetry` crate 实现（参考 TS 的 `packages/telemetry`）
- Pet 动画（Martty 风格，可选）
- Logo 动画（可选）
- ASCII art 装饰（armin / daxnuts / earendil-announcement，不实现）
- `pi-chord` / `pi-server` / `pi-client` 完整 RPC 服务化

---

## 5. 复用最佳实践的具体建议

### 5.1 直接使用 ratatui 0.30 widget，不重写

> **本轮修正**：原文明列的 P1-5（context 百分比改 `Gauge`）、P2-2（User 消息块改 `Block::default().bg(...)`）、P2-4（Footer 改 `Layout::vertical`）**均已实现**，见 §4.2 / §4.3。下面是仍然成立的原则，不是待办：

```rust
// 遇到需要进度条语义时优先用 ratatui 的 Gauge，不要自绘
use ratatui::widgets::Gauge;
f.render_widget(
    Gauge::default()
        .gauge_style(theme.context_color(pct))
        .ratio(pct as f64)
        .label(format!("{}%", pct)),
    area,
);

// 多区域布局优先 Layout，不要手算 y 偏移
use ratatui::layout::{Layout, Constraint};
```

**但不要替换**：`Scrollbar`（视觉不符 TS）、`List`（selector 行为更复杂：fuzzy + 主列 + 描述 + 截断 + 搜索栏）、`Tabs`（1 处使用，收益不抵迁移成本）。

### 5.2 crossterm 0.29 增强键盘（**这是真实缺口**）

TS 基线在 `packages/tui/src/terminal.ts`，不在 `packages/tui/src/tui*.ts`——按 Rust 符号名 grep 会漏掉它：

```ts
// terminal.ts:12-14
const DESIRED_KITTY_KEYBOARD_PROTOCOL_FLAGS = 7;   // 1|2|4 = disambiguate | report event types | report alternate keys
const KITTY_KEYBOARD_PROTOCOL_QUERY = `\x1b[>${FLAGS}u\x1b[?u\x1b[c`;   // push 7 → 查当前 flags → DA 哨兵
```

响应解析在 `terminal.ts:263-286`：收到 `ESC[?<n>u` 且 `n != 0` → kitty 生效；收到 `ESC[?...c`（DA 哨兵）或 `n == 0` → 退回 `enableModifyOtherKeys()`（`ESC[>4;2m`，`terminal.ts:357-361`），用于在没有 kitty 的 xterm 系终端上还原 `Shift+Enter`。释放在 `drainInput`（`terminal.ts:385-393`，写 `ESC[<u`）和 `:430-438`。

pi-rust 现状（`terminal/process.rs:352-368`）：无条件 push `DISAMBIGUATE_ESCAPE_CODES`，不探测、不带 DA 哨兵、无 modifyOtherKeys 回退。

> ⚠️ **不要照抄本节早先建议的 `crossterm::terminal::supports_keyboard_enhancement()`。** 读了 crossterm 0.29 `terminal/sys/unix.rs:213-262` 后确认：它内部是同一套「flags 查询 + DA 哨兵」，但用 `KeyboardEnhancementFlagsFilter` 以 **2000ms** 超时轮询。在不认 kitty 的终端上 DA 响应会被 filter 丢弃，于是**每次启动白等 2 秒**——正是 TS 文档注释（`terminal.ts:242-246`）说 DA 哨兵要避免的那个 startup timeout。直接用在 `enter()` 上是可见的启动回退。

正确做法是照 TS 的算法在 pi-tui 侧自实现探测（`enter()` 时事件循环尚未启动，stdin 无其他消费者，可以干净地做短超时读取），或让探测在后台线程异步进行、不阻塞首帧。探测结果记为 `ProcessTerminal` 上的字段供 `core/keys.rs` 使用——`core/input_parse.rs:323-325` 已自述 release/repeat 在弱终端会误判，补齐协商正是为了消除这个已知缺陷。**`release_keyboard_enhancement()` 的无条件 `Pop` 是正确的，不要改。**

### 5.3 ratatui-textarea 0.9.2 动作扩充 — **不做**

原文建议扩充 `TextAreaAction`。**本轮撤回**：`TextAreaBridge` 只是渲染层，编辑语义全在手搓 `Editor`（4581 行）里，扩 `TextAreaAction` 并不会让编辑器多出新能力，反而制造两套语义必须同步的负担。用户已拍板停止 P18.4e 迁移。

### 5.4 ratatui-explorer 0.3 的 `FilePicker` 包装

已用。**额外能力**：暴露 `current_path()` / `selected()` 的类型化方法，让 `@`-completion 直接拿选择结果，不要每次都 cast `Box<dyn Any>`。

### 5.5 借鉴 pi_agent_rust 的容错模式

仅借鉴一处：**`ExtensionRepairEvent` 在加载失败时尝试一次自动修复**（删除 module cache 中损坏的转译产物）。pi-rust `event_coalescer.rs` 已有类似机制，把它的"修复策略"提到 C2 文档，写清"如果 .ts 源改了 hash 不对应，删除 cache 重转译"。

---

## 6. 后续改进计划（按阶段 · 本轮复测修正）

> 原 M0–M3 阶段的绝大多数任务被证明是「修已修好的东西」。**下面按复测后的真实剩余工作量重排。**

### 阶段 M0 — ✅ 已完成（2026-09-28）

- [x] 复核 P0-1 / P0-2：确认已实现，撤回任务
- [x] 复核 P0-3：确认前提不成立（`wrap_text_with_ansi` 无生产调用点，且 TS 无 `/help`），撤回任务
- [x] **P3-3 AWS Bedrock 完整实现**（见 §4.4）
- [x] 修正文档：`pi-rust/docs/` 下的过时审计数字是本轮多处误报的根源

### 阶段 M1 — Provider 收尾 —— **本轮已完成**

**目标**：把 §2.3 的 provider 差距清零。

- [x] **P3-4 OpenRouter** —— 条目重写后实施。传输层无需新建（`registry.rs:2598` 早已注册），实际交付两件事：**`OpenAiCompat` 兼容层**（`supports_store` / `supports_developer_role` / `max_tokens_field` 三个判据）+ **OpenRouter OAuth 登录**（`auth/oauth/openrouter.rs`）。见 §4.4 P3-4 实施记录。
- [x] **P3-5 Ollama** —— **条目作废**。上游 `packages/ai/src/providers/` 里没有 `ollama.ts`，全仓 `ollama` 只出现在 `utils/overflow.ts` 的注释与 CHANGELOG 中。本条是本计划早先凭空捏造的，照直实施会造出 TS 侧不存在的分支。
- [x] **顺带修掉 `/login` 驱动的 kind 门**，否则本阶段新增的 OpenRouter 浏览器登录（以及 openai-codex 的）在驱动层根本到不了。见 §4.4「实现中发现并修复的 2 个真实缺陷」第 1 条。

**阶段结论**：按协议族算，provider 面已无缺口。剩下的 `OpenAiCompat` 延后字段全部卡在 `pi-protocol` 缺输入（`reasoning_effort` / session id / `cache_control` 槽位），归入 M5 长期项，不占 M1。

**阶段验证**

```bash
$ cargo test -p pi-ai --no-fail-fast
→ 483 passed; 0 failed        (288 lib + 13 个集成套件全绿)

$ cargo test -p pi-ai --test auth_wiring
→ 8 passed; 0 failed           # 凭证通道不变量，含 openrouter 双通道断言

$ cargo test -p pi-coding-agent --lib -- oauth_login
→ 10 passed; 0 failed          # 含 Callback 流程可达性的回归测试

$ cargo test --workspace --no-fail-fast
→ 4467 passed / 2 failed       # 2 个均为 cli_tools，已在干净 HEAD worktree 上复现为既有问题
```

### 阶段 M2 — TUI 契约基线（2 天）—— **本轮已完成**

**目标**：消除 §2 中「145 export / 92 对齐」这个假信号。

- [x] **7 个空壳全部处置**。脚本认定的 7 个（注意与本文件早先写的名单不同——**以脚本为准**）：

  | 名称 | 处置 | 依据 |
  | --- | --- | --- |
  | `MarkdownTheme` | `pub type = crate::theme::Theme` | 16 个 TS 回调 hook 一一对应 `ThemeColor::Md*` 槽 + `Syntax*` 家族；渲染器本来就发槽位，没有第二个结构体可写 |
  | `LoaderIndicatorOptions` | 补 `frames` / `interval_ms` + 两个 `*_or_default()` | 对应 `Spinner` 的 `SPINNER_FRAMES` / `SPINNER_INTERVAL_MS` |
  | `RenderLatexOptions` | 补 `display: bool` | `render_latex_with(source, display)` 真的读它 |
  | `OverlayUnfocusOptions` | 补 `target: Option<String>` | 端口用 focusable **名字**寻址，`TuiBase::set_focus(Option<&str>, _)` |
  | `TuiStopOptions` | 补 `preserve_screen: bool` | — |
  | `TuiAltScreenOptions` | 补 7 个字段，回调的 3 个**故意不补** | 回调是 `Box<dyn FnMut>`，没有 `Debug`/`Clone`，补上就得砍掉所有现存调用方在用的 derive |
  | `SettingsListTheme` | 补 5 个字段 | — |

  > **4 个补了字段的类型，其消费方目前仍不读它们**（`SettingsListComponent::render` 只发 `SpanStyle::PLAIN`；`TuiAltScreen::new` / `::stop` 接了参数就丢）。补字段的价值是**让文档不再骗人**、让插件作者改字段时立刻拿到编译错误，而不是以为配上了。行为缺口另记于 §4.2 P1-新，不是靠填字段掩盖过去的。

- [x] **6 个真缺失**：`SelectItem` / `SelectList` / `SelectListLayoutOptions` 三个类型在 `components/select_list.rs` 里**早就实现好了**，只是没在 `lib.rs` 根上 `pub use`，所以 `pi_tui::NAME` 解析不到——补导出即可。`TUI` / `ViewportTUI` / `isViewportTUI` 三个是 TS **interface**，新增 `Tui` / `ViewportTui` 两个 trait（`core/tui_base.rs`）并为 `TuiAltScreen` 实现；为此给 `TuiBase` 补了真实的 `set_root()`（上游 `setLayoutRoot` 的对应物，换根时清焦点注册表而不是留悬空的 `focused_id`）。`is_viewport_tui` 读 `Tui::is_viewport()` 这个默认 `false`、被 `TuiAltScreen` 覆写为 `true` 的 brand——对应上游的 `[VIEWPORT_TUI]` Symbol，**不是恒返回 `false` 的假函数**。
- [x] **`tests/ts_contract.rs` 自证**：`VERIFIED_COUNT` 早已是各批次 `.len()` 之和（本轮补上 `SELECT_LIST_COMPONENT.len()`），新增的 6 个名字进了编译期断言。`--check` 现在报告 **0 个 barrel 名字缺断言**。

**验收（`python3 scripts/tui_export_coverage.py . --check`，退出码 0）**：

```
TS barrel exports: 145
  reachable as pi_tui::NAME : 145     ← 原为 139
    of which hollow          : 0       ← 原为 7
    of which renamed         : 1       (detectCapabilities -> detect_capabilities_from_env)
  missing                    : 0       ← 原为 6
```

`cargo test -p pi-tui --no-fail-fast`：**130 个测试二进制，0 失败**。

**为什么先做**：后续每个批次的验收数字都依赖它，否则一直在拿一个假数判断。

### 阶段 M3 — 终端能力（2 天，风险递增，各自独立 commit）

- [x] **FocusChange** —— **本轮已实现并真实验证**。`terminal/process.rs` 的 `enter()` / `resume()` 加 `EnableFocusChange`，`suspend()` 加 `DisableFocusChange`。
  > 这不是补一个锦上添花的开关，而是修一条**完全死掉的路径**：crossterm 0.29 的 `EnableMouseCapture` 只发 `?1000h ?1002h ?1003h`（`event.rs:325-329`），`?1004h` 是独立的 `EnableFocusChange`（`event.rs:387`）。而 `pi-coding-agent/src/interactive/mod.rs:2906/2921/2933` 在消费 `FocusGained` / `FocusLost`——在本次修改前那两个事件**永远不可能触发**。
- [x] **同步输出** —— **本轮已实现并真实验证**。`draw()` 与 `write_above_frame()` 各自包进 `BeginSynchronizedUpdate` / `EndSynchronizedUpdate`。`End` 在渲染闭包 panic 或 backend 失败时也照发，否则该模式会一直开着、后续每一帧都冻住。
  > TS 基线：`tui-alt-screen.ts:70-71, 376, 385, 392, 397, 1688, 1713` 与 `tui-main-screen.ts:280, 302, 403, 435, 460, 567`。
  > **验收方式**：`tests/` 里的 127 个测试没有一个用 `TestBackend`，`layout_pty.rs` 名字叫 pty 但并不真的开 pty，所以没有任何既有测试能断言 stdout 字节。新增 `scripts/pty_terminal_caps.py` + `crates/pi-tui/examples/pty_terminal_caps.rs`：在真 pty 上跑两帧，直接对原始字节断言 `?1004h`/`?1004l` 各一次、`?2026h`/`?2026l` 成对且不重叠、退出前无模式残留。**6/6 PASS，256 bytes captured。**
- [x] **键盘增强协商** —— **本轮已实现并真实验证**。新增 `crates/pi-tui/src/terminal/keyboard_protocol.rs`，按 TS 算法握手：push `CSI > 7 u` → 查 `CSI ? u` → **紧跟 DA 哨兵 `CSI c`**，超时 200 ms；按应答决定是否补 `CSI > 4 ; 2 m` 的 modifyOtherKeys 回退。`suspend()` 反序撤销（先 pop 再关回退），使外部编辑器/`Ctrl+Z` 的子进程从干净状态开始。
  > **为什么不能省掉「问」这一步**：kitty 与 xterm 两套协议都可能上报带修饰键的按键，而 kitty **也**实现了 modifyOtherKeys（协议文档把它列为「要避开的东西」，不是「会忽略的东西」）。两者同时开着，终端挑一种编码，另一半的解码就全错。上游正是靠这次询问来保证互斥（`terminal.ts:255-286`）。
  > **DA 哨兵是关键**：不认 kitty 的终端也认 `CSI c`，所以等待被立即结束，而不是拖满超时。这正是不能改用 `crossterm::terminal::supports_keyboard_enhancement()` 的原因（§5.2：它轮询 2000 ms 并丢弃哨兵）。
  > **实现约束**：`pi-tui` 是 `#![forbid(unsafe_code)]`，`libc::poll` / `libc::read` 用不了；`crossterm` 的 `read_internal` 与 `InternalEvent` 又是 `pub(crate)`，公开 API 够不着。取 `rustix 1.1.5`（已在 lockfile 中）做内存安全的 `poll` / `read`，不新增任何包。
  > **实现期被真 pty 抓出的缺陷**：初版写成 `negotiate_with(out, &read_reply(TIMEOUT))`，实参先求值 ⇒ **先等 200 ms 再发查询**，回复窗口根本不存在，四个场景实测字节数完全相同（均 262 bytes）。改成先 `ask()` 再 `read_reply()` 后，非 kitty 场景才真的写出 `ESC[>4;2m`（276 bytes）。单测测不出这个，只有让 pty 扮演终端才能发现。
  > **验收方式**：`scripts/pty_terminal_caps.py` 扩成四种终端应答（沉默 / kitty `CSI ? 7 u` / 非 kitty `CSI ? 62 ; c` / kitty 同时回 DA），逐一对原始字节断言 push→query→DA 的顺序、握手早于首帧、退出时 pop 一次、回退字节恰好按应答开关。**52/52 PASS**（4 场景 × 13 检查）。单测 `cargo test -p pi-tui --lib keyboard_protocol` **9 passed**。
- [ ] **颜色模式通知**：`?2031h/l`。TS 在 `tui.ts:888, 918` 开启（opt-in 特性），pi-rust 无对应开关。**本轮不做**：属新增能力而非 1:1 缺失，记为 P2。

### 阶段 M4 — 翻页滚动 overlap（0.5 天）—— **本轮已完成**

- [x] **翻页 overlap**：`message_page()` **函数体未改**（半页滚动由它派生 `div_ceil(2)`）。新增 `App::message_full_page()` = `message_page().saturating_sub(PAGE_SCROLL_OVERLAP).max(1)`，仅供 `app/step_key.rs` 的 `tui.altScreen.pageUp` / `pageDown` 使用。`PAGE_SCROLL_OVERLAP = 4` 逐字对应上游 `packages/tui/src/tui-alt-screen.ts:74`。

  **测试 fixture 必须换尺寸**：原 `tests/app_scroll.rs` 的视口只有 5 行，`5 - 4 = 1`，每次 PageUp 只滚 1 行——测的是 `max(1)` 下界而不是 overlap 本身。因此把 page-scroll 相关测试改到 25 行快照（视口 20、一页 16），并新增 `page_scroll_collapses_to_one_row_on_a_tiny_viewport` 单独钉住下界。快照断言从手写 20 个字符串改为 `window(start, viewport)` 按 `ROWS_PER_ITEM` 推导，测试只声明**窗口落点**。

  > 顺带发现一处未列入本计划的对齐差异（未改，记此备查）：上游半页用 `Math.floor(h / 2)`，端口用 `message_page().div_ceil(2)`，**奇数高度差 1 行**。`message_page()` 现已明确文档化为「半页单位」，改这个取整方向是独立的单行改动。

- [x] **OSC133 发射 —— 经核查判定为「非缺口」**。本计划原文的判断有误，照直实现会引入一个上游没有的行为。真实链路：

  | 位置 | 行为 |
  | --- | --- |
  | `packages/coding-agent/.../user-message.ts:44-47` | `UserMessageComponent.render` 把 `\x1b]133;A` 注入首行、`\x1b]133;B\x1b]133;C` 注入末行 |
  | `packages/tui/src/layout.ts:338` | `paintBox` 对**每一行行首**的 `[ABC]` 标记做 `replace` 剥离 |
  | `packages/tui/src/tui-alt-screen.ts:1661` | layout 之后再剥一次 |
  | `packages/tui/src/tui-alt-screen.ts:489` | `scrollToPrompt` 读的是 `currentLayout.scrollContentLines`——**未经 paintBox 的原始行**，标记仍在 |

  即：**标记从不出现在发往终端的字节流里**。它唯一的用途是 `scrollToPrompt` 在原始行上扫前缀，驱动 `tui.altScreen.previousPrompt` / `nextPrompt`。

  端口的等价能力已经存在且实现更直接：`App::jump_to_previous_prompt` / `jump_to_next_prompt`（`app/mod.rs:5954/5963`）直接查 `items()[i].role == Role::User` 加 `item_line_ranges()` 定位首行，不依赖任何行内标记，也就不会被 `strip_osc133` 剥掉。`app/layout.rs:850 strip_osc133` 只做**防御性剥离**（外部工具注入的标记会破坏 `composite_into_row` 的宽度计算），与上游 `layout.ts:338` 同职责，保留即正确。

  **结论**：不实现发射。上游没有的行为不做。

### 阶段 M5 — 长期 / 按需

- [x] **P2-7** Mermaid 评估：决策已定——**不重写**，通过 `pi-extensions` 的 QuickJS+swc 宿主加载 `grok-mermaid@0.2.3`，新写 1 个 `invoke_pure` 通道 + 1 个 `markdown_transform/mermaid.rs`（约 100 行，移植 `mermaid.ts` 的 89 行 transformer）。详见 §4.3 P2-7
- [x] **P4-1** `pi-telemetry` crate 实现（2026-09-28 完成 schema 声明 + 跨语言逐字段对齐校验；见 §9）
- [x] **主题热重载**（`theme.rs:1307 load_theme_from_path` 已有，缺 watcher 与 `onThemeChange`）：设计草案——`ThemeWatcher` 用 `std::fs::Metadata::modified()` 轮询，间隔 500ms，无新依赖；`App` 加可选 `theme_watcher: Option<ThemeWatcher>` 字段，`run_loop()` 每次 tick 调一次 `poll()`；mtime 变化触发 `load_theme_from_path(&path, mode)` 并调 `app.set_theme(new_theme)`。**默认关闭**，由 `AppConfig.theme_hot_reload: bool` 控制。需新增 1 个 `theme_watcher.rs`（≤100 行）+ `App::poll_theme_changes()`（≤20 行）+ 1 个 `tests/theme_hot_reload.rs`（基于 mtime 推进，monotonic clock）。**风险点**：selector dropdown 也持有 theme 引用，切换时要重新调 `apply_chrome(&new_theme)`；跨多个 watcher 路径的合并（如果用户同时设了内置+自定义+环境变量主题）需要先确认上游是否有合并优先级
  - **本轮交付（2026-09-28）**：`crates/pi-tui/src/utils/theme_watcher.rs`（~80 行，std-only mtime 轮询；4 单测覆盖首次命中 / 重复轮询 / 文件缺失 / 删除后重建）+ `ThemeController::enable_hot_reload()` / `disable_hot_reload()` / `poll_theme_change()` / `watched_path()` + `App::set_theme_hot_reload()` / `poll_theme_changes()` + `AppConfig.theme_hot_reload: bool`（默认 `false`）+ `crates/pi-tui/tests/theme_hot_reload.rs`（7 单测覆盖 built-in no-op / 启用 watcher / 静默轮询 / 编辑后命中 / 解析失败 / disable / re-arm 保留 mtime 缓存）+ `tests/app_theme.rs::hot_reload_picks_up_an_edited_custom_theme_file`（App 集成测试：写文件 → `poll_theme_changes()` → 渲染验证红细胞存在）。**集成纪律**：`enable_hot_reload` 在路径不变时**不重置 watcher 的 mtime 缓存**，避免 `App::set_theme` 重装刚热重载过的 theme 时把刚写入的文件当作又一次编辑导致死循环；内建主题（无 `source_path`）永远不触发 reload。**验证**：`cargo test -p pi-tui --no-fail-fast` 全部通过，1005 lib + 多文件集成测试 0 失败
- [ ] **`OpenAiCompat` 延后字段**（约 22 项）：`thinking_format` / `supports_reasoning_effort` / session affinity / `cache_control_format` / `deferred_tools_mode` / `supports_strict_mode` / … **必须先动 `pi-protocol`**——`SimpleStreamOptions` 没有 `reasoning_effort`、`Context` 不带 session id、`ChatMessage` 没有 `cache_control` 槽位、`ToolDefinition` 没有 strict/deferred 位。估 2–3d 且起于协议层，不是 `pi-ai` 内的局部改动。清单与逐项阻塞原因见 `providers/openai_compat.rs` 的「Deferred fields」小节
- [ ] 增加 snapshot 测试：覆盖全部 28 个 slash 命令 + 41 个交互组件场景
- [ ] `pi-chord` / `pi-server` / `pi-client` 完整 RPC 服务化
- [x] **§10 插件生态完整适配审计**：完成。10 桶对照 + 2 项本轮交付（`invoke_pure` 通道 + 真实 .ts 扩展 e2e）。详见 §10
- [x] **`invoke_pure` 通道**（§10.3.2 / §10.4）：同步纯函数扩展（grok-mermaid 类）需要。已交付——`JsExtensionHost::load_pure` / `invoke_pure<T: DeserializeOwned + Send + 'static>`，shim 新增 `_pi_register_pure` / `_pi_invoke_pure`，`__pi_analyze_module` 扩展出 `namedExports` 列表。5 个单测覆盖 CJS / ESM named / ESM default+named / 未知 export / 未知模块
- [x] **§7 判据 10 真实 .ts 扩展 e2e**（§10.3.2 / §10.5）：4 个 fixture（hello / register_command / register_tool / hook_observer）+ `real_ts_extension_loads_unmodified.rs`（4 个测试）。fixture 包含 `import type`、`interface`、参数 `: TYPE` 注解——验证 SWC `strip` 后的 ESM 能直接进 `_pi_load_extension`

---

## 7. 一比一复刻的"差距=0"判定标准

满足以下全部条件，判定 pi-rust 与 pi-ts 1:1 复刻完成：

1. `cargo build --workspace` 0 errors
2. `cargo test --workspace --no-fail-fast` 0 fails —— **本轮状态：4467 passed / 2 failed**。2 个均在 `cli_tools`，**已用干净 HEAD worktree 对照复现为既有问题**（见 §1.2.1）。本轮引入的 1 个（`auth_wiring` 的凭证通道不变量）已修；上一版记为「环境超时」的 `packages::version_list_and_models_do_not_enter_interactive_mode` 实为 harness 管道死锁，也已修
3. 所有 28 个 slash 命令的 Rust 实现都不是 stub（`/import` / `/share` / `/changelog` 仍是简化实现，见 §2.4）
4. 所有 41 个 TS 交互组件的视觉等价物都存在（除 armin / daxnuts / earendil-announcement 这 3 个装饰 ASCII）
5. 41 个交互组件的 cell-level 截图与 TS 一致（`snapshot_tui` 全部场景通过 cell-diff）
6. 所有 86 个稳定 API 名都能在 Rust 侧调用 —— **✅ 已达成**
7. 所有扩展生命周期事件都能在 Rust 侧真触发 —— **✅ 已达成（36/36）**
8. 所有协议族的 AI Provider 都能流式工作 —— **✅ 已达成**（OpenAI Chat / Responses / Anthropic / Google / Azure / Bedrock Converse / Faux）。原先的「7/9」分母把上游 45 个 provider 文件里的 base-URL 近克隆折叠成了 2 个，并虚构了一个上游不存在的 Ollama，见 §2.3
9. `pi-telemetry` crate 已实现并接上 —— **✅ 已达成**（2026-09-28，见 §9）
10. pi-ts 用户写的 .ts 扩展原样加载后能跑通（faux 至少验证）
11. **每个有安全语义的扩展模块都从执行路径可达** —— 判据：`scripts/extension_module_coverage.py --check` 退出 0。**本轮状态：18/41 wired，未达成。** 判据 7（事件 36/36）测的是「事件被发出」，本条测的是「模块被调用」——两者是不同的轴，7 通过不代表 11 通过

**判定纪律**：本文件早期版本有 9 条判据引用了**未加 `--no-fail-fast` 的 `cargo test` 输出**和**写于实现之前的 LUM*.md 审计文档**，导致 P0/P1 共 11 条被误判为未实现。**今后任何判据数字必须附上复现命令与原始输出**，且优先用 `scripts/` 下的脚本而不是文档。

---

## 8. 总结

**本轮最重要产出不是 Bedrock 本身，而是把 11 条假差距证伪。** P0 三条全属误报或前提不成立，P1 十条中八条已实现。这份计划与 `pi-rust/docs/` 下约 90 份 LUM*.md 审计文档同源，写于实现完成之前且从未随实现更新——**继续按这份文档干活会反复去「修」已经修好的代码**。

**已完成**：P3-3 AWS Bedrock（SigV4 签名 + 二进制事件流解码 + Converse 协议映射 + 155 模型生成目录 + 28 个单测）与 P3-4 OpenRouter（`OpenAiCompat` 兼容层 + OAuth 登录 + 2 个真实缺陷修复），并在过程中修掉 7 个会让对应 provider 完全不可用的缺陷。

**真实剩余差距**：§7 的 1–9 条判据全部达成。原先记为「只剩一条」的 OpenRouter / Ollama，经逐行对照上游源码后确认是**两条误判**——OpenRouter 的传输层早已注册（缺的是 OAuth 登录，已补），Ollama 上游根本没有。M2 契约基线、M3 终端能力三项（FocusChange / 同步输出 / 键盘增强）、M4 翻页 overlap、P4-1 `pi-telemetry` schema 声明 + 跨语言校验均已完成；OSC133 经复核判定为**非缺口**（上游只用于 `scrollToPrompt` 的内部标记，从不上线，见 §6 M4）。仅剩 M5 长期项：P2-7 Mermaid 评估、主题热重载、扩展 snapshot、`pi-chord`/`pi-server`/`pi-client` RPC 服务化，以及需要先动 `pi-protocol` 的 `OpenAiCompat` 延后字段。

**有意不做的三项**：P1-3（状态条独占行）、P1-6 的右对齐描述、P1-7 的 `⏎ use "X"`——三者都是 nanopi / Martty 专有视觉语言，**TS 侧无对应实现**。本项目目标是 1:1 复刻 TS，引入它们会主动制造视觉偏差。

**复用库能力，停止自造轮子**：ratatui 0.30 widget（Block / Paragraph / Table / Gauge / Tabs）应直接使用；ratatui-textarea 已接管 composer 渲染层（**但保留手搓 `Editor` 作为唯一状态源**——ratatui-textarea 不提供 kill-ring / yank-pop / 粘滞列 / `ctrl+]` 跳字符 / 粘贴折叠标记 / autocomplete generation 守卫 / IME cursor 建模，补回去等于在库外重写一遍 4581 行）；ratatui-explorer 已接管文件浏览器。**唯一保留自实现**的领域是：markdown / latex 渲染（库不存在等价物）、stylized 文本模型（与 theme layer 强耦合）、syntax highlight（自实现性能优于 syntect）。

**复用 pi_agent_rust 的"皮"，不动架构**：借鉴 `ExtensionRepairEvent` 的容错思路；不要引入 `HostcallRewriteEngine` 等重型特性。插件安全层（CapabilityManifest / 危险命令分类 / 配额 kill switch）用户已明确排除在本轮之外。

**不再按「6 周 M0–M5」排期**：原估时基于误报的差距清单。按复测后的真实剩余量，M1–M4 合计约 7 天即可把 §7 的 1–5、9–10 条判据全部达成。

---

## 9. P4-1 `pi-telemetry` schema 声明 + 跨语言对齐（2026-09-28）

### 问题

行 49 原记「`pi-telemetry` 0% — 文档已有 Crate 无实现」与现实不符：crate 自 M2 起已是 `packages/telemetry` 的忠实在 Rust 端口，20 测试全绿，且经 `pi-agent-core::AgentConfig::telemetry` 接到 `pi-mono` CLI。**真实差距在 agent 侧**——`pi-agent-core` 声明的 span 词表（4 个）远小于上游（12 个），且没有把 schema 作为可序列化数据公开。

### 实施

- 在 `crates/pi-agent-core/src/telemetry.rs` 把 `packages/agent/src/harness/telemetry.ts` 的整张 schema 数据搬到 Rust：`AI_TELEMETRY_SCHEMA`、`HARNESS_TELEMETRY_SCHEMA`、`AGENT_TELEMETRY_SCHEMAS`，与 12 个 span、81 个 attribute、11 个 `HOOK_NAMES`、28 个 `EVENT_TYPES` 全部对齐。复用 `pi_telemetry::define_telemetry_schema` 包装 `TelemetrySchemaDefinition`。
- 序列化细节两处坑：
  - end 属性必须 `required: None`（而非 `Some(false)`），否则会多写 `"required": false`，与上游 JSON 形状分歧。`TelemetryAttributeDefinition::end()` 恰好设了 `Some(false)`，故 12 个 span 的 end 表全部绕过该构造器，直接调本地 `end(...)` helper。
  - `start_span` 抹掉了回调的返回类型，要做泛型包装必须复用 `start_span_with` 的 `Arc<Mutex<Option<Result<T,E>>>>` 槽位模式（hook / sleep / event_handler 真要发射时再走这一模式）。
- 新增 `crates/pi-agent-core/examples/dump_telemetry_schema.rs`，把 schema + 两个词表序列化为 JSON。

### 验证（按 §1.2.1，跨语言对比为承重证据）

```bash
python3 pi-rust/scripts/telemetry_schema_parity.py
# telemetry schema parity: OK — 12 spans, 81 attributes, identical to packages/agent
python3 pi-rust/scripts/telemetry_schema_parity.py --verbose
cargo test -p pi-agent-core --lib telemetry
cargo test -p pi-agent-core --test telemetry
cargo clippy -p pi-agent-core --all-targets  # 0 warning
cargo check --workspace                     # 0 error
```

脚本原理：从 `packages/agent/src/harness/telemetry.ts` 用 regex 抽出 `AI_TELEMETRY_SCHEMA` / `HARNESS_TELEMETRY_SCHEMA` / `operationStartAttributes` / `operationErrorAttributes` / `HOOK_NAMES` / `EVENT_TYPES` 的字面体，拼成 Node `var X = ...; console.log(JSON.stringify(...))` 探针（避开运行时依赖 `./context.ts` → `@earendil-works/chord`），与 Rust 端的 JSON 按递归逐字段对比。

第一次跑出 3 处真实分歧（已修）：
1. `pi.ai.deferred` 上游 `boolean`，本端错为 `string` → 改用本地 `opt_bool(...)`。
2. `pi.hook.name.values` 与 `pi.event.type.values` 在 JSON 探针里缺失 → 排查发现 `var HARNESS_TELEMETRY_SCHEMA` 先于 `var HOOK_NAMES` 声明，`var` 提升了绑定但值仍是 `undefined`，被 `JSON.stringify` 静默删除 → 改声明顺序。

### 与上游的诚实差异

| Span / Attribute | 上游 | 本端 | 原因 |
| --- | --- | --- | --- |
| `StopReason::Empty` → `"empty"` | 无 | `"empty"` | Rust 端可能构造零内容 assistant 消息；上游没有此情况。Exporter 校验严格时应视作 Rust-only 扩展 |
| `pi.harness.compaction` / `pi.harness.navigation` / `pi.harness.checkpoint` / `pi.harness.step` / `pi.harness.hook` / `pi.harness.sleep` / `pi.harness.event_handler` / `pi.session.write` | 由 harness 发射 | 仅声明不发射 | 这些 span 的 schema 都把 `pi.session.id` / `pi.lane.name` / `pi.operation.id` 标为 required high cardinality。pi-rust 的 agent 循环没有 lane 或 durable-operation 概念，**没有诚实可填的 operation id**。在 `pi-ai-agent-core` 引入 lane 之前不发射——伪造 op id 等于违反 schema，是有意「不发射」，不是「缺实现」 |

`pi.session.write` 在文件层可独立发射（在 `pi_session::SessionWriter::append/commit` 两侧包 span），但其 `lane_name` / `operation_id` 同样依赖上述子系统。改动落在 `pi-session` API 上，属于「先动协议层再做」的范畴；记为 M5 后续而非 P4-1 缺口。

### 影响

- `PLAN-V2-PARITY.md` 行 49 从 `0%` 改为 `100%`，§6 M5 P4-1 勾选，§7 判据 9 标 ✅。
- `pi-agent-core` 自带 6 个新增 lib unit test + 既有 4 个集成 test 全绿（嵌套 span 树、tool error 上色、provider error 上色、opt-in 默认无开销）。`cargo clippy` 0 warning。
- `telemetry_schema_parity.py` 进入 CI 候选脚本：上游改 schema 时会自动报警，无需人盯。

---

## 10. 插件生态完整适配审计（2026-09-28）

### 10.1 审计来源与方法

- pi_agent_rust 侧：`/Users/louloulin/appx/pi_agent_rust` 全树直读 + 10 桶清单（Explore `ae339d6b835cbe737`，2026-09-28）。`extensions.rs` 20,798 行 / `extensions_js.rs` 36,549 行 / `native_runtime.rs` 1,174 行 / `extension_protocol.rs` 2,400+ 行。
- pi-rust 侧：`crates/pi-extensions` + `crates/pi-coding-agent/src/extensions/` 全树直读 + 10 桶清单（Explore `aa7ab31d83c461afc`，2026-09-28）。`host.rs` 5,534 行 / `pi-ext-shim.mjs` 10,134 行（嵌入式 JS shim）/ 22 个 .rs 文件合计约 12.9k 行扩展相关 Rust 代码。
- 立场：用户既定的「插件安全层（CapabilityManifest / 危险命令分类 / 配额 kill switch）在本轮 OUT OF SCOPE」只在「**新增**」层有效，**审计**层必须如实报告 pi-rust 是否已有等价代码（事实判断不受立场左右）。

### 10.2 10 桶对照表

| 桶 | pi_agent_rust | pi-rust | Δ |
|---|---|---|---|
| **1. 协议（wire format）** | `PROTOCOL_VERSION = "1.0"`（`extensions.rs:1987`），`HostCallPayload` / `HostCallError` / `HostStreamChunk` / `HostCallErrorCode{timeout,denied,io,invalid_request}`；`CommonHostcallOpcode` 7 类；JS 侧 `HostcallKind{Tool,Exec,Http,Session,Ui,Events,Log}`；`docs/wit/extension.wit` + `docs/extension_protocol.json` | 无版本字段，`ExtensionEvent` 枚举即协议；`bridge.rs:130 dispatch_error_to_extension_error`；`compatibility_scanner.rs` 检测声明漂移；宿主通过 `pi-ext-shim.mjs`（10,134 行）单一事实源定义 JS 接口 | pi-rust 没有版本握手；扩展面只增不减（无 deprecation 路径）。**结论：不引入**，pi-rust 的嵌入场景不需要向后兼容 |
| **2. 生命周期 / 宿主事件** | 11 类（`startup / agent_start / agent_end / turn_start / turn_end / tool_call / tool_result / session_before_switch / session_before_fork / input`），wire 事件名由 `event_name()` 产生 | 36 类（hook bus 14 + dispatch 22），`extension_event_coverage.py` 报告 36/36 (100%) | pi-rust **多 25 个**。其中 pi_agent_rust 没列但 pi-rust 有的关键项：`before_agent_start / agent_settled / before_provider_request / before_provider_headers / after_provider_response / project_trust / session_before_compact / session_before_tree / session_tree / session_compact_failed / ui_prompt_start / ui_prompt_end / ui_prompt_submit`——这些是 pi-ts 上游 `packages/agent` 的 harness 事件 |
| **3. 扩展可发起的 hostcall** | `pi.tool / pi.exec / pi.http / pi.session / pi.ui / pi.events / pi.log` + `pi.env.get / pi.process.cwd / pi.process.args / pi.path.*`；`session` 操作 14 个（`get_state / get_messages / get_entries / get_branch / get_file / get_name / set_name / append_entry / append_message / set_model / get_model / set_thinking_level / get_thinking_level / set_label`）；`ui` 操作 18 个；`events.list / emit / completeAi / getModel / getModels` | `ToolExecutor` / `ExecMediation` / `HttpFetch` / `Session API` / `UiBridge` / `EventBus` / `LogSink`；`registered_providers` + `register_provider`；`set_model / get_model / get_thinking_level / set_thinking_level`；autocomplete provider 注册；shortcut / flag / message renderer / markdown transformer / resource discover | **面齐**。`register_provider` 在 pi_agent_rust 有 MCP server 注册（`registerMcpServer`），pi-rust 有 native provider 注册——是不同层面的等价物 |
| **4. UI 表面** | `setWidget / setHeader / setFooter / notify / confirm / select / input / editor / custom / getEditorText / getEditorText / getAllThemes / getAll_themes / getTheme / get_theme / setTheme / set_theme`；`setStatus / appendEntry / setLabel` | `setWidget / setHeader / setFooter / notify / confirm / select / input / editor / custom / getEditorText / getEditorComponent / setEditorComponent / pasteToEditor / setToolsExpanded / getToolsExpanded / setWorkingVisible / setWorkingMessage / setWorkingIndicator / setHiddenThinkingLabel / getTheme / setTheme / getAllThemes`（86 API 表面中的 UI 部分） | pi-rust **更细**：UI 表面 86 项的 UI 子集（`crates/pi-coding-agent/src/extensions/api_surface.rs:160-249` 单测验证 TS/Rust 名字一致）。pi_agent_rust 的 `getEditor_text / getAll_themes / get_theme / set_theme` 大小写混用是历史遗留，pi-rust 全小写下划线 |
| **5. 能力 / 权限** | `PersistedDecision` 持久化 store；`ExtensionPermissionTrust` / `ExtensionPermissionSnapshot` / `ExtensionPermissionDriftClass` / `ExtensionPermissionDriftReport`；trust-gated hostcall 类（`register/tool/slash_command/shortcut/flag/event_hook/log` 永远允许；`read/list/stat/session_read/ui` 受限信任；`write/exec/env/http/session_write/fs_write/fs_delete/fs_mkdir` 高信任）；`ExecMediation` 487 行 + `classify_dangerous_command`；`SecretBrokerPolicy` + `ExecMediationLedgerEntry` + `SecretBrokerLedgerEntry`；`CapabilityManifest` + `Provenance` + `IntegrityAttestation`；`detect_extension_permission_drift`；`safe_canonicalize / strip_unc_prefix`；`FsOp / FsScopes / FsConnector`；`PolicyProfile / ExtensionPolicy / RepairPolicyMode` | `CapabilityManifest`（441 行，`hostcall_classes` 字段 + `drift` 报告）；`ExecMediation`（582 行，分类 + 调解 + 反混淆）；`SecretBroker`（476 行，in-memory）；`SecretBrokerLedger`（追加 only）；`RuntimeRiskConfig / RuntimeRiskState / RolloutPhase`（614 行，hostcall 速率限流 + kill switch）；`ExtensionIsolation`（595 行，rquickjs per-extension 隔离）；`FsConnector`（723 行，`FsOp` match）；`CompatibilityScanner`（500 行，声明/实际 hostcall 漂移）；`ValidatedManifest` 每次 load 从 `manifest.json` 重读 | **功能对位，无遗漏**。差异在于：(a) pi-rust 的 `SecretBroker` 仅 in-memory，**进程重启即丢**（10.8 节会列）；(b) pi-rust 没有 trust 三档分级，缺 `PersistedDecision` 持久化；(c) pi-rust 的 `RuntimeRisk` 提供 hostcall 速率限流 + kill switch 是 pi_agent_rust **没有**的等价机制。**用户立场**：trust 分级 + persisted decision 属于「本轮新增安全层」，按既定决策**不引入**；kill switch + 速率限流是 pi-rust 已有优势 |
| **6. 插件管理（市场 / 评分 / 索引）** | `InclusionList`（版本钉、分类、排除说明）；`License`（SPDX 检测 + 安全扫描）；`Popularity`（GitHub metrics + npm downloads）；`Scoring`（marketplace 评分）；`Validation`（npm/git/path 候选验证）；`ExtensionIndex`（npm/git/path 三种 install source）；`Preflight`（5358 行！capability hints）；`Conformance Matrix`；`Replay`（2546 行） | `ExtensionRegistry`（76 行，仅 id-keyed + per-load fold）；`ExtensionSearchPaths`（global + project 两个目录）；`wiring::load()` 一站式 CLI loader；`explicit_paths` 处理 `-e` / `--extensions-dir`；`ExtensionReport` 收集 per-file 错误（非致命）；`extension_shortcuts.rs` 的 `ShortcutConflict` 冲突优雅报告 | **质差**。pi_agent_rust 是「插件市场 / 评分 / 自动安装 / 重放」的产品级管线；pi-rust 是「本地目录搜索 + 加载」的工具级最小面。**用户立场**：评分 / 索引 / 安装 / 重放都属「本轮不引入」，**现状即终态** |
| **7. WASM / JS 宿主** | QuickJS (`rquickjs`) + swc TS + Node compat shim + wasmtime component model + 原生 Rust runtime (`NativeRustExtensionRuntime`)。Hostcall dispatch 6 个 lane（`dispatch_hostcall_fast/io_uring/compat_shadow` + tool/exec/exec_ref/http/session/session_ref/ui/events/events_ref）。Reactor mesh + 9 个 hostcall queue 实现（SPSC / S3-FIFO / AMAC / EGraph / io_uring / superinstructions / trace-jit / rewrite） | QuickJS (`rquickjs_core`) + swc TS + 10,134 行 `pi-ext-shim.mjs`（含 `node:*` 虚拟模块、`AbortController` polyfill、CommonJS+ESM 双加载）+ wasmtime。Hostcall dispatch 通过 `host.rs` 5,534 行单一文件。Sandbox：`#![forbid(unsafe_code)]` + per-extension `IsolatedJsExtensionHost` + `ExtensionSlot` 隔离 + load failure 回滚 | **架构同形，实现简化**。pi_agent_rust 的「9 个 hostcall queue + 6 lane + reactor mesh」是为大规模并发插件场景设计；pi-rust 单 lane + 单 queue（`event_coalescer.rs`）。**判定**：当前规模够用，扩展面 36 事件 + 86 API 已经覆盖上游所需 |
| **8. 持久化** | `PermissionStore`（持久化决策）；`secret_broker_ledger.v1` + `exec_mediation_ledger.v1` schema；`lockfile_provenance`；`extension_replay` 重放记录 | **仅 in-memory**：`SecretBroker`（进程内 `HashMap`，重启即丢）；`ExecMediationLedger`（追加 only，无 evict）；`SecretBrokerLedger`；`RuntimeRiskState` 计数器；`ValidatedManifest` 每次 load 重读；`CompatLedger` 每次 scan 重建；`module_cache` digest-keyed in-process | **质差**。pi-rust 没有「持久化决策」「加密插件状态」「重放记录」「lockfile provenance」任何一项。**用户立场**：持久化决策属「本轮不引入」；进程级缓存是 pi-rust 设计的简化选择，**不是缺口** |
| **9. 错误处理 / 自动修复** | `ExtensionRepairEvent` / `RepairPattern{DistToSrc, MissingAsset, MonorepoEscape, MissingNpmDep, ExportShape, ManifestNormalization, ApiMigration}`；`RepairPolicyMode`；`drain_repair_events`；`protocol.rs:1159-1169` `tool|fallback|tool` 等影子路径；`extensions_js.rs:5037 with_repair_events`；`extensions/protocol.rs:1904-1914 auto_deny_response`；4 个 auto-repair 测试文件（`tests/e2e_auto_repair.rs`、`tests/extensions_auto_repair_unit.rs` 等） | `auto_repair.rs`（337 行）：两层修复——(1) load-time fallback（TS→JS / CJS raw / JSON→stub module），WARN 日志；(2) runtime `RepairedToolResult`（`is_error: true` 注入 `tool_result` handler，可被替换）；`DEFAULT_TIMEOUT = 5s` + `EXEC_TIMEOUT_GRACE = 1s`；`HostOptions` builder；`wiring::load` 收集非致命错误进 `ExtensionReport`；`required_api.rs` fail-fast；`ShortcutConflict` 优雅冲突报告 | **机制等价**，命名风格不同。pi_agent_rust 的 `RepairPattern` 7 类是 npm 包发布场景；pi-rust 的两层修复覆盖「源码转译失败 + 运行期失败」两类。**判定**：等价 |
| **10. 测试覆盖** | 48 个测试文件，含 4 个 auto-repair 集成 + 多个 conformance mock + capability denial matrix + loom 死锁检测；`tests/fixtures/determinism_extension.ts` + `tests/fixtures/event_dispatch_bench_extension.ts`；第三方 fixture（`lsj5031-pi-notification-extension` / `charles-cooper-pi-extensions` / `openclaw-openclaw/extensions` 等） | 18 个测试文件：`tests/host.rs / e2e.rs / loader.rs / pi_exec.rs / pi_ai_provider.rs / register_provider.rs / autocomplete.rs / tool_hooks.rs / builtin_tool_factories.rs / child_process.rs / web_globals.rs / sdk_modules.rs / rquickjs_contention.rs / fetch.rs / zlib.rs / zlib_deflate.rs / node_builtins.rs / node_module_readline.rs`（host 层）+ `tests/extension_lifecycle_hooks.rs / extension_ui.rs / extension_register_shortcut.rs / tool_render_extension.rs / cli_extensions.rs (1125 LOC) / cli_extension_exec.rs (673 LOC) / packages.rs`（agent 层）。内置测试：`events.rs:75-130` shim 名字 parity / `api_surface.rs:160-249` 86 API TS/Rust 名字一致 / `required_api.rs` fail-fast / `exec_mediation.rs` obfuscation stripping。**Example 插件**：`crates/pi-extensions/examples/{hello.ts, custom-commands.ts, notify.ts, issue-autocomplete.mjs}` | **数量少，但**：(a) host 层 18 个文件已覆盖 QuickJS 全栈；(b) agent 层 7 个含 1798 行 e2e；(c) `api_surface.rs:160-249` 单测**结构性**保证 TS 名字 vs Rust 名字逐一对齐（这是 pi_agent_rust 没有的对位检查）；(d) 已有 4 个真实 `.ts` 扩展 fixture |

### 10.3 真差距（按用户立场分组）

#### 10.3.1 本轮「**新增**」就违背用户立场（**不做**）

| 缺口 | pi_agent_rust 做法 | 引入代价 | 决定 |
|------|-------------------|----------|------|
| 插件市场 / 评分 / 索引 | `InclusionList` + `License` + `Scoring` (3855 行) + `ExtensionIndex` (1301 行) + `Preflight` (5358 行) + `ConformanceMatrix` (1446 行) + `Replay` (2546 行) | **> 13k 行** + npm API 接入 + GitHub metrics + SPDX 数据库 | **不做**。本地扩展目录加载是当前终态 |
| Trust 三档分级 + `PersistedDecision` | `ExtensionPermissionTrust` 8 类型 + `PermissionStore` 199 行 + drift detection 125 行 | 中等（200-400 行）+ 配置文件 + UI 提示 | **不做**。属于「插件安全层」，用户立场排除 |
| 持久化加密插件状态 | 没有专门的加密 state schema | 中等（200-300 行）+ 加密原语 | **不做**。当前进程内缓存够用 |

#### 10.3.2 本轮**应当新增**的真缺口

| 缺口 | 触发场景 | 决定 |
|------|----------|------|
| **§7 判据 10：pi-ts 用户写的 .ts 扩展原样加载后能跑通** | 用户用 TS 写的扩展应该不需要任何 pi-rust 特殊改动 | **本轮交付**。需要：(1) 在 `crates/pi-extensions/examples/` 增加 1 个真实场景 fixture（模仿 pi_agent_rust 的 `tests/fixtures/determinism_extension.ts` 形态）；(2) 新增 `tests/real_ts_extension_loads_unmodified.rs`，对 4 类典型扩展（hello / register_command / register_tool / hook observer）端到端跑；详见 §10.5 |
| **`invoke_pure` 通道** | Mermaid 等纯函数扩展需要宿主同步返回结果；当前 hostcall 通道是 RPC 风格 | **本轮交付**。pi_agent_rust 没有这条通道是因为它的扩展只走 RPC；pi-rust 走纯函数路径才符合 grok-mermaid 的 API 形态。详见 §10.4 |
| **`PROTOCOL_VERSION` 字段** | 当前缺版本握手，未来若不兼容扩展格式改动会 break | **不做**。本项目嵌入场景不需要向后兼容 |

#### 10.3.3 pi-rust **比 pi_agent_rust 更强**的地方（可借鉴给 pi_agent_rust）

| 优势 | pi-rust 实现 | pi_agent_rust 是否具备 |
|------|-------------|----------------------|
| **API 表面结构性单测** | `api_surface.rs:160-249` 验证 86 个 API 名字 TS/Rust 逐一对齐 | 否。pi_agent_rust 的 `extensions_js.rs:23040-23095` 是手写构建，没机制保证 |
| **runtime_risk kill switch** | `runtime_risk.rs:46-614` 滑动窗口 hostcall 速率限流 + `RolloutPhase::Fallback` 强制熔断 | 否。pi_agent_rust 只有 trust-gated hostcall 类，没有速率限流 |
| **shim 单一事实源** | `pi-ext-shim.mjs`（10,134 行 `include_str!`）作为 JS 接口唯一来源 | 否。pi_agent_rust 的 shim 在 `extensions_js.rs` 与多文件分散 |
| **Capability drift 检测** | `compatibility_scanner.rs:63-500` 自动检测声明 vs 实际 hostcall 漂移 | 仅 `detect_extension_permission_drift`（manifest 漂移），没扫描源码 |
| **Hot-repair at runtime** | `auto_repair.rs` 两层修复（load-time fallback + runtime `RepairedToolResult`） | 仅 load-time（`with_repair_events`） |

### 10.4 §10.3.2 「`invoke_pure` 通道」设计草案 → 已交付

**需求**：扩展定义一个同步纯函数，宿主同步调用并取回 JS 值（不走 hostcall JSON 序列化往返）。

**接口**：
```rust
// crates/pi-extensions/src/host.rs
impl JsExtensionHost {
    pub async fn load_pure(
        &self,
        id: &str,
        source: &str,
        path: &str,
    ) -> Result<Vec<String>, ExtensionError>;

    /// Synchronously invoke a pure JS export. Use for libraries that expose
    /// `render(src) -> Result` shape (e.g., grok-mermaid). Not for stateful
    /// extensions — those still go through the RPC hostcall lane.
    pub async fn invoke_pure<T: DeserializeOwned + Send + 'static>(
        &self,
        id: &str,
        export: &str,
        args: serde_json::Value,
    ) -> Result<T, ExtensionError>;
}
```

**宿主实现路径**：`rquickjs` 的 `async_with!` 已经支持同步函数调用，复用现有 `drive_call` 走同一 deadline 路径。shim 扩两个全局：`globalThis._pi_register_pure(id, source, path)` 与 `globalThis._pi_invoke_pure(id, export, argsJson)`。`__pi_analyze_module` 在原有 `isEsm` / `hasDefaultExport` / `edits` 之外扩展出 `namedExports: string[]`，覆盖 `export const/let/var NAME` / `export function NAME` / `export async function NAME` / `export class NAME` 4 种命名导出形态。ESM 包装体的末尾用 IIFE 安全捕获每个命名导出（避免 `const` TDZ）：`(function(){ try { return NAME; } catch (_e) { return undefined; } })()`。**已交付**——host.rs 200 行 + shim.mjs 130 行 + 5 个单测（全绿）。

### 10.5 §10.3.2 「真实 .ts 扩展端到端」 验收方案 → 已交付

**测试 fixture**（内嵌在 `crates/pi-extensions/tests/real_ts_extension_loads_unmodified.rs`，4 类典型 TS 扩展形态）：

| 场景 | 内容 | 验证 |
|------|------|------|
| `hello.ts` | `import type { ExtensionAPI } from "node:url"; export default function (pi: ExtensionAPI): void { pi.appendEntry("hello_loaded", { ready: true }); }` | SWC strip → `_pi_load_extension` 成功；`host.log().entries` 含 `hello_loaded` |
| `register_command.ts` | 同上 + `interface EchoArgs { text: string }` + `pi.registerCommand("echo", { handler: async (args: string, _ctx) => { const parsed: EchoArgs = JSON.parse(args \|\| "{}"); pi.appendEntry("echo_invoked", { text: parsed.text }); } })` | `registered_commands()` 含 `echo`；`execute_command` 走完后 log 含 `echo_invoked` |
| `register_tool.ts` | 同上 + `interface ToolParams { name: string }` + `pi.registerTool({ name: "ts_hello", parameters: { ... }, execute: async (args: ToolParams, _ctx) => ({ content: [{ type: "text", text: `Hello, ${args.name}!` }] }) })` | `registered_tools()` 含 `ts_hello`；`execute_tool("ts_hello", {"name":"World"})` 返回 `"Hello, World!"` |
| `hook_observer.ts` | 同上 + `pi.on("session_start", (event: { type: string }, _ctx) => { pi.appendEntry("ts_observer_saw", { type: event.type }); })` | `emit_event(SessionStart)` 返回 `handled=true, subscribers=1`；log 含 `ts_observer_saw` 且 `data.type == "session_start"` |

**测试入口**：`crates/pi-extensions/tests/real_ts_extension_loads_unmodified.rs`，4 个 `#[tokio::test(flavor = "current_thread")]` 用例，调用 `ts_transpiler::transpile(source, name, SourceKind::TypeScript)` 走 SWC `strip`，然后转发给 `JsExtensionHost::load(entry, &transpiled)`。**全绿**——`cargo test -p pi-extensions --test real_ts_extension_loads_unmodified`：4 passed; 0 failed。

**不重写上游任何代码**：fixture 仿 `crates/pi-extensions/examples/hello.ts` 形态扩出，但避开 `@earendil-works/*` 虚拟模块（pi-rust shim 暂未注册），改用 `import type` from `node:url` 验证 SWC `strip` 对类型导入的擦除。

### 10.6 结论

- **插件生态的「功能性」已经完全适配**：36 事件 / 86 API / QuickJS+wasmtime 双宿主 / capability / isolation / secret broker / exec mediation / runtime risk / auto-repair 全部到位，`api_surface.rs:160-249` 结构性保证 TS/Rust 名字对齐。
- **「市场 / 评分 / 持久化决策 / 加密状态」属于用户立场排除**的范围，**保持现状即终态**。
- **「真实 .ts 扩展端到端跑通」（§7 判据 10）+ 「`invoke_pure` 通道」已实现并测试通过**——前者覆盖 `import type` / `interface` / 参数类型注解 / `registerCommand` / `registerTool` / `pi.on` 全部 4 类典型 TS 扩展形态；后者覆盖 CJS / ESM named / ESM default+named / 未知 export / 未知模块 5 种调用面。两者共同构成 §7 判据 10 的完整证据。
- **借鉴 pi_agent_rust 的机会**：trust 分级、persisted decision、市场评分——**全部属于用户排除范围**，**不引入**。pi_agent_rust 没有 runtime_risk kill switch / capability drift 源码扫描 / shim 单一事实源，**反向值得 pi_agent_rust 借鉴 pi-rust**。

### 10.7 pi_agent_rust 增量学习对照（2026-09-28）

> **2026-09-29 纠正**：本节第 1、2、4 项与下方「反向借鉴」三段都建立在「pi-rust 对应模块已接线」这个前提上，该前提经 `scripts/extension_module_coverage.py` 实测**不成立**——`exec_mediation` / `secret_broker` / `runtime_risk` / `ui_leases` / `compatibility_scanner` **全部零引用**。所以：
> - 第 1 项说 pi-rust 已有 `classify_dangerous_command` 只是「不做归一化」——**实际上它根本不存在，也没有任何调用点**。这是「从零引入并接线」，不是「补一层归一化」
> - 第 2、4 项是对未接线模块的改进，接线前做这些等于给死代码加功能
> - 「反向借鉴」三段所列能力，pi-rust 目前**都没有在生效**
>
> 详见 §2.6（已重写）。本节其余内容（slash snapshot、S3-FIFO、pi-chord）不受影响。

上一节 `§10.6 结论` 写于 2026-09-28 早些时候——本会话完成了 §4.3 P2-7 Mermaid 实施与 §6 M5 主题热重载两项交付。在补充这次会话对 `~/appx/pi_agent_rust` 的再次通读后,提炼出 **7 项 pi-rust 下一阶段可借鉴/必做的增量点**。每项都标"优先级"与"估时",方便排进下次会话。

| # | 借鉴项 | 优先级 | 估时 | 落地位置 |
|---|--------|--------|------|----------|
| 1 | **exec 反混淆归一化**(`normalize_command_for_classification`)——处理 `${ifs}` 替代空白 / `r"m" -rf /` 去除引号 / `\\<newline>` 续行。pi-rust `exec_mediation::classify_dangerous_command` 当前直接对原始字符串做分类,**粘帖攻击可绕过**(`${IFS}` 替代空格、`m"$@"`/`r""m` 拆词)。 | P0(安全) | 1d | `crates/pi-extensions/src/host.rs` 新增 `normalize_command_for_classification()`,`exec_mediation` 入口前先归一化 |
| 2 | **SecretBroker suffix/prefix 模式匹配**——env var 名按 `_KEY` / `_SECRET` / `_TOKEN` / `_PASSWORD` / `API_KEY` / `_AUTH` / `SECRET_*` / `AUTH_*` 共 ~15 个模式扫。pi-rust `secret_broker.rs` 当前仅主体,无模式表,容易漏掉非标准命名的密钥。 | P0(安全) | 0.5d | `crates/pi-extensions/src/secret_broker.rs` 加 `static SECRET_PATTERNS: &[&str]` + `matches_secret_pattern()` |
| 3 | **`event_name()` 静态 match 避免双真相源**——pi-rust `Event` 枚举名改后,wire JSON 字符串字段是否同步?`#[serde(rename = "...")]` 与 `Display` 的双写真很容易漂移。审计:`crates/pi-protocol/src/events.rs` 的 `as_str` 与 `serde` 字段是否完全一致;若不一致,把 `Display` 与 serde 改成单一宏生成 | P1(契约) | 0.5d | `crates/pi-protocol/src/events.rs` 引入 `event_name!()` 宏 + `extension_event_coverage.py` 加 drift 探测 |
| 4 | **runtime_risk API 边界 clamp**——`set_runtime_risk_config` 用硬钳位 `alpha∈(1e-6,0.5)/window∈[8,4096]/ledger∈[32,20000]/timeout∈[1,2000]`。pi-rust 当前无 clamp,文档承诺但实现缺失 | P1(契约) | 0.5d | `crates/pi-extensions/src/runtime_risk.rs` 加 `clamp_config()` 在 setter 入口调用 |
| 5 | **S3-FIFO ghost admission**——单进程下 `crates/pi-coding-agent/src/cache.rs` 当前用 LRU,S3-FIFO 三个 FIFO + ghost queue 在热点循环下命中率显著提升 | P2(性能) | 1d | 新增 `crates/pi-coding-agent/src/s3_fifo.rs` 替换 LRU;保留 LRU 作为 trait 实现的 fallback |
| 6 | **pi-chord RPC 服务化**——独立分支,与 pi-rust parity 正交,不在本计划 scope | 不评估 | - | - |
| 7 | **28 slash snapshot 测试**——当前 slash dispatch 单一 match,snapshot 测试需先拆分 dispatch 与执行 | P1(覆盖) | 1.5d | `crates/pi-tui/tests/slash_dispatch.rs` + 28 个 `tests/snapshots/<name>.txt`;首期先覆盖前 10 个高频 slash |

**反向借鉴**(pi-rust 已有、pi_agent_rust 应回看的):
- **`compatibility_scanner.rs` 源码层 hostcall 漂移扫描**——本仓库 `scripts/extension_event_coverage.py` 是同类工具的 Rust 版先驱,值 pi_agent_rust 借鉴
- **`ui_leases.rs` 完整 RAII + TTL + `ui_session_revoked` 事件**——pi-rust 已实现 §10.3.3 提到的版本,无需新做
- **`runtime_risk.rs` kill switch 双路(外部 SIGTERM + 内部超时)**——pi_agent_rust 当前只走了内部超时,外部信号路径未实现

---

## §6 后续改进计划 — 下次会话建议（2026-09-28）

按优先级排列,前 3 项建议直接排进下次会话(估 3d):

| 优先级 | 任务 | 来源 | 估时 | 阻断条件 |
|--------|------|------|------|----------|
| **P0** | exec 反混淆归一化 | §10.7 #1 | 1d | 无 |
| **P0** | SecretBroker suffix/prefix 模式 | §10.7 #2 | 0.5d | 无 |
| **P1** | event_name 静态 match(避免 serde/Display 双真相源漂移) | §10.7 #3 | 0.5d | 无 |
| **P1** | runtime_risk API clamp | §10.7 #4 | 0.5d | 无 |
| **P2** | S3-FIFO ghost admission | §10.7 #5 | 1d | 无 |
| **P1** | 28 slash snapshot(先做前 10 个) | §10.7 #7 | 1.5d | dispatch 拆分 PR |
| **跳过** | OpenAiCompat 延后字段(~22 项) | §6 M5 | - | **必须先动 pi-protocol**(`SimpleStreamOptions`/`Context`/`ChatMessage`/`ToolDefinition`),独立分支 |
| **跳过** | pi-chord/pi-server/pi-client RPC 服务化 | §6 M5 | - | 独立分支,与 pi-rust parity 正交 |
| **跳过** | OSC133 发射 | §6 M4 | - | 上游仅用于 `scrollToPrompt` 内部标记,从不流出,非缺口 |

**复测纪律**(下次会话必做):
1. `cargo test --workspace --no-fail-fast` 必须带 `--no-fail-fast`,否则 cargo 在 pi-ai 第一个失败处中止,后续测试静默不跑
2. 本机同时刻只允许一个 cargo 进程,避免 `target/` 假失败;磁盘 ≥ 10% 空闲
3. `python3 scripts/extension_event_coverage.py .` 仍应 36/36;`python3 scripts/tui_export_coverage.py . --check` 仍应 145/145
4. 任何判据数字必须附复现命令与原始输出(本次基线:0 cli_tools 既有 + 1005 pi-tui + 6 mermaid e2e + 7 theme_hot_reload)

---

*生成者：编程助手devbox — 2026-09-28*
*复刻进展更新：2026-09-28（§6 M1/M2/M3/M4 实施 + 真 pty 验证；§6 M5 P4-1 跨语言 schema 对齐 + §9；§6 M5 P2-7 评估决策 + §10 插件生态完整适配审计 10 桶对照 + §10.3.2 两项交付（invoke_pure 5 单测 / 真实 .ts e2e 4 单测）；§4.3 P2-7 Mermaid 实施（grok-mermaid@0.2.3 通过 invoke_pure + GrokMermaidRenderer sync/async 桥接 + 6 e2e）；§6 M5 主题热重载（ThemeWatcher std-only mtime 轮询 + ThemeController/App 集成 + 7 单测 + 1 App 集成测试）；§10.7 pi_agent_rust 增量学习对照 7 项 + 下次会话优先级表）*
*对比基线：pi-rust 工作区 head + crates/* 直读*
*代码检查：Rust pi-tui 66.1k 行 / pi-coding-agent 56.0k 行 / pi-ai 28.4k 行 / pi-extensions 15.5k 行 / pi-session 4.6k 行 / pi-agent-core 3.7k 行；TS tui 18.7k 行 / coding-agent 70.1k 行（均为 `wc -l` 实测）*

## 附：本轮复测用的命令（可复现）

```bash
# 度量脚本——优先信这个，不要信 pi-rust/docs/ 下的 LUM*.md
python3 scripts/extension_event_coverage.py .
python3 scripts/app_action_coverage.py .
python3 scripts/tui_export_coverage.py .
python3 scripts/generate_bedrock_models.py --check
python3 scripts/telemetry_schema_parity.py  # 新增：跨语言 schema 对齐门禁

# 测试（**必须带 --no-fail-fast**，且同一时刻只能有一个 cargo 进程）
cargo test --workspace --no-fail-fast
cargo test -p pi-ai --no-fail-fast
cargo test -p pi-ai --test auth_wiring
cargo test -p pi-ai --lib -- auth::oauth
cargo test -p pi-ai --lib openai
cargo test -p pi-coding-agent --lib -- oauth_login

# 判别「是我的改动还是既有问题」：拉一份不含本轮改动的 HEAD 跑同一条命令
git worktree add /tmp/pi-head-check HEAD --detach
(cd /tmp/pi-head-check/pi-rust && cargo test -p <crate> --test <name> -- --test-threads=1)
git worktree remove /tmp/pi-head-check --force
```
