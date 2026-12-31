# pi-rust 交互式 UI 全栈差距与最小改造 (Textbook 2026-09-26)

> 通过 pty 抓帧（TS pi vs pi-rust）+ Rust 源码逐层审读，给出 actor 视角的执行流程对照、组件级深度差距、最小补丁清单。

---

## 0. 抓帧方法

```bash
python3 /tmp/capture_flow3.py        # T0=idle, T1=typed, T2=bs, T3=esc
python3 /tmp/render_both.py           # 重放 CUP 到 40x120 网格
```

输出：`/tmp/pi-flow/{ts-pi,rust-pi}.{T0..T3}.{idle,typed,bs,esc}.raw`

---

## 1. Actor 视角：一次完整 chat turn 的执行流程

> 每个 actor 都对应一个独立的"参与者"，看他在 turn 周期内扮演什么角色、产生什么事件、状态如何变化。

### 1.1 参与者清单

| Actor | TS pi 位置 | Rust pi 位置 |
|-------|------------|--------------|
| **Terminal (tty)** | PTY slave | PTY slave |
| **Editor / Composer** | `packages/tui/src/components/editor.ts` | `crates/pi-tui/src/components/editor.rs` |
| **Keymap dispatcher** | `packages/coding-agent/src/modes/interactive/keybindings.ts` | `crates/pi-coding-agent/src/interactive/mod.rs::handle_input_event` |
| **App state machine** | `modes/interactive/interactive-mode.ts` | `crates/pi-tui/src/app/mod.rs` |
| **Status / Footer** | `modes/interactive/components/footer.ts` | `crates/pi-tui/src/components/status.rs` |
| **Message view** | `modes/interactive/components/messages.ts` | `crates/pi-tui/src/components/message.rs` |
| **Agent loop** | `packages/agent/src/agent.ts` | `crates/pi-agent-core/src/agent.rs` |
| **Tool runner** | `modes/interactive/components/tool-execution.ts` | `crates/pi-coding-agent/src/tools/render.rs` |
| **Extension host** | `packages/coding-agent/src/core/extensions/host.ts` | `crates/pi-coding-agent/src/extensions/wiring.rs` |

### 1.2 单 turn 时序图（TS pi）

```
User  →  Terminal ──keystroke──► Editor (text inserted)
                                  │
                                  ├─ keymap: handleKey ─► App.submit(text)
                                  │
                                  └─ Enter ─► App.handleSubmit
                                              │
                                              ├─ push user Message(role=User)
                                              ├─ Composer.clear()
                                              ├─ agent_loop.push(text)
                                              │
                                              ▼
        Agent loop ──► on_token(delta) ─► App.push_assistant_delta(text)
                       on_tool_call(name, args) ─► App.push_tool_call(name, args)
                       on_tool_result(text, images) ─► App.push_tool_result(text, images)
                       on_done(usage) ─► App.push_assistant_done(text, usage)
                                              │
                                              ▼
        Editor (frame redraw)
        Footer (status update: tps ↑, cost ↑, ctx%)
        MessageView (append tool/user/assistant rows)
                                              │
                                              ▼
        Composer (focus, cursor visible)  ── ready for next turn
```

### 1.3 单 turn 时序图（Rust pi）

```
User  →  Terminal ──keystroke──► Editor (text inserted)
                                  │
                                  ├─ keymap: handle_input_event ─► App.submit(text)
                                  │     (interactive_loop.rs:441)
                                  │
                                  └─ Enter ─► App.handle_submit
                                              │
                                              ├─ self.messages.push_user_text(text)
                                              ├─ self.editor.clear()
                                              ├─ agent.lock().await.push(text)
                                              │
                                              ▼
        Agent loop (run_loop tick @ line 304-449)
        ──► drain_agent_events()
        ──► on_event(AgentEvent::TextDelta)
            → app.push_assistant_text(text)
        ──► on_event(AgentEvent::ToolCall)
            → app.push_tool_call(name, args)
        ──► on_event(AgentEvent::ToolResult)
            → app.push_tool_result(text, images)
        ──► on_event(AgentEvent::Done)
            → app.push_assistant_done + StatusData.add_usage
                                              │
                                              ▼
        terminal.draw(|frame| app.render_to_buffer(area, frame.buffer_mut()))
        Composer (focus restored)  ── ready for next turn
```

