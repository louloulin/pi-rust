# pi-rust ↔ pi-ts TUI 对齐路线图

> 本文取代 `~/.claude/plans/pi-rust-pi-ts-rust-pi-users-louloulin-a-cozy-pebble.md`。
> 那份计划里的 7 条断言已被本轮审计证伪或修正，逐条列在 §9「对旧计划的更正」里，
> 另有 7 项它完全没提的发现列在同节末。
>
> 数据来源：`packages/tui/src/index.ts`（TS 基线）、`pi-rust/crates/pi-tui/src/**`（Rust 现状）、
> `pi-rust/Martty/src/**`（同栈第三方参照）、`/Users/louloulin/appx/pi_agent_rust/src/extensions.rs`（插件安全层参照）。
> 凡与 `pi-rust/docs/LUM*.md` 冲突者一律以代码为准。

---

## 1. 本轮审计的方法与可信度

四路并行调查 + 主线逐条复核，第二轮补扫 TS/Rust 文件清单的**双向差集**：

| 调查 | 范围 | 结论状态 |
| --- | --- | --- |
| 主线 | export 覆盖率、契约测试、OSC133 层次、半页语义 | 逐行读码确认 |
| A | 终端能力 | 全部 grep + 读码确认为真实缺口（第二轮从 5 项补到 6 项） |
| B | ratatui/crossterm/textarea/explorer 使用面 | 全仓统计 + 对照 Martty |
| C | TS pi / pi-rust / pi_agent_rust 三方插件设计 | 逐项对照 `types.ts` / shim / `extensions.rs` |
| D | Martty 工程实践 | 全量 grep 确认与 TS pi 零亲缘 |
| E（补） | **TS ↔ Rust 文件清单双向差集** | 找出 3 个 TS 独有文件零对应、7 个 pi-rust 独有模块（§6.6、§12.1） |
| F（补） | **`ts_compat.rs` 全量 trait 的必需方法数** | 找出度量脚本的 `INERT` 检测洞（§8） |

**可信度约定**：本文出现的每个数字，要么是当场跑出来的，要么标明是引用既有文档的旧值。
凡「引用」一律标出处，读者可自行复核。

> 第二轮（E/F）的教训：**只审计"我以为存在的差距"会漏掉整类差距**。
> E 是把两边文件清单列出来做差集才发现的；F 是问「这条判据能骗过什么」才发现的。

---

## 2. 真实基线

### 2.1 契约覆盖率（2026-09-28 实测）

```
145 个 TS barrel export
  → 139 可达（pi_tui::NAME 解析成功）
  →   7 hollow（可达但空壳，逐个列出 TS 侧缺失的 36 个成员）
  → 1 renamed（detectCapabilities → detect_capabilities_from_env）
  → 6 missing
```

**6 missing 的成因**（此前一直被当作"缺功能"）：

- `SelectItem` / `SelectList` / `SelectListLayoutOptions` —— `select_list.rs` 与 `selector.rs` 双实现，
  `lib.rs:228` 只导出 `Selector*`。**这不是缺失，是刻意去重**（详见 §5.2）。
  注意：这三个名字在 `pi_tui::ts_compat::` 下**仍然可达**（`plugin_smoke.rs:44` 就从那里导入），
  脚本判 missing 是因为它只读 `lib.rs` —— 判据是"插件能不能用 `pi_tui::NAME` 拿到"，不是"类型存不存在"。
- `TUI` / `ViewportTUI` / `isViewportTUI` —— 原本是**零实现者的空 marker trait**。
  已删除。TS 的 `TUI` 有 5 属性 + **21 方法**，一个空 trait 骗编译比缺名字更糟。

### 2.2 测试基线

| 范围 | 结果 |
| --- | --- |
| `cargo test -p pi-tui` | 2128 passed / 0 failed |
| `cargo test --workspace --no-fail-fast` | 4371 passed / 1 failed |

唯一失败为既有的 `rpc_mode_executes_the_bash_tool_and_feeds_the_result_back`，与 TUI 无关。

> ⚠️ 两条纪律，否则数字不可信：
> 1. **必须 `--no-fail-fast`**。不带时在 `pi-ai` 第一个失败处中止，`pi-tui` / `pi-coding-agent` 静默不跑，看着全绿其实没执行。
> 2. **同一时刻只能有一个 cargo 进程**。并发争抢 `target/` 会产生两类假失败（编译期 `failed to open object file`、运行期 `getcwd`）。判别：单独重跑，真失败稳定复现，竞态会消失。

### 2.3 加权完成度

引用 `docs/RUST_TS_PARITY_METRICS.md` 尾部实测值 **87.2%**（该文档文件头 §0 的 76.1% 是旧快照）。
该文档的「反向验证」纪律值得保留：每个结论都要有一条能推翻它的检查。

---

## 3. 已完成：批次 A（契约基线校正）

**未提交，7 个文件。** 零运行时改动。

