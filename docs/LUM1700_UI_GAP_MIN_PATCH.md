# pi-rust UI 差距与最小改造方案 (2026-09-26)

> 交互运行 `pi` 与 `pi-rust` 后，对首帧及运行期 UI 的逐格比对结论；附 Rust 实现组织问题与最小改动计划。

## 0. 抓帧方法

```bash
python3 /tmp/capture_pi.py            # TS pi + pi-rust 各抓 2.5s / 120x40 PTY
python3 /tmp/render_grid.py           # 重放 CUP 光标定位序列到 40x120 网格
```

产物：`/tmp/pi-compare/{ts-pi,rust-pi}.{raw.ansi,txt}`。

技术差异：TS pi 用 `\n` 行分隔；pi-rust 用 ratatui 走 `EnterAlternateScreen` + CUP 绝对光标定位（Vim 风格）。后者需要 grid 重放器才能做单元格比对；TS 那份用普通行级 strip 即可。

---

## 1. 视觉差距（M2）

| 差距 | 现象 (TS) | 现象 (Rust) | 严重度 |
|------|-----------|-------------|--------|
| **G-A** 启动横幅 | 顶部独立 `Error: Failed to load theme "upup-dark"` + `Fell back to dark theme.` 行 + 扩展横幅 `Jev gate: ON (config file)…` | 无；只剩 `Type a message and press Enter to chat — /help for commands` + 编辑器 + 2 行 footer | **高** — 用户首屏看不到扩展/主题警告 |
| **G-B** 2 行 footer | row-1 `~/appx/pi (feature/pi.rs)`，row-2 `0.0%/1.0M (auto) MiniMax-M3 • medium` | row-1 `~/appx/pi/pi-rust (feature/pi.rs)`，row-2 `?/262k (auto) ? for help session-… (ant-ling) Ling 2.6 1T` | 中 — 行顺序、字段命名不一致 |
| **G-C** 缓存指示 | 第 3 行 `· MiniMax cache 0/0·0M/0M 0.0%` | 无 | 中 — 暴露缓存命中率（Rust 在 footer 文本里有但没单列） |
| **G-D** 扩展状态行 | 第三个 footer 行；多个扩展时按 key 排序、用 `•` 分隔 | 有！`extension_statuses` 字段已存在且按 key 排序；只要扩展调用 `setStatus` 就会显示 | 低 — **已实现** |
| **G-E** `setHeader` 自定义 | 扩展可整体替换首屏 3 行 | 已实现；`App::set_header` 与 `clear_header` 完整 | 低 — **已实现** |
| **G-F** `setFooter` 自定义 | 扩展可整体替换 footer | 已实现；`App::set_footer` 与 `clear_footer` 完整 | 低 — **已实现** |
| **G-G** Working spinner | `⠋ Working …` 每 80ms 切换字形 | 已实现 (Phase 3 G6)；`crates/pi-tui/src/components/loader.rs` 有 `Spinner` | 低 — **已实现** |
| **G-H** Modal `─` 分隔 | `╭─ Select tool ─╮` + 标题 + `─` + 列表 + 底部 `─` | 已实现 (Phase 5 G5) | 低 — **已实现** |

**结论**：视觉差距只剩 **G-A（启动横幅槽位）** 与 **G-B/G-C（footer 行级对齐）** 两个未闭合点；其余已对齐。

---

## 2. Rust 实现组织问题（M3）

### 2.1 已发现

| 问题 | 文件 | 现象 |
|------|------|------|
| **P-1** `setWorkingMessage` / `setWorkingVisible` / `setWorkingIndicator` / `setHiddenThinkingLabel` 在 `api_surface.rs` 白名单里但 Rust 无实现 | `crates/pi-coding-agent/src/extensions/api_surface.rs:108-117` | 扩展调这些方法会得 `ERR_PI_UI_UNSUPPORTED` |
| **P-2** 扩展 UI 请求落 `messages.push_info` 把 banner 也写成 info message | `crates/pi-tui/src/app/mod.rs:2874-2875` | 没法区分 `notify` 等级；banner / error / warn 混在一起 |
| **P-3** `app/mod.rs` 单文件 ~7500+ 行；UI 区域、状态、editor、modal 散落 | `crates/pi-tui/src/app/mod.rs` | 找 UI 钩子要在巨型文件里 grep |
| **P-4** `StatusData.extension_statuses` 是 `Vec<(String, String)>`，不是 `BTreeMap` | `crates/pi-tui/src/components/status.rs:173` | 每次 render 都 `sort_by`，O(n log n) |
| **P-5** `api_surface.rs` 里 5 个 `setWorking*` 仅声明，未给 `pi_tui::App` 任何 setter | 同上 | 调用方无 Rust 入口 |
| **P-6** `notify` 与 `select/confirm/input/editor` 走同一条 `ui_dialogs` mpsc 通道，但 `notify` 转成 `messages.push_info` | `crates/pi-tui/src/app/mod.rs:2844-2886` | 启动 banner 应该进 "扩展通知区"而不是消息流 |

### 2.2 已合规