**两版本时序基本对齐**，但 actor 间通讯机制不同（见 §2）。

---

## 2. State / Event / Render 通路深度对比

### 2.1 关键通路一：键入 → 编辑器 → 提交

| 步骤 | TS pi | Rust pi |
|------|-------|---------|
| 1. 接收 keystroke | `editor.handleKey(key)` (TUI 内部) | `crossterm::event::read()` → `handle_input_event` (loop) |
| 2. 编辑器内部 | `Editor.insert(text)` in-place mutates buffer | `app.editor_mut().insert_char(ch)` |
| 3. 触发 UI 重绘 | `editor.invalidate()` 标记 dirty | `app.invalidate()` 标记 render_due |
| 4. Render 路径 | `Terminal.render()` 走 ratatui-like 但 TS 自己实现 | `terminal.draw(\|frame\| app.render_to_buffer(...))` |
| 5. Submit | Enter → `submit(text)` → `app.pushMessage` + `agent.push` | Enter → `handle_input_event::Submit` → `app.push_user_text` + `agent.lock().push` |

**差异**：Rust 多一层 `agent.lock().await` 异步锁；TS 是同步 push。Rust 在 turn 边界需要 yield 才能让 agent loop 跑。

### 2.2 关键通路二：Tool 执行 → 渲染

TS pi 的 tool execution (`tool-execution.ts:62-128`)：

```
ToolCall → ToolExecution.create(name, args)
         ↓
         ToolExecution.start() → status: running
         ↓  (truncated preview at top, full content folded)
         ToolExecution.appendOutput(chunk) → status: running
         ↓
         ToolExecution.complete(text, images, is_error)
         ↓
         status: success | error
         ↓
         "Took 1.2s" footer inside the tool block
```

Rust pi 的 tool execution (`tools/render.rs:40-200` + `app/mod.rs:tool_block_renderer`)：

```
ToolCall → InteractiveToolRenderer::start(name, args)
         ↓
         tool_block.start(name, args)  → status: Pending
         ↓
         tool_block.append_chunk(chunk) → 折叠预览 + 累计 output
         ↓
         tool_block.complete(text, images, is_error)
         ↓
         status: Success | Error
         ↓
         "Took 1.2s" footer (rust 实现，Phase N3)
```

**结论**：tool execution actor 路径**已对齐**，折叠逻辑、`Took Xs`、状态徽章均到位。

### 2.3 关键通路三：Footer / Status 推送

| 数据 | TS 来源 | Rust 来源 | 字段对齐 |
|------|---------|-----------|----------|
| cwd / branch | `process.cwd()` + `git rev-parse` | `std::env::current_dir()` + `BranchTracker::poll` (LUM-1490) | ✅ |
| 模型 | `getCurrentModel()` | `agent.model()` | ✅ |
| tps | provider usage event | provider usage event (Phase 32) | ✅ |
| ctx% | `contextTokens / contextWindow` | `StatusData::context_percent` | ✅ |
| cache hit% | `provider.cache_read_tokens / total` | 缺失 (G-C) | ❌ |
| 扩展 statuses | `extensionStatus$[key] = text` | `app.set_extension_status(key, text)` | ✅ |
| working label | `spinner.frame + " Working "` | `working_header_line(spinner)` (Phase 3 G6) | ✅ |

**唯一缺的字段**：`cache hit%`。

### 2.4 关键通路四：启动横幅 (banner / startup hints)

TS pi 在 `interactive-mode.ts:948-965` 把横幅塞到 transcript 上方：