| 文件 | 改动 |
| --- | --- |
| `scripts/tui_export_coverage.py` | 新增。所有数字从 `index.ts` 派生，支持 `--check` / `--emit-rust` / `--emit-doc` |
| `tests/ts_contract.rs` | 计数改为**从被断言的批次求和**，不再手写 `let count = 92;` |
| `src/ts_compat.rs` | 删 3 个空 marker trait；`TuiMode` 改成真 enum；`Focusable` 重指向 `core::component::Focusable` |
| `src/lib.rs` | 同步 re-export 列表 |
| `src/components/image_widget.rs` | 删除（99 字节空文件，`components/image.rs` 已覆盖） |
| `examples/plugin_smoke.rs` | 跟进 trait 变更 |
| `docs/PLUGIN_COMPAT.md` | 改为脚本生成（261 行） |

**为什么必须最先做**：后续每个批次的验收数字都依赖它。在假基线上做判断，
会把 36 个已实现的成员当成待办。

---

## 4. W1：视觉回归门禁 ⭐ 最高优先级

> 用户明确要求「关注的对其视觉效果和功能审计」。**当前这条轴没有任何自动化防线。**

### 4.1 事实

- `crates/pi-tui/tests/` 下 **127 个测试文件，0 处 `TestBackend`**。
- 13 个 `*_frames.rs` 测试用 `--nocapture` **打印** cell 网格供人眼/PNG 检查，**不做断言**。
  `lum1460_paste_frames.rs` 自己写明了：「The frames prove what was painted, not the key timing;
  the behaviour is pinned by tests/composer_paste.rs」。
- 无 `insta` / `assert_snapshot` / golden 基线文件。
- 结果：任何一次改颜色、改间距、改边框的提交，**都能无声地改变画面**。CI 不会红。

### 4.2 工具其实已经就位

| 资产 | 位置 | 可直接用于 |
| --- | --- | --- |
| `App::render_to_buffer` | `app/mod.rs:6030` | 在测试里渲染任意场景到 `Buffer` |
| `scripts/frame_to_png.py` | — | Buffer/文本 → PNG，供人眼比对 |
| `scripts/pty_capture.py` | — | 真 PTY + pyte VT 仿真 → 文本 cell dump（**承重证据**）+ PNG（仅取色） |
| Martty `dump_frame` | `Martty/src/ui.rs:4180-4198` | TestBackend 全帧快照的现成手法（**手法可抄，实现不可抄**） |

### 4.3 实施

**W1.1 快照测试骨架**
- 新增 `crates/pi-tui/tests/snapshots/mod.rs`：一个 `snapshot!(name, app_builder, w, h)` 宏，
  内部走 `render_to_buffer`，把结果写成规范化的文本网格。
- 基线文件放 `tests/snapshots/baselines/<name>.txt`。
- 断言：与基线逐字节相同。不同则**打印 diff**（不是只报 `assert failed`）。

**W1.2 首批基线覆盖哪些场景**（按视觉风险从高到低）
1. 聊天区 + 输入区（含边框、圆角、DynamicBorder）
2. 工具调用块（展开/折叠两态）与词级 diff
3. Markdown 渲染（标题/列表/代码块/表格/引用）
4. 选择器（普通 / autocomplete 两种形态）
5. Dialog：confirm / select / input
6. 窄屏降级（`narrow_terminal.rs`）
7. 颜色降级链（truecolor / 256 / 16 色三档，同一场景三份基线）

**W1.3 接进 CI**
- `.github/workflows/` 新增 job，或并入 `api_stability_diff.yml`。
- ⚠️ 现有 `api_stability_diff.yml` 从 `github.com/badlogic/pi-mono` 拉上游（pinned `main`），
  **不是**本地 `packages/tui`，也不跑 `tui_export_coverage.py`。这是另一处独立缺口。

**门禁**：`cargo test -p pi-tui --test snapshots`；故意改一处颜色必须红。

---

## 5. W2：库复用的真实瓶颈

> 用户指令：「能用库提供的就用库提供的」。这条的结论和预期相反，需要讲清楚。

### 5.1 核心发现：瓶颈不是缺依赖，是 widget 层被整体绕过

全仓 `ratatui::widgets` 使用统计：

| 组件 | pi-rust 使用次数 |
| --- | --- |
| `Block` / `Borders` | 1 |
| `Clear` | 2 |
| `WidgetRef` | 2 |
| `Paragraph` / `List` / `Table` / `Tabs` / `Gauge` / **`Scrollbar`** | **0** |

对照同栈的 `Martty/src/ui.rs:8-9` 正常 import `Paragraph, Row, Scrollbar, ScrollbarState, Table, TableState, HighlightSpacing`。

**pi-tui 把 ratatui 当成纯 Buffer/Cell 画布用，绕过了整个 widget 层。**
所有组件都是自己算 Rect、自己写 cell。

依赖数量也印证了这点：ratatui 65 处 use / 26 文件，crossterm 17 / 10，
而 ratatui-textarea 1 / 1、ratatui-explorer 1 / 1。