- `addAutocompleteProvider` 已实现，桥在 `interactive_loop.rs:153,356` 完整。
- `setEditorComponent` / `clear_editor_component` 已实现（LUM-1485/Phase 1+）。
- `custom(factory, options)` 已实现为 `App::custom` overlay。
- `setStatus(key, text)` 已实现且排第三行 footer。

---

## 3. 最小改造方案（M4）

### 3.1 目标

让 Rust pi 启动首屏展示 banner（主题回退、扩展警告、Jev gate 之类），并补齐 footer 第 3 行缓存字段显示。

### 3.2 方案对比

| 方案 | 工作量 | 风险 | 用户体验收益 |
|------|--------|------|--------------|
| **A. 全套对齐 TS** | L（~3d） | 高（动 UI 架构） | 100% 像素一致 |
| **B. 最小补丁**（推荐） | S（~2-3h） | 低 | 修掉启动横幅盲区 + 补 footer 缓存字段 |
| C. 仅修 stderr 日志（已做） | — | — | 已合入 P39.5 |

### 3.3 推荐方案 B 详述

#### Step 1: 扩展 UI 横幅区（修 G-A）

- **新文件**：`crates/pi-tui/src/components/banner.rs`
  - `pub struct Banner { rows: Vec<(NotifyLevel, String)>, max_rows: u16 }`
  - `fn render(&self, width) -> Vec<StyledLine>` —— 每行 `[level] msg`，按 level 上色（error=red, warning=yellow, info=dim）
  - `fn push(level, msg)` / `fn clear()` / `fn is_empty()`
- **`App`**：新增 `banners: Banner` 字段；`App::push_banner(level, msg)` 公开给驱动；`App::drain_banners()` 让 driver 可以清空
- **driver 改造**（`crates/pi-coding-agent/src/interactive/interactive_loop.rs`）：
  - 把 `is_fallback_sufficient_theme_error` 路径：原本写 `startup_log::log_message`，改成 `app.push_banner(Warning, "...")` + log
  - 扩展启动 banner：把 `extension_loaded_list` 摘要成 banner（首条 + 总数）
- **app/mod.rs 渲染**：在 message view 上方预留 banner 槽位（最多 3 行），与 TS `expandable-text + spacer` 模式对齐

#### Step 2: Footer 缓存字段（修 G-C）

- **`StatusData`**：加 `cache_hits: u64`、`cache_misses: u64`、`cache_hit_rate: f32`、`cache_tokens: u64`（已部分有）
- **`StatusBar::render_styled_line`**：在 stats 行右侧追加 `· MiniMax cache H/M·toks rate%`
- **驱动**：turn 收尾时（`interactive_loop.rs` 已有 usage callback）把 cache 字段写进 `StatusData`
- **测试**：`crates/pi-tui/tests/footer_cache.rs` —— 验证行内容

#### Step 3: 把 P-5 5 个 stub UI 方法的"no-op fallback"挪到正确位置

- 不实现完整逻辑；只在 `interactive_loop.rs` 的 `ui_bridge.rs` 加 5 个 no-op：调用方不报错
- 避免 `ERR_PI_UI_UNSUPPORTED` 触发扩展作者困惑

#### Step 4: 小型清理

- **`P-4`**：把 `extension_statuses: Vec<(K,V)>` 换成 `BTreeMap<K,V>` —— `set_extension_status` 用 `entry().or_insert()`，渲染时 `iter()` 已排序；省 `sort_by`
- **`P-3`**：把 banner 相关代码从 `app/mod.rs` 抽到独立模块（Step 1 已经做了）

### 3.4 验证

```bash
cargo test -p pi-tui
cargo test -p pi-coding-agent
cargo run -p pi-coding-agent            # 视觉确认启动 banner
python3 /tmp/capture_pi.py              # 重抓对比
python3 /tmp/render_grid.py | head -60  # 与 TS 比首屏
```

### 3.5 风险

- `Banner` 加进 `App` 后，`App::render_to_buffer` 行预算要 +0（banner 嵌在 message view 内，不抢 footer 的行）
- `StatusData` 加字段是 additive，旧测试不破；只新增测试断言新字段渲染

### 3.6 不做的（明确排除）

- 不重写 `app/mod.rs` 为多模块（M3 P-3）—— 改动面太大，价值低于 Step 1-3
- 不实现 `setWorkingMessage/Visible/Indicator` 真正动画（Phase 3 已实现 working spinner，G6 已闭环）—— 只需要 no-op stub
- 不动 5 阶段以外其它 TS UI 方法 —— 都是 edge case

---

## 4. 总结

| 项 | 现状 | 改造后 |
|----|------|--------|
| 启动 banner 显示 | ❌ 静默（已落到 `~/.pi/agent/logs/pi.log`） | ✅ 屏顶 banner 区显示 |
| Footer 缓存字段 | ❌ 缺失 | ✅ 与 TS 对齐 |
| `setWorking*` no-op stub | ❌ ERR 抛出 | ✅ 静默 no-op |
| `extension_statuses` 数据结构 | ⚠️ 每次 render sort | ✅ BTreeMap |
| 启动 stderr | ✅ 已重定向日志 | 保持 |

工作量估算：**S（约 2-3h）**。