```
Error: Failed to load theme "upup-dark": ...
Fell back to dark theme.

Warning: Jev gate: ON (config file) ...
[Extension issues]
  /Users/.../pi-runtime (user) .../dist/extension-entry
    Extension command '/login' conflicts ...
[Update Available]
  New version 0.87.1 is available. Run pi update
```

Rust pi 的等效路径 (LUM-1700 §3.3 已分析)：
- `startup_log::log_message(...)` 把 stderr 噪声写文件（P39.5 已修）
- `interactive_loop.rs:is_fallback_sufficient_theme_error` 把 theme 错误也走 log
- 但**没有任何路径把这些 notice 放到屏顶**——banner 区空着

**差距**：actor `App.render_to_buffer` 没有"扩展/主题/启动横幅"槽位的逻辑；这是 §4 Step 1 要补的。

---

## 3. 逐组件深度对比

### 3.1 Chat display (Message view)

| 维度 | TS pi | Rust pi | 状态 |
|------|-------|---------|------|
| **消息行类型** | User / Assistant / Tool / ToolResult / Info / Custom | 同 | ✅ |
| **Markdown 渲染** | `markdown.ts` (含代码块、表格、引用、链接) | `message.rs::markdown_render` (含 G3 OSC 8 链接) | ✅ |
| **Box+bgFn 包裹** | `Box(padX, 1, theme.bg(slot, body))` | `BoxLayout::with_bg(slot)` (Phase 6 G7) | ✅ |
| **折叠 Tool 块** | `Ctrl+O` 折叠/展开 | `app.toggle_tool_block(tool_id)` (LUM-1480) | ✅ |
| **滚动** | `ScrollView` 虚拟化 | `ScrollView` 虚拟化 (Phase 11.5) | ✅ |
| **鼠标交互** | click on tool block header | `MouseRegion` (Phase 13) | ✅ |
| **CJK 双宽** | `unicode-width` 处理 | 同 (Phase 12 修过) | ✅ |
| **停止原因尾** | `assistant-message.ts` 显示 stop_reason | `AssistantStopReason` enum (Phase 21) | ✅ |
| **错误徽章** | `[✗]` prefix on error | 同 | ✅ |

**结论**：chat display **已 1:1 对齐**。

### 3.2 Chat input (Composer / Editor)

| 维度 | TS pi | Rust pi | 状态 |
|------|-------|---------|------|
| **多行编辑** | `Editor.ts:498-506` multi-line + undo | `editor.rs::multi_line` + undo stack | ✅ |
| **顶 ─ 边框** | `editor.ts:520` draw `─` row | Phase 2 G3 已合入 | ✅ |
| **SelectedBg 高亮** | per-cell bg | 同 (Phase 33) | ✅ |
| **IME cursor marker** | `▏` glyph on IME state | 同 (Phase 23) | ✅ |
| **Placeholder** | `placeholder=""` when empty | `app.editor_placeholder()` | ✅ |
| **Autocomplete `/` 命令** | `CombinedAutocompleteProvider` | `install_composer_autocomplete` (LUM-1236) | ✅ |
| **`@` 文件补全** | `FilePathProvider` | 同 | ✅ |
| **扩展 autocomplete** | `addAutocompleteProvider` chain | `install_extension_autocomplete` (LUM-1448) | ✅ |
| **外部编辑器** | `$EDITOR` swap | `run_external_editor` | ✅ |
| **剪贴板粘贴 burst** | `PasteBurst` classifier | 同 (LUM-1461) | ✅ |
| **kill ring** | `Editor.killRing` | 同 | ✅ |
| **外部 OSC 133 (focus)** | shell integration | Phase 14 | ✅ |

**结论**：composer **已 1:1 对齐**。

### 3.3 消息交互 (User/Assistant/Tool 三方)