**这既是差距也是护城河**：手写布局能精确复刻 TS 的每一个像素，库组件反而会带来与 TS 不一致的默认样式。
所以正确结论不是「把 widget 换成库的」，而是**把库的边界画清楚**（§5.3）。

### 5.2 三个具体项

| 项 | 事实 | 建议 |
| --- | --- | --- |
| `select_list.rs`（474 行） | **死代码**。布局已全部委托给 `selector.rs`（`select_list_row_spans` / `select_list_visible_range` / `SelectorLayout`）。外部引用只剩 `examples/plugin_smoke.rs:44`、`pi-extensions/tests/sdk_modules.rs:94`、`components/mod.rs:107` | 合并进 `selector.rs`，难度低。或明确标注为 SDK 兼容层并写清理由 |
| `unstable-widget-ref` | **feature 不冗余，但 `Cargo.toml:73-74` 的注释是错的**。注释说是给 autocomplete popover 用，实际只有 `adapters/explorer.rs:223` 和 `components/composer.rs:496`（后者在自己的注释里说"used by tests"，生产渲染走 `composer.rs:490`） | 改注释为真实理由 |
| Scrollbar | `ratatui::widgets::Scrollbar` + `ScrollbarState` 是真实等价物且未使用，`Martty/ui.rs:3680` 有可用实现 | **仍不换**。它带箭头、无 auto-hide，与 TS 视觉不符。列为有意识的例外并写进本文 |

### 5.3 库复用判据（最佳实践）

> **当「用库」与「对齐 TS 视觉」冲突时，对齐 TS 视觉优先。**

这条判据解释了三个看似违反指令的决定，且都有证据：

1. **不换 markdown 引擎**。`Martty/Cargo.toml:12-13` 已在用 `tui-markdown 0.3.9` + `pulldown-cmark 0.13.4`，
   库是现成的。但目标是复刻 TS `marked` 的输出，`components/markdown.rs`(2290L) 是对齐渲染器。
   换库 = 全部 frame 快照失效 + 对齐度下降。
2. **不换高亮引擎**。`ratatui-textarea/src/highlight.rs` 是 style 合并器不是高亮器。
   `utils/highlight.rs`(2574L) 对齐 TS highlight.js，保留。
3. **保留手搓 `Editor`**（用户已拍板，本轮证据支持）。kill-ring / yank-pop、粘贴折叠标记、
   粘滞列、`ctrl+]` 跳字符 在 ratatui-textarea 0.9.2 中**无等价物**。
   `components/composer.rs:464-468 sync_bridge()` 每帧从 `editor.display_text()` 覆盖 bridge ——
   textarea 现在的定位就是**只读渲染镜像**，这是正确终态。textarea 的 undo/redo/search/history 闲置是必然结果，不是缺陷。

**真正值得从 Martty 抄的只有 3 个小函数**（Martty 与 TS pi 零亲缘，只能当"另一个成熟 ratatui agent TUI"参照）：

| 函数 | 位置 | 价值 |
| --- | --- | --- |
| `graphemes_with_width` | `transcript.rs:1581` | grapheme 簇与显示宽度配对返回。注释点明 ZWJ 家族 emoji 与 `❤️` 按 char 求和会算错。pi-rust `utils/width.rs` 无等价物 |
| `pad_to_width` | `ui.rs:3517` | 9 行解决 CJK 列对齐（`{:<n}` 按 char 补白会让 CJK 列错位） |
| `dump_frame` 手法 | `ui.rs:4180` | TestBackend 全帧快照。**只抄手法**，不抄实现（它 bind 在 9783 行的 `app.rs` 上） |

Martty 的布局、overlay、鼠标、终端能力**全面弱于 pi-rust**（无 overlay 栈、无 hit-test 注册表、
无颜色降级链、无 truecolor 探测；`src/input/editor.rs` 自带 `#![allow(dead_code)]` 注明 "slated for removal"）。
不借鉴其架构。

---

## 6. W3：终端能力 6 个真实缺口

全部经 grep + 读码确认。

### 6.1 键盘增强协商（partial）

- `terminal/process.rs:183-188` `enter()` 与 `:237-242` `resume()` 的 `execute!` **从未 push `EnableFocusChange`**。
- `:333-339 request_keyboard_enhancement()` 只 push `DISAMBIGUATE_ESCAPE_CODES`，
  缺 `REPORT_EVENT_TYPES`(flag 2) / `REPORT_ALTERNATE_KEYS`(flag 4)。
- 从未调用 `crossterm::terminal::supports_keyboard_enhancement()` 做能力探测。
  `core/input_parse.rs:323-325` 自述 release/repeat 在弱终端会误判 —— 这个警告至今成立。
- ✅ `release_keyboard_enhancement()` (`:345-348`) 的无条件 Pop 是**正确的，不要改**。

**风险**：`tests/key_event_kinds.rs` 整个文件构造 `KeyEventKind::Release` 并断言被过滤。
期望不变，但语义从「Windows 补丁」变为「协议原生」，该文件头 doc (`:1-26`) 需重写。
**必须单独 commit。**

### 6.2 同步输出（未实现）