| 交互 | TS pi | Rust pi | 状态 |
|------|-------|---------|------|
| User → Submit | Enter (or `\\` for multi) | 同 | ✅ |
| User → 中途 Esc | clear buffer | `app.editor_mut().clear()` | ✅ |
| Assistant → 流式 | `streamText(token)` → delta | `app.push_assistant_text(text)` | ✅ |
| Assistant → Done | `done(text, usage)` → push done row + stats update | `app.push_assistant_done + add_usage` | ✅ |
| Assistant → 中断 | `Ctrl+C` → finalize | 同 (LUM-1480) | ✅ |
| Tool → Start | pending + spinner | pending + glyph (Phase 1 G1) | ✅ |
| Tool → Progress | append chunk → expand preview | 同 | ✅ |
| Tool → Done | success/error + "Took Xs" | 同 (N3) | ✅ |
| Tool → 折叠 | Ctrl+O | 同 | ✅ |
| Tool → 复制输出 | click copy button | 缺失 — 仅 fold / expand | ⚠️ |

**结论**：消息交互**基本对齐**，仅缺 tool 输出"复制到剪贴板"按钮（边缘功能）。

### 3.4 Tools 执行

| 维度 | TS pi | Rust pi | 状态 |
|------|-------|---------|------|
| **bash** | `BashTool.run(cmd)` | `BashRunner::run(cmd)` + InteractiveToolRenderer | ✅ |
| **read** | `ReadTool.read(path)` | `ReadTool` builtin | ✅ |
| **write** | `WriteTool.write(path, content)` | `WriteTool` builtin + queue (Phase 9+) | ✅ |
| **edit** | `EditTool.edit(path, old, new)` | `EditTool` builtin + queue | ✅ |
| **ToolResult.images** | 多图支持 | Phase 92 已修 (P39) | ✅ |
| **Tool validation** | schema + sandbox | `tool_validation.rs` | ✅ |
| **Tool executor 默认** | `defaultExecutor` | `default_executor` | ✅ |
| **扩展 tool bridge** | `registerTool` JS → host | `ExtensionToolExecutor` (Phase 88 P36) | ✅ |
| **tool shadow 提示** | log conflict | `startup_log::log_message("extension tool shadowed")` (P39.5) | ✅ |
| **执行期 UI 反馈** | spinner + working label | 同 (Phase 3) | ✅ |

**结论**：tools 执行**已对齐**。

### 3.5 Footer / Status 段

| 段 | TS pi | Rust pi | 状态 |
|----|-------|---------|------|
| **cwd (branch)** | row 1 | row 1 | ✅ |
| **stats (model, ctx, tps, cost)** | row 2 | row 2 | ✅ |
| **MCP / cache row** | row 3 (`🔌 MCP: 1 · MiniMax cache 0/0·0M/0M 0.0%`) | row 3 仅 `extension_statuses` | ⚠️ |
| **xp indicator** | when experimental | 同 (Phase 4 G2) | ✅ |
| **working label** | spinner + " Working " | 同 (Phase 3) | ✅ |
| **Update Available** | extension banner 区 | ❌ 缺失 | ⚠️ |
| **Theme error banner** | banner 区 | ❌ 缺失 | ⚠️ |
| **Extension issues** | banner 区 | ❌ 缺失 | ⚠️ |
| **Notification (ctx.status)** | footer row 3 (TS 中是 row 4) | `extension_statuses` (row 3) | ✅ |

**结论**：footer 大体对齐，**3 个 banner 类型未上屏**。

---

## 4. 完整问题清单

### 4.1 视觉/UX 差距（用户可见）

| ID | 问题 | 严重度 | 修复路径 |
|----|------|--------|----------|
| **B1** | 启动 theme error / fallback 通知不上屏 | 高 | Step 1 banner 区 |
| **B2** | 扩展 startup issues（如 command conflict）不上屏 | 高 | Step 1 banner 区 |
| **B3** | `Update Available` 通知不上屏 | 中 | Step 1 banner 区 |
| **B4** | footer 第 3 行缺 MCP / cache 字段 | 中 | Step 2 footer cache |
| **B5** | 工具输出"复制"按钮缺失 | 低 | 不做 (低优先) |
| **B6** | ANSI 颜色与 TS 的 256-color (`38;5;X`) 不完全一致 | 低 | TS 用 256 indexed，Rust 用 24-bit；语义等价 |

### 4.2 状态机差距

| ID | 问题 | 严重度 | 修复路径 |
|----|------|--------|----------|
| **S1** | `notify` 等级 (info/warn/error) 落到 `messages.push_info` 没法区分 | 中 | Step 1 banner level enum |
| **S2** | `extension_statuses` 是 `Vec<(K,V)>` 每次 render `sort_by` | 低 | Step 4 BTreeMap |
| **S3** | `setWorking*` 5 个方法在 `api_surface.rs` 声明但 App 无 setter | 中 | Step 3 no-op stub |
| **S4** | `setHiddenThinkingLabel` 同上 | 低 | Step 3 |

### 4.3 Event 流差距

| ID | 问题 | 严重度 | 修复路径 |
|----|------|--------|----------|
| **E1** | 扩展 banner 走 `mpsc<Dialog>` 但 `Notify` 转 info message；语义错配 | 中 | Step 1 banner channel |
| **E2** | `addAutocompleteProvider` 后续注册靠 generation counter polling | 低 | 已 work |
| **E3** | Tool output stream 通过 `InteractiveToolRenderer` 直推 App，不走 message view | 低 | 设计上 OK |

### 4.4 组织结构问题

| ID | 问题 | 严重度 | 修复路径 |
|----|------|--------|----------|
| **O1** | `crates/pi-tui/src/app/mod.rs` 7500+ 行；UI 钩子与状态机散落 | 中 | 不在此次范围 |
| **O2** | `interactive/mod.rs` 同样巨大；handler 一把抓 | 中 | 不在此次范围 |
| **O3** | Banner 类型分散在 startup_log / messages / extension_status | 高 | Step 1 抽 `Banner` 模块 |

---

## 5. 最小改造清单（M4 详细）

### Step 1: Banner 槽位（修 B1/B2/B3 + S1 + O3）

**新增文件**：

- `crates/pi-tui/src/components/banner.rs`
  ```rust
  pub enum NotifyLevel { Info, Warning, Error }
  pub struct Banner { rows: VecDeque<(NotifyLevel, String)>, max: u16 }
  impl Banner {
      pub fn push(&mut self, level: NotifyLevel, msg: impl Into<String>)
      pub fn render(&self, width: u16, theme: &Theme) -> Vec<StyledLine>
      pub fn is_empty(&self) -> bool
      pub fn clear(&mut self)
  }
  ```

**修改文件**：

- `crates/pi-tui/src/app/mod.rs`：
  - `App` 加 `banners: Banner`
  - `App::push_banner(level, msg)` 公开
  - `App::drain_banners()` 取并清
  - `App::render_to_buffer` 中 message view 上方预留 banner 行（按需伸缩）
- `crates/pi-coding-agent/src/interactive/interactive_loop.rs`：
  - `apply_startup_ui_settings` 中 theme fallback：`app.push_banner(Warning, "...")`
  - extension load 失败：`app.push_banner(Error, "...")`
  - 新建 `app.update_available` 钩子：`app.push_banner(Info, "Update available: v0.87.1")`
- `crates/pi-coding-agent/src/extensions/wiring.rs`：
  - `notify(level, msg)` 不再走 `messages.push_info`，改走 `app.push_banner(NotifyLevel::from_js(level), msg)`

**新增测试**：

- `crates/pi-tui/tests/banner.rs`：5 个用例（push / drain / render-width / level color / max-rows）

### Step 2: Footer MCP / cache 字段（修 B4）

**修改文件**：

- `crates/pi-tui/src/components/status.rs`：
  - `StatusData` 加 `mcp_servers: Vec<String>`、`cache_hits: u64`、`cache_misses: u64`、`cache_tokens: u64`