- `draw()` (`:252-266`) 与 `write_above_frame()` (`:298-317`) **均无** `?2026` 包裹。快速重绘时终端会撕裂。
- crossterm 0.29 **已导出** `BeginSynchronizedUpdate` / `EndSynchronizedUpdate`（`terminal.rs:433/486`）
  及 `SynchronizedUpdate` trait（`command.rs:186-249`）。**ratatui 0.30.2 无封装**，需自行 push/pop。
- TS 用 alt screen `?2026h/l`、主屏 `?2031h/l`。
- **影响面：0 个现有测试**（无测试断言 stdout 字节顺序）。低风险。
- 建议先只做 alt screen（`?2026`），主屏 `?2031` 单独提交。

### 6.3 OSC133（只剥离，不发射）

- `app/layout.rs:831-860 strip_osc133()` 8 个调用点（`:623`/`:1071`/`:1088`/`:1098`/`:1101`/`:1110`/`:1120`/`:1130`）。
  零发射点。
- **⚠️ 层次陷阱**：pi-rust 在 layout 阶段**剥离**，TS 在 `render()` **之后**注入行首/行尾。
  注入必须落在 `strip_osc133` 下游（`MessageView::render_lines` 之后、写 buffer 之前），否则被自己吃掉。
- **发射位置在 `packages/coding-agent`，不在 `packages/tui`**（更正旧计划）：

  ```ts
  // packages/coding-agent/src/modes/interactive/components/user-message.ts:60-68
  override render(width: number): string[] {
      const lines = super.render(width);
      if (lines.length === 0) { return lines; }
      lines[0] = OSC133_ZONE_START + lines[0];
      lines[lines.length - 1] = OSC133_ZONE_END + OSC133_ZONE_FINAL + lines[lines.length - 1];
      return lines;
  }
  ```

  `assistant-message.ts:80-88` 同构，但有 `if (this.hasToolCalls || lines.length === 0)` 守卫。
  Rust 侧对应判定为「下一条是否为 `Role::Tool`」（`message.rs:1927`）。
- 加 `AppConfig` 布尔 feature gate。

### 6.4 主题热重载（未实现）

- 无 watcher。`ThemeController`(`theme.rs:1569-1574`)、`load_theme_from_path`(`:1307`)、
  `set_theme()`(`app/mod.rs:2652`)、`set_theme_by_name()`(`:2689`) 均无回调。
- TS 在 `theme/theme.ts:822-870` 有 watcher。
- **`notify = "6.1"` 已在 workspace `Cargo.toml:150`，但无任何 crate 引用** —— 依赖已备，缺的是接线。
- 建议：**先轮询 mtime**（std-only），避免给依赖清单干净的 pi-tui 新增重依赖。默认关闭。

### 6.5 翻页滚动 overlap（未实现）+ 一个新发现的语义分歧

- `app/mod.rs:5740-5743 message_page()` 返回 `height.max(1)`（整个视口高）。
  消费点 `app/step_key.rs:263`/`:271`（`tui.altScreen.pageUp/pageDown`）。
- TS `tui-alt-screen.ts:726`/`:732` 用 `max(1, h - 4)`，`PAGE_SCROLL_OVERLAP = 4` (`:74`)。
- **新发现**：Rust 半页用 `div_ceil(2)`，TS 用 `floor(h/2)` —— **奇数高度下差 1 行**。
  这是一个纯视觉分歧，W1 的快照门禁正好能把它暴露出来。

**做法**：`message_page()` 函数体**不要改**（半页由它派生）。新增
`fn message_full_page(&self) -> usize` 返回 `height.saturating_sub(4).max(1)`，
仅让 `step_key.rs:263/271` 使用。

### 6.6 原生平台集成（本轮新发现，此前完全没进过任何计划）

TS 侧有三个 pi-rust **完全没有对应实现**的文件：

| TS 文件 | 行数 | 能力 |
| --- | --- | --- |
| `native-platform.ts` | 63 | 加载一个 **Node 原生插件**（`.node`），提供 `NativeClipboard` / `enableVirtualTerminalInput()` / `isModifierPressed()` |
| `native-modifiers.ts` | 13 | `isNativeModifierPressed(key)` —— 在终端不报告 Cmd 时，用原生 API 探测 Shift/Cmd/Ctrl/Option |
| `native-module-path.ts` | 31 | 在 4 个候选路径里定位原生模块（单文件二进制场景） |

**pi-rust 侧的现状**：`ts_compat.rs:498-518` 的 `NativeClipboard` 是一个**空转桩** ——
两个方法都只有默认实现（`read()` 返回 `String::new()`，`write()` 是 no-op），
`get_native_clipboard()` 返回一个 `Fallback`，文档注释自己写着「Stub trait; the Rust port
falls back to OSC 52 today」。

> **全仓 `impl NativeClipboard for ...` 只有两处**：一个是上面那个 `Fallback`（空转），
> 一个是 `examples/plugin_smoke.rs:180` 的 `impl TuiNativeClipboard for SampleComponent {}`。
> **零个生产实现。** 也就是说，插件调 `getNativeClipboard().getText()` 永远拿到空串。