- `crates/pi-tui/src/components/status.rs::extension_status_line`：
  - 在 extensions 之后追加 `🔌 MCP: {count} enabled · {model} cache {h}/{m}·{t}tok {rate}%`
- `crates/pi-coding-agent/src/interactive/interactive_loop.rs`：
  - turn 完成时同步 `app.status_data.cache_*` 字段

**新增测试**：

- `crates/pi-tui/tests/footer_cache.rs`：cache 命中/未命中渲染差异

### Step 3: `setWorking*` no-op stub（修 S3 + S4）

**修改文件**：

- `crates/pi-coding-agent/src/extensions/ui_bridge.rs`：
  ```rust
  fn set_working_message(&self, msg: Option<String>) {
      // No-op for now; working label is set by App::set_working internally.
  }
  fn set_working_visible(&self, visible: bool) { /* no-op */ }
  fn set_working_indicator(&self, indicator: Option<String>) { /* no-op */ }
  fn set_hidden_thinking_label(&self, label: Option<String>) { /* no-op */ }
  fn set_editor_text(&self, text: String) { /* no-op stub */ }
  ```
- 移除 `api_surface.rs` 中的 5 个声明（让 JS 调 Rust 这 5 个不会触发 ERR）

### Step 4: `BTreeMap` 化（修 S2）

**修改文件**：

- `crates/pi-tui/src/components/status.rs`：
  - `extension_statuses: BTreeMap<String, String>`
  - 移除 `sort_by` 调用（`BTreeMap::iter()` 已排序）

### Step 5: 验证

```bash
cargo test -p pi-tui --lib
cargo test -p pi-tui --tests
cargo test -p pi-coding-agent
cargo run -p pi-coding-agent                    # 视觉确认
python3 /tmp/capture_flow3.py                   # 重抓
python3 /tmp/render_both.py | head -100         # 与 TS 对比
```

### 风险评估

| 风险 | 概率 | 缓解 |
|------|------|------|
| Banner 行影响 message view 行预算 | 中 | message view 是 min-height 弹性，banner 抢占顶部不影响 footer |
| 异步 push banner 与同步 render 冲突 | 低 | 用 `Mutex<Banner>` 或 channel + drain |
| `BTreeMap` 改 API 影响旧测试 | 低 | `extension_statuses` 是 pub 但访问语义不变 |

---

## 6. 不做的（明确排除）

| 项 | 理由 |
|----|------|
| 重写 `app/mod.rs` 为多模块 (O1) | 改动面 7500 行 / 风险高 / 收益非用户感知 |
| 重写 `interactive/mod.rs` (O2) | 同上 |
| 真正实现 `setWorking*` (S3) | Phase 3 G6 已闭环，spinner 自带；stub 即可 |
| `Tool 复制按钮` (B5) | 边缘功能，先不做 |
| `B6 ANSI palette 差异` | 终端显示等价 |

---

## 7. 工作量

| Step | 工作量 | 风险 |
|------|--------|------|
| 1 Banner 槽位 | M (~3h) | 中 |
| 2 Footer cache | S (~30min) | 低 |
| 3 setWorking stub | S (~15min) | 低 |
| 4 BTreeMap | S (~10min) | 低 |
| **合计** | **~4h** | 中 |

不引入新依赖。所有改动都在 pi-tui + pi-coding-agent 现有模块。

---

## 8. 一句话总结

> TS 与 Rust 的 chat display / chat input / message interaction / tools execution 已 1:1 对齐；剩余 4 类 9 个未闭问题集中在 **启动 banner 槽位** (B1-B3) 和 **footer cache 字段** (B4)，加 2 个状态机清理 (S2-S4)。**最小改动 = 新增 `Banner` 模块 + footer 加 cache 字段 + 5 个 no-op stub + 1 处 BTreeMap** ≈ 4 小时。