`enableVirtualTerminalInput` / `isModifierPressed` 在 pi-rust 侧**完全没有**。
这两项在 macOS 上有实际意义（终端普遍不上报 Cmd 键），但在 Rust 侧需要 CoreGraphics
等价物，**本轮列为"已知差距，不做"**（见 §9）。剪贴板则值得做，见 W4 批次。

---

## 7. W4：插件生态兼容性

### 7.1 现状比预期成熟

宿主是**内嵌 QuickJS + 10134 行 JS shim**（`crates/pi-extensions/runtime/pi-ext-shim.mjs`），
目标是让 TS 扩展**原样不改**运行。

| 维度 | 状态 |
| --- | --- |
| 事件 | **36/36 全部声明并接线**（`pi-coding-agent/src/extensions/api_surface.rs:58`） |
| `ctx.ui.setWidget/setHeader/setFooter/setEditorComponent/setStatus/setTitle/custom` | 真实，经 `host_ui_region` → `UiRegionHost`（`host.rs:1539-1730`） |
| `confirm` / `select` / `input` | 真实，Promise 往返，post 真实 `Dialog` 进循环 |
| `addAutocompleteProvider` | 真实，有 wrapper 链（**仅同步回调**） |
| `node:*` 内建 | fs/os/crypto/zlib/process/child_process/readline/util/module 全桥接 |
| 信任模型 | 未信任项目的 `.pi/extensions` 直接从搜索根移除（`wiring.rs:678`），与 TS 一致且更严格 |

**TS 侧确认**：扩展就是 `.ts`/`.js` 文件 default export 一个 factory，由 `jiti.import()` 同进程加载
（`loader.ts:513`）。**没有 manifest**（唯一清单是 `package.json` 的 `"pi"` 字段）。
**没有沙箱**，无能力声明。生命周期是 `pi.on(<event>, fn)` 的 36 个 snake_case 事件。

### 7.2 真正的硬缺口：shim 里根本没有这些函数

grep 零命中 ⇒ 调用返回 `undefined`：

| 缺口 | 后果 |
| --- | --- |
| `registerShortcut` / `registerFlag` | **加载期就崩** |
| `registerMessageRenderer` / `registerEntryRenderer` / `registerMarkdownTransformer` | **加载期就崩**（`docs/EXTENSIONS.md:597` 自认 out of scope） |
| 磁盘 `require()`（真实路径而非虚拟模块，`NODE_BUILTINS.md:376`） | `doom-engine.ts` 类本地 CJS 插件加载不了 |
| `ctx.ui.onTerminalInput` / `pasteToEditor` / `getEditorText` / `getEditorComponent` / `getAllThemes` / `getTheme` / `setToolsExpanded` | 交互型扩展运行时才炸 |
| 6 个 no-op：`setEditorText` / `setTheme` / `setWorkingMessage` / `setWorkingVisible` / `setHiddenThinkingLabel` / `setWorkingIndicator` | 加载不炸但**功能静默失效** |
| 5 个 provider 缺口：`piMessagesApi` / `bedrockConverseStreamApi` / `googleVertexApi` / `openAICodexResponsesApi` / `mistralConversationsApi`（`SDK_MODULES.md:269`） | `mistralConversationsApi` **适配器已存在，只是没路由** —— 最低成本的一个 |

### 7.3 本轮新发现：SDK widget 是平行 JS 重实现

`pi-ext-shim.mjs:7621 class SelectList` 是**纯 JS 重实现**：`render(width)` 返回行字符串，
**从不触碰 Rust 渲染器**。`:7678 class SettingsList` 同构。

> 这不是巧合：Rust 侧有**三份**选择器实现 —— `select_list.rs`(474L)、
> `selector.rs`(1552L，活)、以及 shim 里的这份 JS。三者互不调用。

> **后果**：插件通过 SDK 用 `SelectList` / `SettingsList` / `Markdown` 时，
> 拿到的组件与原生 `selector.rs` **视觉不同**。`ctx.ui.setWidget` 那一侧是真桥接，
> 但 widget 类这一侧是另一套实现。这是"能加载但不像素一致"的典型盲区，
> W1 的快照门禁目前**测不到**它。

**两条路**：(a) 把 shim 的 widget 类桥接到 Rust 渲染器；(b) 明确记录这是有意的差异并写进 `PLUGIN_COMPAT.md`。
建议先 (b) 后 (a) —— 现在没有任何测试能区分二者，先建测量再谈替换。

### 7.4 安全层：不是缺口

`pi_agent_rust` 的 `CapabilityManifest`(`extensions.rs:545`，带 `risk_tier`/`scope`/`provenance`
签名 attestation)、`DangerousCommandClass`(`:337`)、6 维配额(`:2677`)、kill switch
**在 pi-rust 里都已经有了**：`capability_manifest.rs`(441 行，注释明说 "intentionally a subset of
pi_agent_rust's")、`exec_mediation.rs`(582 行，含 shell 去混淆 + 四级风险)、`runtime_risk.rs`、
`secret_broker.rs`、`extension_isolation.rs`、`wasm_extension.rs`。默认 permissive + opt-in。

> 两点澄清：pi_agent_rust **没有** `HostCallMethod` 枚举（capability/method 都是 `String`），
> 也**没有** OS 级沙箱和 TUI widget 协议（它的 UI 是请求/响应式的 `ExtensionUiRequest`，
> 比 pi-rust 的直连桥**更浅**）。

维持现状。与 TUI 渲染层正交。

---

## 8. 契约度量脚本自身的检测洞（本轮新发现）

> **这节是给未来的自己写的**：批次 A 修好了「手工数字」这个洞，
> 但脚本本身还有一个洞 —— 它**结构性地看不见**一整类假对齐。

### 8.1 成因

`_HOLLOW_RE`（`scripts/tui_export_coverage.py:78-82`）只匹配**字面空**的花括号：

```python
_HOLLOW_RE = re.compile(
    r'^\s*pub\s+(?:struct|trait|type)\s+[A-Za-z_][A-Za-z0-9_]*'
    r'(?:\s*:\s*[^={]+)?\s*\{\s*\}\s*$', re.MULTILINE)
```

于是下面这段**不会被**判为 hollow：

```rust
pub trait NativeClipboard {
    fn read(&self) -> String { String::new() }   // ← 非空 body
    fn write(&mut self, text: &str) { let _ = text; }
}
```

它有 body → 通过「可达 + 有实体」两道检查 → 被报成 `OK`。
但它可以被一行 `impl NativeClipboard for X {}` 完全满足，**什么也不做**。

**这就是批次 A 刚清掉的那种「看起来完成了」的假象，换了个马甲。**

### 8.2 全量排查结果

`ts_compat.rs` 里全部 trait 的必需方法数：

| trait | 方法数 | 必需方法 | 判定 |
| --- | --- | --- | --- |
| `Marked` | 1 | 1 | 正常 |
| `EditorComponent` | 10 | 3 | 正常 |
| `CancellableLoader` | 1 | **0** | **可被空 impl 满足** |
| `Loader` | 1 | **0** | **可被空 impl 满足** |
| `NativeClipboard` | 2 | **0** | **可被空 impl 满足** |
| `TuiInputListener` | 1 | **0** | **可被空 impl 满足** |

**4 个 trait 落进这个洞。其中 3 个在全仓没有任何生产实现**：

```
$ grep -rn "impl.*CancellableLoader for"  crates/
examples/plugin_smoke.rs:171:  impl TuiCancellableLoader for SampleComponent {}   # 空 impl，示例文件
```

`TuiInputListener`（`plugin_smoke.rs:181`）与 `NativeClipboard`（`plugin_smoke.rs:180`）同样。
唯一另一个 `impl` 是 `ts_compat.rs:516` 的 `Fallback`（走默认实现 = 空转）。

> **`components/loader.rs`(169 行) 里的 `Spinner` 是真实的**（`frame()` 返回 `⠋⠙⠹⠸…`，
> 与 TS 逐字节一致），**但它没有实现 `Loader` trait** —— 两者是断开的。
> 插件拿到的 `Loader` 类型只会空转。

### 8.3 修法

1. 脚本新增一个判定维度：**必需方法数 == 0 的 trait** 单独归为 `INERT`（惰性），
   与 `HOLLOW` 并列，生成文档时同样逐个列出 TS 侧成员。
2. 判据用「必需方法数」而不是「body 是否为空」：正则找形如 `fn NAME(...) ;` 的签名，
   有几个算几个。
3. 交叉验证：`impl X for Y {}` 空实现体也算 inert。

**门禁**：`tui_export_coverage.py --check` 的输出里 `INERT` 必须为 0，
否则要求在 `RENAMES`/豁免表里逐个写明理由。

> ⚠️ 修完这个洞，`139 可达` 这个数字会**下降**。这是好事 —— 它本来就把
> 一批空转的东西算成了已完成。

---

## 9. 对旧计划的更正

| 旧计划断言 | 实际 | 依据 |
| --- | --- | --- |
| OSC133 在 `packages/tui` 发射 | 在 **`packages/coding-agent`** 的 `user-message.ts` / `assistant-message.ts` 的 `render()` 后处理 | 直接读源码 |
| `TuiMode` 是 trait | 是字符串联合 `"regular" \| "fullscreen"`，已改成真 enum | `ts_compat.rs` |
| `Focusable` 需要填字段 | 已重指向真实的 `core::component::Focusable`（有 `focused`/`set_focused`/`focus_changed`） | `core/component.rs` |
| 契约「145 只对齐 92，缺 53 个」 | 假信号。真实 139/145 可达 | 批次 A |
| `components/image_widget.rs` 已在 `components/mod.rs:26` 注册 | 未注册，是 99 字节孤儿文件 | `grep -rn image_widget` 零命中 |
| 换 `widgets::Scrollbar` | 仍不换，但**理由要写清**：与 TS 视觉不符 | §5.3 |
| `message_page()` 改 `h-4` | 不能改函数体（半页由它派生），应新增 `message_full_page()` | §6.5 |

**新增发现（旧计划完全没有）**：
- 半页 `div_ceil(2)` vs TS `floor(h/2)` 的奇数高度分歧
- `plugin_smoke.rs` 从 `pi_tui::ts_compat::` 导入而非 `pi_tui::`，
  其文件头声称"proves every export is reachable through `pi_tui::*`"**是假的**
  —— 正是 `lib.rs` 按名字逐个 re-export 那个陷阱
- shim 的 `SelectList` / `SettingsList` 是平行 JS 重实现
- `notify = "6.1"` 依赖已在 Cargo.toml 但无 crate 引用
- `unstable-widget-ref` 的 Cargo.toml 注释理由错误
- `native-platform.ts` / `native-modifiers.ts` / `native-module-path.ts` 三个 TS 文件
  在 pi-rust **零对应**，`NativeClipboard` 是空转桩（§6.6）
- 度量脚本的 `INERT` 检测洞：4 个全默认方法的 trait 被报成 OK，3 个零生产实现（§8）

---

## 10. 明确的非目标（防止后续重启）

1. **不启动 P18.4e ratatui-textarea 迁移**（用户已拍板）。理由见 §5.3，证据支持该决定。
2. **不换 markdown / 高亮引擎**。理由见 §5.3。
3. **不换 `widgets::Scrollbar`**。理由见 §5.2。
4. **不删 legacy flat alias 层**（`lib.rs:39-136`）。它是承重墙：
   pi-coding-agent 有 90+ 处经遗留路径导入（`keybindings` 30 / `input` 29 / `message` 17 /
   `autocomplete` 14 / `editor` 4）。登记为债务，不在本轮。
5. **不统一两套 Component trait**（`component.rs:68` vs `core/component.rs`）、两套编辑器、两套 settings。
6. **不加 sixel**。TS 只有 kitty + iterm2，加了反而超出 1:1。
7. **不重做插件安全层**。已存在（§7.4）。
8. **不把 pi-rust 拆成模块**去追 Martty 的扁平结构。pi-rust 的 `core/` + `app/` + `components/` 分层更完整。
9. **不实现 `isModifierPressed` / `enableVirtualTerminalInput`**（§6.6）。TS 靠 Node 原生插件
   （macOS NSPasteboard / ConPTY / CoreGraphics 事件），Rust 侧需要 CoreGraphics 等价物，
   成本远大于收益。登记为已知差距。
10. **不删 `select_list.rs`**（§5.2）。虽然当前无生产消费者，但 `plugin_smoke.rs` 与
    SDK 测试依赖它；要动就合并进 `selector.rs`，不要直接删。

---

## 11. 批次与依赖

```
A（已完成，未提交）
  ↓
A2 度量脚本加 INERT 维度 ── 与 A 同批做完，否则新数字仍不可信
  ↓
W1 视觉门禁 ──┐
              ├── 之后所有批次的验收数字才有意义
W2 库复用清理 ┘
  ↓
W3-1 翻页 overlap（低风险，独立）
W3-2 同步输出（0 测试影响，低风险）
W3-3 键盘增强（必须独立 commit）
W3-4 OSC133（需先定层次，依赖 W1）
W3-5 主题热重载（默认关闭）
  ↓
W4 插件 shim 缺口（独立于 TUI，可并行）
W4-b NativeClipboard 真实实现（依赖 A2，先把 INERT 数字暴露出来）
```

| 批次 | 门禁 |
| --- | --- |
| A | `cargo test -p pi-tui --test ts_contract`；`tui_export_coverage.py --check` 与文档零 diff |
| A2 | `--check` 输出的 `INERT` 列表为空，或每个都有豁免理由 |
| W1 | `cargo test -p pi-tui --test snapshots`；故意改颜色必须红 |
| W3-1 | `--test p15_altscreen_keybindings --test short_viewport --test scroll_to_end` |
| W3-2 | PTY 抓流确认 `\x1b[?2026h…\x1b[?2026l` 成对包住完整 frame |
| W3-3 | 改前存 `--test key_event_kinds` 基线，改后逐条同过 |
| W3-4 | 新增 `--test osc133` 断言首行 `ESC]133;A`、末行 `ESC]133;B`+`ESC]133;C`；**并重跑全部快照** |
| W3-5 | 扩展 `--test app_theme`（其 doc `:1-8` 已宣称覆盖 hot-swap） |
| W4 | `pi-extensions` 既有测试 + 每个新增 API 一个 shim 往返测试 |
| W4-b | 剪贴板读写各有 1 个真实测试（不能只测「不 panic」） |

---

## 12. 最佳实践（写给后续所有批次）

1. **单一数据源**。任何"完成了 X%"的数字都必须能被一条命令重算。
   手写数字腐化速度极快 —— 旧 `PLUGIN_COMPAT.md` 摘要写"100% aligned"、
   正文列 180+ 个 ⬜，两者都在同一份文件里。
2. **计数必须从被断言的集合求和**，不能复述它。`ts_contract.rs` 现在就是这么做的。
3. **度量工具本身也要被审计**。脚本清掉了手工数字的洞，却留下了「全默认方法 trait
   伪装成已实现」的洞（§8）。**加一个判定维度时，先问「这条判据能骗过什么」。**
4. **区分「能编译」和「会做事」**。空 struct、零必需方法的 trait、`impl X for Y {}`
   —— 三者都能通过编译。任何"已对齐"的说法都要能回答：谁真的调用了它。
5. **库复用判据：与 TS 视觉冲突时，对齐优先**（§5.3）。这条判据比"能用库就用库"更具体，
   因为本仓库的绝大多数手写组件都是**故意**不用库的。
6. **视觉改动必须先有快照基线**。W1 之前不要动任何影响画面的代码 —— 改了你也不知道。
7. **每个批次独立 commit，可单独 revert**。W3-3/键盘增强这类语义变化的必须独立。
8. **测试基线纪律**：`--no-fail-fast`，单 cargo 进程（§2.2）。
9. **PTY 文本 dump 是承重证据，PNG 仅用于取色**。人眼看 PNG 容易漏，看文本不会。
10. **反向验证**：每个"已对齐"的结论都要有一条能推翻它的检查。
11. **改注释时先确认真相**。本轮发现 3 处注释与代码不符（`unstable-widget-ref`、
    `REPORT_EVENT_TYPES`、`image_widget.rs` 注册状态）。注释腐化是文档腐化的先行指标。

### 12.1 最佳最小改造的边界

用户要求「最佳最小改造」。落到本仓库，具体是这四条：

| 原则 | 含义 | 反例（本轮拒绝的） |
| --- | --- | --- |
| **加不改** | 能力缺口优先用**新增**函数/字段补，不改已有签名的行为 | 改 `message_page()` 会连带改半页语义（§6.5） |
| **后端可插** | 新能力带 feature gate / trait 开关，默认保持现状 | 同步输出、主题热重载、OSC133 都带 gate |
| **不动承重墙** | 90+ 处下游依赖的 legacy flat alias 层不碰 | 拆它会波及 pi-coding-agent 全部 import |
| **超集保留** | pi-rust 有而 TS 没有的能力**不删** | `narrow_terminal` / `color_mode` / `frame_pacer` / `high_dpi` / `title` / `raw_tty` / `dynamic_border` / 4581 行 Editor（TS 2461 行）全部保留 |

> 最后一格的依据：pi-tui 66,065 行 vs Martty 32,260 行，多出来的不是冗余，
> 是 TS 侧根本没有的能力（颜色降级链 `theme.rs:749-809`、overlay 栈、hit-test 注册表、窄屏适配）。

---

## 13. 关键文件索引

| 领域 | 文件 |
| --- | --- |
| 契约 | `pi-rust/scripts/tui_export_coverage.py`（`_HOLLOW_RE` 在 `:78-82`）、`crates/pi-tui/tests/ts_contract.rs`、`src/ts_compat.rs`（`NativeClipboard` 空转桩在 `:498-518`） |
| 视觉 | `crates/pi-tui/src/app/mod.rs:6030` (`render_to_buffer`)、`scripts/frame_to_png.py`、`scripts/pty_capture.py` |
| 终端 | `src/terminal/process.rs`（`:183-188` enter / `:237-242` resume / `:252-266` draw / `:298-317` write_above_frame / `:333-348` enhancement）、`src/terminal/capabilities.rs` |
| 原生平台 | TS 侧 `packages/tui/src/native-platform.ts` / `native-modifiers.ts` / `native-module-path.ts`（pi-rust 零对应） |
| OSC133 | `src/app/layout.rs:831-860`（`strip_osc133`，8 处调用）、`src/components/message.rs` |
| 主题 | `src/theme.rs:1307`/`:1569-1574`、`src/app/mod.rs:2652`/`:2689` |
| 滚动 | `src/app/mod.rs:5740-5743` (`message_page`)、`src/app/step_key.rs:263`/`:271` |
| 库适配 | `src/adapters/textarea.rs`、`src/adapters/explorer.rs:223`、`src/components/composer.rs:464-490` |
| 选择器 | `src/components/selector.rs`（活）、`src/components/select_list.rs`（死） |
| 插件 | `crates/pi-extensions/runtime/pi-ext-shim.mjs`（`:7621` SelectList / `:7678` SettingsList）、`src/host.rs:1539-1730`、`pi-coding-agent/src/extensions/api_surface.rs:58` |
| 假实现样例 | `examples/plugin_smoke.rs:171`/`:180`/`:181` —— 三个空 `impl`，是 §8 里三个 INERT trait 的**唯一**实现 |
| Martty 参照 | `Martty/src/transcript.rs:1581`、`Martty/src/ui.rs:3517`/`:3680`/`:4180` |
| pi_agent_rust 参照 | `pi_agent_rust/src/extensions.rs:545`/`:337`/`:2677` |
