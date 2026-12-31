# pi-extensions 原生化：用 Rust 彻底替换 `pi-ext-shim.mjs`

Status: 计划（P0 完成；P1 完成；P2 **完成**——`node:*` 23 族已全部落地为 Rust：
`path` / `url` / `os` / `constants` / `string_decoder` / `net` / `zlib` / `buffer` /
`crypto` / `util` / `assert` / `process` / `fs` / `fs/promises` / `child_process` /
`http`（服务端半边）/ `events` / `stream` / `readline` / `module` / `timers` /
`timers/promises` / `async_hooks`；
P3 **进行中**——`typebox`（第 24 个虚拟模块）、`pi-tui` 文本面（4 个导出、
已知分歧 0）、`Intl.Segmenter` / `Intl.PluralRules` / `Intl.NumberFormat` /
`getCanonicalLocales` 已按"规则进 Rust、顺序留 JS"落地；
**扩展 API 面覆盖 98.4%（121 covered / 1 gap / 1 missing，共 123 个上游成员）**——
由 `scripts/extension_api_coverage.py` 实测，两侧都从仓库里读（上游读
`packages/coding-agent/src/core/extensions/types.ts` 等，本机读
`runtime/prelude.mjs` 的对象字面量），`--check` 双向卡住漂移，已进 `ci.sh`；
prelude 起点 17,631 行 → **当前 13,206 行**（不是"降到 6,950"：6,950 是
`580178a9c` 的数，此后新增了会话 `pi.*` 面、Web Streams、WebAssembly、工具渲染器
缓存泵，实测轨迹 6,996 → 6,812 → 6,847 → 6,950 → 7,678 → 9,781 → 13,057 → 13,154 → 13,272 → 13,337 → 13,604 → 13,621 → 13,786 → 13,206，方向已经反转，
见 §5.58）；
库检索见 `docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.6–§2.18 与 §5.5–§5.21；第七轮完成
全网库检索与八维兼容面分析，第八轮把 P4a `node:http` 服务端半边接上 `tiny_http 0.12`，
第九轮把 `typebox` 接上并**实测证明引擎侧零 `Intl` 支持**，第十轮起把 `Intl` 的
四个构造器接到 ICU4X / CLDR，第十七轮查清 `DOMException` 是引擎自带（关闭 1 条具名
分歧），第十八轮把 TS 转译管线换成 `swc_ts_fast_strip`（76 行自建 SWC 驱动退役，
擦除改为原地进行 → 行号保真））
Owner: extension host
Scope: `crates/pi-extensions`
Reference: `pi_agent_rust/src/extensions_js.rs`（36,549 行，设计与行为参照）

## 0. 目标与判定标准

把 `crates/pi-extensions/runtime/prelude.mjs`（原 `pi-ext-shim.mjs`，
当前 10,893 行，起点 17,631 行 / 665 KB，
`include_str!` 后整段 `ctx.eval`）拆解为 Rust 拥有的实现，同时保持 pi 扩展
生态 100% 兼容。JS 引擎保留（QuickJS-ng，经 `rquickjs-core` **0.14.0** 接入），
因为 TS/JS 扩展是生态兼容的唯一途径。

"彻底替换"的判定标准（三条全中才算完成）：

1. 没有"整段 shim 一次性 `eval`"的路径；引擎启动时只加载一个最小
   prelude，其余模块按需由 Rust 生成或由 Rust 拥有的 `runtime/*.js`
   片段装配。
2. 没有运行期源码改写层：词法涂白、tokenizer、`import`/`export` 重写、
   deferred binding、`new Function` 包装全部删除；改由真正的 ESM
   loader（`Module::declare` + `import.meta` 注入）承担。
3. 每个虚拟模块、每条宿主胶水通道都有明确的 Rust 所有权（Rust 类型 +
   Rust 侧导出表），并有一条自动化的"导出表一致性"门禁。

## 1. 现状盘点（本计划的事实基线）

### 1.1 已有资产

- `src/runtime/{compile,loader,cjs,mask,prepare}.rs` 已落地（1,900 行）：
  - `ModuleHost` trait + `ExtensionModuleResolver` / `ExtensionModuleLoader`
    已通过 `Runtime::set_loader` 生效，静态/动态/传递 `import` 全部走 Rust。
  - `prepare.rs` 负责 QuickJS 无法解析的 hashbang 与 import attribute。
  - `cjs.rs` 是自包含的 CJS→ESM 变换（`module`/`exports`/`require`/
    `__dirname`/`__filename` + `arguments` 包装 + live default 绑定）。
  - `compile.rs` 注入 `import.meta.url` / `dirname` / `filename`。
- `src/runtime/builtins/`（P2）已落地**二十二族** Rust 拥有的虚拟模块：`path.rs`
  是 Node `lib/path.js`（POSIX）的移植，`url.rs` 是 Node `url` 内部实现
  的移植，`os.rs` / `constants.rs` 把 `node:os` 的模块对象与
  `node:constants` 的数据表收回 Rust，`string_decoder.rs` 收编了增量解码的
  整个状态机，`net.rs` 收编了地址分类与 `BlockList`，`zlib.rs` 把
  `node:zlib` 的模块对象、常量表与整层校验收回 Rust（op 表不动），
  `buffer.rs` 把 `Buffer` 的整个模块对象、类与参数契约收回 Rust，
  `crypto.rs` 把 `node:crypto` 的模块对象、算法表与整层参数契约收回 Rust
  （差分门 145 个叶子，5 条具名分歧规则），`util.rs` 把 `node:util` 的调色板、
  `types` 谓词表、errno 表、信号表、VT 转义模式与整套 MIME 语法收回 Rust，
  类主体（`inspect` / `format` / `parseArgs` / `diff` / `TextEncoder` 等）
  保留为 `runtime/util-module.js` 片段（差分门 2,871 个叶子，4 条具名分歧
  规则）；`assert.rs` 拥有 Myers diff 与整条错误消息流水线，比较器与
  `Assert` 类主体保留为 `runtime/assert-module.js` 片段（见 §5.4）；
  `process.rs` 收编 `node:process` 的 43 个导出、EventEmitter 原型链与
  env Proxy（见 `crates/pi-extensions/docs/NODE_BUILTINS.md`）；`mod.rs`
  是 `VirtualModule` 注册表 + 导出表一致性门禁。这二十二族已从 prelude 切线，
  prelude 不再包含它们的 JS 实现。
- rquickjs 已从 vendored 0.9 升到 **0.14.0**（P0 完成 → §5.29；`as_bytes` 的
  `unsafe` 由 `crates/pi-extensions-ffi` 孤岛承接），vendor patch 已删除。
- 测试：`cargo test -p pi-extensions --offline --no-fail-fast` 目前
  **921 通过 / 0 失败**（50 个 suite），全绿。`assert_module` 的
  `node_assert_matches_node_on_every_recorded_case` 收敛到 **0 处未登记分歧**
  （1,652 叶 / 9 组，3 条登记分歧，见 §5.4）；`node:assert` 是第十一个落地族，
  它的差分门从 283 处起步，先红后绿。（`--no-fail-fast`，2026-10-02 第三轮实测）。
  第十二个是 `node:process`（`builtins/process.rs`，42 个导出、EventEmitter 原型链、
  env Proxy；`tests/node_process.rs` 4 个用例，3 条登记分歧，见 `NODE_BUILTINS.md`）。
  会话开始时为 387/15；P1-e 删除
  `cjs_to_esm` 时按其定义一并删掉了它的 19 个单元测试，行为覆盖留在
  `runtime/cjs.rs` 与 `tests/relative_imports.rs`；P2 新增
  `tests/node_path.rs` / `tests/node_url.rs`（各 3 个用例）、
  `tests/node_string_decoder.rs`（3 个用例）/ `tests/node_net.rs`（5 个）/
  `tests/node_zlib.rs`（8 个）、
  `tests/node_builtins.rs` 的 `node:constants` 用例，与
  `builtins/{path,url,os,constants,string_decoder,net,zlib}.rs` 的单测。

### 1.2 prelude 规模分解（按行数，P2 二十二族切线后实测）

`runtime/prelude.mjs` 起点为 **6,996 行**（此处原文记的是当时值；当前实测
**13,154 行**，见头部 Status 的轨迹表）（`events` / `stream` / `readline` /
`module` / `timers` / `timers/promises` / `async_hooks` 七族切线前 8,763 行，
`node:child_process` 与 `fs` 原生面切线前 10,190 行，`node:process` 切线前
10,288 行，`node:assert` 切线前 10,893 行，`node:util` 切线前 10,858 行，
`node:crypto` 切线前 13,057 行，再往前是起点 17,631 行）。下表是**剩余**
待迁移量（按章节分隔符逐段实测，2026-10-02 第六轮）：

| 区块 | 行数 | 归属阶段 |
|---|---:|---|
| `node:*` 内建模块（23 族全部已切线；prelude 里只剩"Rust-owned，见 builtins/xxx.rs"说明行） | 0 | P2 ✔ |
| SDK virtual modules（`@earendil-works/*` + autocomplete 1,812 + typebox） | 2,625 | P3 |
| `Intl`（PluralRules / NumberFormat / Segmenter 的 JS 形状） | 955 | P4 |
| Web globals（`btoa` / `atob` / `fetch` / `Headers` / `Request` / `Response`） | 323 | P4 |
| pi API / ctx.ui / session 状态 / 宿主 helper（含 AbortController polyfill 与 `__pi_buffer_ctor`） | 3,094 | 保留 + P3 |
| Autocomplete provider chain | 1,812 | P3 |
| SDK virtual modules（`@earendil-works/*`） | 2,638 | P3 |
| `Intl.PluralRules` / `NumberFormat` / `Segmenter` | 887 | P4 |
| `AbortController` / `AbortSignal` | 365 | P4 |
| Web globals（`btoa` / `atob` / `crypto` / `fetch` / `Headers` / `Request` / `Response`；`URL` / `URLSearchParams` 已随 `node:util` 片段切线） | 323 | P4 |
| `typebox` 子集 | 234 | P3 |
| UI 组件注册表（`ctx.ui.setWidget` / `setHeader` / `setFooter`） | 223 | P3 |
| Session `ctx.ui` 状态 | 114 | P3 |
| 纯模块注册表（`_pi_invoke_pure` 等） | 65 | P1 残留 |
| 头部说明 / 命名空间收尾 | 136 | 保留 |

`node:assert` 曾占 prelude 第 3,106–3,762 行（657 行），是 P2 余下各族里最小的
一族，也是唯一一族"一半进 Rust"的：Rust 拥有 Myers diff 与整条消息流水线，
比较器与类主体留在 `runtime/assert-module.js`（§5.4）。

虚拟模块共 48 个 specifier（含裸名与 `node:` 双拼写）、6 个
`@earendil-works/*`（含 `@mariozechner/*` 与 `pi-tui` 裸名三重别名）。

### 1.3 参考实现的迁移价值

`pi_agent_rust/src/extensions_js.rs` 已经用 Rust 拥有全部虚拟模块源码
（`default_virtual_modules() -> HashMap<String, String>`，20+ 段 JS 由
`compressed_js_literal!` 编译期压缩内嵌）。它的取舍与我们的计划一致：
**纯数据/算法进 Rust，类主体过重且无宿主副作用的保留为 Rust 拥有的 JS
片段**。可直接移植其片段与导出表，但必须适配我们的约束（edition 2021、
`#![forbid(unsafe_code)]`、无 `compressed_js_literal!` 宏基础设施）。

### 1.4 会话开始时 15 个失败的收口结果（全部关闭）

| # | 测试 | 结论 | 修复位置 |
|---|---|---|---|
| 1 | `host::esm_type_only_import_is_erased` | 已修 | `runtime/compile.rs` + `ts_transpiler::strip_type_only_syntax`（P1-a） |
| 2 | `relative_imports::a_json_module_exposes_one_named_export_per_top_level_key` | 测试源码违反 Node 语法（`import { private }` 是保留字），改测 `pkg.private` | `tests/relative_imports.rs` |
| 3 | `relative_imports::every_injected_name_may_be_shadowed_at_the_top_level` | shim 时代注入名消失，测试重写 | `tests/relative_imports.rs` |
| 4 | `relative_imports::a_helper_may_declare_its_own_require_and_its_own_module` | 已修（tokenizer 识别箭头函数绑定） | `runtime/scan.rs`（P1-a） |
| 5 | `relative_imports::a_commonjs_cycle_loads_against_the_half_built_exports…` | **已修到 Node 语义**：`require` 对 mid-evaluation 依赖返回实时视图代理 | `runtime/cjs.rs`（见 §1.5） |
| 6 | `module_forms::a_helper_that_imports_a_node_builtin_as_module_still_loads` | 已修 | `runtime/scan.rs`（P1-a） |
| 7 | `assert_module::strict_is_the_same_surface_with_loose_comparators_aliased` | 断言与 Node 相反（`ns.default !== ns`），按 Node 纠正 | `tests/assert_module.rs`（P5 规格化） |
| 8 | `async_hooks::enter_with_and_disable_manage_the_stack` | 同上 | `tests/async_hooks.rs`（P5 规格化） |
| 9 | `builtin_tool_factories::the_all_tools_constructors_name_their_missing_member` | **已修**：`virtual_export_table` + 入口链接期检查 | `src/host.rs`、`runtime/loader.rs`（P1-b） |
| 10 | `sdk_modules::sdk_gaps_throw_named_errors_and_undeclared_names_read_as_undefined` | 按真实命名空间语义重述（命名空间读 `undefined`，gap 错误经 `default` 可达） | `tests/sdk_modules.rs`（P1-b 规格化） |
| 11 | `sdk_modules::an_unimplemented_package_loads_but_throws_named_when_used` | stub 的命名空间读为 `object`（真实 ESM 语义） | `tests/sdk_modules.rs` + `runtime/compile.rs`（P1-c） |
| 12 | `package_imports::an_uninstalled_package_still_loads_as_a_stub` | 已修 | `runtime/loader.rs` + `runtime/compile.rs`（P1-c） |
| 13 | `package_imports::a_symlink_out_of_node_modules_is_refused` | 已修 | 同上 |
| 14 | `policy_gate::denying_env_refuses_the_read_and_leaves_the_load_alone` / `ungated_ops…` | 已修（facade 对访问器属性不取值） | `src/host.rs::virtual_facade_body`（P1-d） |

### 1.5 P1 关键实现（本会话新增）

- **`runtime/scan.rs`（新，1,362 行）**：单遍 tokenizer，替换全部字节级启发式。
  产出 `top_level_bindings` / `imported_locals` / `require_specifiers` /
  `has_static_module_syntax` / `has_default_export` / `has_type_only_syntax` /
  `module_export_names` 等；顶层 `require` 提升、嵌套 `require` 不提升；
  `import type` 与绑定名为 `type` 的导入可区分。
- **`ModuleHost::virtual_export_table`**：把 shim 的 `{implemented, declared,
  accessors}` 读成 Rust 的 `VirtualExportTable { implemented, gaps }`；
  gap 现在携带**原因**（shim 的 `__pi_sdk_manifest_data[..].reasons`）。
- **`runtime::check_virtual_imports`**：链接期契约。命名导入 gap → 报模块
  自己的原因；命名导入未声明名 → 报 "no export"；命名空间导入放行。
  入口模块由 `JsExtensionHost::load` 直接调用（它不过 resolver）。
- **CJS 实时视图**：`runtime/cjs.rs` 的 `require` 在依赖 mid-evaluation 时
  返回命名空间代理，读穿透到命名空间与 `module.exports`，使 CommonJS 循环
  达到 Node 语义而不再整轮 load 失败。
- **可选依赖 stub**：未解析的裸 specifier → `pi://stub/<spec>?<importer>`，
  导出名为调用即抛错的可调用代理（`then === undefined`、`has` 恒 true）。

## 2. 阶段计划

进度（2026-10-02）：P0 完成；P1-a..e 全部完成；P2 进行中（`node:path`、
`node:url`、`node:os`、`node:constants`、`node:string_decoder`、`node:net`、
`node:zlib`、`node:buffer`、`node:crypto`、`node:util` 已从 prelude 切线，
是前十个 Rust 拥有的虚拟模块；`node:buffer` 的差分门 2,243 个叶子中 15 处
差异，`node:crypto` 145 个叶子中 5 类，`node:util` 2,871 个叶子中 4 类，
全部是有记录、有"必须仍命中真实分歧"自检的分歧规则）。
`cargo test -p pi-extensions --offline --no-fail-fast` 895 通过 / 0 失败；
`scripts/extension_module_coverage.py --check` 绿（28/28）。

P0/P1 是其余阶段的前置；P2/P3/P4 文件不重叠，可并行。每阶段都必须
`cargo test -p pi-extensions --offline` 全绿且 clippy `-D warnings` 干净。

### P0 — 引擎升级与基线固化（已完成）

- rquickjs-core 0.12.2 落地，`loader` + `futures` + `parallel` 开启；
  vendored patch 与 `vendor/rquickjs-core/` 删除。
- `cargo check/clippy --all-targets -D warnings` 当前仍为 306 条既有
  `missing_docs`（lib）等告警，作为固定基线在 P5 清零。
- 退出标准：`cargo test -p pi-extensions --offline` 达到"失败均为已知
  根因"的状态（15 条，见 1.4）。

### P1 — 完成 Rust ESM loader，删除改写层

#### P1-a：编译管线补齐（预计 1-2 天）

1. **`import type` 擦除**：所有 JS/TS 模块统一经过 SWC strip 再判断是否
   CJS，而不是只对 TS 后缀跑 SWC。`.js/.mjs` 走 `Syntax::Es`（SWC 的
   `strip` 对 `import type` 有效），`.ts/.tsx` 保持现有 TS syntax。
   影响文件：`src/runtime/compile.rs`、`src/runtime/loader.rs`。
   验收：`host::esm_type_only_import_is_erased` 通过；新增
   `import type` 出现在 `.js`/`.mjs`/`.ts` 三种后缀的用例。
2. **绑定识别修正**：`declares_top_level` 需要识别
   `const/let/var <name> =` 、`function <name>`、`class <name>`
   **以及** `const <name> = (...) => …`、`const <name> = function`、
   解构 `const { a } = …` / `const [a] = …`。当前按关键字后紧跟标识符的
   `&str` 扫描不够。改成小型 tokenizer（复用 `mask.rs` 掩码 + 单遍
   token 流），供 `cjs.rs` 与未来的 `prepare` 校验共用。
   影响文件：`src/runtime/cjs.rs`（`top_level_bindings`）、
   `src/runtime/mask.rs`（新增 `tokens` 模块）。
   验收：`a_helper_may_declare_its_own_require_and_its_own_module` 通过。
3. **`import.meta` 语义补齐**：`import.meta.resolve` 目前缺失，最小可用
   实现（返回解析后的 URL 字符串）放进 `compile.rs` 前缀，避免依赖
   shim。验收：新增单元测试。

#### P1-b：命名导出的链接期契约（预计 2-3 天）

问题：真实 ESM 在**链接期**校验命名导出。shim 的 SDK 模块是 Proxy，
`__pi_virtual_export_table` 只回 `implemented`，于是：

- "已声明缺口"（gap）被当成"不存在的导出"，抛
  `Could not find export`，丢掉原因与 `ERR_PI_SDK_UNIMPLEMENTED`；
- 未声明的名字本应 `undefined`（运行时读），命名导入本应链接期失败；
  两者现在的行为与 shim 一致但实现路径不再是 Proxy。

方案：在 Rust 侧把 SDK 模块的**完整名字集**（implemented ∪ gaps）作为
模块的静态导出表交给 facade 生成器：

1. `__pi_virtual_export_table` 改为返回
   `{ implemented: [...], gaps: { name: reason, ... } }`（shim 侧一处改动）。
2. facade 生成（两类名字都要**声明为导出**，差别只在求值时机）：
   - `implemented`：保持 `export const <name> = __pi_virtual.<name>;`。
   - `gaps`：同样声明 `export const <name> = __pi_virtual[<name>];`，
     因为 `__pi_virtual` 是 Proxy 且其 get 对 gap 名抛带
     `ERR_PI_SDK_UNIMPLEMENTED` 的命名错误。链接期因此通过（导出存在），
     读取期才抛错——这与 shim 的"读时抛命名错误"契约一致。
     facade 生成器**不得**把 gap 名跳过，否则退回今天的
     `Could not find export`。
3. `__pi_sdk_check_named` 的命名检查随之删除（真实 ESM 已经完成）。
4. Rust 侧新增 `VirtualExports { implemented, gaps }`，facade 生成器
   同时处理两者；`sdk_manifest` 指纹同步。

影响文件：`src/host.rs`（`VirtualExports` / `virtual_facade_body`）、
`runtime/pi-ext-shim.mjs`（`__pi_virtual_export_table` +
`__pi_sdk_module` 的 get 契约）。

验收：`the_all_tools_constructors_name_their_missing_member`、
`sdk_gaps_throw_named_errors_and_undeclared_names_read_as_undefined` 通过；
保留 `a_named_import_of_an_undeclared_export_fails_the_load` 与
`top_level_gap_import_fails_the_load`（链接期失败语义不变）。

#### P1-c：可选依赖 stub（预计 1 天）

复原 shim 的 `__pi_stub_module` / `__pi_stub_export` 语义：裸 specifier
解析失败时**不报错**，而是模块成功加载、导出名可读为"调用即抛命名错误"
的代理。`ModuleHost` 增加：

```rust
/// 裸 specifier 解析失败时的兜底；None 表示"照常报错"。
fn missing_package_stub(&self, specifier: &str) -> Option<String> { None }
```

loader 在 `package_resolver::resolve` 返回 `None` 时：
- `node:*` / `@earendil-works/*`：保持"缺实现"报错（既有
  `unsupported_virtual_error`）；
- 其他裸名：返回 stub 模块（`pi://stub/<specifier>`），体为
  Rust 生成的 `export default <proxy>;` 与 `export const <name> = …`
  由调用方按需读取——由于真实 ESM 无法穷举导出名，采用与 shim 一致的
  "default 代理 + 命名读时抛错"（默认导出为 Callable Proxy，`has` 恒 true，
  `then` 为 undefined）。

验收：`an_uninstalled_package_loads_but_throws_named_when_used`、
`an_uninstalled_package_still_loads_as_a_stub`、
`a_symlink_out_of_node_modules_is_refused` 通过。

#### P1-d：虚拟模块的"链接期不取值"契约（预计 1 天）

问题：facade 为每个命名导出生成

```js
const __pi_virtual = globalThis.__pi_virtual_modules["node:process"];
export default __pi_virtual;
export const env = __pi_virtual.env;   // 求值期就读取
```

`node:process` 的 `env` 是一个 **访问器属性**（getter 内部走
`__pi_node_call("process.env")`），因此 `export const env = …` 在模块求值
时就触发了 host op，被 `Capability::Env` 门禁直接拒绝，扩展连加载都失败。
Node 中 `import { env }` 不读值，门禁应该发生在 `env.KEY` 读取的那一刻。
ESM 没有 getter 导出，所以不能靠"导出一个访问器"解决。

方案：facade 生成器区分**数据属性**与**访问器属性**，靠
`Object.getOwnPropertyDescriptor` 判定：

- 数据属性（`path.dirname` 这类一次装配、永不变的函数与常量）：
  保持 `export const <name> = __pi_virtual.<name>;` 的快照。
- 访问器属性（`process.env`）：
  `export const <name> = new Proxy(<receiver>, { get(target, key) { … } });`
  代理体内按需调用 `__pi_node_call`，不需要在求值时读值。

这样 `import { env }` 只取到代理，真正的 `Capability::Env` 判定发生在
`env.KEY` 读取的那一刻，与 Node 的"导入不读值"一致。

shim 侧的 `node:process` 已经为此留好了形状（`env` 是 getter，
全量读取后交给 host op 过滤），改动集中在 Rust 的 facade 生成器。

验收：`denying_env_refuses_the_read_and_leaves_the_load_alone`、
`ungated_ops_survive_a_policy_that_denies_every_capability` 通过。

#### P1-e：删除 shim 改写层与旧路径（已完成）

**已落地**：

- **入口 / 纯模块 / 隔离宿主全部走 Rust**：`install_prelude_and_boot`
  （原 `install_shim_and_boot`）发布 `pi` 与 `__pi_*` 全局；入口用
  `compile_entry` + `check_virtual_imports` + `evaluate_entry_module`；
  纯模块用 `evaluate_pure_module`（`Module::declare` + 命名空间 keys）；
  `extension_isolation.rs` 每 slot 一个 `HostModuleHost`，不再调
  `_pi_load_extension`。
- **prelude 删除 3,139 行**（17,631 → 14,492，−17.8%）：`_pi_load_extension`、
  `_pi_register_pure`、整节 `ESM support`（2,878 行）、
  `__pi_sdk_check_named`、`__pi_bind_imports`、`__pi_defer` /
  `__pi_drain_deferred`、`__pi_sdk_unknown_export_error`。
- **`src/cjs_to_esm.rs` 删除**（854 行）：`auto_repair.rs::compile_with_repair`
  改走 `runtime::cjs`（`rewrite_commonjs` 单点适配），`lib.rs` 的
  `pub mod cjs_to_esm` / `pub use cjs_to_esm::*` 一并删除。
- **死代码清理**：`host.rs` 的 `host_module_source` 桥、
  `ModuleLoadError`、`resolve_relative_module`、`read_module_source`、
  `module_candidates`、`MAX_MODULE_SOURCE_BYTES`（prelude 不再有调用点，
  已核实），共 12.8 KB。
- **8 MiB 导入上限搬家**：helper 的大小上限从被删的
  `read_module_source` 移到 `runtime/loader.rs::load_body`，在
  `read_to_string` 之前按 metadata 判定（附单元测试，用稀疏文件构造）。
- **`shim.rs` → `runtime::PRELUDE_SOURCE`**：文件重命名为
  `runtime/prelude.mjs`，常量落在 `src/runtime/mod.rs`，`src/shim.rs`
  删除；`events.rs` / `host.rs` 的引用同步更新。
- **覆盖率基线同步**：`extension_module_coverage_baseline.json` 去掉
  `cjs_to_esm` / `shim`、补上 `intl` / `package_resolver`；
  工具把 spine 里的 `shim.rs` 换成 `runtime/mod.rs`。

**退出标准**（已达成）：没有 `cjs_to_esm` 调用点；没有 `SHIM_SOURCE`；
prelude 不再被当作"loader"；`cargo test -p pi-extensions --offline`
783/783 通过；`node --check runtime/prelude.mjs` 通过。行数目标
（≤12,000 行）改由 P2 承担——P1 只删运行时改写层，虚拟模块本身属于 P2/P3/P4。

### P2 — `node:*` 原生化

统一为一个 Rust 模块注册表 `src/runtime/builtins/`（名字用 `builtins`
而不是 `virtual`：`virtual` 是 Rust 保留字）：

```rust
pub(crate) struct VirtualModule {
    pub(crate) specifier: &'static str,          // "node:path"
    pub(crate) aliases: &'static [&'static str], // ["path"]
    pub(crate) exports: &'static [&'static str], // 导出名清单
    pub(crate) install_script: &'static str,     // 一次性装配脚本

}

pub(crate) fn registry() -> &'static [VirtualModule];
pub(crate) fn module_for(specifier: &str) -> Option<&'static VirtualModule>;
```

所有权有三层，缺一不可：**行为**是 Rust 函数，经同一个
`host_node_call` op 表抵达；**模块对象**由 `install_script` 在 boot 时写入
`globalThis.__pi_virtual_modules`；**导出名清单**是 `exports`，host 在每次
启动时把脚本实际发布的名字与它逐项比对，不一致直接启动失败（不是运行期
`undefined`）。prelude 不再 `Object.freeze` 那张表——host 在 Rust 模块全部
发布之后才封存。

分工：**纯数据/算法必须进 Rust native**，类主体过重且无宿主副作用者
保留为 Rust 拥有的 JS 片段（`runtime/<module>.js` + `include_str!`）。

**已落地：`node:path`**（本轮）

- `src/runtime/builtins/path.rs`（820 行）移植 Node v24.16.0 的
  `lib/path.js` POSIX 实现；`join` / `resolve` / `normalize` / `dirname` /
  `basename` / `extname` / `isAbsolute` / `relative` / `parse` / `format`
  共 10 个 op，`op_capability` 全部 `None`（纯计算，无需门禁）。
- prelude 删除 187 行 JS 与 `"node:path"`/`path` 两条映射；3 处内部调用
  改走 `globalThis.__pi_virtual_modules["node:path"]`。
- 移植修掉了 JS 版的三处偏差：`dirname("//a//")`（原 `"//a"`，Node `"//"`）、
  `extname("a/..")`（原 `"."`，Node `""`）、`relative("/a","b")`（原不按
  cwd 解析）。
- 差分门：`tests/node_path.rs` 把 `tests/fixtures/path_posix_probe.mjs`
  原样跑在 host 与 Node v24.16.0 两边，比对
  `tests/fixtures/path_posix_node.json`（18 个 `format` 用例、25 个
  `normalize`、16 个 `relative` …），无白名单。探针自行擦除工作目录
  （`<CWD>` / `<CWD_PARENT>` 标记 + 纯 `..` 结果的深度偏移），所以
  基线与运行机器的目录深度无关。
- 兼容性门禁 `upstream_node_imports_are_all_bridged_or_documented` 改为
  读取 prelude 映射 ∪ `runtime::rust_owned_virtual_specifiers()`，模块从
  JS 搬到 Rust 不会掉出门禁。

**已落地：`node:url`**（本轮第二块）

- `src/runtime/builtins/url.rs` 移植 Node 的 `url` 内部实现（POSIX）：
  `fileURLToPath` / `pathToFileURL` 两个 op，`op_capability` 均 `None`。
- prelude 删除 77 行 JS 与 `"node:url"`/`url` 两条映射；"模块对象为什么
  不冻结"的注释上移到 `globalThis.__pi_virtual_modules` 处（14 处引用
  一并改指），这样后续每搬走一个模块都不用再移动锚点。
- 移植修掉 JS 版四处偏差：相对路径不再抛错（Node 按 cwd 解析）、
  `file://host/...` 不再被当作 `//host/...` 返回、畸形百分号转义不再
  静默回退成原文（Node 抛 `URIError`）、`.`/`..` 段按 URL 解析器归一化。
- `pathToFileURL` 的转义集合是**实测**出来的：字母数字与
  `!$&'()*+,-.:;=@_/` 放行，`~ [ ] ^ | \ %` 与控制符全部转义——不是
  `encodeURIComponent` 的集合。
- 差分门：`tests/node_url.rs` + `fixtures/url_posix_probe.mjs` /
  `url_posix_node.json`（63 个 `fileURLToPath` 用例、38 个
  `pathToFileURL` 用例，**错误码/消息/错误构造函数全部比对**），无白名单。
- 保留的刻意分歧两条：模块对象带 `default` 自引用；
  `pathToFileURL` 返回 `{href, toString, toJSON}` 而不是真正的 `URL`
  （宿主还没有自己的 URL 类，属 P4）。

**已落地：`node:os` 与 `node:constants`**

- `os.rs`：模块对象收回 Rust，八个 op（`os.homedir` / `tmpdir` /
  `platform` / `arch` / `type` / `eol` / `release` / `hostname`）与它们的
  capability 门禁原样不动；`EOL` 改成安装时读 `os.eol`，让属性和函数是
  同一个值（与 Node 一致）。`os.cpus()` 仍是具名失败。
- `constants.rs`：46 个常量（15 个 `O_*` + 19 个信号 + 8 个 `S_IF*`）的
  **数据在 Rust**，经一个 `constants.table` op 以 `[name, value]` 对交给
  安装脚本装配——不在 JavaScript 里留第二份数字。发布顺序由 Rust 决定，
  `Object.keys(constants)` 稳定。
- 顺带解决一个会反复出现的问题：14 处"模块对象为什么故意不冻结"的注释
  从"见上面那个模块"改指 `globalThis.__pi_virtual_modules`（注释随注册表
  常驻），此后每搬走一个模块都不必再移动锚点。
- 测试：`tests/node_builtins.rs` 新增 `node:constants` 用例，断言
  `graceful-fs` 真正会做的 `O_RDONLY | O_SYMLINK` 组合与完整发布名集合
  （名消失要失败，而不是静默变 `undefined`）。

**已落地：`node:string_decoder`**

- `string_decoder.rs` 把增量解码的整个状态机收进 Rust：hold-back 规则、
  解码器、编码别名表、`end()` 的冲刷，一次 `write` 只跨桥一次，回来四个
  小数字。
- 三个编码各自带状态，理由不同，都**实测**钉死：UTF-8 保留被 buffer 切断
  的字符开头，且 Node 对第二个字节**不套**严格校验器的区间（128 个 lead
  byte 全测，`0xC0`–`0xF7` 保留，`0xF8`–`0xFF` 不保留——套用校验器会改变
  `lastNeed`/`lastTotal`）；UTF-16LE 的 `end()` 丢弃孤字节而非替换；
  `base64`/`base64url` 保留**整个**不完整 3 字节组（`write([1,2,3,4])` →
  `"AQID"`，`lastNeed === 2`，`end()` → `"BA=="`）。
- 修掉 JS 版三处契约缺失：`text(buf, offset)` 在 Node 是**方法**（shim 给的是
  返回 `undefined` 的 getter，调用方拿到 `TypeError`）；字符串参数原样返回
  且不动状态（与 Node `if (typeof buf === 'string') return buf;` 一致，不是
  先 UTF-8 编码）；`end()` 只有 `undefined` 算"没传参"，`end(null)` 与
  `write(null)` 同样抛 `ERR_INVALID_ARG_TYPE`。
- 差分门：`tests/node_string_decoder.rs` + `fixtures/sd_probe.mjs` /
  `sd_node.json`，128 项 hold 表、56 组切分往返、150 组建解码行、粘滞窗口、
  `end()` 各种入参形状全部比对。唯一白名单是 `base64` 的 `lastChar`——那是
  C++ 缓冲区随 `write` 切分方式变化的产物，Node 自己把它归在 "undocumented
  legacy stuff" 标题下，判定谓词窄到"单次 write 的行错了仍然失败"。

**已落地：`node:net`（本轮）**

- `net.rs` 收编 `isIP`/`isIPv4`/`isIPv6` + `BlockList`，prelude 删除 323 行。
- **本轮几乎没写地址算术，因为那本来就不是错的部分**：
  - 解析/拒绝交给 `std::net` 的 `Ipv4Addr::from_str` / `Ipv6Addr::from_str`。
    对 Node v24.16.0 用 28 个边界拼写实测，**零差异**——含手写解析器最常错的
    两种：前导零八进制拼写（`01.2.3.4` 被拒）与会让第九组出现的点分四元组；
    空 `%` zone、超长组、裸 `:::` 也逐条一致。
  - 区间比较交给 `Ord`，`start ≤ end` 是标准库的回答，不手写字节比较。
  - 前缀包含交给 **`ipnet` 2.12.2**——它已在 `Cargo.lock` 里（经
    `reqwest` → `hyper-util`），提升为直接依赖，**lockfile 零新增包**。
    `contains` 就是 `network() <= addr <= broadcast()`，与"前 prefix 位相同"
    同义。
  - 文本渲染交给 `Display`（RFC 5952），**只有 4 行补丁**：`Display` 与 Node
    在 v4-*compatible* 形式上分歧（`std` 给 `::102:304`，Node 给
    `::1.2.3.4`）。用 708 个 Node 渲染样本（全部零段长度 × 偏移 + 600 伪随机）
    拟合出的规则很窄：**仅当最长零段恰为前 6 组**才用点分形式，所以
    `::102:304` → `::1.2.3.4`，而 `::1`（7 组零）、`::`、`::2`（8 组）保持压缩。
- 于是留在 Rust 里的是这个模块**真正属于它的契约**：校验顺序、错误文本、
  IPv4-mapped 回退、`rules`/`toJSON`/`fromJSON` 文本形式。
  - **校验顺序是契约，而且反直觉**。逐方法用"同时给两个非法参数"实测：
    `addAddress` 是 address-type → family-type → family-value → address-parse；
    `addSubnet` 是 network-type → family-type → family-value → **network-parse**
    → prefix-type → prefix-integer → prefix-range。两处 surprise——address
    类型先于 family 校验、`addSubnet` **先解析 network 再看 prefix**——
    shim 两处都搞反了。只有差分能发现：扩展传入计算出来的 prefix 和
    network 时会拿到错误的错误码，分不清是自己哪个表达式坏了。
  - `check` 是反例证明规则：只校验两个参数**类型**，之后**永不抛**
    （未知 family 与解析失败都是 `false`）。
  - **IPv4-mapped 回退是双向的**，shim 只有单向：v4 规则应答 `::ffff:` 查询，
    `::ffff:10.0.0.0/120` 应答 v4 查询（prefix 减 96 重基）。且只有
    `::ffff:0:0/96` 算 mapped——`64:ff9b::`（NAT64）与 `::10.0.0.1`
    （v4-compatible）在 Node 是不同族，不重映射。
  - `rules` 读回**未掩码**的 network（Node 按原样打印）：
    `addSubnet("172.16.5.5", 12)` 读回 `172.16.5.5/12`。
  - 顺带修了 prelude `util.inspect` 的字符串引号规则：Node 按 `'` → `"`
    → `` ` `` 顺序取**不含**的那个，所以 `inspect("a'b")` 是 `"a'b"`，
    `inspect("a'b\"c")` 是 `` `a'b"c` ``。这条错误消息格式依赖它。
- 差分门：`tests/node_net.rs`（5 个用例）+ `fixtures/net_probe.mjs` /
  `net_node.json`（Node v24.16.0，372 行 / 7 组 + 形状）。
- **Node 缺陷，明确不复刻**：`SocketAddressBlockListWrap::AddSubnet` 对任何
  "JS 整数但非 int32 Smi"的 prefix 触发 V8 `CHECK`（`args[1]->IsInt32()`）
  **崩溃进程**——`addSubnet("1.2.3.0", -0)` / `1e2` / `1n` 直接 abort。探针
  录不到；本 host 正常返回，单元测试
  `an_integer_valued_prefix_that_node_would_crash_on_is_accepted_here` 钉死。
- 两处已接受分歧（写在 `is_accepted_divergence` 与模块文档里）：
  `Object.keys(net)` 本宿主 6 个名字 vs Node 17 个（缺的 11 个是出站 TCP，
  属受门禁的宿主操作；已导出的 `createConnection`/`connect` 抛**指名宿主**
  的错误）；`default === mod`（全部 Rust 拥有模块统一如此，
  `node_path.rs`/`node_url.rs` 已如此断言）。

**已落地：`node:zlib`（本轮）**

这是**七个模块里唯一一个 op 表完全不动、只搬模块对象和校验层**的——因为
行为早就是 Rust 的（`deflate.rs`：`flate2` 的 DEFLATE 内核 + Node 容器分期 +
工作区的 `zstd = 0.13`），prelude 剩下的只是一层校验，而 bug 全在那一层。
`os.rs` 的同一个切口，套在最需要它的家族上。

- **四个真 bug，全部是同一个形状：prelude 做了转换，Node 没有。**
  1. `options.level` 用 `Number(...)` + `Number.isInteger(...)` 校验。实测
     Node 的真实规则是：必须是 **number 类型**（`"3"` 是 `TypeError`）、必须
     **有限**（`Infinity` 是 `ERR_OUT_OF_RANGE`）、**原始值**必须在
     `-1..=9`（`-1.5` 越界，尽管截断后是合法的 `-1`）、`NaN` 合法且表示
     zlib 默认、其余**向零截断**（`-0.5` 按 level 0 压）。prelude 恰好把
     Node 拒的两个（`"3"`）放行、把 Node 允许的一个（`1.5`）拒了。
  2. zstd 家族**认 `options.level`，Node 完全忽略它**——只走
     `options.params`。`openai-codex-responses.ts` 用的是
     `params[ZSTD_c_compressionLevel]`，但一个按 `options.level` 调的扩展在
     Node 上和在本宿主上会拿到不同的帧。
  3. `options.params` 用 `!== undefined` 兜底。显式的
     `params: { 100: undefined }` 在 Node 上是 `TypeError`（包里每个值都必
     须是 number），这个兜底把它静默变成了"默认"。
  4. 字节参数走 `Buffer.from`，而它**接受普通 `Array`**。Node 的门是
     string(utf8) / `Buffer` / 任意 `TypedArray` / `DataView` / `ArrayBuffer`，
     仅此而已——`zlib.deflateSync([1,2,3])` 在 Node 上抛错，在本宿主上返回了
     一个缓冲区。
- **顺带修掉的错误分期。** `err.code` 是扩展真正分支的东西，所以 zlib 的
  分期顺序就是契约：流**还没开始**是 `Z_BUF_ERROR`；流开始了但**不是它声称
  的东西**才是 `Z_DATA_ERROR`。魔数要在知道长度之前读
  （`gunzipSync("hello")` 是 `Z_DATA_ERROR`，尽管五字节比 gzip 头还短），
  zlib 容器的头校验和要在压缩方法**之前**查（`00 00` 是 "unknown compression
  method"，`de ad` 是 "incorrect header check"）。`crc32` 的 seed 按
  **类型 → 整数 → 范围**校验，顺序可观测：`-1` 是整数所以是*范围*错，
  `1.5` 在范围内所以是*整数*错。
- **常量表来自库，不是抄的。** `zlib.constants` 在 Node 上是 44 个 zlib 名 +
  63 个 Brotli 名 + 63 个 zstd 名。zstd 那一半**一个数字都不是手打的**：
  全部读自 `zstd::zstd_safe::zstd_sys` 再导出的枚举
  （`ZSTD_cParameter` / `ZSTD_dParameter` / `ZSTD_strategy` /
  `ZSTD_EndDirective` / `ZSTD_ErrorCode`）——**零新增依赖、零新增 lockfile
  条目**，因为 `zstd` → `zstd_safe` → `zstd_sys` 是公开再导出链。zstd 升级时
  表跟着动，枚举改名是编译错误而不是悄悄过期的数字。
  `the_table_agrees_with_node_s_own_values` 把全部 106 个值对着 Node 录制的
  `zlib.constants` 逐项比对。zlib 那一半没有库可读——`flate2` 是 DEFLATE 的
  **实现**，但 `Z_*` 属于 zlib 的 C API，图里没有任何 crate 把它导出成 Rust
  枚举——所以是 Rust 表，和 `constants.rs` 一样。
- **同一批再导出还 retire 了一张手写查找表。** `zstd` crate 把失败包成
  `io::Error`，message 是 `ZSTD_getErrorName()` 的散文、**数字码被丢掉**，
  所以只能从散文往回走。`zlib::zstd_error_code` 现在**问库**：zstd 把错误
  `N` 编码成 `(0 - N)`，所以 `get_error_name` 能报出它的散文——28 个错误码
  全部解析，而手写的前身只覆盖 7 个、其余一律 `ZSTD_error_GENERIC`。
- **zstd 解压换成流式解码器**（不是 `zstd::bulk::decompress`）：流式解码器
  先读帧头，所以非 zstd 帧报 `ZSTD_error_prefix_unknown`（与 Node 一致，也
  是调用方分支的码），而 `bulk` 对同样的字节报 `srcSize_wrong`；上限用
  `take(MAX + 1)` 施加，而不是让 `decode_all` 按帧声明的大小分配。空输入
  返回空缓冲区，和 Node 一样。
- 差分门：`tests/node_zlib.rs`（8 个用例）+ `fixtures/zlib_probe.mjs` /
  `zlib_node.json`（Node v24.16.0，8 组 234 行 + 形状）+ `zlib_node_constants.json`。
  剩余 29 处分歧全部落在**四条带理由的规则**里（模块子集 / `default === mod` /
  编码器字节 / 两个容器头字段），测试会断言每条规则仍然命中真实分歧，
  规则一旦失效就是失败而不是静默通过。
- **又一处 Node 崩溃，不复刻**：`zlib.crc32(data, -0)` 触发 V8 `CHECK`
  （`node::CRC32` 的 `args[1]->IsUint32()`）**崩溃进程**。`-0` 是整数、在范围
  内、且是 `Math.trunc` 对负小数的结果，所以链式 CRC 的调用方能碰到。
  与 `net`'s `addSubnet` 同类、同样原因：C++ 层断言了 JS 层从未校验的表示。

**库复用决策记录（本轮，`node:net`）**

「能用库就别自己实现」在本轮的取舍，逐条附否决理由：

| 能力 | 复用 | 理由 |
|---|---|---|
| 地址解析 / 比较 / 渲染 | `std::net`（`FromStr` / `Ord` / `Display`） | 28 个边界拼写与 Node 逐条实测一致，零手写字节比较 |
| CIDR 包含 | `ipnet 2.12.2` | 已在 `Cargo.lock`，提升直接依赖，零新增包 |
| `BlockList` 状态 | **rquickjs `Class`：已评估并否决** | `JsClass` 要求 `unsafe trait JsLifetime`，而 `pi-extensions` 是 `#![forbid(unsafe_code)]`；derive 还需把 `rquickjs-macro` 拉进 lockfile。改用既有 `__pi_node_call` op 表（`string_decoder` 已建立的模式），保证架构一致 |
| 错误消息的 `util.inspect` | prelude 的 `node:util.inspect` | 复用而非另写；本轮修正了它的引号规则 |
| `ZSTD_c_compressionLevel` / 全部 zstd 常量 | **`zstd::zstd_safe::zstd_sys` 的枚举** | 零新增依赖（`zstd` → `zstd_safe` → `zstd_sys` 是公开再导出链），zstd 升级自动跟随，枚举改名即编译错误 |
| `ZSTD_getErrorName()` 散文 → `ZSTD_error_*` | 同一再导出（zstd 的 `(0 - N)` 错误编码） | 替掉 7 条手写字符串 + GENERIC 兜底，28 个错误码全部解析 |
| zstd 帧头的内容长度 | **拿不到** | `zstd` crate 的 `Encoder` 没有 pledge 源长度的方法，safe API 内无法设置；记为已知分歧（帧仍然合法可解） |

**库复用决策记录（本轮，`node:zlib` / `node:crypto`）**

上一轮「离线 registry 没有 `flate2` / `miniz_oxide`，所以自研 RFC 1951」的前提
在这一轮**不再成立**：本地 registry 缓存里 `flate2 1.1.10`、`miniz_oxide 0.9.1`、
`adler2 2.0.1`、`crc32fast 1.5.x`、`sha1 0.10.7`、`hmac 0.12.1` 全在。于是把
两处手写算法换成了库，`deflate.rs` 958 → 544 行、`digest.rs` 469 → 283 行：

| 能力 | 复用 | 理由 |
|---|---|---|
| DEFLATE 解码/编码（RFC 1951） | `flate2 =1.1.10`（默认 `rust_backend` = `miniz_oxide 0.9.1`） | 图里唯一成熟的 safe 实现，也是 Firefox 用的那个；自研版只有「level 0 → stored；1..9 → 单块 final fixed-Huffman 贪心 LZ77」，压缩率明显落后 |
| 容器头分期（RFC 1950/1952） | **保留本地** | Node 报的是 zlib **第一个**出错的阶段，扩展按 `err.code` 分支：`00 00` 是 `Z_DATA_ERROR "incorrect header check"`、`78 00` 是 `Z_BUF_ERROR`、`gunzipSync("hello")` 是 `Z_DATA_ERROR`。交给 `flate2` 自己报会得到不同的码和顺序，这是**契约**不是算法，不外包 |
| CRC-32 / gzip trailer | `crc32fast =1.5.2` | `Hasher::new_with_initial(prev)` 的语义正好是 Node 的 `crc32(data, prev)` 链式续算 |
| Adler-32 | **不单独引入** | `flate2` 的 `ZlibDecoder` 自己校验 trailer，本地 12 行的表被删除 |
| SHA-1 / SHA-256 | `sha1 =0.10.7` / `sha2`（已是直接依赖） | FIPS 180-4 向量逐条对齐；`sha1` 早已在 `Cargo.lock`（`wasmtime` 传递依赖） |
| HMAC（RFC 2104） | `hmac =0.12.1` | 替掉手写 ipad/opad 与超长 key 先摘要的分支；RFC 4231 / RFC 2202 向量对齐 |
| zlib 的 `Z_*` 常量 | **仍是 Rust 表** | `flate2` 不导出 C API 的 `Z_*` 集合，图里无枚举可读 |

代价（写进 `NODE_BUILTINS.md` 的分歧表）：**编码字节不再是 zlib 的字节**。
自研编码器当初刻意模仿 zlib 的贪心匹配，`tests/zlib_deflate.rs` 因此断言过
「level 6 的 ASCII 输出与 `zlib.compress` 逐字节相同」。那是编码器的性质、
不是格式的性质（DEFLATE 不规定编码器挑哪些匹配），且调用方无法观测——解码
方向才是契约，而 Python fixture 的解码测试原样保留。测试改为断言可观测的
容器字节（`FLEVEL`、gzip 头、`level: 0` 的 stored 块）并新增
「截断 → `Z_BUF_ERROR`」「坏 Adler → `Z_DATA_ERROR`」两条错误码断言。

另外记录一条**没有改动**的决策：`rquickjs` 的 `Class` / `#[qjs]` derive
在 `pi-extensions` 里依旧不可用（`#![forbid(unsafe_code)]` vs
`unsafe trait JsLifetime`），本轮实测 `grep -rn "Object::new\|Class::" src/`
为 **0**——宿主根本不构造 rquickjs 对象图，虚拟模块与 `pi` 全局都由 prelude
的 JS 装配、Rust 只提供 `Function::new` 桥。所以「改用 `rquickjs` facade +
宏」没有迁移目标；`array-buffer` / `properties` / `classes` 三个 feature 在
0.12.2 已是 deprecated no-op（默认开启），现有
`["futures", "parallel", "loader"]` 就是需要的全部。

**已落地：`node:buffer`（本轮）**

- `src/runtime/builtins/buffer.rs`（1,973 行 + 本轮新增的单测）把模块对象、`Buffer`
  类、`SlowBuffer` 与整个参数契约收回 Rust；prelude 里的 `Buffer` 一节整段删除，
  `globalThis.Buffer` 由这个 install script 自己安装。
- 与其它模块不同，这个模块的"算法"几乎不在这里：七个编码走 `buffer.encode` /
  `buffer.decode` op，宽度/字节序/浮点/BigInt 走 `DataView`，搜索是 Rust 的切片
  比较，`compare` 是 `Ord for [u8]`，`byteLength` / `isAscii` / `isUtf8` 各有 op。
  剩下的是 **Node 的参数契约**——先看哪个参数、拒绝时说什么、按什么顺序看。
- 差分门 `tests/node_buffer.rs`：`fixtures/buffer_probe.mjs` 在 Node v24.16.0 与
  本宿主各跑一遍，比对 2,243 个叶子（十二组 + 发布形状）。白名单只有 **8 条规则**，
  每条都写清原因（4 GiB `alloc`、`Blob`/`File`、`allocUnsafe` 的未初始化内存、
  以及四处两个引擎措辞不同但抛出相同的 `TypeError`），并有"规则必须仍命中真实
  分歧"的自检。
- 探针实测出、别的测试看不见的六个缺陷：`subarray` 走 species 构造器导致视图
  **被复制**（`new BufferBase(sharedArrayBuffer, 0, 1)` 的 `super(view)` 是拷贝）；
  `write` / `fill` 完全没有参数移位重载；`Buffer.byteLength("abc","nope")` 抛错；
  `lastIndexOf` 只搜 `from` 附近而不是向下走；`readUIntLE` 家族被并入定宽别名，
  原型上少了八个名字；`equals` 把参数名写成共享 helper 的 `buf2`。
- 顺带补上 `src/runtime/builtins/buffer.rs` 的单测（本轮之前是 0 个）：反向搜索的
  区间、空 needle 的夹取、`compare` 的字典序、`is_ascii` / `is_utf8` 的
  overlong 与代理对拒绝、`spans` 的错误分支。

**已落地：`node:crypto`（本轮）**

- `src/runtime/builtins/crypto.rs`（679 行）把 `node:crypto` 的模块对象、
  算法名表、UUID 渲染与整层参数契约收回 Rust；prelude 里 279 行的
  `__pi_crypto_module` 整段删除，13,057 → 12,780 行。
- 复用而非自研：`sha1` / `sha2` / `md-5` / `hmac` 四个 RustCrypto crate
  （前三者的传递依赖全在锁内，`md-5` 只新增一个包），算法集从
  SHA-1/SHA-256 扩到整个 sha2 家族加 MD5（md5/224/256/384/512）；
  `sha2` 的 `Sha512` 直接对上 RFC 4231 的向量，`Md5` 对上 RFC 1321。
  `getrandom` 提供熵，`crate::digest` 只剩 Node/WebCrypto 的**命名**
  映射——而且是两张表：`NAMES`（`getHashes()`）与 `WEBCRYPTO_NAMES`
  （`subtle` 的窄集，且强制连字符）。
- 新增 3 个 host op：`crypto.params`（启动时读一次算法名与两个整数上界）、
  `crypto.randomInt`（Node 的 48 位拒绝采样，不是 32 位）、
  `crypto.randomUUID`（版本/变体位与文本渲染都在 Rust）。
- 新增 `runtime/node-errors.js`：`inspectValue` / `invalidArgType` /
  `outOfRange` / `unknownEncoding` 等 Node 错误构造函数，用
  `include_str!` 共享给后续所有模块，避免每个模块各写一份错误文本。
- 差分门 `tests/node_crypto.rs`：`fixtures/crypto_probe.mjs` 在 Node
  v24.16.0 与本宿主各跑一遍，比对 145 个叶子；接受的分歧是 **5 条具名
  谓词**（cipher/sign/KDF/X509 族、`subtle` 的密钥对象操作、QuickJS 无
  `DOMException` 的三处名字、两处 `default` 形状），每条都有"必须仍命中
  真实分歧"的自检。
- **删掉了一条假分歧**：`md5` 曾被登记为"离线 registry 没有 MD5 crate"，
  实测为假——`md-5` 从本地缓存可解析，且它需要的 `digest` /
  `crypto-common` / `block-buffer` / `generic-array` / `typenum` 全在
  `Cargo.lock` 里（经 `sha1`/`sha2`），只新增一个包。现在
  `createHash("md5")` 与 `createHmac("md5", k)` 都返回真实字节
  （RFC 1321 / RFC 2104 向量已进单测）。这条教训写进了模块头：写原语前
  要问的不是"我能不能写"，而是"有没有库、编译期够不够得着"，且后半句
  必须实测。
- 同时发现并修正一个方向性错误：`subtle` 与 `createHash` 原本共用一份
  算法表，而 Node 的两份不同——`subtle` 更窄（拒 `md5`/`sha224`）且
  **要求连字符**（`sha-256` 可以，`sha256` 拒绝，与 `createHash` 相反）。
  现在 `crate::digest::WEBCRYPTO_NAMES` 独立成表，并被断言为 `NAMES`
  的真子集，探针里也加了四条对立用例。
- 探针实测出、旧实现答错的 12 条契约，全部写进模块文档头：
  `randomBytes` 的参数强制转换、`randomInt` 的 32 位上限、
  `createHash` 在构造时抛错、`createHmac` 的错误类不同、
  `Hmac.digest()` 二次调用返回空摘要（而 `Hash` 抛错）、
  `getRandomValues` 的 `DOMException` 码、`getHashes` 完全缺失等。

| 模块 | 归属 | 说明 |
|---|---|---|
| `path` / `url` | Native | **已完成**（见下） |
| `os` | Native（模块对象） | **已完成**：op 表不变，只把模块对象收回 Rust |
| `constants` | Native（数据表） | **已完成**：表在 Rust，JS 只做装配 |
| `buffer` | Native | **已完成**：模块对象与 `Buffer` 类由 install script 装配，编解码 / 搜索 / `compare` / `byteLength` / `isAscii` / `isUtf8` 走 `buffer.*` op；差分门 `tests/node_buffer.rs`（2,243 叶，8 条白名单规则） |
| `crypto` | Native | **已完成**：模块对象 / 算法表 / 参数契约在 `crypto.rs`（见上）；差分门 145 叶，5 条具名分歧规则；`md5` 已按库优先原则补齐；cipher/sign/KDF/X509 族是记录在案的缺口 |
| `zlib` | Native | `flate2`（miniz_oxide 内核）+ Node 容器分期 |
| `string_decoder` | Native | **已完成**：UTF-8 尾字节状态机（见上） |
| `assert` | **进行中**：JS 片段（比较器 + 错误类）+ Native（消息流水线） | **无库可用**：`deepStrictEqual` 的语义（代理 / boxed primitive / 访问器 / 私有字段 / 原型链 / 稀疏数组 / TypedArray 视图 / `Error` 子类）是 Node 自己的规范，没有第二个实现能对齐。**本轮实测后改判**（详见 §5.4）：比较器（`isDeepEqual` / `isDeepStrictEqual` / `isPartialStrictEqual`）**留在 `runtime/assert-module.js` 片段**，消息流水线（Myers diff + `printMyersDiff` + `createErrDiff`）**进 Rust**（`builtins/assert.rs` 的 `mod diff`）。原写的"整体搬进 Rust"被否掉：`rquickjs-core` 0.12.2 的 `Object` 只有 `own_keys` / `get` / `get_prototype`，**没有 `get_own_property_descriptor`，也没有 `as_map` / `as_set` / `as_date` / `as_regexp` / `Reflect.ownKeys`**——Node 那 1,046 行每节点要 5–8 次过桥往返（三层五键对象约 40 次 crossing），照搬更慢、更多代码，还按名字耦合十几个 JS 内建，与高内聚低耦合相反。进度：`assert.rs` 916 行已写完（10 个单元测试），`assert-module.js` 与 host op 未落地，差分门红 **283 处 / 1,652 叶** |
| `util` | Native（表与语法）+ JS 片段（类主体） | **已完成**：`util.rs` 持有 56 名调色板、43 行 `types` 谓词表、errno 表、31 名信号表、Node 的 VT/OSC 模式（`regex`）与整套 MIME 语法（两个 `regex` 字符类 + 手写状态机，10 个新 op，全 `op_capability = None`）；`runtime/util-module.js` 持有 `inspect` / `format` / `parseArgs` / `parseEnv` / `diff` / `TextEncoder` / `TextDecoder` / `MIMEType` 类壳 / `getCallSites` / `aborted` 家族，理由是桥只走 JSON，活值与孤立代理过不去。差分门 `tests/node_util.rs`（3,047 叶，4 条具名分歧）；导出表逐字等于 Node 24 的 34 个名字（`the_export_list_is_nodes`） |
| `process` | Native | op 表不动，模块对象收回 Rust。库：`nix` 加 feature `resource` / `user` / `hostname`（`getrusage`、`getuid`、`gethostname`），`num_cpus`、`dirs` 已在图。**陷阱**：`getrusage` 的 `ru_maxrss` 单位随平台变（macOS 字节 / Linux KiB），而 Node 的 `memoryUsage().rss` 是字节，不换算就是 Linux 上差 1024 倍。`process.on('SIGINT')` 用 `signal-hook` 的 `flag::register`（见 §5.2） |
| `fs` / `fs/promises` | Native | 现有 host op 表 + `fs_connector`。库：`walkdir`（已在图）、`globset` + `ignore`（`fs.glob` 与 `node_modules` 遍历）、`memmap2`（大文件 `readFile` 零拷贝）、`filetime`（`fs.utimes`，`std::fs` 无此 API）。**出站缺口**：`fs.watch` 的唯一出路 `notify` 索引里根本没有，kqueue / FSEvents 都要 unsafe → 记为边界并写进 `NODE_BUILTINS.md` |
| `net` | Native | **已完成**：地址分类 + `BlockList`（见上）；出站 TCP 仍是缺口 |
| `zlib` | Native（模块对象 + 常量表 + 校验层） | **已完成**：op 表本就是 Rust，本轮搬的是模块对象、`constants` 全表与整层校验（见上） |
| `child_process` | Native | 现有 `exec` 中介通道。库：`os_pipe`（`std::process` 只给单向管道，Node 的 `spawn` 要双向）+ `wait-timeout`（带超时的 `wait`，现有 `host_child_wait` 自己轮询，超时语义要重测）；per-signal `kill` 用已在图的 `nix(signal)`，不是一律 SIGKILL |
| `module` | Native | `createRequire`/`isBuiltin`/`builtinModules`。库：`globset` + `ignore`（解析与 `node_modules` 遍历） |
| `timers` / `timers/promises` | Native | 复用 `hostcall_reactor` 时钟 + `tokio::time`，无新依赖 |
| `readline` | Native（状态机）+ JS 片段（`Interface` 类壳） | raw mode 走 `nix::sys::termios::{tcgetattr, cfmakeraw, tcsetattr}`（收 `AsFd`，零 unsafe）；输入就绪判定用 `nix::poll`；`termios` 0.3.3 同样能编译但 API 是 `RawFd` + `c_int`，不选。缓冲用 `ropey`。**注意**：`termios` crate 的 `LocalFlags`/`cfmakeraw` 都不存在，别照着旧文档写 |
| `events` / `stream` / `async_hooks` | JS 片段 | 类主体过重、生态靠 monkey-patch 扩属性。只把状态机（`EventEmitter` 的监听表与 once 语义、背压记账、async_hooks 的 `executionAsyncId` 栈）搬 Rust；类主体留 `runtime/*.js` |

退出标准：每个模块导出名集合与 Node 22 逐项对照（新增对照测试）；
`node:fs/promises`、`child_process.spawn`、自定义 `Readable/Writable`、
`readline` 交互全部走通；`node_builtins.rs` / `node_string_decoder.rs` /
`node_module_readline.rs` / `zlib*.rs` / `timers.rs` 全绿。

### P3 — SDK 模块与宿主胶水原生化

- `@earendil-works/{pi-coding-agent,pi-ai,pi-tui,pi-agent-core,gondolin}`、
  `@mariozechner/*`、裸名 `pi-tui` 三重别名进 Rust 注册表；
  `pi-ai/compat` 作为独立 specifier。
- `typebox` 的 `Type` 子集：**✔ 第九轮已落地**（`builtins/typebox.rs` 315 行 +
  `runtime/typebox-module.js` 230 行 + `tests/typebox_schema.rs` 7 个端到端）。
  分工是"规则进 Rust、顺序留 JS"：`Type.Enum` 把调用方的 `Object.keys` 顺序
  当 `order` 参数过桥（`serde_json::Map` 是 BTreeMap，声明顺序会丢）；
  `Optional` / `Readonly` 的 `Symbol.for` 活值标记必须留 JS（过桥一次
  `JSON.stringify` 就丢了，而 `registerTool` 要的正是丢了之后的形状）。
  保留"与真 `typebox@1.3.7` 逐字节一致"的对照测试（`src/host.rs` 已有该机制）。
- `pi` 全局、`buildCtx`、`makeUiContext`、autocomplete wrapper 链、
  footerData、`__pi_sdk_manifest` 由 Rust 构建；"三元命名别名 +
  已声明缺口抛错、未声明读 undefined"的纪律保留（P1-b 已把契约搬到
  链接期）。
- 仅 TUI 组件类（`Text`/`Box`/`Container`/`Markdown`/`Editor`/
  `SelectList`/`CustomEditor` 等）保留为 Rust 拥有的 JS 片段。

退出标准：`sdk_modules.rs` 全绿；`ctx.ui.*` 全通道经 Rust 往返；
`autocomplete.rs` / `custom_renderers.rs` / `keybinding_hints.rs` 全绿。

### P4 — Web globals 与 Intl 原生化

- `btoa`/`atob`（P0 已无条件安装，语义保留）、`URL`/`URLSearchParams`、
  `fetch`/`Headers`/`Request`/`Response`、`AbortController`/`AbortSignal`
  进 Rust（`fetch` 复用 `reqwest`，`AbortSignal` 归 Rust）。
- ~~`Intl.Segmenter`~~ **✔ 第十轮完成**：边界计算在 `src/intl.rs`，引擎换成
  `icu_segmenter` 2.3.0（`new_dictionary` + `compiled_data`，不开 lstm），三种
  粒度全部可用，与 Node v24.16.0 对拍 42/42 逐条一致。
- ~~`Intl.PluralRules`~~ **✔ 第十一轮完成**：基数/序数规则迁 `src/intl.rs`，
  数据来自 `icu_plurals` 2.3.0；68/68 对齐 Node，分歧表 32 → 21。
- ~~`Intl.NumberFormat`~~ **✔ 已落地**（第十六轮复核确认）：
  `src/intl/number.rs` 2,531 行 + `src/intl/mod.rs`，经
  `intl_number_format` / `intl_number_resolved_options` 两个 op 抵达，
  `icu_decimal 2.3` + `icu_experimental 0.6`（`dimension` 出
  currency / percent / unit）。**第十二轮的"ICU4X 2.3 没有
  `NumberFormatter`"结论第十六轮用 docs.rs 复核仍然成立**——分工就是
  `icu_decimal` 出 decimal + compact、`icu_experimental::dimension` 出
  currency / percent / unit、ECMA-402 的数值选项落在预舍入上；
  scientific 与 `formatRange` 仍登记为分歧（全生态无库）。
- **P4c（剩下七个 Intl 构造器）降级为 P6，第十六轮改判。**
  理由是实测而不是估计：299 个真实扩展包、119.6 MB 代码里，
  `Intl.DateTimeFormat` / `Collator` / `ListFormat` / `RelativeTimeFormat` /
  `DisplayNames` / `Locale` / `DurationFormat` 出现 **0 次**
  （`Intl.Segmenter` 88 次、`NumberFormat` 2 次、`PluralRules` 1 次，
  三个都已落地）。库是齐的——`icu_collator 2.3.1` / `icu_datetime 2.3.0` /
  `icu_list 2.3.0` / `icu_locale_core 2.0.0` 在图，
  `icu_experimental 0.6.0` 有 `relativetime` / `displaynames` / `duration`——
  但**扩展面用不到**，所以不排在 `WebSocket`（54 次引用，
  `tungstenite` 一行依赖）前面。
- **P4d（Web 平台面）前置到 P2-G 之前**，面清单与库分工见 §5.19.5–§5.19.7 与
  §5.20（第十七轮把每个批次该用哪个库、为什么不能用库逐条定下来）。
- `console` / `global` / `Buffer` / `process` 全局别名归 Rust 安装。

退出标准：`web_globals.rs` / `fetch.rs` / `pi_exec.rs` 全绿；
PKCE OAuth 示例（`custom-provider-anthropic`）加载并跑通。

### P4d — Web 平台面（第十六轮新增，取代原 P4 尾部的排期）

实测缺口（`~/.pi/agent/npm/node_modules`，299 包 / 17,671 文件 / 119.6 MB）：
已装全局量覆盖 **78.7%** 的引用，缺 **21.3%**（1,029 次）。
宿主全局实测共 **274** 个名字，优先级集合 56 个里缺 23 个。

按"底层用库、形状自建"三条判据分工（§5.19.7 有完整表）：

| 批次 | 面 | 语料引用 | 库 | 自建部分 |
| --- | --- | --- | --- | --- |
| W1 | `Event` / `EventTarget` / `CustomEvent` | 289 | 无可依赖的 crate；`deno_web` 绑 V8、`event-emitter-rs` 形状不对。**语义参照：LLRT `llrt_events`（`Emitter` trait 505 行）+ `llrt_abort`（280 行）**（已发布但 pin `rquickjs ^0.11`，不能直接依赖） | 全部：派发算法 + JS 原型；abort 理由用引擎的 `DOMException`（§5.20.1） |
| W2 | `navigator` / `setImmediate` / `clearImmediate` / `gc` / `reportError` / `performance` | 158 | 无（`gc` 用 `Runtime::run_gc`） | **第二十二轮落地 `performance` / `navigator` / `setImmediate` / `clearImmediate`（§5.24）；`gc` / `reportError` 第二十五轮取消（§5.30.2）——node 没有** |
| W3 | `WebSocket` | 54 | **`tungstenite 0.28.0`（缓存实扫；0.30 需一次 fetch）** | JS 侧类 + 事件桥 |
| W4 | `CompressionStream` / `DecompressionStream` | 8 | **`brotli 9.0.0` + `flate2 1.1.10`（都在图）** | 流形状 |
| W5 | `Blob` / `File` / `FormData` | 310 | **第二十三轮落地 `Blob` / `File`（§5.26，字节模型进 Rust + 差分门）；`FormData` 与 multipart 待做，见 §5.26.8** | `mime_guess 2.0.5`（缓存）+ `form_urlencoded 1.2.2`（在图）+ **可选 `deno_media_type 0.4.0`**（`type` 的解析/规范化）；参照 `llrt_buffer/blob.rs` + `file.rs` | multipart 解析（`multer` 是 axum 绑定，不可用） |
| W6 | `structuredClone` | 49 | 无 | 全部；`own_keys` + `get` + `set_prototype` 够用，accessor / `Map` / `Set` / `Date` 四类退化为自建编码 |
| W7 | `ReadableStream` / `WritableStream` / `TransformStream` | 97 | 无（`deno_web` V8 绑定、`web-streams` wasm 绑定）；**Rust 侧算法候选 `whatwg_streams 0.1.0-alpha.11`（MIT、纯 Rust，alpha → 先读不接）**；参照 `llrt_stream_web` | 全部 |
| W8 | `Worker` / `MessageChannel` / `MessagePort` / `BroadcastChannel` | 73 | rquickjs `AsyncRuntime`（0.12.2 已有）+ `async-channel` | JS 侧类 |

`File`（211）+ `Event`（187）两项就占缺口的 38%，
所以 W1 排最前不是因为它难，是因为它最常被撞到。

第十七轮补两行：

- **W2 的 `navigator.hardwareConcurrency` 用 `num_cpus 1.17.0`（已在缓存）**，
  `sysinfo` 已在树，不再加 `os_info`。
- **`WebAssembly` 全局（不在 W1..W8 里，但同属 Web 平台面）用树内的
  `wasmtime 22`（`[workspace.dependencies]`，`pi-server` 同用），0 新 crate**；
  `wasmi 2.0` 的 MSRV 1.86 顶破声明的 1.85，除非先改 MSRV 政策（§5.20.4）。

### P5 — 兼容性防线与差分门

1. **模块清单指纹**：把 `provider_protocol` 的指纹扩展为"导出表指纹"，
   Rust 侧导出表与 shim 片段导出表不一致时 `cargo test` 失败（不是
   运行期）。新增 `tests/virtual_export_tables.rs`。
2. **差分脚本** `pi-rust/scripts/extension_diff.py`：同一扩展分别跑
   `pi-rust` 与 `pi_agent_rust`，dump 工具注册/命令/事件序列/工具输出
   为 JSON 后逐项 diff；`pi_agent_rust/tests/ext_conformance/artifacts`
   下 91 个 fixture 作为语料。
3. **示例扩容**：`upstream_example_extensions.rs` 从 9 个扩到
   `packages/coding-agent/examples/extensions` 全量 79 个；
   新增真实 npm 扩展端到端（`~/.pi/agent/npm/node_modules`，299 个包，
   如 `pi-lens`）。
4. **差分输出用库**（第十六轮新增）：`extension_diff.py` 现在逐项打印 JSON，
   换 **`similar 3.2.0`**（MSRV 1.85，正好等于 workspace 声明值）出
   unified diff；`pi-tui` 文本面另加 **`proptest 1.11.0`**（MSRV 1.85）
   的随机串属性测试，补上"全量枚举"覆盖不到的组合（随机 ANSI 序列 +
   随机字素簇 + 随机宽度）。
5. **告警清零**：既有 `missing_docs` 等告警全部补齐，
   `cargo clippy --workspace --all-targets -- -D warnings` 归零。
5. **规格化结果**（已写入 `crates/pi-extensions/docs/EXTENSIONS.md`
   的 "ESM module semantics: three deliberate divergences"）：
   - **CommonJS 循环**：曾经是引擎级分歧，现已**按 Node 语义修复**——
     `runtime/cjs.rs` 对 mid-evaluation 依赖返回命名空间实时视图代理，
     `atBackEdge === "undefined"` 与 `afterLoad === "from-a"` 两半都成立。
     纯 ESM 循环读未初始化绑定仍抛 `<name> is not initialized`
     （QuickJS 0.15 限制，与 Node 的重试不同），文档已记录。
   - **`default !== ns`**：断言已改为 Node 的真实行为
     （`assert_module`、`async_hooks` 两处）。live 模块对象经
     `ns.default` 可达，SDK gap 的命名错误也经它抛出。
   - **`node:module` 的 facade**：`default === __pi_virtual` 保留
     （生态依赖该对象恒等），作为有记录的分歧。

退出标准：差分门零 mismatch（有记录的刻意分歧需白名单 + 理由）；
79/79 示例绿；npm 扩展端到端绿；clippy 全绿。

## 3. 公共接口变更

- 新增 `pi_extensions::runtime::rust_owned_virtual_specifiers()`：Rust 侧
  拥有的全部虚拟 specifier（含别名）。注册表本身
  （`runtime::builtins`）保持 crate 私有，只有这个清单是公共 API。
- `ModuleHost` 新增 `missing_package_stub(&self, specifier: &str) -> Option<String>`。
- `shim::SHIM_SOURCE` 移除；替换为 `runtime::PRELUDE_SOURCE`。
- `cjs_to_esm` 模块删除（`cjs_to_esm::rewrite` 不再导出）；所有调用点
  改用 `runtime::cjs`。
- 宿主导入面（36 个 `host_*` import）签名保持不变；
  `host_node_call` op 表按模块家族扩项，新增 op 同步更新
  `docs/NODE_BUILTINS.md`。
- `ProviderProtocol` 指纹升级版本号，覆盖导出表清单。

## 4. 测试计划

- 单元/集成：`cargo test -p pi-extensions --offline`（402 用例的等价
  覆盖不得下降）；`./scripts/ci.sh` 全绿。
- 加载器：循环依赖、`import.meta.url`/`dirname`/`filename`/`resolve`、
  `export *`、动态 `import()`、CJS↔ESM 互操作、bare specifier 的
  `node_modules` 包含性、`import type` 三后缀擦除、可选依赖 stub。
- 模块对照：每个 `node:*` 导出名集合与 Node 22 逐项比对；
  `typebox` schema 与真 `typebox@1.3.7` 逐字节比对。
- 生态：79 个上游 TS 示例全量加载 + 行为断言；真实 npm 扩展端到端。
- 差分：`pi-rust` ↔ `pi_agent_rust` 的工具/命令/事件/输出逐项 diff。
- 文档：更新 `docs/EXTENSIONS.md`、`docs/NODE_BUILTINS.md`、
  `docs/SDK_MODULES.md`、`docs/ARCHITECTURE.md`、`docs/PLAN.md` 与
  `docs/FEATURE_PI_RS_STATUS.md`。

## 5. 工作量与依赖

| 阶段 | 预计 | 依赖 | 可并行 |
|---|---:|---|---|
| P0 | 已完成 | — | — |
| P1-a | ~~1-2 天~~ 完成 | P0 | — |
| P1-b | ~~2-3 天~~ 完成 | P1-a | — |
| P1-c | ~~1 天~~ 完成 | P1-a | — |
| P1-d | ~~1 天~~ 完成 | P1-b | — |
| P1-e | ~~2 天~~ 完成 | P1-a..d | 否 |
| P2 | 5-8 天（path / url / os / constants / string_decoder / net / zlib / buffer / crypto / util 已落地，余 assert / module / timers / process / child_process / fs） | P1-e | 与 P3/P4 |
| P3 | 3-4 天 | P1-e | 与 P2/P4 |
| P4 | 2-3 天 | P1-e | 与 P2/P3 |
| P5 | 3-4 天 | P2/P3/P4 | 否 |

### 5.1 库优先：离线实测的候选清单（2026-10-02）

> 本节是第二轮的口径（"够得着 = 离线缓存命中"）。第三轮实测见 §5.6：`cargo`
> 配的 `ustc` 镜像网络可达，候选库都能 fetch；判据②应读作"本机能取到"。

原则是"能复用库就不自己实现"，但复用只在**编译期够得着**时成立，所以这份
清单的唯一事实源是本机离线 registry（`~/.cargo/registry/cache/`，1,180 个
`.crate`），每个候选都在 `/tmp` 的探针工程里跑过 `cargo metadata --offline`，
被采纳的那一批还跑过一次真实 `cargo build --offline`。**不靠 `Cargo.lock`
推断**——上一轮就把"`md5` 没有 crate"当成事实记了很久，实测是假的。

已在本仓采用（`pi-extensions/Cargo.toml` 现 Dependencies）：

| 库 | 版本 | 锁内 | 用在哪 |
|---|---|---|---|
| `regex` | 1.13.1 | 是 | `util.stripVT` 的 VT/OSC 模式、`MIMEType` 的两个字符类 |
| `encoding_rs` | — | 是 | WHATWG 编解码（`string_decoder` / `buffer`），`wasmtime` 带入 |
| `base64` / `hex` | — | 是 | Node 自己的字节渲染 |
| `flate2` / `crc32fast` / `zstd` | — | 是 | `node:zlib` |
| `sha1` / `sha2` / `hmac` / `md-5` | — | 是 | `node:crypto` |
| `ipnet` | 2.12.2 | 是 | `BlockList.addSubnet` 的前缀判定 |
| `icu_segmenter` | 2.3.0 | 是 | `Intl.Segmenter`（UAX #29，grapheme / word / sentence）—— 第十轮从 `unicode-segmentation` 换入 |
| `nix`（feature `signal`） | 0.29.0 | 是 | `process.kill`，`#![forbid(unsafe_code)]` 下唯一安全的 `kill(2)` |
| `walkdir` | 2.5.0 | 是 | 扩展目录遍历 |
| `reqwest` | 0.12.28 | 是 | `fetch` 全局，与 provider 共用一套 TLS/代理策略 |
| `tokio-util` / `futures` / `tokio` | — | 是 | 取消令牌、provider 事件流、hostcall 反应堆时钟 |
| `swc_*` | — | 是 | TS/JS → ESM 擦除 |
| `wasmtime` | — | 是 | `.wasm` 扩展 |

实测可采纳（离线可解析且可编译，等 P2/P3/P4 落位时直接加）：

| 库 | 版本 | 锁内 | 拟用于 | 备注 |
|---|---|---|---|---|
| `os_pipe` | 1.2.3 | 否（+1 包） | `child_process` 的管道 | Node 的 `spawn` 要双向管道，`std::process` 只给单向 |
| `wait-timeout` | 0.2.1 | 否（+1 包） | 同上，带超时的 `wait` | 现有 `host_child_wait` 自己轮询，超时语义要重测 |
| `nix`（feature `process`） | 0.29.0 | 是 | `waitpid` / `setsid` / fd 操作 | 只加 feature，不加包 |
| `filetime` | 0.2.29 | 否（+1 包） | `fs.utimes` | `std::fs` 无设置 mtime 的 API |
| `memmap2` | 0.9.11 | 否（+1 包） | 大文件 `readFile` | 零拷贝；要留意 `forbid(unsafe_code)`——该 crate 内部 unsafe 不影响本仓 |
| `globset` | 0.4.20 | 否（+1 包） | `fs.glob` / `module` 解析的 glob | |
| `ignore` | 0.4.33 | 否（+1 包） | `node_modules` 遍历的 `.gitignore` 语义 | 比 `walkdir` 重，只在真需要 ignore 规则时用 |
| `unicode-width` | 0.2.2 | 是 | `inspect` / SDK 组件宽度 | 已在图里（TUI） |
| `memchr` | 2.8.3 | 是 | `buffer.indexOf` / `Buffer` 搜索 | 已在图里（`regex` 传递依赖） |
| `rayon` | 1.12.0 | 是 | 批量字节变换 | 已在图里，暂不需要 |
| `http` / `hyper` / `bytes` | 1.5.0 / 1.11.1 / 1.12.1 | 是 | `fetch` 的 `Headers` 遍历与流式 body | 随 `reqwest` 已在图里，直接用零成本 |
| `tokio-util`（`CancellationToken`） | 0.7.19 | 是 | `AbortSignal` ↔ `pi.exec` 取消 | 已接一半 |
| `nix`（feature `term`） | 0.29.0 | 是 | `readline` 的 raw mode | `cfmakeraw` / `tcgetattr` / `tcsetattr` 收 `AsFd`，零 unsafe |
| `nix`（feature `resource`） | 0.29.0 | 是 | `process.memoryUsage` / `cpuUsage` | `getrusage` 是无 `/proc` 时唯一可移植来源（见下方陷阱） |
| `nix`（feature `user` / `hostname`） | 0.29.0 | 是 | `process.getuid` / `getgid` / `hostname()` | 比 `whoami` / `libc` 都干净 |
| `nix`（feature `poll`） | 0.29.0 | 是 | `readline` 的 `_setRawMode` 之外的输入就绪判定 | `PollFd::new(BorrowedFd, …)` |
| `signal-hook`（仅 `flag::register`） | 0.4.4 | 否（+1 包） | `process.on('SIGINT')` | 见下方"unsafe 边界"一节 |
| `ropey` | 1.6.1 | 否（+1 包） | Editor 组件 / 超长 `inspect` 的文本缓冲 | rope 索引，避免每次编辑 O(n) 搬移 |
| `dashmap` | 6.2.1 | 否（+1 包） | hostcall reactor 的 op 注册表 | 现有 `parking_lot::Mutex<HashMap>` 是热点 |
| `arc-swap` | 1.9.2 | 否（+1 包） | 能力清单 / policy 快照的热更新 | 读多写少，替换 `RwLock` 读路径 |
| `tokio-tungstenite` | 0.24.0 | 否（+7 包） | 生态里 `ws` 包的落点 | 可选；`node:net` 不做 WebSocket |
| `num_cpus` | 1.17.0 | 是 | `availableParallelism` | 已在图里 |
| `dirs` | 5.0.1 | 是 | `os.homedir` / `tmpdir` | 已在图里；**必须钉 5.0.1**，6.0.0 拉不到 |

实测**不可用**（写在这里是为了下次不再试）：

| 库 | 结论 |
|---|---|
| `console` | 传递依赖 `encode_unicode 1.0.0` 不在离线缓存，`cargo metadata --offline` 直接失败。ANSI 调色板因此自建（`util.rs` 的 `STYLE_CODES`，56 名，录制比对） |
| `icu_plurals` / `icu_decimal` / `fixed_decimal` / `intl-memoizer` / `icu_locid` | 离线全部够不着（cache 里只有 idna 带上来的 `icu_locale_core` / `icu_properties` / `icu_normalizer` / `icu_provider`，**没有复数规则与小数格式数据**）。上游仍然活跃——`icu4x` 2.x 已改名为 `icu`，`icu4x-datagen` 能生成 CLDR 数据——所以"英文限定"是**离线数据缺失**，不是上游没有 |
| `notify` | 不在缓存（文件监听） |
| `sysinfo` | 在缓存但 macOS 目标解析失败（缺 `ntapi`） |
| `portable-pty` / `duct` | 不在缓存 |
| `deno_core` / `rusty_v8` | 换引擎，与 QuickJS 方案冲突 |
| `tiktoken-rs`（默认 features） | 缺 `fancy-regex` |
| `jsonschema`（默认 features） | 默认 feature 链在离线图里不完整 |
| `rquickjs` full | 会拉 `loader` 之外的重依赖；本仓已按需开 `futures` / `parallel` / `loader` |
| `notify`（第二轮复测） | 结论要分两半说，上一轮把两半混成了一句话。**上游是活的**：crates.io 上 `notify 8.2.0` 已发布（9.0.0-rc.5 在前），1.6 亿下载。**本机离线够不着**：`~/.cargo/registry/index/…/.cache/no/ti/notify` 不存在，`cargo metadata --offline` 报 `no matching package named notify`。所以 `fs.watch` 是边界不是因为库没人维护，而是因为离线 vendored registry 里没有它 |
| `sysinfo`（第二轮复测） | 索引里有 `sysinfo`，`cargo metadata --offline` 仍失败在 `failed to download ntapi v0.4.3`——`sysinfo` 把 Windows 后端写进了默认 feature，离线图里没有 `ntapi`。`process` 族改走 `nix::resource`，这条结论不变，但原因是依赖缺而不是包缺 |
| `procfs` / `sysctl` / `heim` / `byte-unit` | 全部不在缓存。macOS 侧 `sysctl` 无 crate，`memoryUsage` 只能靠 `getrusage` |
| `portable-pty`（复测） | `shared_library 0.1.9` 拉不到。readline 不需要 pty（输入走 `host_ui_input`） |
| `termios` 0.3.3 | 能编译，但 API 是 `Termios::from_fd(RawFd)` + `tcsetattr(fd, c_int, …)`，没有 `LocalFlags` 位标志、没有 `cfmakeraw`。**同一个 `tcsetattr` 系统调用，`nix::sys::termios` 给的是 `AsFd` + `SetArg` + `cfmakeraw`**，本仓 `#![forbid(unsafe_code)]` 下选后者 |

**刻意不复用**（有库但不用，理由比"没有库"更重要）：

| 想复用的 | 为什么不 |
|---|---|
| `url` / `idna` / `percent-encoding` 做 `node:url` 与 `URL` | `url.rs` 是 Node `lib/url.js` 的移植，不是 WHATWG 规范的一个实现。实测过：Rust `url` crate 的转义集合、`file://host/…` 处理、相对路径解析三处都与 Node 不同，而扩展生态读的是 Node 的行为。规范一致 ≠ 行为一致 |
| `similar` 做 `util.diff` | `similar` 是 Myers 的变体但输出形状不同（统一 diff hunk、相似度提示）。Node 的 `diff` 输出**就是** `myersDiff` 的结果，两个测试的输入常常就是同一段期望字符串 |
| `textwrap` 做 `inspect` 换行 | Node 的换行不是 textwrap：边界由 `isBelowBreakLength` 的"条目数算两次 + `start` 里那个 `+ 10`"决定，数组还要走 `groupArrayElements` 的列打包。已经逐行照抄源码，套 `textwrap` 只会重新引入偏差 |
| `jsonschema` 做 `typebox` 校验 | 生态要的是 `typebox` 自己的错误形状（`TypeBoxError` 消息与 `path`），不是 JSON Schema 的 |
| 任何 crate 做 `assert` 深比较 | Node 的 `deepStrictEqual` 语义（代理、boxed、访问器、私有字段、原型链）是它自己的规范，没有第二个实现能对齐 |
| `similar` / `diff` / `strsim` 做 SDK 的 `fuzzyMatch` | pi 的打分不是编辑距离：连续命中加分、`[\s\-_./:]` 词边界加分、前缀命中额外加分。三个 crate 都是"距离"模型，套上去排序会变，而排序就是用户看到的列表顺序 |
| `ropey` 替换 `prelude` 的字符串拼接 | 只用在 Editor 组件与超长 `inspect` 的**数据通路**。`inspect` 的断行算法仍必须照抄 Node（见上一行 `textwrap` 的理由）——rope 解决的是"别反复搬内存"，不是"怎么断行" |

### 5.2 `#![forbid(unsafe_code)]` 划出来的库边界（本轮实测）

这是选库时最容易被忽略、也最贵的一条约束：一个库"能编译"不等于"能在本仓用"。
本仓 `pi-extensions` 是 `#![forbid(unsafe_code)]`，所以同一族库里往往只有一部分
API 是可达的。逐个探针跑出来的结论：

| 想要的能力 | 不可用 | 可用 | 为什么 |
|---|---|---|---|
| 监听信号（`process.on('SIGINT')`） | `signal_hook::low_level::register` 是 `unsafe fn`（传错信号号会 fault） | `signal_hook::flag::register`（返回 `Result<SigId>`） | `flag` 版只置一个 `AtomicBool`，由 reactor 轮询。这恰好就是 Node 的形状：不是每信号一个 handler 线程 |
| 终端 raw mode（`readline`） | `libc::tcgetattr` 需要 `unsafe` | `nix::sys::termios::{tcgetattr, cfmakeraw, tcsetattr}`，参数是 `AsFd` / `SetArg` | 探针实测：`cfmakeraw` 返回 `()`（无错误可处理），`Termios` 是 `Clone`，所以"改→设→还原"三步都能写 |
| 读进程内存 | `procfs` / `sysctl` / `heim` 都不在缓存 | `nix::sys::resource::getrusage` | 陷阱：`Usage` 没有公共的 `ru_maxrss` 字段，要 `as_ref().ru_maxrss`；且**单位随平台变**（macOS 字节 / Linux KiB），Node 的 `memoryUsage().rss` 是字节，直接透传会在 Linux 上差 1024 倍 |
| 内存映射读大文件 | — | `memmap2` | `unsafe` 全在 crate 内部（建映射），调用点只有 `MmapOptions::map(&File)`；本仓只调用，不 `forbid` 它自己的 unsafe |
| 零拷贝读 fd | `rustix` 的裸 `read` 也走 unsafe | `nix::unistd::read`（`BorrowedFd`） | 已在 workspace 里（pi-tui 用 `rustix` 1.1.5），本仓选 `nix` 因为它已经在图里 |

一个具体例子说明为什么这条约束会改变设计。`process.on('SIGINT', handler)` 在 Node 里
是"注册一个回调"。如果照搬 `low_level::register`，本仓就得为它开一个 `unsafe` 块
——那等于在 §6 的约束上打一个洞，后面每个读 fd 的地方都会引用这个洞。改用
`flag::register` 之后，形状变成：

```
Rust:  flag = Arc<AtomicBool>          ← signal-hook 注册一次（安全 API）
       reactor 每 50ms 读 flag          ← 已有 tokio 任务，不新增线程
JS:    process.on('SIGINT', fn)  →  host op 把 fn 存进一张表
       flag 变 true 时，reactor 逐个调 fn
```

多了一次 50ms 的延迟，但换来的是零 unsafe、零额外线程、以及"信号处理不碰 JS 引擎"
——这三点比 50ms 更重要，因为信号处理里碰 JS 是崩溃的常见来源。

### 5.3 JS / TS 侧的库（问题："有没有现成的 Rust 实现 Node/TS 那套东西"）

这一类单独列，因为问法不同：不是"某个 API 用什么库"，而是"整个引擎/工具链有没有现成的"。
逐个探针跑 `cargo build --offline` 的结果：

| 想要的东西 | 结论 | 影响 |
|---|---|---|
| **JS 引擎** | 本仓用 `rquickjs-core` **0.14.0**（QuickJS-ng）；0.13 起 `ArrayBuffer::as_bytes` 是 `unsafe fn`，本仓用 `pi-extensions-ffi` 孤岛承接（§5.29）。`deno_core 0.412` / `rusty_v8 0.32` / `boa_engine 0.22` 都要 V8 或换引擎 | 引擎这一层不是选择题——QuickJS 已经跑通 921 个测试。V8 路线还会同时毁掉 `wasm32` 与 `forbid(unsafe_code)`，见 §5.6 |
| **TS / JS 转译** | `swc_*` 全家（`ecma_parser` / `codegen` / `transforms_typescript` / `transforms_base` / `visit`）在图里且可编译。`oxc 0.152` 上游存在且更快，但**离线不在图**；`biome` 同理 | `compile.rs` 继续用 SWC。这不是"没有更好的"，是"更好的够不着"，换 `oxc` 要连带换掉 vendored registry 的整条链 |
| **TS 类型检查 / 语言服务** | 没有任何 crate（`tsc` 是 TS 自己的）。本仓只做**擦除**，不做类型检查 | 与 Node 一致：`.ts` 扩展加载时不报类型错 |
| **Node 内建的 Rust 实现** | crates.io 上有 `deno_node 0.197`（119 个 polyfill 文件）与 `napi`，都在 V8 之上；离线都没有。纯名册类 crate（`nodejs-built-in-modules` / `builtin_modules`）离线也没有 | 逐族自己收，这正是 P2 在做的事。`deno_node` 的价值是**架构证据**而不是代码来源：它同样把 Node 自己的 `lib/**` 近乎原样 vendor 成 JS 片段，再把 C++ binding 换成 Rust ops（见 §5.5） |
| **测试断言** | `similar_asserts` / `dissimilar` / `assert_cmd` / `predicates` 都在缓存，但断言的是 **Rust 值**；我们要断言的是 **JS 值经 rquickjs 往返后的行为** | 差分门必须自己驱动 QuickJS 再比对 JSON，`insta` 之类的快照库不解决"跨语言往返"这个问题。这条在 assert 一族上再次被验证：`similar 2.7.0` 离线可用，但它是"给两个 Rust 字符串算 diff"，而这里要的是"Node 的 `myersDiff` 对两串 inspect 结果输出的那一串" |
| **WebSocket** | `tokio-tungstenite` 0.24 + `tungstenite` 可编译（+7 包） | 可选。生态里 `ws` 包确实存在，但 `node:net` 不做 WebSocket；先记着，不主动加 |
| **终端 / ANSI** | `termwiz` 0.23 / `termios` 0.3 / `crossterm` 0.29（已在图）都能编译 | `readline` 的 raw mode 选 `nix::sys::termios`（理由见 §5.2）；渲染归 `pi-tui` |

一句话结论：**JS/TS 这一层没有"换个库"的余地，也不需要**。rquickjs + SWC 已经是这个
组合里最省事的一个（`rquickjs` 的 full crate 也能编译，但它会拉 `loader` 之外的重依赖，
本仓按需开 `futures` / `parallel` / `loader` 三个 feature 更干净）。真正有选择余地的
是下面这些"标准库替代品"，而它们全部已经实测过。

### 5.4 `node:assert` 的分工：比较器留 JS，消息流水线进 Rust（2026-10-02 实测改判）

原计划（§P2 表）写"`deepEqual` / `deepStrictEqual` / `partialDeepStrictEqual`
整体搬进 Rust"。本轮拿 Node v24.16.0 的真实源码与 rquickjs 的真实 API 对了一遍，
**这条被证据否掉**，改为三层分工。

**否掉的理由（可当场复核）**

1. Node 的 `internal/util/comparisons` 是 1,046 行，核心是
   `innerDeepEqual` 的类型分派：原型比较、`Reflect.ownKeys`、
   `getOwnPropertyDescriptor`（判 enumerable / getter / accessor）、
   `Date.getTime` / `RegExp.prototype.source` / `flags` / `lastIndex`、
   `Map` / `Set` 的内建方法、`ArrayBuffer.isView` + 逐字节 `compare`、
   循环引用的 pair memo 表。
2. `rquickjs-core` 0.12.2 的 `Object<'js>` 公开面只有
   `get` / `set` / `remove` / `contains_key` / `keys` / `own_keys(Filter)` /
   `props` / `values` / `get_prototype` / `is_instance_of` / `into_array`。
   **没有** `get_own_property_descriptor`，**没有** `as_map` / `as_set` /
   `as_date` / `as_regexp`，也没有 `Reflect.ownKeys` 的等价物。
3. 于是每个被比较的节点都要"进 JS 拿描述符 → 回 Rust → 再进 JS"。
   一个三层五键的对象大约 40 次 crossing。`builtins/*.rs` 走的是
   `host_node_call` 的 JSON op 表，拿到的是**已经被 JSON 化的值**——
   `Symbol` 身份、`-0` 与 `0`、稀疏数组的 hole、`undefined` 与缺失键、
   `Error` 的 `cause` 环，全部在过桥时就丢了。留在 JS 则一次都不用过桥。

**留下的与搬走的**

| 层 | 归属 | 理由 |
|---|---|---|
| `isDeepEqual` / `isDeepStrictEqual` / `isPartialStrictEqual` | `runtime/assert-module.js`（Rust `include_str!` 拥有） | 判据①活值：一次都不许过桥 |
| `inspectValue` | 复用 `__pi_virtual_modules["node:util"].inspect` | 判据②③：读任意属性 + 渲染文本 |
| `AssertionError` / `CallTracker` / `Assert` / 22 个导出 | `runtime/assert-module.js` | 类主体，且要挂活值 `actual` / `expected` |
| Myers diff + `printMyersDiff` / `printSimpleMyersDiff` / `createErrDiff` / `getStackedDiff` / `getColoredMyersDiff` / `readableOperator` | `builtins/assert.rs` 的 `mod diff` | 纯字符串进、纯字符串出——正好是 op 桥的形状，10 个单元测试已过 |

**op 的形状**（Rust 看不到属性，所以参数必须先在 JS 侧摊平）

```rust
// host.rs 的 op 分支：assert.errDiff
// 8 个位置参数，全部是标量或已经 inspect 过的字符串
operator, actual, expected,
actualKind:  "object" | "string" | "other",
expectedKind: 同,
customMessage: Option<&str>,
diffType: "simple" | "full",
hasColors: bool,
// → 一串：Node 的 generated message
```

**判据③在这里不成立，理由要写下来**：`util.diff` 留 JS 是因为它返回
UTF-16 码元数组，会带孤立代理；而 `util.inspect` **不会**——Node 的
inspect 把孤立代理渲染成 `\ud800` 这样的转义文本（实测
`util.inspect("\uD800") === "'\\ud800'"`），过桥拿到的是干净文本。
这正是"同一个模块里两半命运不同"的原因。

**差分门（已绿）**：`tests/fixtures/assert_probe.mjs` 在 host 与
Node v24.16.0 两边各跑一遍，录 `assert_node.json` = **1,652 叶 / 9 组**
（shape / deepStrictEqual / deepEqual / partialDeepStrictEqual / shallow /
throws / rejects / doesNotThrow / argErrors），`tests/assert_module.rs`
逐叶比对。门是从 **283 处**起步、分两轮收敛到 **0 处未登记分歧**的，下面
这一串就是它抓出来的真实 bug（现在全部关闭，留着是因为它就是"先红后绿"
这套做法值不值得的证据）：

- `shape`：`CallTracker` / `Assert` 缺失；`keys.length` 20、`strictKeys.length` 19
  （Node 22 口径）；`defaultSelf` 应为 `false`（ESM namespace 的 `default`
  不是自己）。
- `partialDeepStrictEqual` 整个不存在。
- **消息格式完全不是 Node 的**：prelude 用 `expected: X / actual: Y`，
  Node 用 `Expected values to be strictly deep-equal:\n+ actual - expected\n\n<unified diff>`。
- `throws` 失败时 `actual` / `expected` / `operator` 没挂上；`generatedMessage`
  该 `false` 时是 `true`。
- `doesNotThrow`：`Got unwanted exception.\n\n  message: 'boom'` vs Node 的
  `Got unwanted exception.\nActual message: "boom"`。
- 校验消息用反引号 vs Node 的双引号。
- **循环引用**：同构自环应判 EQ，prelude 判 NEQ。
- **symbol 键**被丢弃。**稀疏数组**：`new Array(3)` vs `[,,]` 应 EQ、
  `[1,,3]` vs `[1,undefined,3]` 应 NEQ。`Error` / `Map` / `Set` / boxed
  primitive / `ArrayBuffer` 各有独立条目（注意 Node 的 known quirk：
  `Map([[a,1]])` vs `Map([[a,2]])` 判 **EQ**，它根本不比 Map 内容）。

**收敛结果**：0 处未登记分歧。剩下 3 条路径由 `ACCEPTED_DIVERGENCES`
登记，而且登记的是**规则**不是白名单——`assert_divergence_is_documented`
会逐条断言"差异还是文档里描述的那一处"，集合还用等号比对，所以规则失效或
新增分歧都会让门变红。两条规则都是引擎边界：V8 的 `stack` 帧文本
（`file:///…:153:6` + 4 帧内部帧）QuickJS 给不出，它只给一帧
`<anonymous>`；`assert.ok(false)` 无消息时 Node 打印**调用点源码**
（`assert.ok(false)`），QuickJS 不暴露调用点源码，本机回落到 Node 自己在
查不到源码时用的那句话 `false == true`。

第二轮另外关掉了两个 **`util.inspect` 的真实 bug**（它们同时影响
`console.log`，不只是 assert）：稀疏数组的连续 hole 现在合并成
`<3 empty items>`（Node 的 `formatArray` → `formatSpecialArray` 两段式），
以及 `Error` 的 inspect 现在认 `instanceof`（`AssertionError` 比较两个
Error 时会把它们拷成原型是 `Error.prototype` 的普通对象，
`Object.prototype.toString` 对那种对象返回 `[object Object]`，旧分支因此
打 `Error {}`，Node 打 `[Error: x]`）。还顺手补了 `expectedTypesText` 的
单类分支（`must be or an instance of RegExp` → `must be an instance of
RegExp`）。

探针本身踩过两个坑，值得记下来：`cap` 是同步 try/catch，给 async 函数用会
把 pending promise 包成 `{ok:true, value:<promise>}`，外层 `await` 等的是
那个包装对象而不是里面的 promise → unhandled rejection 打崩进程（所以另要
一个 `capAsync`）；而且 `JSON.stringify` 一个还没 settle 的 promise 渲染成
`{}`，**静默录成空对象**——递归 `await` 整棵树的 `deepResolve` 是必需的，
不是锦上添花。

### 5.5 全网库检索（第二轮，2026-10-02）：三条判据 + 离线/在线分表

> **第三轮更正（2026-10-02，见 §5.6）**：本节把判据②写成"本机离线够得着"，
> 于是把"镜像缓存里没有"记成了"上游没有 / 是缺口"。第三轮实测 `cargo` 配的
> `ustc` 镜像**网络可达**，本节 B 表里的库全部一次 `cargo add` + `cargo fetch`
> 成功。"离线"只描述缓存状态，不描述可行性。

"能复用库就不要自己实现"要能落地，得先把"能"字拆成三个互不相同的判据，
因为过去几轮的误判全部出在把第①条当成了第②条：

1. **上游存在吗**——`https://crates.io/api/v1/crates/<name>` 有 `max_version`。
2. **本机离线够得着吗**——在 `/tmp` 的探针工程里跑 `cargo metadata --offline`，
   连索引（`~/.cargo/registry/index/…/.cache`）带 `.crate` 缓存（1,183 个
   `.crate`）一起查，`--offline` 说解析不了就是解析不了。
3. **本仓允许用吗**——`pi-extensions` 是 `#![forbid(unsafe_code)]`，同一族库里
   往往只有一部分 API 可达（§5.2）。第①条成立、第②条成立、第③条不成立的
   库，比"根本没有这个库"更需要写下来。

#### A. 离线可用（`cargo metadata --offline` 通过）——已采纳或已排期

| 库 | 离线版本 | 用在哪 / 拟用在哪 |
|---|---|---|
| `regex` | 1.13.1 | `util.stripVT` 的 VT/OSC 模式、`MIMEType` |
| `encoding_rs` `base64` `hex` | 0.8.35 / 0.22 / 0.4 | WHATWG 编解码、Node 的两种字节渲染 |
| `flate2` `crc32fast` `zstd` | — | `node:zlib` |
| `sha1` `sha2` `hmac` `md-5` | — | `node:crypto` |
| `ipnet` | 2.12.2 | `BlockList.addSubnet` |
| `icu_segmenter` | 2.3.0 | `Intl.Segmenter`（UAX #29）；`unicode-segmentation` 仍在图，但只服务 `pi-tui` |
| `nix`（`signal`，本机还有 0.28/0.31） | 0.29.0 | `process.kill`；`#![forbid(unsafe_code)]` 下唯一安全的 `kill(2)` |
| `walkdir` | 2.5.0 | 扩展目录遍历（已在图） |
| `reqwest` | 0.12.28 | `fetch`，与 provider 共用 TLS/代理策略 |
| `swc_*` | 26 / 29 / 32 / 45 / 49 / 55 | TS/JS → ESM 擦除 |
| `wasmtime` | 22.0 | `.wasm` 扩展 |
| `blake3` | 1.8.x | 新发现：`#![forbid(unsafe_code)]` 下可用，可补 `crypto.createHash("blake3")` 这类非 Node 算法（**不是** Node 内建，暂不加） |
| `glob` | 0.3.4 | 比 `globset` 轻的备用路径；`fs.glob` 仍选 `globset`（Node 的匹配集更接近它） |
| `event-listener` | 5.x | 新发现：`EventEmitter` 的唤醒记账可以用它替代自建 wait/notify |
| `tokio-stream` | 0.1.x | 新发现：`node:stream` 的 `Readable.from(asyncIterable)` 有现成适配 |
| `unicode-linebreak` / `unicode-display-width` / `unicode-truncate` | 0.1.5 / 0.3.0 / 2.0.1 | 新发现：`inspect` 的换行仍是照抄 Node（§5.1 刻意不复用表），但 `pi-tui` 与 SDK 组件的宽度截断可以用它们 |
| `similar` | **2.7.0** | 离线可用（不是"仅在缓存"）。仍**不**用于 `util.diff`：见刻意不复用表 |
| `imara-diff` | 0.1.8 | 离线可用，`Myers` 的高性能实现（helix / gitoxide 在用）。同样**不**用于 `node:assert`：Node 输出的是它自己那份 `Int32Array` Myers 的逐行结果，换实现就等于换输出 |
| `textwrap` `ropey` `pretty_assertions` `diff` `strsim` | 0.16.2 / 1.6.1 / 1.4.1 / 0.1.13 / 0.11 | 离线可用；分别为"`inspect` 换行"（不用）、"Editor 数据通路"（可用）、"Rust 值断言"（不用）、"字符串 diff"（不用）、"编辑距离"（不用）的候选 |
| `os_pipe` `wait-timeout` `filetime` `memmap2` `globset` `ignore` | 1.2.3 / 0.2.1 / 0.2.29 / 0.9.11 / 0.4.20 / 0.4.33 | `child_process` / `fs` / `module` 的 P2-B..D 排期（§5.1） |
| `num_cpus` `home` | 1.17 / 0.5.x | `process` 族：`availableParallelism()` 与 `homedir()` 的第二个来源（`os` 已自建，这里是兜底） |
| `termios` | 0.3.3 | 能编译但 API 更差；见 §5.2，仍选 `nix::sys::termios` |

#### B. 上游存在、离线够不着——缺口，不是"没有库"

| 库 | 上游最新（crates.io） | 下载量 | 离线失败点 | 影响 |
|---|---|---:|---|---|
| `notify` | 8.2.0（9.0.0-rc.5） | 1.63 亿 | 索引里没有 `no/ti/notify` | `fs.watch` 记为边界 |
| `oxc` / `oxc_parser` / `oxc_semantic` | 0.152.0 | 160 万 / 781 万 | 索引里没有 | 转译继续用 SWC |
| `icu_plurals` `icu_decimal` `fixed_decimal` `intl-memoizer` `icu_locid` | `icu` 2.x（ICU4X 改名） | — | 索引里没有 | `Intl` 英文限定 |
| `sysinfo` | 0.39.6 | 2.13 亿 | `failed to download ntapi 0.4.3`（默认 feature 拉 Windows 后端） | `process.memoryUsage` 走 `nix::resource` |
| `portable-pty` | 0.9.0 | — | `failed to download shared_library 0.1.9` | readline 不需要 pty |
| `duct` `rustyline` `reedline` `chardetng` `dirs` `whoami` `sourcemap` `wax` `brotli` `tungstenite` `rquickjs 0.14.0` | 各自都有 | — | 索引缺 / 传递依赖缺 | 逐个替代或记为边界 |
| `deno_core` / `deno_node` / `napi` / `boa_engine` / `rusty_v8` | 0.412 / 0.197 / 3.14 / 0.22 / 0.32 | 800 万+ | 索引里没有 | 见下：这是**架构证据**，不是候选依赖 |
| `nodejs-built-in-modules` / `builtin_modules` | 1.0.0 / 0.2.0 | 148 万 / 3 千 | 索引里没有 | 名册类 crate；我们已经在 Rust 里手写导出表并加一致性门禁，够用 |

#### C. 离线可用但刻意不用（理由比"没有库"重要）

| 候选 | 为什么不 |
|---|---|
| `url` / `idna` / `percent-encoding` 做 `node:url` | 实测三处与 Node 不同（转义集合、`file://host/…`、相对解析）。规范一致 ≠ 行为一致 |
| `similar` / `imara-diff` 做 `util.diff` 与 `assert` 的 diff | Node 的 `diff` **就是** `myersDiff` 的输出形状；两个实现都能算"最小编辑"，但 hunk 边界与行标记不同 |
| `textwrap` 做 `inspect` 换行 | Node 的换行由 `isBelowBreakLength` 的"条目数算两次 + `start` 里那个 `+ 10`"决定，数组还要走 `groupArrayElements` |
| `jsonschema` 做 `typebox` 校验 | 生态要的是 `typebox` 自己的 `TypeBoxError` 与 `path` |
| `similar` / `diff` / `strsim` 做 SDK 的 `fuzzyMatch` | pi 的打分是"连续命中 + 词边界 + 前缀"模型，不是编辑距离；排序就是用户看到的列表顺序 |
| `ropey` 替换 prelude 的字符串拼接 | 只解决"别反复搬内存"，不解决"怎么断行" |
| `sysinfo` / `procfs` 即使够得着 | `forbid(unsafe_code)` 下 `nix::resource` 是唯一全程安全的路径，而 `getrusage` 恰好是 `memoryUsage` 的权威来源 |

#### D. 结论：JS/TS 这一层没有"换个库"的余地

`deno_node`（Deno 的 `ext/node`）是这个结论最强的外部证据：它同样**把 Node
自己的 `lib/**` 近乎原样 vendor 成 JS 片段**（119 个 polyfill 条目，含
`assert.ts` / `assert` / `async_hooks.ts` / `buffer.ts` / `child_process.ts`），
再把 C++ binding 换成 Rust ops，用 `deno_core::extension!` 把两者装到一起。
换句话说，"Rust 拥有算法与表、JS 片段保留 Node 的形状"不是本仓的妥协，而是
这条路上唯一被验证过的分工。区别只有引擎：Deno 用 V8，本仓用 QuickJS——
那是离线与 `wasm32` 约束下的选择，不是设计分歧。

真正还有选择余地的是**标准库替代品**（A 表与 B 表），而它们每一个都已经
在探针里跑过 `--offline`，A 表是可直接加的，B 表是必须写进边界的。

### 5.6 全网库检索（第三轮，2026-10-02）：网络可达重测 + rquickjs 能力盘点

第三轮把上一轮记成"离线够不着"的候选全部重测了一遍。探针在 `/tmp/probe-net2`
（`cargo add` 后 `cargo fetch`，registry 是 `ustc` 镜像），**15 个候选一次拉齐、
零失败、零版本冲突**：`notify 8.2.0`、`icu_plurals` / `icu_decimal` /
`icu_datetime` / `icu_segmenter` 2.3.0、`fixed_decimal 0.7.2`、`portable-pty 0.9.0`、
`chardetng 1.0.0`、`dirs 7.0.0`、`whoami 2.1.3`、`sourcemap 9.3.2`、`wax 0.7.0`、
`brotli 9.0.0`、`nucleo 0.5.0`、`flume 0.12.0`、`oxc_parser 0.152.0`。

所以判据②改成"本机能取到"（缓存命中 **或** 网络 fetch 成功），真正的边界只剩
判据③（本仓约束）与纪律④（形状）：

| 阻塞点 | 事实 | 影响 |
|---|---|---|
| MSRV | 本机 toolchain 1.95.0；`oxc_parser 0.152` 要 1.96.0 | 转译继续 `swc_*`；`sysinfo 0.39.6` 要 1.95，恰好可用 |
| `#![forbid(unsafe_code)]` | `rquickjs 0.13.0` 把 `TypedArray::as_bytes` / `ArrayBuffer::as_bytes` 改成 `unsafe fn`（issue #736 安全修复） | **已解决（§5.29）**：字节读取移入 `crates/pi-extensions-ffi`（唯一 unsafe 孤岛，3 个安全函数），`pi-extensions` 的 `forbid` 保留。0.12.2 → 0.14.0 只有 2 处编译错误 |
| 依赖形态 | `rquickjs-core` 不 re-export 过程宏；`#[rquickjs::module]` / `embed!` 要 `rquickjs` facade + `macro` | 要用宏得换依赖形态，单开一个提交 |
| 形状 | `icu_*`（数据）、`notify`（事件源）可复用，但 ECMA-402 / `fs.watch` 的对外形状是 V8 / Node 定的 | 数据与事件源进 Rust，形状自建 + 差分门 |

**rquickjs 0.12.2 已有但未用足的能力**（源码核对 `rquickjs-core/src/loader/`）：

- `loader::{Bundle, BuiltinLoader, Resolver}` —— `loader` feature 已开，内建模块的
  解析/装载可以交给引擎，本仓现在这套自建 resolver 可以只保留路径部分。
- `module::{ModuleDef, Declarations, Exports}` —— 数据表类导出（常量、errno、
  信号名）可以由 Rust 声明成原生模块，省掉 `install_script` 里手写的属性描述符。
- `rquickjs-macro 0.12.2` 确有 `#[rquickjs::module]`（`src/lib.rs:582`）与
  `embed!`（`src/lib.rs:754`），但只有 `rquickjs` facade 会 re-export。
- `rquickjs 0.14.0` 的新增项（`intrinsic::DOMException`、`Exception::throw_dom`、
  wasm32 支持）受 0.13 的 `unsafe` 变更挡住，暂不可用。

**参照实现（只读源码，不进依赖）**：

- `awslabs/llrt`（Apache-2.0，QuickJS + Rust node builtins）：`llrt_fs` /
  `llrt_child_process` / `llrt_stream` / `llrt_events` / `llrt_timers` /
  `llrt_process` / `llrt_modules` / `llrt_crypto` / `llrt_dns` / `llrt_tty` /
  `llrt_intl` / `llrt_buffer` / `llrt_path` / `llrt_encoding` / `llrt_compression`
  与本仓剩余 10 族逐族对应。它的 `API.md` 兼容矩阵可直接当差分清单。不引依赖的
  原因：只有 `-beta` 预发布、且绑 `rquickjs ^0.11`（两份 QuickJS 不能共存）。
- `ferrijs` / `ferrijs-std 0.5.0`：QuickJS 上的 Node + web stdlib（WHATWG Streams /
  Events / Abort / crypto）。单人维护、发布不足一个月、绑 `rquickjs 0.13`，
  高风险，只值得一次 spike。
- `deno_node`：架构证据（§5.5 D）。

### 5.7 第四轮：crates.io 实况、生态语料排序与 `fs` 落地（2026-10-02）

**A. 库检索这次是"全量 + 可复算"。** 对 149 个候选直接打
`crates.io/api/v1/crates/<name>`（148 个 200；唯一 404 是 `import-maps`，那是
仓库名不是 crate 名），再对关键族查 `~/.cargo/registry/cache`（1,291 个
`.crate`）。结论分两层，逐条表在 `docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.6：

- **已在本地缓存**：`notify 8.2.0` + `notify-types 2.1.0` + `inotify 0.11.5`、
  `globset 0.4.20`、`filetime 0.2.29`、`icu_* 2.3.0` 全套数据、`ropey 1.6.1`、
  `wax 0.7.0`、`ignore 0.4.33`、`memmap2 0.9.11`、`tempfile 3.27.0`、
  `wait-timeout 0.2.1`、`os_pipe 1.2.3`、`portable-pty 0.9.0`、`signal-hook 0.4.4`。
  也就是说 `fs.watch`（第三轮还写"可 fetch 但不在缓存"）的事件源现在**离线也
  够得着**；根 `Cargo.toml` 里那条没人用的 `notify = "6.1"` 应改 `=8.2.0`。
- **要联网取一次**：`tiny_http 0.12`、`httparse 1.10.1`、`rustyline 18`、
  `shared_child 1.1.2`、`wasmi 2.0.0`、`tungstenite 0.30`。
- **MSRV 已经漂了**：`sysinfo 0.39.6`（1.95）、`globset 0.4.20` / `icu_* 2.3` /
  `notify 8.2`（1.88）、`unicode-segmentation 1.13.3`（1.85）都高于 workspace
  声明的 `rust-version = "1.85"`，而 `rust-toolchain.toml` 是 1.95。这个数字
  该跟着改；不改的话，它就是一条没人验证过的声明。
- **`oxc_resolver 11.24.3`（MSRV 1.95）本轮可用**——它和第三轮被判死的
  `oxc_parser 0.152`（1.96）不是同一个包，npm 忠实解析仍有备选。

**B. 优先级第一次由生态语料决定，而不是由 prelude 行数决定。** 对 299 个 npm
包统计 `require`/`import`/`import()`（裸名与 `node:` 双拼写都算）：

```
path 933  fs 874  crypto 316  os 197  child_process 159  url 127  stream 98
util 82  assert 81  http 80  net 73  buffer 60  module 51  worker_threads 39
events 36  process 28  async_hooks 28  zlib 20  readline 14  tls 11
string_decoder 10  https 9  vm 8  dns 5  querystring 4  timers 1
```

前 12 位里 12 个已由 Rust 拥有（本轮补齐 `fs`）。剩下的顺序因此是
`child_process` → `stream` → `http` → `module` → `worker_threads` → `events`
→ `async_hooks` → `readline` → `timers`，而不是按 prelude 里的行数从大到小。

`http` 是这张表里唯一的"未接但已被第一方扩展在用"：`pi-mcp-adapter/dist/
mcp-callback-server.js`（440 行）用 `createServer` 起 OAuth 回调服务器，只用到
`createServer` / `listen(port,host,cb)` / `close(cb)` / `unref()` / `req.url` /
`req.headers` / `res.writeHead` / `res.end` 八个名字。这八个名字就是
`node:http` 的第一交付集，载体选 `tiny_http 0.12`（同步、线程/连接，面最小），
不是 `hyper`（async 生命周期与本仓 `host_node_call` 的同步模型要额外对齐）。

`worker_threads` 没有可复用的 crate：正确做法是 rquickjs 自己的
`AsyncRuntime` + `Runtime::spawn`（`parallel` feature 已开）起第二个 QuickJS
runtime，再用 `MessagePort` 形状连线——引擎能力，不是库。

**C. rquickjs 0.12.2 的能力本轮按源码核实**（`~/.cargo/registry/src/*/
rquickjs-core-0.12.2/src/`）：`Module::declare_def` + `ModuleDef`
（`value/module.rs:281`）、`loader::BuiltinLoader`、`Bundle` + `HasByteCode` +
`WriteOptions`、`Class`/`Trace`/`JsLifetime` 都在；而 `as_map` / `as_set` /
`as_date` / `as_regexp` / `get_own_property_descriptor` 仍然**没有**，这就是
`assert` 比较器与 `fs` 的 `ReadStream`/`WriteStream` 类壳留在 JS 片段的唯一
理由。`rquickjs` 0.12.2 只是薄壳 crate（`pub use rquickjs_core::*`），换成
`rquickjs` + `macro` feature 是独立提交，不阻塞任何族。

**D. `fs` 落地记录（本轮唯一的代码变更）。**

- 新增 `src/runtime/builtins/fs.rs`：`MODULE`（`node:fs`/`fs`）+ `PROMISES_MODULE`
  （`node:fs/promises`/`fs/promises`）两个 `VirtualModule` 共用同一份
  `include_str!("../../../runtime/fs-module.js")`，与 `node:assert` /
  `node:assert/strict` 的既有模式一致——两个 specifier 注册两遍是为了让
  boot 对 **每个** specifier 都做导出表比对。
- 片段从 prelude 原样搬出（727 行 → 文件 738 行），只改三处：
  `BufferCtor` 与新增的 `Emitter` 改成从 `globalThis.__pi_virtual_modules`
  读（片段是独立 `eval` 的脚本，依赖 prelude 的词法绑定是隐式契约），末尾补上
  四个 `__pi_virtual_modules[...] = ...` 注册。行为零变化。
- 导出清单：`node:fs` 35 名、`node:fs/promises` 14 名，都是搬走前 prelude 的
  同一份子集，没有借搬家顺手增删。
- prelude 删除 727 行（`__pi_buffer_to_base64` / `__pi_file_payload` /
  `__pi_fs_module` 与两条注册行），10,190 → **9,463 行**；
  `__pi_buffer_ctor` 仍被 `child_process` / `stream` / `readline` 使用，保留。
- 验证：`cargo check -p pi-extensions --offline --all-targets` 0 error；
  `cargo test -p pi-extensions --offline --no-fail-fast` **925 通过 / 0 失败**
  （50 suite，+4 个新单元测试）；`node --check` 过片段与 prelude；ANSI 架构图
  所有框线 104 列校验为 0 错。
- 仍未做（P2-C2）：`fs.globSync`、`fs.utimesSync`、`fs.constants` 全表、
  `fs.chmod`/`mkdtemp`/`open`/真实 fd 一族、`fs.watch`。`globset` 与 `filetime`
  已在 `Cargo.toml` 里 pin 好，只等接线。

### 5.8 第五轮：`fs` 原生面与 `child_process` 落地 + 全量 MSRV 复核（2026-10-02）

**A. 这一轮的库检索换了问法：不查"有没有"，只查"装不装得下"。** 对 40 个剩余
候选逐个打 `https://crates.io/api/v1/crates/<name>`，同时取 `max_stable_version`
与**该版本的 `rust_version`**（第四轮只取版本号）。逐条表在
`docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.7；结论是**唯一超过本机 1.95 的是
`oxc_parser 0.152`（1.96）**，`reedline 0.52.0` 正好等于 1.95，两者都不在
产品路径上。顺带修正第四轮的一个错记：`notify 8.2.0` 的 MSRV 是 **1.77**，
不是 1.88（1.88 是 `globset` / `ignore` / `icu_*` / `encoding_rs 0.8.42`）。

**B. `fs` 原生面（P2-C2）落地。** 五个新 op 进 `src/host.rs` 的 op 表，各带
capability 门，模块对象仍是 `runtime/fs-module.js` 这一份片段：

| op | capability | 库 | 关键实现点 |
|---|---|---|---|
| `fs.glob` | `FsRead` | `globset 0.4.20` + `walkdir` | 模式取字面前缀做 walk 根，再经 `FsConnector::resolve` 做作用域检查；`node_arg` 同时接受 string 与数组 |
| `fs.chmod` | `FsWrite` | `std::fs::set_permissions` | 范围 `0..=0o7777`（Node 的 `parseFileMode` 口径） |
| `fs.utimes` | `FsWrite` | `filetime 0.2.29` | `node_arg_f64` → `unix_seconds()` 处理负时间戳 |
| `fs.mkdtemp` | `FsWrite` | `tempfile 3.27.0`（`Builder::permissions`） | `tempdir_in` + 0700 + `keep()` |
| `fs.constants` | `None` | `nix 0.29` 的 `libc` | 55 个键由平台读出，不手抄 |

导出表从 35 → **43**（`node:fs`）、14 → **18**（`node:fs/promises`），
`fs-module.js` 727 → **820 行**。`fs.constants` 的 macOS 值录进
`tests/fixtures/fs_constants_node.json`，测试 `the_constants_table_matches_nodes_recording`
按 Node v24.16.0 的实况逐键比对——Linux 要另一份录制，不是放宽断言。

差分测试 `node_fs_native_surface_matches_node` 把 Node v24.16.0 的实测值写死：
mode `600`/`640`、mtime `1577934245000`、mkdtemp mode `700`、`globSync("**/*.js")`
→ `["a.js","sub/c.js"]`（`.hidden/e.js` 被 dot 规则排除）、`withFileTypes` →
`[{name,parentPath}]`、brace 模式、`constantsOk`（55 键）、6 个 `typeof`。

**这轮把四处"看起来一样"的行为差异钉了出来**（都靠 Node 实测，不靠推理）：

1. `mkdtempSync` 返回的是**调用方自己拼写的路径**（`/var/...` 不是
   `/private/var/...`），因为 `uv_fs_mkdtemp` 是把随机后缀拼在字符串上；
   顺带修正了前缀以分隔符结尾时的父子切分（`/tmp/foo/` 的 name 是空串，
   不是 `foo`）。
2. `tempdir_in` 默认按 umask 建目录（实测 755），Node 用的是 0700，所以必须
   `Builder::permissions(0o700)`。
3. 相对模式的 `globSync` 结果必须相对调用方的 `cwd` 拼写；宿主解析过的
   walk 根（`/private/var/...`）与调用方的 `cwd`（`/var/...`）差一次
   `strip_prefix`，不处理就整批退化成绝对路径。
4. `withFileTypes` 的 `parentPath` 在 Node 是**绝对目录**（同一拼写），
   不是 `"."`；片段里的 `toPathObject` 因此先锚定 `cwd` 再切分。

`fs.watch` 仍未接（`notify 8.2` 已在本地缓存），是 `fs` 族唯一的剩余面。

**C. `child_process`（P2-D 第一刀）落地。** prelude 第 3,657–4,356 行整段
（705 行）搬成 `runtime/child_process-module.js`，只改三处：`BufferCtor` 与
新增的 `Emitter` 从 `globalThis.__pi_virtual_modules` 读（片段是独立 `eval`，
不能依赖 prelude 的词法绑定），末尾补 `node:child_process` / `child_process`
两条注册。新增 `src/runtime/builtins/child_process.rs`：8 个导出
（`exec` / `execFile` / `execSync` / `execFileSync` / `spawn` / `spawnSync` /
`ChildProcess` / `fork`），4 个单元测试，`fork` 是具名抛错（Node 的 `fork` 要
worker 层，与 `worker_threads` 一起做）。行为层仍是宿主的 `host_child_read` /
`host_child_wait`；`os_pipe` / `wait-timeout` / `shared_child` 是下一刀
（真双向管道与 per-signal kill）的备选。

**D. 顺手修掉一个会在 boot 期炸掉所有扩展的缺陷**：`fs.rs` 的 `EXPORTS`
把四个新名字写了两遍（43 → 51），而 boot 是**集合比对**，所以第一次全量测试
481 + 449 个用例全红。集合比对是对的，重复项是错的——修法是删掉重复，
不是放宽比对。

**E. 验证**：`cargo test -p pi-extensions --offline --no-fail-fast`
**930 通过 / 0 失败**（50 suite，+5 个新测试）；`python3
scripts/extension_module_coverage.py --check .` 基线 28 / 实测 28；ANSI 架构图
（`docs/ARCHITECTURE_PI_EXT_RUST.ansi.txt`）全部框线 104 列校验 0 错，L2 已
改 15 族。

### 5.9 第六轮：`node:*` 收尾（7 族一次搬完，2026-10-02）

**A. 搬了什么。** 一次把 prelude 里剩下的 7 族搬成 Rust 拥有的片段，`node:*`
计数到此归零：

| 族 | 片段 | 行数 | 导出 |
|---|---|---|---|
| `node:events` | `runtime/events-module.js` | 450 | 5（`EventEmitter` / `once` / `on` / `getEventListeners` / `addAbortListener`） |
| `node:stream` / `node:stream/promises` | `runtime/stream-module.js` | 1204 | 12（6 个类名 + `pipeline` / `finished` 实现 + `addAbortSignal` 具名抛错 + 3 个谓词）；子路径复用同一片段再发 `pipeline` / `finished` |
| `node:readline` | `runtime/readline-module.js` | 275 | 2 |
| `node:module` | `runtime/module-module.js` | 120 | 4 |
| `node:timers` / `node:timers/promises` | `runtime/timers-module.js` | 60 | 7 / 2 |
| `node:async_hooks` | `runtime/async_hooks-module.js` | 70 | 1 |

`node:readline` 与 `node:module` 在上一轮已经完成（本轮的 module 只是补齐
记录）。prelude 8,763 → **6,996 行**。

**B. 两个教训，都写进了代码。**

1. **prelude 的顶层 `const` 是全局词法绑定，后来的 `eval` 看得见**。这不是
   理论：`runtime/util-module.js` 与 `assert-module.js` 都读
   `__pi_buffer_ctor`，而它是 prelude 里的一个 `const`。第一版把这段 Proxy
   删了，`node:util` 立刻在 install 时报 `__pi_buffer_ctor is not defined`，
   全量测试红成一片。结论有两条：片段"不得依赖 prelude 词法绑定"这条纪律
   有**既存例外**（util / assert 读 `__pi_buffer_ctor`，它是 Proxy，
   行为等价，已记录）；搬一个模块前必须 `grep` 它在 prelude 之外的所有引用，
   而不是只看它自己那一节。
2. **registry 的安装顺序是契约**。`events` 必须在 `stream` / `readline` /
   `fs` / `child_process` **之前**安装，因为这四个片段的顶层就写着
   `globalThis.__pi_virtual_modules["node:events"].EventEmitter`。`mod.rs`
   的注释现在把这条顺序写成了理由，而不是注释一句"顺序即安装顺序"。

**C. 验证**：`cargo test -p pi-extensions --offline --no-fail-fast`
**948 通过 / 0 失败**（50 suite）；`python3
scripts/extension_module_coverage.py --check .` 基线 28 / 实测 28；ANSI 架构图
（`docs/ARCHITECTURE_PI_EXT_RUST.ansi.txt`）全部框线 104 列校验 0 错，L2 已改
23 族、L3 列出 12 个片段。

**D. `node:*` 之后**：剩下的 prelude 是 P3（SDK + autocomplete 2,625 行 +
pi API 3,094 行）与 P4（Web + fetch 323 / Intl 955）。按生态语料，P4a
`node:http`（80 次 import，第一方 `pi-mcp-adapter` 的 OAuth 回调 server 只用
8 个名字，选 `tiny_http 0.12`）与 P3 的 SDK 命名空间表可以并行；`worker_threads`
（39 次）是引擎能力（rquickjs `AsyncRuntime` + `Runtime::spawn`），排在两者之后。

### 5.10 第七轮：全网库检索、rquickjs 能力复核与八维兼容面分析（2026-10-02）

本轮不改代码，交付的是"下一步怎么走"的完整依据；结论全部落在
`docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.8 与 §3.5，这里只记事实与顺序。

**A. 三条实测探针。**

| 探针 | 做法 | 结果 |
|---|---|---|
| P1 版本 | 150 个候选打 `crates.io/api/v1/crates/<name>` | 全部 200，无"上游没有"的候选 |
| P2 MSRV | 105 个目标版本取 `rust_version`，比本机 1.95.0 | 只有 `oxc_parser 0.152`(1.96) 与 `reedline 0.52.0`(1.95 边界) 越线，都不在产品路径 |
| P3 缓存 | scratch crate `cargo fetch`（`ustc` 镜像） | `tiny_http 0.12.0` + `httparse 1.10.1` + `chunked_transfer 1.5.0` 落缓存 |

P3 的意义：第四章记的"`tiny_http` 未命中缓存"这一条消失，P4a `node:http`
从"要联网 + 要选型"降到"只差写 host op + 片段 + 差分"。`httparse 1.10.1`
本来就在 `Cargo.lock`（hyper 的传递依赖）。

**B. rquickjs 0.14 变更复核（"能不能升"的完整答案）。** 读 `CHANGELOG.md`：

- 0.13.0（breaking）：`TypedArray::as_bytes` / `ArrayBuffer::as_bytes` /
  `as_slice` 变 `unsafe fn`，删除 `AsRef<[T]>` 安全 impl（修 #736 的 UB）。
  `#![forbid(unsafe_code)]` 挡住 —— 这是升级的唯一挡路石。
- 0.14.0（2026-09-17，MSRV 1.87）：新增 `DOMException` intrinsic
  （`PredefinedAtom::DOMException` / `intrinsic::DOMException` /
  `Exception::throw_dom`），修了 `Ctx::execute_pending_job` 吞异常与
  `Object::instance_of` 留挂起异常，支持 wasm32-unknown-unknown。
- 出路是本仓已用过的 **vendored patch**：`[patch.crates-io]` 现在挂
  `vendor/cpufeatures`，第五轮之前挂过 `vendor/rquickjs-core`
  （0.9.0 的 `WithFuture::poll` double-drop）。重新 vendor 0.14 并把
  `as_bytes` 包成安全 API，unsafe 只留在 vendored crate 内，本仓纪律不破。
  记为 **P0''**，独立提交，不阻塞 P3 / P4。

**C. 复用 rquickjs 能力的最佳方式。** 四个引擎原语今天就能用（`futures` /
`parallel` / `loader` 三 feature 已开）：`ModuleDef` + `Module::evaluate_def`
（数据表族改原生模块）、`BuiltinResolver` / `BuiltinLoader`（虚拟模块查表）、
`Bundle` + `WriteOptions`（片段改预编译字节码）、`AsyncRuntime` +
`ContextBuilder::build_async` + `Ctx::spawn`（`worker_threads` 的独立 runtime
并发）。唯一缺的是活值反射（无 `as_map` / `as_set` / `as_date` /
`get_own_property_descriptor`），这正是 `assert` 比较器留在 JS 片段的理由。

**D. 八维兼容面。** 把"完全兼容 pi 生态"拆成八条（源形态 / 模块解析 / 值语义 /
事件循环 / 权限 / 错误栈 / 全局量 / 生命周期），前四条"能跑"已全部有实现与门禁，
后四条"像 Node"的缺口集中在事件循环（`worker_threads`）、错误栈
（`DOMException`，P0'' 可解）与全局量（`WebSocket` / `dns`）。逐维度表在
`PLUGIN_ECOSYSTEM_LIB_MAP.md` §3.5。

**E. 剩余面的选型映射（能库就库；无库的写清为什么）**

| 面 | 决定 | 状态 |
|---|---|---|
| P4a `node:http` server | `tiny_http 0.12` + `httparse` | 依赖已缓存，可开工 |
| zlib Brotli | `brotli 9.0.0` | 依赖已缓存 |
| `fs.watch` | `notify 8.2.0`（workspace 现在写 `notify = "6.1"`，要 bump） | 依赖已缓存；事件折叠自建 |
| P2-G `worker_threads` | rquickjs `AsyncRuntime` + `Ctx::spawn` | 引擎能力，无新 crate |
| P3 SDK 命名空间表 | 无 crate | Rust 常量表 + 指纹门禁 |
| P4b Web/Intl | `icu_* 2.3` + `icu_provider_blob` / `tungstenite 0.30` / `hickory-resolver 0.26` / `rustls 0.23` | 数据可复用，形状自建 |
| P0'' rquickjs 升级 | vendored patch | 独立提交 |

**F. 验证与进度。** 本轮无代码变更，`cargo test -p pi-extensions --offline
--no-fail-fast` 复跑仍为 **948 通过 / 0 失败**（50 suite）；进度口径不变
（阶段等权 55% / 工作量加权 65% / §0 三条判定 67%），但新增一条
"剩余面选型 100% 已定"。

**G. 下一步顺序（按"依赖已就位 + 生态频次"排）**：P4a `node:http`（第 10 位
import，依赖已缓存）→ P6b zlib Brotli（依赖已缓存，改动小）→ P6a `fs.watch`
（补齐 fs 最后一面）→ P2-G `worker_threads` → P3 SDK 常量表 → P4b Web/Intl →
P0'' rquickjs vendored 升级。

### 5.11 第八轮：P4a `node:http` 服务端半边落地（2026-10-02）

**范围。** 把第七轮定死的选型接上：`tiny_http 0.12` 持有 listener 生命周期，
Rust 侧是 `src/http_server.rs`（`HttpServers` 注册表 + 每 server 一个 OS 线程
+ 请求/响应 channel 握手），JS 侧是 `runtime/http-module.js` 的 Node 形状
（`Server` / `IncomingMessage` / `ServerResponse` / 两个 header 校验器），
中间是 `host_http_listen` / `host_http_respond` / `host_http_close` 三个同步
import 与 `http.constants` 一个 op。`Capability::Http` 是唯一的门，和
`fetch` 同一根轴——否则 `deny_caps: [http]` 看起来像断了网，其实只断了出网。

**为什么客户端半边不发。** 出站请求和入站监听是同一个副作用的两面，而出站
这一面本仓已经有 `fetch`（`reqwest` 栈，带 TLS）。再造一个客户端就是给同一个
问题第二个答案、两套分歧规则。名字仍然发布（`typeof http.get === "function"`
成立），使用时抛 `ERR_PI_HTTP_CLIENT_UNSUPPORTED` 并指向 `fetch` —— 扩展能
catch 一个具名错误，而不是在栈深处收到 `TypeError`。

**四个实测出来的边界（都不是设计选择，是"这个宿主没有事件循环"的后果）：**

| 现象 | 原因 | 处理 |
|---|---|---|
| 完好的 GET 收到 `504` | 无 `Content-Length` 的请求 `read_to_end` 等对端关闭，keep-alive 客户端不关 | 判据走头部：`body_length()` 为 `None` 即无 body |
| handler 收到请求但没响应 | body 投递骑在 microtask 上，两次宿主调用之间没人 drain | 改成监听器驱动：挂上 `on("data")` / `on("end")` / `resume()` 才发 |
| `res.end("…")` 永远发不出去 | `end` 先置 `writableEnded` 再 `write`，`write` 抛 `ERR_STREAM_WRITE_AFTER_END` | 先 `write` 再置位 |
| `Buffer.concat` 抛错导致 500 | body 跨 JSON 边界是 base64 文本，片段没解 | `Buffer.from(text, "base64")`（`node:buffer` 的 Rust 实现），且投递放进同一个 `try` |

**测试口径。** socket 不是能靠"对着 Node 录基线"判定的对象，所以
`tests/node_http.rs` 断言**效果**而不是 diff：真绑一个端口、`reqwest` 真发
请求、看 handler 看到了什么 / 客户端收到了什么 / `close()` 之后端口是否释放，
再加 capability 拒绝、客户端半边具名抛错、常量表三组。8 个 `http_server` 单测
覆盖 413 / 504 / 端口复用 / bind 失败映射。合计 965 通过 / 0 失败（51 suite），
覆盖率门 29/29。

**库复盘。** `tiny_http 0.12` 够用，且是最小面：实际只用到
`Server::http` / `server_addr` / `recv_timeout` / `unblock` / `Request::respond`
五个方法，缓存里的 `httparse` / `chunked_transfer` 一个都没引用。
`hyper 1.x` 虽已在 `reqwest` 图里（不新增包），但要 async 生命周期，且会把
listener 挂到 runtime 上——对"一个扩展起一个回调 server"这个真实形状更重。

### 5.12 第九轮：P3 第一个面 `typebox` + 引擎侧 `Intl` 的实测结论（2026-10-02）

**范围。** 两件事：一件是把 P3 的第一个面落地（第 24 个 Rust 拥有的虚拟
模块），另一件是把 P4b 的一个假设变成实测事实。

**P3-1 `typebox`。** 见 P3 段的分工说明。要点复述：`enum_members(order, values)`
与 `literal_keys_of(schema)` 两个 op 是全部规则；`op_capability` 对
`typebox.enum` / `typebox.recordKeys` 显式 `=> None`，因为它们是纯计算、没有
可扣留的副作用。`__pi_sdk_module` 因此新增第 4 个参数 `lazy`，getter 装在
target 上且 `enumerable: true`，lazy 名字进 `declared` 集合与
`__pi_sdk_manifest_data[specifier].implemented`；`@earendil-works/pi-ai` 的
`Type` 从 `implemented` 移到 `lazy`。

> 踩过的坑：`__pi_sdk_module` 的**第三个参数是 gaps，第四个才是 lazy**。

**P4b 的实测结论（本轮最有价值的一条）。** 解包
`static.crates.io/crates/rquickjs-sys/rquickjs-sys-0.14.0.crate` 后确认：它
vendor 的是 **quickjs-ng 0.16.2**（`QJS_VERSION = 0/16/2`），`quickjs.c` 里
`Intl` 命中 **0** 次，`quickjs.h` 无任何 `intl` 符号，没有 `intl.c` 也没有
`CONFIG_INTL`；quickjs-ng master（0.17.0）同样 0 命中。

推论有三条，都写进 `PLUGIN_ECOSYSTEM_LIB_MAP.md`：

1. `Intl` **不可能**靠引擎 intrinsic 拿到，`icu_*` 2.3 从"一个候选"升为
   **唯一数据来源**；
2. ECMA-402 形状（`formatToParts` / `resolvedOptions` / `PluralRules` 的
   选择规则）**100% 自建**，没有可抄的上游 —— P4b 的工作量估算要上调；
3. `Intl.Segmenter` 现在能直接从 `intl.segment` op 走 `icu_segmenter` 2.3.0，
   替掉 `src/intl.rs` 里的手写 UAX #29 分段（现有实现 445 行，11 个单测，
   作为差分基线保留）。

**另一条复核：rquickjs 0.12.2 → 0.14.0 的引擎换成 quickjs-ng，但 API 面没变。**
`Ctx::spawn<F>(&self, future: F) where F: Future<Output = ()> + 'js` 与 0.12
同形，`AsyncRuntime` 的 `drive()` / `idle()` / `execute_pending_job()` /
`set_loader()` 也不变，所以 P2-G `worker_threads` 的选型不变。升级的挡路石
仍然只有 `ArrayBuffer::as_bytes` 从 0.13 起的 unsafe 化，用本仓已有的
`[patch.crates-io]` vendored 口子解（`vendor/cpufeatures` 是先例）。

**生态面重测带来的范围收窄。** 对 79 个上游示例 + 13 个 sdk 示例 +
`packages/**` 源码重测 import 频次后：需要补的 `node:*` 只剩 4 族
（`worker_threads` / `https` / `tls` / `stream/promises`）；`node:test`(37) /
`node:perf_hooks`(4) / `node:inspector`(3) / `node:sqlite`(2) / `node:vm`(1)
是 pi 自己的测试与调试用，**不是扩展面，不实现**。真正的验收线是 4 个第三方
npm 包：`@anthropic-ai/sdk` / `@anthropic-ai/sandbox-runtime` /
`@earendil-works/gondolin` / `ms`。

**测试口径。** `typebox` 与 `http` 一样不是能靠"对着 Node 录基线"判定的
对象（前者是类型层的构造顺序，后者是 socket），所以两者的门都是**效果断言**，
不是字节 diff。合计 983 通过 / 0 失败（52 suite），覆盖率门 29/29。

### 5.13 第十轮：P4b-1 `Intl.Segmenter` 换用 ICU4X（2026-10-02）

**范围。** 第九轮解包 `rquickjs-sys-0.14.0.crate` 证明引擎侧 `Intl` 命中为 0，
于是 ICU4X 成为唯一数据来源。本轮把这个来源接上：`crates/pi-extensions` 的
`Intl.Segmenter` 从 `unicode-segmentation` 换成 `icu_segmenter` 2.3.0。

**做了什么。**

| 项 | 变化 |
|---|---|
| 依赖 | `icu_segmenter = { version = "2.3.0", default-features = false, features = ["compiled_data"] }`；`unicode-segmentation` 从 `pi-extensions` 移除（`pi-tui` 仍用） |
| `src/intl.rs` | `Granularity` 增加 `Sentence`；三种粒度全部走 ICU4X；新增 `utf16_len` 把字节偏移转成 UTF-16 偏移 |
| `runtime/prelude.mjs` | 删掉 `sentence` 的具名抛错分支 |
| `tests/web_globals.rs` | 分歧表删掉"字典分词"那一条（33 → 32），分组从六组变五组 |
| `tests/fixtures/intl_node.json` | 探针扩到 `sentence` 后重录 |

**为什么是 `new_dictionary` 而不是 `new_auto`。** 前者是词表裁剪、确定性、无
推理；后者是 LSTM 推理引擎，慢，且不是 Node `Intl.Segmenter` 的默认行为。配
`default-features = false`，`core_maths` 整棵子树不进依赖图。

**为什么用 `compiled_data`。** 表烘焙进二进制：没有运行时数据目录要定位、没有
`DataProvider` 管道，也就没有"数据文件缺失导致分段静默降级"这个失败模式。

**对拍结果。** 探针 20 个输入 × 2 粒度 = 42 条，Node v24.16.0 与本实现
**42/42 逐条一致**（换之前 40/42，两条分歧是 `中文分词` 与 `ภาษาไทย` 的词切分）。
加上 `sentence` 之后是 20 × 3 = 60 条，同样全等。

**基线重录的可证明性。** `intl_node.json` 重录后用 `difflib` 做行级比对：21 个
opcode **全部是 `insert`**，零 `delete`、零 `replace`。也就是说这次重录只可能
新增 `sentence` 键，不可能悄悄改动任何既有值——这正是"基线是测量而不是复述"
这句话的操作化形式。

**`isWordLike` 的性质变了。** 旧实现用"含 alphanumeric 字符"近似 UAX #29 的
`Word_Break` 派生规则；现在直接读 ICU 的 `Letter` / `Number` / `None` 标签。
对"字母全是组合记号的脚本"，旧实现是错的。

**测试口径。** `intl.rs` 单测 10 个（含两个新的：一个钉住字典分词现在与 Node
一致，一个钉住 `isWordLike` 来自 `Word_Break` 而非字符集判断）；
`web_globals` 差分门 10 个全绿；全量 984 通过 / 0 失败（52 suite）；覆盖率门
29/29。

**没做的部分与理由。** `Intl.PluralRules` / `Intl.NumberFormat` 按计划要"迁
Rust"，但当前的 JS 实现已经与 Node 一致且刻意限定英文，搬进 Rust 只会多一次
JSON 往返、零规则收益（纪律④）。真要动它们，理由应该是**扩大语言覆盖**
（`icu_plurals` / `icu_decimal` / `icu_collator`），而不是"位置对齐"。

### 5.14 第十一轮：P4b-2 `Intl.PluralRules` 迁 Rust（2026-10-02）

**范围。** 计划 P4 的第二条："`Intl.PluralRules` / `Intl.NumberFormat` 从 JS 迁到
Rust"。本轮做前者。

**依赖。** `icu_plurals` 2.3.0 + `icu_locale_core` 2.0.0 + `fixed_decimal` 0.7.2
（`ryu` feature）。后两个是前者的类型依赖：`Locale` 是两边共用的语言标识，
`Decimal` 是 `category_for` 吃的操作数类型。

**分工。** Rust 持有规则与操作数推导（`intl::plural_select` /
`intl::plural_categories`），shim 保留构造器校验、`resolvedOptions()` 的键序与
`selectRange` 的具名抛错。

**为什么"迁 Rust"在这里不是纪律④的违反。** 纪律④禁止的是"为了位置对齐而搬"。
本轮的理由是上一条被证伪的旧理由：旧实现里的 `__pi_en_cardinal` /
`__pi_en_ordinal` 是**按 `en` 写的规则表**。它让"不支持 `fr`"成为一个诚实的
拒绝；但要支持 `fr`（`0` 是 `one`）、`ru`（有 `many` 类）、`lt`（小数进复数类），
就必须有 CLDR 的全部语言规则——那正是 `icu_plurals` 的内容。所以从"英文限定"
走到"全语言"这一步，在逻辑上就要求数据进宿主。

**操作数不是 double 的属性（最容易做错的一处）。** ECMA-402 先用该对象自己的
`NumberFormat`（`maximumFractionDigits: 3`）格式化，再从字符串导出
`n` / `i` / `v` / `f`。`1.0000000001` 因此是 `one`（格式化成 `1`，`v=0`），
`1.005` 是 `other`（`v=3`）。按二进制精确值舍入会把这两个都算成另一种。实现是
`Decimal::try_from_f64(v, FloatPrecision::RoundTrip)` → `round(-3)` →
`trim_end()`：`RoundTrip` 给最短往返十进制，与 Node 格式化的那串数字一致。
（`round` 的参数是**数量级**不是小数位数，3 位小数是 `-3`。）

**`pluralCategories` 有序，不能排序。** Node 给的是该语言 CLDR 声明序：
`en` 序数 `["one","two","few","other"]`、`ru` 基数 `["one","few","many","other"]`。
旧 shim 把这两个数组写死成常量，`en` 碰巧对上而其它语言会错——而探针只测
`en`，所以这个错误本来不会自己暴露。现在由 `PluralRules::categories()` 给出。

**差分门。** 删掉 11 条登记分歧（`locales.plural|*` 十条 +
`locales.supportedPlural` 一条），32 → **21**，`unlisted` 仍为空。如果实现只是
把 `RangeError` 换成别的错误，这 11 条会变成 11 条新的登记项；正因为规则来自
CLDR，这 11 个路径变成与 Node 一致。

**shim 侧同步改动。** `__pi_en_cardinal` / `__pi_en_ordinal` / `__pi_plural_operands`
三个函数删除（无调用点）；新增 `__pi_json_number`（`NaN` / `±Infinity` 在
`JSON.stringify` 里会变成 `null`，而 `select(NaN)` 在 Node 是 `other` 不是抛错，
所以这三个值以字符串形式过桥）与 `__pi_plural_categories`。

**测试。** `intl.rs` 单测从 10 增到 16（新增 6 个：Node 实测值表对照、
非有限值、类别顺序、语言差异、根回退、类型解析）；`web_globals` 10 个全绿；
全量 **990 通过 / 0 失败（52 suite）**；覆盖率门 29/29；clippy 对本 crate
零诊断。

**没做的部分与理由。** `Intl.NumberFormat` 需要 CLDR 的 pattern 数据而不是
舍入数据，`icu_decimal` 不够，要 currency / percent / unit 那一族——单独一轮。
（第十二轮把"要 `icu` 元 crate 的 `NumberFormatter`"这句改成了实测结论，见
§5.15；当时的判断错在类型名与覆盖面两处。）
`supportedLocalesOf` 对"ICU 无数据的语言"会报支持，因为 baked data 无法枚举
数据集，而"规则集等于 root"与"没有规则集"在本宿主不可区分；探针覆盖的
`["en","fr"]` 与 Node 一致，`["xx","en"]` 会分歧，已写进代码注释。

### 5.15 第十二轮：全网库复核（ICU4X 2.3 逐类型 + 宿主全局实测，2026-10-02）

本轮不改代码，只做两件事：**把上一轮对 `Intl.NumberFormat` 的库估算换成实测**，
以及**第一次量化宿主全局面**。两件事都推翻了旧结论，所以单列一节。

**方法。** crates.io API（带 UA）与 sparse index 取版本 / `rust_version`；
docs.rs 逐个读 2.3.0 的类型清单与方法签名；宿主侧写了一个一次性探针
（`typeof globalThis[name]`，61 个名字，跑完即删），对照 Node 24 的同一份名单。

#### 5.15.1 纠偏：ICU4X 2.3 没有 `NumberFormatter`

第十一轮的计划原文写"要 `icu` 元 crate 的 `NumberFormatter`，currency / percent /
unit / compact / scientific 一并覆盖"。读 `icu_decimal 2.3.0` 与
`icu_experimental 0.6.0` 的类型清单后，这个判断在**类型名**和**覆盖面**两处都错：

| ECMA-402 style | ICU4X 2.3 的实际类型 | 判定 |
| --- | --- | --- |
| `decimal` | `icu_decimal::DecimalFormatter` | 有 |
| `compact` | `icu_decimal::CompactDecimalFormatter`（`try_new_short` / `try_new_long`，附 `compact_exponent_for_magnitude`） | 有 |
| `currency` | `icu_experimental::dimension::currency::formatter::CurrencyFormatter`（symbol / narrowSymbol / code / name / no_currency 五种宽度） | 有，但换依赖族 |
| `percent` | `icu_experimental::dimension::percent::formatter::PercentFormatter` | 有，同族 |
| `unit` | `icu_experimental::dimension::units::categorized_formatter::CategorizedFormatter` | 有，同族（CLDR "categorized" 形态正好对上 ECMA-402 的 sanctioned units） |
| `scientific` | 只有 `fixed_decimal::ScientificDecimal` 这个**数值类型**，没有任何 formatter | **无库** |
| `formatRange` / `formatRangeToParts` / `selectRange` | 无 | **无库** |

`icu_decimal` 的 crate 级文档还写着"support for compact notation is planned"，
而同一版本的类型清单里 `CompactDecimalFormatter` 就在——**这份文档是陈旧的**，
所以判据仍然是"读类型清单，不读散文"。

第二个纠偏：`DecimalFormatterOptions` 是 `#[non_exhaustive]`，而它**只有
`grouping_strategy` 一个字段**。ECMA-402 的 `minimumFractionDigits` /
`maximumFractionDigits` / `minimumSignificantDigits` /
`maximumSignificantDigits` / `roundingMode` / `roundingIncrement` 一个都不在
formatter 上——它们必须在**喂进去之前**作用在数值上。`fixed_decimal 0.7.2`
正好逐个提供：`round_with_mode_and_increment`（8 种 `SignedRoundingMode` 与
ECMA-402 的 8 个 `roundingMode` 一一对应）、`pad_end`（min/max 小数位）、
`set_max_position`（有效数字位）、`padded_start`、`trimmed_end`。
这与第十一轮 `select()` 用 `round(-3)` 预舍入是同一个位置。

**因此分工改写为**：库负责"这个 locale 的分隔符 / 货币符号 / 单位名 / 缩写模式
/ 舍入算术"；自建负责"ECMA-402 的选项校验顺序、`resolvedOptions()` 的键序、
`formatToParts` 的分段、区间模式"。判据④不变，但"必须自建"的部分从"整个
NumberFormat"缩到"外壳"。

#### 5.15.2 八个缺失的 `Intl` 构造器，全部有库

`shapes.absent` 那条分歧说八个构造器是 `undefined`。逐个查下来 **七个有库，
第八个（`Intl.Locale`）也有**——上一轮"没有 `Intl.Locale` 的库"是错的，
`icu_locale 2.3.1` 就是：

| 构造器 | crate | 关键类型（2.3 / 0.6 实测） |
| --- | --- | --- |
| `Intl.Collator` | `icu_collator 2.3` | `Collator` / `CollatorBorrowed`；`CollatorOptions{strength, alternate_handling, case_level, max_variable, CollationCaseFirst, CollationNumericOrdering, CollationType}` |
| `Intl.ListFormat` | `icu_list 2.3` | `ListFormatter`；`ListFormatterOptions{ListLength}` ↔ ECMA-402 的 `type` |
| `Intl.DateTimeFormat` | `icu_datetime 2.3` | 时间 / 日历 / 时区字段格式化 |
| `Intl.Locale` | `icu_locale 2.3.1` | `Locale` / `LocaleCanonicalizer` / `LocaleExpander`（`maximize` = `Intl.Locale.maximize`）/ `LocaleFallbacker` / `extensions::unicode::Keywords` |
| `Intl.DisplayNames` | `icu_experimental::displaynames 0.6` | `multi::{Language,Region,Script,Variant}DisplayNames` |
| `Intl.RelativeTimeFormat` | `icu_experimental::relativetime 0.6` | `RelativeTimeFormatter` + `Numeric` 枚举 |
| `Intl.DurationFormat` | `icu_experimental::duration 0.6` | `DurationFormatter` / `DurationFormatterOptions`（数字 / 各字段 style 都有对应枚举） |
| `Intl.NumberFormat` | 见 §5.15.1 | 4 / 6 个 style |

MSRV 全部 1.88（`icu_experimental 0.6` 是 1.88，`icu` 元 crate 也是 1.88），
本机 1.95 通过。**取包成本**：`icu_experimental` 的 25 个依赖里已有 18 个在
离线缓存（`either` / `num-bigint` / `num-rational` / `num-traits` / `litemap` /
`smallvec` / `tinystr` / `zerotrie` / `zerovec` / `potential_utf` / `displaydoc` /
`writeable` / `fixed_decimal` / `icu_pattern` / `icu_normalizer` /
`icu_properties` / `icu_locale_core` / `icu_plurals` / `icu_decimal` /
`icu_provider`），缺 7 个要一次 `cargo fetch`：`icu_experimental`、
`icu_experimental_data`、`icu_casemap`、`icu_list`、`icu_locale`、
`icu_locale_data`、`databake`。仍然没有"拿不到"的候选。

#### 5.15.3 生态里没有"ECMA-402 实现"这种 crate

crates.io 搜 `ecma402` 只有 11 个结果：`ecma402_traits`（Firefox 的**类型 trait**，
零数据零实现）与 `unic-langid` 一族。搜 `intl` 排第一的可用物是
`intl_pluralrules 7.0`（fluent 自带的复数分类器，670 万次近期下载）——它的
覆盖面比 `icu_plurals` 窄（只有 CLDR 规则，没有 locale 数据），在已经引入
`icu_plurals` 的前提下没有理由再引一个。**结论：ECMA-402 的"形状"没有库，
只能自建；"数据"全部有库。** 这一条把 P4b 的边界钉死了。

#### 5.15.4 第一次量化宿主全局面：27 在 / 34 缺

`web_globals.rs` 的差分门只测 `Intl` 与少数 Web 全局，从没数过"Node 有、本宿主
没有"的全集。本轮用一次性探针数了 61 个名字：

- **在（27）**：`AbortController` `AbortSignal` `Buffer` `DOMException` `Headers`
  `Intl` `Request` `Response` `SharedArrayBuffer` `TextDecoder` `TextEncoder` `URL`
  `URLSearchParams` `atob` `btoa` `console` `crypto` `fetch` `global` `globalThis`
  `performance` `process` `queueMicrotask` `setTimeout` `setInterval`
  `clearTimeout` `clearInterval`。
- **缺（34）**：`Event` `EventTarget` `CustomEvent` `MessageEvent`
  `MessageChannel` `MessagePort` `BroadcastChannel` `EventSource` `Blob` `FormData`
  `WebSocket` `ReadableStream` `WritableStream` `TransformStream`
  `ReadableStreamDefaultReader` `URLPattern` `structuredClone` `navigator`
  `setImmediate` `clearImmediate` `CompressionStream` `DecompressionStream`
  `WebAssembly` `PerformanceObserver` `Performance` `Navigator`
  `ByteLengthQueuingStrategy` `CountQueuingStrategy` `SubtleCrypto`
  `URLPattern`。

（`require` / `module` / `exports` / `__dirname` / `__filename` 也在缺名单里，
但它们是**模块作用域**的名字不是全局，不算缺口。）

三条判断：

1. **`Event` / `EventTarget` 缺失是最刺眼的一条**，因为 `AbortController`
   已经在名单的"在"侧——一个已经装上的全局正依赖一个没装的全局。任何
   `signal.addEventListener` 或 `new Event("x")` 的生态代码都会在
   `AbortSignalPolyfill` 之外再炸一次。这是零 crate 的引擎级面（QuickJS-ng
   没有 DOM 事件系统），但**不需要 crate**：ECMA-402 之外的
   `Event` 形状很小，自己在 Rust 里写一个 `Class` 就能补。
2. **`WebAssembly` 缺失与本仓的能力矛盾**：crate 已经用 wasmtime 托管 `.wasm`
   扩展，但 JS 侧看不到 `WebAssembly` 全局，于是生态的 feature detection
   （`if (typeof WebAssembly === "object")`）会走 fallback 分支。
3. **有库的**：`URLPattern` → `urlpattern 0.6.0`（Rust 实现 WHATWG 标准）；
   `WebSocket` → `tungstenite 0.30`；`CompressionStream` /
   `DecompressionStream` → 树里已有的 `flate2` + `zstd`；`BroadcastChannel` →
   树里已有的 `crossbeam-queue`；`performance` → `web-time`。
   **没有库的**：`Event` / `EventTarget` / `MessageChannel` / `MessagePort` /
   整个 Web Streams 家族（`ReadableStream` 等）——它们是引擎级状态机，
   在 QuickJS 上要么自己写，要么换引擎。这是"换引擎"这条路的成本证据，
   不是本轮要做的。

#### 5.15.5 由此得到的排序修正

生态语料按 `require` / `import` 频次排下来，剩余项里 `worker_threads` 是 **39**，
`tls` 11，`https` 9，`stream/promises` 未计。这三项都是 `node:*`，属 P2；
`Intl.NumberFormat` 属 P4。**按频次，`worker_threads` 排在 `Intl.NumberFormat`
前面**——第十一轮把它排在后面是按"阶段编号"排的，不是按生态压力排的。
本轮起 P2-G（`worker_threads`，rquickjs `AsyncRuntime` + 每线程一个 `Runtime`）
与 P4b-3 并列推进，P5 差分门最后。

### 5.16 第十三轮：`-u-nu-` 的两处根因（NumberingSystem + BCP 47 canonicalization，2026-10-02）

上一轮把 `Intl.NumberFormat` 换到 ICU4X 时留下四条未登记分歧，全部指向
`numberingSystem` / `numberingDigits`。本轮把它们从"4 条分歧"变成"1 条"，
并且在过程中发现**分歧的根因不在 Rust 侧**——有一半在 shim 的 locale
canonicalizer 里，它把 Unicode extension 整个丢掉了。

#### 5.16.1 第一个根因：canonicalizer 丢扩展，`-u-nu-` 根本没到宿主

`Intl.getCanonicalLocales("en-US-u-nu-arab")` 在 Node 返回
`["en-US-u-nu-arab"]`，`new Intl.NumberFormat("en-US-u-nu-arab")` 也照此格式化。
shim 的 `__pi_canonical_locale` 却**主动丢弃**整个 extension run，注释写的是
"the way Node drops them from `resolvedOptions().locale`"。这句话只对了一半：

| tag | Node `resolvedOptions().locale` | 理由 |
| --- | --- | --- |
| `en-US-u-nu-arab` | `en-US-u-nu-arab` | `nu` 是 NumberFormat **真的用掉**的扩展 |
| `en-US-u-co-phonebk` | `en-US` | `co` 与数字无关，丢弃 |
| `en-US-u-ca-gregory-nu-arab` | `en-US-u-nu-arab` | 只留 `nu`，其余丢弃 |
| `en-US-x-p` / `en-US-t-de-…` | `en-US` | 私有用与 transform 丢弃 |
| `und-u-nu-thai` | `en-US` | 语言无法解析，扩展随之丢弃 |

丢弃是有意的，**丢太多**了：`state.wireLocale` 也来自这个 canonical tag，
于是 Rust 侧 `locale_of()` 拿到的永远是 `en-US`，`DecimalFormatter` 也就永远
看不到 `-u-nu-`。这不是 ICU4X 的缺口，是 shim 自己把参数扔在半路。

修法分两处，都是"该用库用库"而不是自己造：`__pi_canonical_locale` 改成
ECMA-402 `CanonicalizeLocaleList` 的完整形态，`__pi_locale_with_numbering_system`
只保留 `nu`。Segmenter 另配 `__pi_locale_base`（UAX #29 与语言无关，Node 报
`en-US`）。三个构造器现在各报各的，测量结果与 Node 逐条相同。

canonicalization 语料 **38 条**写进 probe 并重录 fixture，覆盖：大小写、script、
region、variant、legacy `posix` → `u-va-posix`、attribute 在 keyword 之前、
keyword 重排、重复 key（取首个）、`x-a-b`（私有用吸收单字符子标签）、`t`/`u`
排序，以及 Node 的**两种**错误消息：

- `Incorrect locale information provided` — 形状就错了（非法字符 / 子标签长度 /
  缺语言 / 位置上的畸形 variant，如 `en-US-abc-`、`toolongsubtag9`）
- `Invalid language tag: <小写 tag>` — 语言/script/region/variant 都合法，
  **扩展 run 内部**才出错（`en-US-u-a-nu-arab`、`en-US-u-@@@`、`en-US-`、
  `en-US-t-a-de`、`en-US-x-`）

分界线就是"extension run 从哪里开始"，所以 `intlInvalidTag` 只从那里抛出。

#### 5.16.2 第二个根因：ICU4X 的两个 payload 是两种索引方式

`-u-nu-` 到宿主后，ICU4X 侧仍有一处判断错。读 `icu_decimal 2.3.0` 的
baked 数据（`icu_decimal_data-2.3.0/data/decimal_symbols_v1.rs.data`）得到
两条硬事实：

1. `DecimalSymbolsV1` 的 trie **只有 locale 键，全文没有 `u-nu`**。
   `DecimalFormatter::try_new_unstable` 传下来的
   `for_marker_attributes_and_locale(nu, locale)` 因此**静默命中 locale 自己的
   payload**——不报错，返回 `en` 的 `latn` 分隔符。
2. `DecimalDigitsV1` 相反：trie 只有 27 个键，**全是 numbering system 名**
   （`attributes_domain = "numbering_system"`），locale 恒为 `und`。

所以"这个 tag 解析成哪个 numbering system"只能问 digits，问 symbols 一定错。
`resolved_numbering_system()` 改成查 `DecimalDigitsV1`：命中就用 tag 要的，
不命中退回 locale 自己的。`bogus` 之所以能答对，是因为它是**合法子标签**、
能解析成 attributes，然后在数据里查无此项——回声 tag 会报出一个根本没在用的
数字系统。

#### 5.16.3 第三个根因：`en` 在 symbols 数据里根本不存在

改完之后 `en-US-u-nu-arab` 反而退回 `latn` 了。临时探针的输出解释了它：

```
tag          want_lang   resolved   own
en           en           und        false
en-US        en           und        false
en-GB        en           und        false
ar           ar           None       true      ← 精确命中
ar-EG        ar           None       true
th           th           und        false
und          und          None       true
fr           fr           None       true
```

baked provider **自己走 fallback 链**（`FALLBACKER.fallback_for(...)`，命中才
`metadata.locale = Some(...)`），所以"load 成功"完全不代表"有这份数据"。
而 `en` 没有 symbols 条目并非数据缺失：**CLDR root 的分隔符就是 `.` / `,`**，
`en` 与 root 逐字节相同，datagen 直接去重了。所以拿 symbols 判断"宿主认不认得
这个语言"必然把英语判成不认识。

改用 `PluralsCardinalV1` 判断——**CLDR 有复数规则的语言就是宿主会格式化的
语言**，这正是要问的问题，而且 `icu_plurals` 本来就在依赖里。
`has_own_data()` 比对 `metadata.locale.language` 与请求的 language：`en-US`
落到 `en`，仍是英语；`xx-YY` 落到 `und`，不是 `xx`。

`honored_locale()` 据此决定要不要把 extension 摘掉再交给 formatter。Node 的
`xx-YY-u-nu-arab` 解析成 `en-US`（扩展整个消失），宿主照此办理：四个
`preferences` 构造器 + `symbols()` 全部改走它。

#### 5.16.4 剩下的那一条，是模型差异不是实现差异

| probe | Node | 宿主 |
| --- | --- | --- |
| `numberingDigits\|en-US-u-nu-thai` | `๑,๒๓๔.๕` | 同 ✔ |
| `numberingDigits\|en-US-u-nu-arab` | `١٬٢٣٤٫٥` | `١,٢٣٤.٥` |

`thai` 用 ASCII 分隔符（Node 与宿主一致），`arab` 用 `٬` `٫`（Node 如此）。
原因就是 §5.16.2 第 1 条：CLDR 把 numberSymbols 挂在**数字系统**上，ICU4X 把
symbols 挂在 **locale** 上。`en-u-nu-arab` 在 ICU4X 里没有表示方法——除非维护
一张"numbering system → 默认 locale"的表，那就是把 CLDR 抄一遍。

已登记为第 12 条已知分歧，理由写明。数字本身与 `numberingSystem` 报告值都对，
只差两个分隔符码位。

#### 5.16.5 本轮的门禁与账

| 项 | 上一轮 | 本轮 |
| --- | --- | --- |
| 未登记分歧 | 4 | **1** |
| 已知分歧 | 25 | 26（第 12 条为新增） |
| `intl::number` 单测 | 27 | **28** |
| probe 语料 | numbering 14 条 | numbering 14 + **canonical 38** = 52 条 |
| 全量测试 | 1017 | **1018 全绿 / 0 失败 / 52 suite** |
| 覆盖门禁 | 30 wired | 30 wired（`--check` exit 0） |
| `intl/number.rs` clippy | 3 个死方法 | **0** |
| `prelude.mjs` | 6,812 行 | 7,047 行 |

顺带修掉的既有问题：`Notation` / `SignDisplay` / `RoundingMode` 上三个从未被
调用的 `as_str`（clippy `-D warnings` 的最后三个），以及一处被上一轮调试残留
掏空的测试（`the_constructor_asks_the_host_for_two_answers` 已按新行为重写）。

**判据复盘。** 本轮三处修复里有两处的正解是"调用库已经算好的答案"而不是自己
推导：`DecimalFormatter` 内部的 numbering system 解析、`DataResponse.metadata`
里的 fallback 落点。前一版之所以错，是自己拼了一个 `DataRequest` 去猜库
内部怎么解析——**能问库就别猜库**。这条要写进 §0 的判据表。


### 5.17 第十四轮：P3 起步——`pi-tui` 文本面迁 Rust（2026-10-02）

#### 5.17.1 这一刀切的是哪一块

`@earendil-works/pi-tui` 的公开**纯算法**导出共四个，全部没有 TTY、没有宿主
对象、没有生命周期，可以整个搬进 Rust：

| 导出 | 搬之前 | 搬之后 |
| --- | --- | --- |
| `stripTerminalSequences` | prelude 手写正则 | `tui::strip_terminal_sequences` |
| `visibleWidth` | prelude 手写 ~30 段 East-Asian-Width 范围表 | `tui::visible_width` |
| `truncateToWidth` | prelude 简化版（不认 ANSI） | `tui::truncate_to_width`（上游算法） |
| `wrapTextWithAnsi` | prelude 简化版 | `tui::wrap_text`（仍是简化版，见 §5.18） |

搬掉 prelude 里 6 个 `__pi_sdk_*` 宽度/换行 helper，新增
`crates/pi-extensions/src/tui/{mod.rs,text.rs}`（864 行，其中 8 个单测），
宿主侧新增 4 个 **原生 typed 桥**（`host_tui_visible_width` /
`host_tui_strip_sequences` / `host_tui_truncate` / `host_tui_wrap`，
不是 op、不过 JSON），prelude 侧只剩 4 个薄委托。

`host_tui_wrap` 返回 JSON 数组而不是 `Vec<String>`：`Func` 闭包拿不到
`Ctx` 去造 rquickjs 的 `Array`，而这三个纯字符串函数都能直接走 typed
签名。这是"能 typed 就不用 op"的边界，注释里写明了。

#### 5.17.2 有意的行为变化（对齐上游）

| 输入 | 之前（prelude 手写表） | 现在（对齐上游） |
| --- | --- | --- |
| `visibleWidth("🚀")` | 1 | **2** |
| `visibleWidth("👨‍👩‍👧")` | 6 | **2** |
| `truncateToWidth("hello world", 8, "...")` | `"hello..."` | `"hello\x1b[0m...\x1b[0m"` |
| `truncateToWidth("\x1b[31mhello world\x1b[0m", 8, "...")` | 丢色 | `"\x1b[31mhello\x1b[0m...\x1b[0m"` |

第二条是本轮最有价值的一条：prelude 逐**码位**累加，ZWJ 家族量成 6 列，
真实终端只画 2 列——扩展里任何带 emoji 的 diff / 列表都会横向撑爆。
`truncateToWidth` 的收尾 `ESC[0m` 是上游 `finalizeTruncatedResult` 的行为，
少一个 reset 就会把前景色漏给调用方后面的输出。

#### 5.17.3 `strip_terminal_sequences` 为什么不用库

树里能拿到的 ANSI 解析器（`strip-ansi-escapes` / `vte` / `crossterm`）都是
**SGR 导向**的：`strip-ansi-escapes` 的表里没有 OSC，`vte` 的状态机会把
OSC 8 的 payload 当参数吃掉而不是丢弃。问题在于 `ESC ] 8 ; ; url BEL` 正是
`pi-tui` 自己 `hyperlink()` 发的——`visibleWidth` 漏掉它就会把 URL 的长度
算进列宽。

所以这里保留一个 90 行的手写扫描器，但把它当作**刻意不用库**登记进
`PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.3 的 C 表，理由写死：需要一个覆盖
CSI / OSC / APC·PM·DCS / Fe / 8-bit CSI 且能区分"未终止 introducer 返回
`None`"的扫描器，现成库都不满足最后一条。

一个容易写错的点：U+009B 在 UTF-8 里是 `C2 9B` **两字节**，匹配必须落在
lead byte 上；直接照抄 JS 正则的 `\x9b`（一个 UTF-16 单元）会切在
continuation byte 上。

#### 5.17.4 本轮的门禁与账

| 项 | 上一轮 | 本轮 |
| --- | --- | --- |
| 全量测试 | 1018 全绿 / 0 失败 / 52 suite | **1026 全绿 / 0 失败 / 52 suite** |
| 覆盖门禁 | 30 wired | **31 wired**（`--check` exit 0，基线已重写） |
| `tui::text` 单测 | — | **8 / 8** |
| `src/tui` clippy | — | 1 个死赋值，已清 |
| `prelude.mjs` | 7,047 行 | 6,950 行 |

`policy_gate::allowing_exec_still_lets_child_process_spawn_sync_run` 在一次
全量里红过一次，单跑即绿、复跑全量也绿，是 `/tmp` 写权限的偶发环境问题，
与本轮文本改动无关——记录在此以免下次误判为回归。


### 5.18 第十五轮：全网库复核 + 全码点宽度差分审计（2026-10-02）

本轮不改代码，做的是**把上一轮的结论重新量一遍**，结果推翻了其中一条。

#### 5.18.1 crates.io 现状复核（2026-10-02）

| crate | 最新稳定 | MSRV | 本仓缓存 | 结论 |
| --- | --- | --- | --- | --- |
| `rquickjs` / `-core` / `-sys` / `-macro` | 0.14.0 | 1.87 | **0.14.0** | **✔ 已升（§5.29）**：`as_bytes` 的 unsafe 化由孤岛承接，破坏面 2 处 |
| `rquickjs-serde` | 0.8.0 | 1.87 | 无 | 只在需要 `Serde` 派生时加，收益为零 |
| `icu_collator` | 2.3.1 | 1.88 | **无** | P4c 用；一次 `cargo fetch` |
| `icu_datetime` | 2.3.0 | 1.88 | 2.3.0 ✓ | |
| `icu_list` | 2.3.0 | 1.88 | 2.3.0 ✓ | |
| `icu_locale` | 2.3.1 | 1.88 | 2.3.1 ✓ | |
| `tungstenite` / `tokio-tungstenite` | 0.30.0 | 1.85 | 0.24.0 | P4b ws；一次 fetch |
| `hickory-resolver` | 0.26.3 | 1.88 | 无 | P4b dns |
| `brotli` | 9.0.0 | 1.59 | 9.0.0 ✓ | P6b |
| `urlpattern` | 0.6.0 | 未声明 | 无 | P4b URLPattern |
| `web-time` | 1.1.0 | 1.60 | 无 | `performance.now()` 细分 |
| `oxc_resolver` | 11.24.3 | **1.95** | 无 | 本机 1.98 可用，但与 SWC 解析器重复 |
| `educe` | 0.8.1 | **1.89** | 无 | 只是派生宏，零收益 |
| `nucleo-matcher` / `fuzzy-matcher` | 0.3.1 / 0.3.7 | 未声明 | 无 | 见 §2.8 P6：打分序列是 JS 可见值，库不暴露 |
| RGI_Emoji 属性表 | — | — | — | **不存在这样的 crate**（已搜 `emoji` / `RGI` / `unicode-emoji`） |

#### 5.18.2 审计方法：把 `visibleWidth` 逐码点跑一遍

`/tmp/oracle` 里用 `packages/tui/dist/utils.js` + 官方 `get-east-asian-width`
搭了一个真实 Node oracle，然后把 `0x20..0xFFFF` 全部 63,456 个单码点各跑
一遍，两边对比。**结论：`unicode-width` 不是上游的等价物。**

| | 数量 | 占比 |
| --- | --- | --- |
| 单码点一致 | 63,139 | 99.50% |
| 单码点分歧 | 317 | 0.50% |

分歧全部落在五类，**每一类都是"legacy `wcwidth` 分配了一格而 UAX #11 不分配"**
（或反向），因为上游 `graphemeWidth` 是从 `string-width` 抄的，而
`string-width` 跟的是老 `wcwidth` 表，`unicode-width` 跟的是 UAX #11：

| 类 | n | 上游 | 本仓 |
| --- | --- | --- | --- |
| Hangul Jamo 中/末位（U+1160–U+11FF、U+D7B0–U+D7FF） | 231 | 1 | 0 |
| ASCII 以外的 C0/C1 控制符 | 33 | 0 | 1 |
| 间距标记 `General_Category=Mc` | 28 | 1 | 0 |
| 格式符 / `Default_Ignorable_Code_Point` | 9 | 0 | 1 |
| legacy `wcwidth` 间距标记（U+065F、U+1033–U+103E、U+FF9E/FF9F） | 8 | 1 | 0 |
| 其余 | 8 | — | — |

**在正常文本里看不到。** 预组合的 Hangul 音节（`가` / `한`）是 `Lo`，
两边都给 2；只有**分解形式**的 Jamo 序列才落到分歧里。CJK 汉字、假名、
全角标点、emoji ZWJ 家族、肤色修饰符、区域指示符旗帜、keycap、
组合记号——全部一致。

**判定：这一条不改成"自己实现 `graphemeWidth`"。** 理由是 317 个码位要靠
五张表（`Mc` / `Cc` / `Cf` / `Default_Ignorable` / legacy 间距标记）才能补齐，
而其中 `RGI_Emoji` 根本没有 crate（§5.18.1）——补齐它等于把
`string-width` 重写一遍，也就是回到"自己实现"，而且是实现得更差的一份。
正确做法是在 `unicode-width` 之上加一层**只覆盖这五类的纠正**（`Mc` 与
`Cc`/`Cf` 两张表可以从已在依赖图里的 `icu_properties` 取，零新增包），
把 0.50% 压到 0，然后把这五类作为**显式分歧**登记，而不是留成一个隐形的
0.50% 随机误差。排 **P3-续-1**。

#### 5.18.3 审计方法二：`wrapTextWithAnsi` 的 tracker 缺口

对照上游 `packages/tui/src/utils.ts:507` 的 `AnsiCodeTracker`，
发现第十四轮搬过去的 `wrap_text` 其实是 **prelude 的简化版**，
不是上游的 `wrapTextWithAnsi`。上游有三件事本仓一件都没有：

1. `getActiveCodes()` —— 每个续行**重新发出**当前激活的 SGR + OSC 8；
2. `getLineEndReset()` —— 每个被折断的行**追加** `ESC[24m`（只关下划线，
   保住背景色）和 OSC 8 close；
3. `cjkBreakRegex` —— 汉字 / 假名 / 谚文 / 注音符号**各自是一个断点**。

实测（上游 oracle）：

```
wrapTextWithAnsi("\x1b[31mone two three four\x1b[0m", 10)
  → ["\x1b[31mone two", "\x1b[31mthree four\x1b[0m"]
本仓
  → ["one two", "three four"]        // 颜色全丢
```

无样式 ASCII 文本两边完全一致（`"one two three"` / 7 → `["one two","three"]`）。
**排 P3-续-2，优先级高于 P3-续-1**：丢颜色是"看得见的错"，0.50% 的 Jamo
宽度是"看不见的错"。

#### 5.18.4 本轮的门禁与账

| 项 | 第十四轮 | 本轮 |
| --- | --- | --- |
| 全量测试 | 1026 全绿 / 0 失败 / 52 suite | 1026 全绿 / 0 失败 / 52 suite（未改代码） |
| 覆盖门禁 | 31 wired | 31 wired（`--check` exit 0） |
| 全 BMP 宽度差分 | 未测 | **317 / 63,456（0.50%）** |
| `SDK_MODULES.md` 宽度条目 | "范围表近似"（已过时） | 改为五类分歧表 + `wrapTextWithAnsi` 三条缺口 |


### 5.19 第十六轮：差分门收口 + 全网库第十六次检索 + 生态语料实测排序（2026-10-02）

本轮做了三件事，顺序不能颠倒：**先让差分门全绿（改代码），
再检索全网库（推翻两条旧结论），最后用真实 npm 语料重排优先级（推翻一条排期）**。

#### 5.19.1 差分门抓到的三个错，全是"比上游更正确"

上一轮建的差分门（`tests/tui_text.rs` + `tests/fixtures/tui_probe.mjs` /
`tui_node.json`，node v24.16.0 录制）第一次运行就是 **3 passed / 3 failed**。
三个失败都不是编码错，是**把上游的行为当成了 bug 修**：

| # | 我们的实现 | 上游真实行为 | 根因 |
| --- | --- | --- | --- |
| 1 | `strip_terminal_sequences` 用一个"宽"扫描器（CSI 终结符 `0x40`–`0x7E`、8-bit CSI、Fe、PM/DCS） | `stripTerminalSequences`（`utils.ts:298`）只调 `extractAnsiCode`（`utils.ts:406`），终结符只有 `m G K H J`，不认 8-bit CSI | 上游的 `stripTerminalSequences` / `truncateToWidth` **共用同一个窄语法**。我们另起一个更宽的扫描器，`visibleWidth` 就和渲染它的代码不一致了 |
| 2 | `wrap_text` 有 `if width == 0 { 1 }`，注释写"否则会死循环" | 上游**没有**这个守卫，`wrapTextWithAnsi("ab", 0)` 是 `["", "a", "b"]` | 守卫是从 prelude 继承的。`breakLongWord` 每轮消费一个字素簇，不会空转 |
| 3 | 10 个 astral 码位 `U+18E17` 等返回 1 | 返回 2 | 见 §5.19.2 |

**第 1 条的实测对照**（`/tmp/oracle` 真实 Node）：

```
stripTerminalSequences("a\x1b[b")        → "a\x1b[b"      // b 不是已知终结符
stripTerminalSequences("a\x1b[1;2")      → "a\x1b[1;2"    // 未终结，不算序列
stripTerminalSequences("\x9b1mbold\x9b0m") → 原样          // 8-bit CSI 不在语法里
stripTerminalSequences("a\x1b[2Jclear")  → "aclear"       // J 在集合内
visibleWidth("\x9b1mbold\x9b0m")         → 8              // C1 0x9B 是 Cc，零列
```

**修法**：`escape.rs` 从两个扫描器收回一个。删掉 `escape_at` / `csi_tail` /
`string_terminated` / `nonzero` 四个函数（238 → 170 行），`strip_terminal_sequences`
改成对 `extract_ansi_code` 的循环，只留 `utf8_step` 给 `truncate.rs` 步进。
模块顶部原来那段 "Two scanners, on purpose" 的论证被**证伪**，已改写成
"One scanner, and it is upstream's narrow one"。

**这条的教训比修复本身重要**：兼容性工作的默认方向是"我们的实现更差"，
但**这一类问题的默认方向是反的**。判据只有一条——
*这个行为在扩展里可观察吗？* `visibleWidth` 是公开 SDK 导出，可观察，
所以"更正确"就是 bug。

#### 5.19.2 `WIDE_BY_DEFAULT`：ICU4X 与 `get-east-asian-width` 的 `@missing` 分歧

10 个分歧码位全部是 `General_Category=Unassigned`（`U+18E17`–`U+19180`，
CJK Ext B 区域内）。逐层定位：

| 步骤 | 结论 |
| --- | --- |
| `get-east-asian-width("U+18E17")` | **2** |
| `CodePointMapData::<EastAsianWidth>::get('U+18E17')` | **`Neutral`** |
| 二者差在哪 | `EastAsianWidth.txt` 用 `@missing` 规则给未分配码位定默认值；`icu_properties` 的属性表**只覆盖已分配码位** |

`get-east-asian-width` 的生成表 `wideRanges` 有 125 段，其中 **16 段包含未分配码位**，
共 57,156 个；其中 `20000..2FFFD` 与 `30000..3FFFD` 两段（56,126 个）就是
`EastAsianWidth.txt` 头部明写的"Planes 2 and 3 全部未指定码位默认 W"。

**修法**：`width.rs` 加 `WIDE_BY_DEFAULT: [(u32, u32); 16]`，
只在 `general_category(c) == Unassigned` 时查。
实测 196,608 个 astral 码位里 **916 个**的答案只能由这张表给出。

**为什么不把这张表从 JS 库生成出来**（"能用库就别自己实现"在这里的边界）：

* 这 16 段不是抄 `wideRanges`，而是**它按"含未分配码位"过滤后的结果**——
  同一张表的两个不同投影。构建期生成等于把被纠正的那个对象 vendoring 进来。
* 唯一可能变陈旧的路径是"Unicode 升级把某码位分配到非 W 块"，
  此时 `GeneralCategory` 守卫会让规则不再触发，表只是对该码位失效。
* 真的新增 W 保留空间会漏——所以**门禁从抽样改成全量**（下一条）。

#### 5.19.3 门禁从"抽样"改成"全量"，因为抽样正好漏掉了这个 bug

`astral` 抽样步长是 97，而 10 个分歧码位**一个都没落在步长上**。
把平面 1、2、3 全部 196,608 个码位录成"每码位一个数字"的字符串
（fixture 234 KB → 433 KB），差分门从 6 个测试变 7 个：

| 语料 | 用例数 | 分歧 |
| --- | --- | --- |
| 全部 BMP 码位 | 63,456 | 0 |
| 平面 1 / 2 / 3 全部码位 | 196,608 | 0 |
| 两码点簇（6 种后缀 × BMP 抽样） | 380,736 | 0 |
| 具名 emoji ZWJ 家族 / 旗帜 / keycap / 泰老 AM / 分解 Jamo | 34 | 0 |

**判据固化**：*当一条规则的正确性依赖一个"稀有但成片"的数据集时，
门禁就不能抽样* —— 因为抽样的步长和数据集的密度是独立的两件事。

#### 5.19.4 全网库检索（第十六次）：推翻两条旧结论

本轮 165 个 crate 走 crates.io API 核对最新稳定版 + MSRV + 缓存状态，
外加 docs.rs 逐个核实 API 形状。**一条推翻、一条修正、一条加强、一条确认**：

| 结论 | 旧 | 新（第十六轮，附证据） | 性质 |
| --- | --- | --- | --- |
| `DOMException` 被 P0''（rquickjs vendored 升级）挡住 | P0'' 是它的**唯一**解锁条件（`intrinsic::DOMException` 是 0.14 新增） | **推翻**：宿主全局实测（`Object.getOwnPropertyNames(globalThis)`，共 **274** 个名字）显示 `DOMException` **已经在了**，来源是 `runtime/prelude.mjs:89` 起的 JS 片段（注释原文："nothing in the host provides `DOMException`"），不是 rquickjs 的 intrinsic **（第十七轮再修正：这两句都错，来源是引擎自带，`prelude.mjs` 全文 0 个定义，见 §5.20.1）** | **推翻 1 条**。P0'' 的收益只剩"pending-job 吞异常"与"`instance_of` 留挂起异常"两项，优先级下调 |
| `tungstenite` 0.30.0 可用 | §2.2 B 表写"0.30.0（crates.io 元数据）；未进本轮 fetch 探针，接入前重测" | **修正**：扫 `~/.cargo/registry/cache/` 实测，**离线可得的是 0.28.0**（MSRV 1.63），0.30.0 需一次 `cargo fetch` | **修正 1 条**。`--offline` 纪律下选 0.28.0（帧编解码 API 已完整，0.30 的增量是 HTTP/2 over WebSocket，不在本仓面内） |
| `RGI_Emoji` 无 crate | "不存在这样的 crate"（已搜 `emoji` / `RGI` / `unicode-emoji`） | **加强**：`unic-emoji 0.9.0` 确实存在，但 docs.rs 顶部横幅是 **Unmaintained**，且 0.9.0 只 `pub use unic_emoji_char`（单码位属性），**无序列 API**；`icu_properties 2.3.0` 的 `props` 公开列表 grep `Rgi` 命中 0（只有 `BasicEmoji` 与 `EmojiSetData`） | **加强 1 条**。维持"用 `unicode-width` 自带状态机"的决定，理由从"搜不到"升级为"存在但不可用" |
| `notify` 8.2.0 | 8.2.0（9.0.0-rc.5 未采纳） | **确认**：crates.io 上最新 tag 确为 `9.0.0-rc.5`（MSRV 1.88），最新稳定确为 `8.2.0`（MSRV 1.77），两者都在离线缓存里 | 顺带发现一条**死声明**：根 `Cargo.toml:228` 仍写 `notify = "6.1"`，与实际选用的 8.2.0 不一致；P6a `fs.watch` 落地时必须改成 `=8.2.0` |

**本轮新增的可用库**（此前 15 轮未记录的）：

**缓存列是"离线可得"实测，不是查表**——扫
`~/.cargo/registry/cache/mirrors.ustc.edu.cn-*/` 的 `.crate` 文件，
再读解包后 `Cargo.toml` 的 `rust-version`：

| crate | 最新稳定 | 离线可得 | MSRV | 用途 | 判定 |
| --- | --- | --- | --- | --- | --- |
| `similar` | 3.2.0 | **2.7.0 ✓** | 1.60 | P5 `extension_diff.py` 的 unified diff 输出，替掉手写 JSON 逐项比对 | **采纳 2.7.0**（离线即可，`--offline` 纪律不破） |
| `proptest` | 1.11.0 | **1.11.0 ✓** | **1.85** | `pi-tui` 文本面的属性测试（随机串 → 与 oracle 对拍），补上"全量枚举"覆盖不到的组合 | **采纳**（离线可得，MSRV 正好等于 workspace 声明值） |
| `tungstenite` | 0.30.0 | **0.28.0 ✓** | 1.63 | `WebSocket` 全局（语料 54 次引用） | **采纳 0.28.0**（0.30 要一次 fetch；0.28 的帧编解码 API 已够） |
| `mime_guess` | 2.0.5 | **2.0.5 ✓** | 未声明 | `Blob` / `File` 的 MIME 推断（`File` 语料 211 次，缺口第一） | **采纳** |
| `notify` | 8.2.0（9.0.0-rc.5 是预发布） | **8.2.0 ✓** | 1.77 | `fs.watch`（P6a） | **采纳 8.2.0**，不用 rc |
| `icu_experimental` | 0.6.0 | ✓ 已在 `Cargo.lock` | 1.88 | 模块实测：`dimension` / `displaynames` / `relativetime` / `duration` / `units` / `measure` / `personnames` / `transliterate` | **已在图**，P4c 直接可用 |
| `fixed_decimal` | 0.7.2 | 无 | 1.82 | `Intl.NumberFormat` 预舍入（已从 ICU4X 拆出可独立取） | 不换（`intl/number.rs` 已自建舍入且 2,531 行在跑） |
| `multer` | 3.1.0 | 无 | — | `FormData` 的 multipart 解析 | **判为 axum 绑定**（要 `Stream<Item=Bytes>` + axum `Request`），不直接可用；`pi-extensions` 已有 `tiny_http` 的 `Request`，需自建 ~120 行 |
| `libtest-mimic` | 0.8.2 | 无 | 1.65 | P5 自定义 harness | 备选（`cargo test` 已够，暂不加） |
| `criterion` | 0.8.2 | 无 | **1.86** | 基准 | **排除**（MSRV 越过 workspace 声明的 1.85） |
| `oxc_*`（parser/ast/codegen/transformer/resolver） | 0.152.0 | 无 | **1.96** | 解析 / 转译 | **排除**（本机 1.95，且与现有 SWC 重复） |
| `wasmtime` | 49.0.1 | 22.0 | **1.96** | WASM 插件 | 维持 pin 22.0 |

**注意 `tungstenite` 的版本差**：最新 0.30.0，但离线只有 0.28.0。
`--offline` 纪律下选 0.28.0 而不是"顺手升到最新"——**帧编解码 API 在
0.28 已经完整**（`tungstenite::protocol::frame::Frame` 的
`Frame::text` / `Frame::binary` / `Frame::Ping` / `Frame::Close`），
升级带来的收益是 0.30 的 HTTP/2 over WebSocket，那不在本仓面内。

**"能库就不自己实现"在 Web 平台面上的边界（本轮最重要的负面结论）**：

| crate | 版本 | 依赖 | 判定 |
| --- | --- | --- | --- |
| `deno_web` | 0.290.0（167 万下载） | **`deno_core ^0.412.0`（V8）** + `brotli` + `flate2` + `urlpattern =0.4.2` + `tokio` | **不可用**：整套 Web API（`Event` / `Blob` / `File` / `FormData` / `WebSocket` / 流）的 Rust 实现存在且质量很高，但硬依赖 `deno_core` 绑 V8。用它等于换掉 QuickJS，会连带作废现有 1038 个测试 |
| `web-streams` | 0.1.3 | `wasm-bindgen` | **不可用**：QuickJS 没有 `js-sys` externs |
| `web-streams-core` / `-ext` / `-polyfill` / `web-streams-rs` | — | — | crates.io **不存在** |
| `event-emitter-rs` / `async-event-emitter` | 0.1.4 / 0.1.5 | — | **形状不对**：这是 Rust 侧回调发射器，而 `EventTarget` 要求 JS 对象 + 原型链 + `addEventListener`/`dispatchEvent`/`once`/`capture`/`AbortSignal` 选项。算法 ~150 行，无可复用件 |

结论：**rquickjs 生态没有可直接复用的 Web 平台 crate**，
这不是"没搜到"，是"搜到了且都被引擎绑定排除"。因此 Web 平台面
按"底层用库、形状自建"分工（`WebSocket` → `tungstenite`；
`CompressionStream` → `brotli` + `flate2`；`FormData` → `form_urlencoded` +
自建 multipart；`Event`/`EventTarget` → 无可复用件，自建），
并且**每一条都写进 C 表登记理由**。

#### 5.19.5 生态语料实测：优先级要重排，`Intl` 不是缺口

在 `~/.pi/agent/npm/node_modules`（**299 个真实扩展包、17,671 个 JS/TS 文件、
119.6 MB**）上跑引用统计。这推翻了 P4c 的排期理由：

```
--- Intl.* ---
     88  Intl.Segmenter      ← 已落地
      2  Intl.NumberFormat  ← 已落地
      1  Intl.PluralRules   ← 已落地
      0  Intl.DateTimeFormat / Collator / ListFormat /
         RelativeTimeFormat / DisplayNames / Locale / DurationFormat
```

**`Intl` 剩下的六个构造器在 119.6 MB 真实扩展代码里出现 0 次。**
上一轮把 P4c（七个 Intl 构造器）排在 P2-G 之前，理由是"ECMA-402 覆盖面"。
实测不支持这个理由：生态不碰它们，因为 Node 自带的够用，扩展没动机重写。

真正有量的缺口在 Web 平台面：

| 缺口 | 语料引用 | 有库吗 |
| --- | --- | --- |
| `File` | 211 | `mime_guess`（MIME 推断） |
| `Event` | 187 | 无可复用件 |
| `EventTarget` | 70 | 无可复用件 |
| `ReadableStream` | 66 | 无（`deno_web` V8 绑定） |
| `Blob` | 64 | 无可复用件 |
| `navigator` | 57 | 自建 stub |
| `WebSocket` | 54 | **`tungstenite 0.30.0`** |
| `structuredClone` | 49 | 见 §5.19.6 |
| `Worker` | 49 | **rquickjs `AsyncRuntime`** |
| `setImmediate` | 42 | 自建宏任务队列 |
| `FormData` | 35 | `form_urlencoded` + 自建 multipart |
| `CustomEvent` | 32 | 无可复用件 |
| `gc` | 29 | 自建（`Runtime::run_gc`） |
| `reportError` | 21（旧口径） | **不做（§5.30.2）**：node v24.16.0 无此全局 |
| `WritableStream` / `TransformStream` | 16 / 15 | 无 |
| `MessageChannel` / `MessagePort` | 13 / 11 | `async-channel`（内部传输） |
| `CompressionStream` / `DecompressionStream` | 5 / 3 | **`brotli` + `flate2`（已在图）** |

**两条覆盖率的硬数字**（这是本轮最有用的产物）：

| 面 | 已覆盖 | 缺口 |
| --- | --- | --- |
| `node:*` 导入点（语料 41 个 specifier / 3,067 个导入点） | **96.3%**（2,954） | 3.7%（113） |
| Web 全局量引用（4,839 次引用） | **78.7%**（3,810） | **21.3%（1,029）** |

`node:*` 的 3.7% 缺口明细（这是剩下的全部）：

```
 21  node:worker_threads      7  node:vm          4  node:stream/promises
 13  node:perf_hooks          7  node:v8          4  node:stream/web
 12  node:test                6  node:http2       3  node:querystring
  7  node:https               5  node:dns/promises 3  node:diagnostics_channel
  7  node:tls                 5  node:util/types  2  node:console / node:sqlite
                                                          1  node:tty
```

**排期结论**：P4c 七个 Intl 构造器**降级为 P6**（不是删除——
`Intl.Collator` / `DateTimeFormat` 在 `pi-ai` 的 provider 层有用，
只是不在扩展面），**P4d Web 平台面前置到 P2-G 之前**。
理由是"能库就库"在两处的收益差一个量级：
`WebSocket` 一行依赖换 54 次引用，`Collator` 要新拉一个依赖族换 0 次引用。

#### 5.19.6 两条被细化的旧结论

**（a）`structuredClone` 不是"被反射缺口挡住"，是被"描述符缺口"挡住。**
上一轮记的是"无 `get_own_property_descriptor` / `as_map` / `as_set` / `as_date`"。
逐个核对 `rquickjs-core 0.12.2` 源码后，准确的说法是：

| 能力 | 0.12.2 有吗 | 备注 |
| --- | --- | --- |
| `Object::own_keys(Filter)` | **有** | `Filter::new().string().symbol()` 能拿到全部 own key（含不可枚举、含 symbol） |
| `Object::get` / `get_prototype` / `set_prototype` | **有** | 读值、读原型、设原型都够 |
| `Object::get_own_property_descriptor` | **无** | 分辨不出 accessor vs data、读不到 `get`/`set`/`writable` |
| `as_date` | **无** | `Date` 的内部值取不出 |
| `as_map` / `as_set` | **无** | `Map` / `Set` 只能当普通对象遍历，会丢插入序与身份 |

所以 `structuredClone` **可以**做（`own_keys` + `get` + `set_prototype` 足够覆盖
plain object / array / typed array / symbol 键），代价是
accessor 属性会退化成值、`Map`/`Set`/`Date` 三类要自建编码。
而 `assert` 的比较器**仍然必须留 JS**——它要的就是描述符。
**这两件事被上一轮混成一条了。**

**（b）`worker_threads` 的引擎底座已在 0.14 就位。**
docs.rs `rquickjs 0.14.0` 实测：`AsyncRuntime` 是 `Send + Sync`，
带 `drive` / `idle` / `execute_pending_job` / `is_job_pending` / `set_loader` /
`set_interrupt_handler` / `set_memory_limit` / `set_max_stack_size` / `set_gc_threshold` /
`set_promise_hook` / `set_host_promise_rejection_tracker`；
`Ctx` 带 `spawn` 与 `execute_pending_job`。
**结论不变**（每线程一个 `AsyncRuntime`，无新 crate），但**可以在不升 rquickjs 的
前提下先做**：`AsyncRuntime::new()` + 独立 OS 线程在 0.12.2 上同样存在，
缺的只是 `set_host_promise_rejection_tracker`（0.12 有等价物需核实）。
这把 P2-G 从"等 P0''"里解耦出来了。

#### 5.19.7 目标架构（Web 平台面，按"底层用库、形状自建"）

```
                          扩展源码（299 包 / 17,671 文件 / 119.6 MB）
                                     │
        ┌────────────────────────────┼────────────────────────────┐
        ▼                            ▼                            ▼
  node:* 96.3%                   Web 全局 78.7%              pi-* SDK
  24 族 Rust 拥有                  缺口 21.3%                  typebox 已落地
  （三层：行为/模块对象/导出表）           │                            │
        │                            │                            ▼
        │        ┌───────────────────┼───────────────────┐    pi-tui 文本面
        │        │                   │                   │    4 个导出，差分 0
        │        ▼                   ▼                   ▼         │
        │  ┌──────────┐      ┌────────────┐     ┌────────────┐    │
        └──┤ 可复用 crate│      │ 形状自建    │     │ 库+自建混合 │◀───┘
           │ tungstenite│      │ Event      │     │ WebSocket  │
           │ brotli 9.0 │      │ EventTarget│     │ tungstenite│
           │ flate2 1.1 │      │ navigator  │     │ Compress…  │
           │ mime_guess │      │ setImmediate│    │ brotli+flate2│
           │ form_url…  │      │ gc         │     │ File→mime_guess│
           │ async-channel│    │ reportError│    │ FormData→自建mp│
           │ rquickjs    │      │ structured…│     └────────────┘
           │ AsyncRuntime│      └────────────┘
           └──────────┘
```

**第十七轮补充**（库决策，明细见 §5.20 与 `PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.17）：
`tungstenite 0.28` / `brotli 9.0` / `flate2` / `mime_guess` / `num_cpus` 在缓存；
`WebAssembly` 用树内 `wasmtime 22`（0 新 crate）；`Event` 家族的语义参照是**已发布
但绑 `rquickjs ^0.11` 的 LLRT**（`llrt_events` / `llrt_abort` / `llrt_buffer` /
`llrt_stream_web`）；`deno_ast` 排除（swc 旧树会拉第二棵），要的只是它内部的
`swc_ts_fast_strip 58.0.0`（与本仓 swc pin 逐条相同，只加 1 个 crate）。

**分工判据（三条，按顺序问）**：

1. **算法/编解码有 crate 且不绑引擎？** → 用 crate。
   `WebSocket` 的帧编解码是最贵的一块，`tungstenite` 直接给。
2. **有 crate 但绑了别的引擎（`deno_web`→V8、`web-streams`→wasm-bindgen）？**
   → 不用，登记理由。**这不是"没找到"，是"找到了且被排除"**，
   两者在计划里的可信度不同，必须分开写。
3. **形状是 JS 对象语义（原型链 / 描述符 / 事件派发）？** → 自建。
   Rust 侧的回调发射器和 JS 的 `EventTarget` 不是同一个东西。

#### 5.19.8 本轮账

| 项 | 第十五轮 | 第十六轮 |
| --- | --- | --- |
| 全量测试 | 1026 / 0 失败 / 52 suite | **1038 / 0 失败 / 53 suite** |
| 覆盖门禁 | 31 wired | 31 wired（`--check` exit 0） |
| `pi-tui` 差分门 | 6 测试 / BMP + 抽样 / **3 失败** | **7 测试 / BMP + 平面 1-3 全量 + 两码点簇 / 全绿** |
| `src/tui/` clippy 告警 | — | **0** |
| `src/tui/` 行数 | 1,932（5 文件） | 1,976（5 文件，含 16 段 `WIDE_BY_DEFAULT`） |
| npm 语料覆盖基线 | 未测 | **`node:*` 96.3% / Web 全局 78.7%** |
| 库结论 | 15 轮 | 16 轮，**推翻 2 条**（`DOMException` 被 P0'' 挡住 / `notify` 最新版）、**加强 1 条**（RGI_Emoji） |


### 5.20 第十七轮：全网库检索（rquickjs 生态 / 引擎自带能力 / 可替换的自建实现，2026-10-02）

检索手段同前（crates.io API 核 `max_version` + `rust_version`、实扫 `.crate` 缓存、
解包读依赖与 API），**新增一步读 vendored 引擎源码** —— Web 平台面没有可依赖的
crate，而"引擎有没有这个类"前三轮都只凭 prelude 里的注释，注释是错的。
完整表见 `docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.17，本节只记结论与动作。

#### 5.20.1 已落地（本轮改完，1038 测试复测全绿，覆盖门 31/31）

1. **`DOMException` 的来源查清并纠正**：不是 P0''、也不是 prelude 片段，
   是引擎自带的类。证据链：`rquickjs-sys 0.12.2` vendor 的 quickjs-ng
   **0.15.1**（`quickjs.h:1410-1413`）在 `JS_AddIntrinsicAToB` 里安装它
   （`quickjs.c:62138-62395` / `:63338-63345`），而 `JS_NewContext` 一定会调
   `JS_AddIntrinsicAToB`（`quickjs.c:2536-2552`），宿主走的正是
   `AsyncContext::full`（`src/host.rs:3187` → `rquickjs-core 0.12.2/src/context/async.rs:157-166`）。
   独立复现：`typeof DOMException === "function"`，
   `new DOMException("x","AbortError").code === 20`。name→code 表是规范值：
   AbortError **20** / TimeoutError **23** / TypeMismatchError **17** /
   QuotaExceededError **22**。
2. **abort 理由改用真 `DOMException`**：`runtime/prelude.mjs` 新增
   `makeDomError(name, message, code)`（无引擎时回退 `Error`，`code` 仍写数字），
   `makeAbortError` 与 `AbortSignal.timeout` 走它；`runtime/timers-module.js`
   的 `abortError()` 优先用 `globalThis.DOMException`。
   `tests/pi_exec.rs` 加三条断言钉住 `name` / `code: 20` / `instanceof`。
3. **关闭 1 条具名分歧**：`src/runtime/builtins/crypto.rs` 的 `getRandomValues`
   改抛真 `DOMException`，`tests/node_crypto.rs` 里
   `/grv/*/isDomException` 从"已登记分歧"变成"与 Node 相等"，规则与文档同步删除。

#### 5.20.2 采纳：`swc_ts_fast_strip 58.0.0` 换掉自建 SWC 驱动

`operate(&SourceMap, &Handler, String, Options{ mode: StripOnly })` 就是
`src/ts_transpiler.rs`（686 行）里 `run_swc` / `transpile_inner` 做的事：
`Globals`/`SourceMap`/`Mark` 装配、`resolver`、`typescript::strip`、`Emitter` 回写。
它的 swc 依赖与本仓 workspace pin **逐条相同**（`swc_common ^26` / `swc_ecma_ast ^29` /
`swc_ecma_codegen ^32` / `swc_ecma_parser ^45` / `swc_ecma_transforms_base ^49` /
`swc_ecma_transforms_typescript ^55`），`swc_atoms 10.0.0` / `bytes-str 0.2.9` /
`swc_ecma_transforms_react 55.0.1` 已在 `Cargo.lock` → **只加 1 个 crate**（该 crate 本身不在缓存，需一次 `cargo fetch`）。
保留 `prepare.rs`（hashbang / import attributes）、`json_to_esm`、`SourceKind`。
验收：`module_forms` + `real_ts_extension_loads_unmodified` + 79 个上游示例。

#### 5.20.3 排除与参照（登记，避免重搜）

| 项 | 版本 | 结论 |
| --- | --- | --- |
| `deno_ast` | 0.53.3 | 排除：edition 2024 + swc exact pin 在旧树（`=17.0.1/=18.0.0/=27.0.7`，本仓 26/29/45）→ 会拉第二棵 SWC 树。要的只是它内部的 `swc_ts_fast_strip` |
| `llrt_*`（`llrt_events` / `llrt_abort` / `llrt_buffer` / `llrt_stream_web` …，43 个） | 0.8.1-beta | **已发布（Apache-2.0）但不能依赖**：全部 pin `rquickjs ^0.11`（本仓 0.12.2），且用 `unsafe impl JsLifetime` + `llrt_hooking`/`llrt_utils_watts`；→ **W1/W4/W5/W7 的语义参照**（`llrt_events/lib.rs` 505 行 `Emitter`、`llrt_abort/abort_signal.rs` 280 行、`llrt_buffer/blob.rs` 278 + `file.rs` 124） |
| `deno_web` / `deno_node` | 0.290 / 0.197 | 排除（第十六轮已断）：硬依赖 `deno_core ^0.412`（V8）。用 = 换引擎 |
| `rquickjs-extra`（timers/console/url/os/sqlite） | 0.2.1 | 排除：`rquickjs >=0.10,<0.12` |
| `wasmi` | 2.0.0 | 暂不接：MSRV 1.86 > workspace 声明 1.85；**`WebAssembly` 全局用树内 `wasmtime 22`，0 新 crate** |
| `tinywasm` / `wasmtime 49` / `oxc_parser 0.152` | — | 排除：MSRV 1.98 / 1.96 / 1.96 |
| `whatwg_streams` | 0.1.0-alpha.11 | 候选（MIT、纯 Rust、无引擎绑定）→ W7 的 Rust 侧算法；alpha，先读不接 |
| `deno_media_type` | 0.4.0 | 候选（MIT、edition 2021）→ W5 的 `type` 解析；与 `mime_guess 2.0.5` 分工 |

#### 5.20.4 两条待决策 / 一条待接

- **待决策**：`oxc_resolver 11.24.3` 的 MSRV 是 **1.95**，workspace 声明
  `rust-version = "1.85"`。第十六轮按"本机 1.95"把它算作可用，但同一个判据
  下 `criterion`（1.86）被排除。要先决定 MSRV 政策（升到 1.95 还是继续守 1.85），
  再决定它进不进 P5 的模块解析对照。
- **待决策**：`deno_media_type` 与 `mime_guess` 是二选一还是并用（`Blob.type`
  的规范化用 `MediaType::parse` 一次，扩展名推断用 `mime_guess`）。
- **待接**：`rquickjs 0.14.0`（2026-09-17，MSRV 1.87）的 `Exception::throw_dom` /
  `intrinsic::DOMException` / `execute_pending_job` / `instance_of` /
  `Params::is_constructor` 五项；挡路石仍是 0.13 起的 `ArrayBuffer::as_bytes`
  unsafe 化，走 `vendor/` patch（既有先例）。

#### 5.20.5 本轮账

| 项 | 第十六轮 | 第十七轮 |
| --- | --- | --- |
| 全量测试 | 1038 / 0 失败 / 53 suite | **1038 / 0 失败 / 53 suite**（复测，含新断言） |
| 覆盖门禁 | 31 wired | **31 wired（`--check` exit 0）** |
| 已关闭的具名分歧 | — | **1 条**（`node:crypto` `/grv/*/isDomException`） |
| 库结论 | 推翻 1 / 修正 1 / 加强 1 / 确认 1 | **采纳 1（只加 1 crate）/ 排除 6 类（另 2 类复核不变） / 参照 3 / 修正 2** |
| 生态覆盖基线 | `node:*` 96.3% / Web 78.7% | 不变（本轮不动实现面） |

### 5.21 第十八轮：`swc_ts_fast_strip` 落地（TS 管线换库，2026-10-02）

§5.20.2 记的是采纳结论，本轮把代码换完。完整分档表见
`docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.18，这里只记动作与验收。

#### 5.21.1 换完的东西

1. **依赖**：workspace 与 `pi-extensions` 各加一行 `swc_ts_fast_strip =58.0.0`
   （精确 pin）。`cargo fetch` 实测 `Cargo.lock` 净增 **12 包**：本体 +
   `swc_sourcemap` / `base64-simd` / `vsimd` / `data-encoding` / `bitvec` /
   `radium` / `tap` / `wyz` / `funty` / `if_chain` / `outref`。后 11 个来自该
   crate 对 `swc_common` 的无条件 `features = ["sourcemap"]`；SWC 主体
   （`common ^26` / `ast ^29` / `codegen ^32` / `parser ^45` / `transforms_*`）
   与本仓 pin 逐条重合，**0 新增**。
2. **管线**：删掉 `src/ts_transpiler.rs` 的 `run_swc` / `transpile_inner`（76 行），
   改成 `strip_only`（`Mode::StripOnly`，原地擦除）→ 若返回
   `ErrorCode::UnsupportedSyntax` 再走 `transform`（同库 `Mode::Transform`）。
   `swc_ecma_transforms_base` / `swc_ecma_transforms_typescript` /
   `swc_ecma_visit` 三个 direct 依赖退出 `pi-extensions/Cargo.toml`
   （仍由新库传递引入）；`swc_common` / `swc_ecma_ast` / `swc_ecma_codegen` /
   `swc_ecma_parser` 保留，`transpile_as_es` 与 `json_to_esm` 还要直接用。
3. **缓存**：`src/module_cache.rs` 的 `CACHE_VERSION` 1 → 2（管线变了必须失效）。
4. **三件必须自己做**：① `HANDLER.set(&handler, || operate(..))` —— 拒绝路径只认
   thread-local `HANDLER`，不设 scoped TLS 的后果是"既不报错也不擦除"，`enum`
   原样留在输出里；② 自建 `DiagnosticSink(Arc<Mutex<Vec<String>>>)` 实现
   `swc_common::errors::Emitter`，诊断进 `tracing::debug!` 而不是 stderr；
   ③ `catch_unwind` 把库内 `assert!`/`expect` 的 panic 转成
   `TsError{ code: Unknown }`（`pi-client` / `pi-tui` / `pi-chord` 已有 6 处同型先例）。

#### 5.21.2 行为变化（两条纠错 + 一条收益）

| 构造 | 换前 | 换后 |
| --- | --- | --- |
| `enum` / `namespace` / 构造器参数属性 / `export =` | 静默擦除（enum）/ 依 `strip` 版本（未定义行为）：模块能解析，运行时 `E is not defined`，参数属性字段永不赋值 | 同库 `Mode::Transform`：`var E;(function(E){…})(E||(E={}))`、`this.x = x`，值真的存在 |
| 其余全部（注解 / `interface` / `type` / 泛型 / `import type` / `declare`） | 擦除，但 codegen 会重排整篇 → **行号漂移**，栈里的行号不是作者写的那一行 | 编辑计划原地擦除 → **行号保真** |
| 真实语料 | — | 上游 79 示例 + `packages/**` 实测 **0 处 `enum`** → 回退路径几乎不触发，只在用户自写扩展里出现 |

这不是回归：旧行为产出的是"能解析但语义错"的代码，新行为产出的是 tsc / tsx /
esbuild 会给的代码。

#### 5.21.3 验收

| 项 | 结果 |
| --- | --- |
| `cargo test -p pi-extensions --offline --no-fail-fast` | **1041 通过 / 0 失败 / 53 suite**（第十七轮 1038；+3：enum 值化 / 参数属性赋值 / 行号保真） |
| `python3 pi-rust/scripts/extension_module_coverage.py --check pi-rust` | `baseline wired: 31   measured wired: 31`，exit 0 |
| `cargo clippy -p pi-extensions --all-targets --offline` | `ts_transpiler.rs` **0 新增告警**（文件内 10 条全部是既有的 `missing_docs` ×9 + `thread_local` const 提示 ×1） |
| `Cargo.lock` 净增 | 12 包（全部可离线解释，见 5.21.1） |

#### 5.21.4 本轮账

| 项 | 第十七轮 | 第十八轮 |
| --- | --- | --- |
| 全量测试 | 1038 / 0 失败 / 53 suite | **1041 / 0 失败 / 53 suite** |
| 覆盖门禁 | 31 wired | 31 wired（`--check` exit 0） |
| 自建可换库的存量 | 1 处已定点 | **0 处**（唯一一处已落地） |
| 库结论 | 采纳 1（仅调研） | **落地 1（+12 包）/ 退役 76 行自建驱动**；本轮另排除 5 类（jstime、fn0-ski、quickjs-rusty、ferrijs-std、viperjs）、新增可用 1 个（`urlpattern 0.6.0`，只加 1 包） |
| 生态覆盖基线 | `node:*` 96.3% / Web 78.7% / 合计 85.6% | 不变（本轮不动兼容面） |

#### 5.21.5 下一步（顺序仍按生态压力，不按编号）

1. **P4d W1** `Event` / `EventTarget` / `CustomEvent` / `AbortSignal`：语料 289 次
   引用，是最大的单个缺口。无引擎外库可用 → 以 LLRT `llrt_events`（`Emitter`
   505 行）/ `llrt_abort`（280 行）为语义参照自建，验收对 Node 实测。
2. **P4d W2** `navigator` / `setImmediate` / `gc` / `reportError`（`num_cpus 1.17`
   在缓存，`gc` 用 `Runtime::run_gc`）。
3. **P4d W5** `File` (211) / `Blob` (64) / `FormData` (35)：`mime_guess 2.0.5`
   （缓存）+ 可选 `deno_media_type 0.4.0`；multipart 自建约 120 行。
4. **P2-G `worker_threads`**：底座是 rquickjs `AsyncRuntime` + `Ctx::spawn`（引擎
   能力，不是 crate），**不必等 P0''**。
5. **P5 差分门通用化**（`similar 2.7` + `proptest 1.11`，都离线可得）——它要给
   1–4 验收，所以排在它们后面而不是最后。
6. **P6a `fs.watch`**（`notify 8.2.0` 在缓存，MSRV 1.77）+ **P6b Brotli**
   （`brotli 9.0.0` 在缓存）；落地 P6a 时顺手清掉根 `Cargo.toml:236` 的
   `notify = "6.1"` 死声明。

### 5.22 第十九轮：P4d-W1 落地（`Event` / `EventTarget` / `CustomEvent` / `MessageEvent` + `AbortSignal` 重写，2026-10-02）

§5.21.5 的第 1 条是本轮做的事。完整分档与语料实测见
`docs/PLUGIN_ECOSYSTEM_LIB_MAP.md` §2.19，这里只记动作、判据与验收。

#### 5.22.1 先问库：这一族确实没有可依赖的实现（四类候选四类死因）

| 候选 | 死因 |
|---|---|
| `llrt_events` / `llrt_abort` 0.8.1-beta | pin `rquickjs ^0.11`；本仓 0.12.2 → cargo 里两条依赖线各链一份 `rquickjs-sys`，链接期撞 quickjs-ng 符号。**只能当语义参照**（已解包读源：`llrt_events/src/lib.rs` 505 行 `Emitter`、`llrt_abort/src/abort_signal.rs` 280 行） |
| `rquickjs-extra` / `ferrijs` / `rquickjs-extension` | MSRV 越线（1.88）或 rquickjs ^0.13（同一条撞符号），且模块表里没有 events |
| `rong_event` / `use-event-target` | MSRV 1.95，远超 workspace 声明的 1.85 |
| `webbind` / `jsbind` / `wasm_evt_listener` / `gloo-events` / `web-sys` | wasm-bindgen 系：目标是"把 Rust 编译进浏览器"，方向与本仓相反 |

唯一登记进 W6 备选的是 `rquickjs-serde 0.6.1`（`rquickjs ^0.12`，MSRV 未声明）——它是
`serde` 桥，对 `structuredClone` 有用，对 events 无用。

**决定：自建，参照 node v24.16.0 的 `internal/event_target`（1198 行）。** 不是参照
WHATWG 文本，因为生态读的是 node 的实现形状。

#### 5.22.2 语料实测（方法：`rg --no-ignore --hidden -o -F <pat> <dir> | wc -l`）

必须带 `--no-ignore --hidden`：`~/.pi/agent/npm/node_modules` 下有 `.gitignore`，
不带这两个开关 ripgrep 返回 0（本轮踩到并记录）。语料 299 包 / 13,235 个
js|mjs|cjs：

`addEventListener` 1,644 · `AbortSignal` 1,252 · `removeEventListener` 908 ·
`onabort` 624 · `new AbortController` 295 · `EventTarget` 229 · `dispatchEvent` 210 ·
`CustomEvent` 97 · `new Event(` 52 · `extends EventTarget` 24 · `new CustomEvent(` 8 ·
`new EventTarget` 4 · `instanceof Event` 2。

直接路径（都在语料里）：`eventsource`（`class ErrorEvent extends Event`）、
`undici`（`WebSocket` / `FileReader` / `EventSource` 三个 `extends EventTarget`）、
`linkedom`、`@mixmark-io/domino`、`defuddle`。

#### 5.22.3 差分门的建法（这是本轮的方法论产出）

`tests/fixtures/web_events_probe.mjs`（639 行）导出 `probe()`，**同一份源码在两个
地方跑**：node v24.16.0 下落成 `fixtures/web_events_node.json`（48 键 / 325 行），
宿主内由 `tests/web_events.rs` 重放，逐叶子 diff，分歧路径形如
`/abortDispatch/seen/0/targetIsSignal`。

三条设计点，都可复用：

1. **记录观测值，不做断言。** 每条 case 是 `record(key, fn)`，抛错记成
   `{threw, code}`，于是"两边都抛同一种错"也是一个可 diff 的观测值。
2. **只保留生态能观察的东西。** `shape()` 过滤掉非 `Symbol.` 前缀的符号——node 的
   `Symbol(kTarget)` / `nodejs.internal.kHybridDispatch` / `nodejs.util.inspect.custom`
   是它自己的实现细节，不该进基线。
3. **录制进程要能活下来。** node 把监听器抛出的错误 rethrow 到
   `process.nextTick`，默认会杀掉录制（第一次录出来是**截断的** JSON）。探针里装
   `process.on("uncaughtException")` 吞掉它，48 个键才录全。

#### 5.22.4 必须复刻的 node 细节（六条 + 三条）

1. `Event.prototype.type` 的 brand check 是**鸭子类型**：`typeof v?.[Symbol("type")] === "string"`。
   所以继承读 `customEvent.type` 正常，而
   `Event.prototype.type.call(new CustomEvent("y"))` 抛 `ERR_INVALID_THIS`
   （探针记 `typeOnOtherEvent: "TypeError"`）。
2. 监听器列表是**每类型一条链表**，不是 `Set`：`once` 先摘再调、监听器自摘不影响本次
   遍历、dispatch 期间新增的监听器不参与本次。
3. **`capture` 是身份的一部分，但 `removeEventListener(type, fn, true)` 不是 capture 变体**
   （node 写 `options?.capture === true`，而 `true.capture` 是 `undefined`）。实测：
   `add(true)` + `add(false)` + `add({capture:true})` → 2 个；`remove(true)` 摘掉的是
   **非** capture 那个。
4. 监听器抛错被隔离，`dispatchEvent` 返回 `!defaultPrevented`。node 的隔离是
   `process.nextTick(() => { throw err })`；本宿主没有进程级异常汇 → 丢弃错误、继续派发。
5. `stopImmediatePropagation` 之后 **`passive` 监听器仍然执行**
   （node 的 `iterationCondition` 是 `resistStopPropagation || passive || event[kStop] !== true`）。
6. 重入 dispatch 抛的 `ERR_EVENT_RECURSION` 是**普通 `Error`，不是 `TypeError`**。
   本轮先写成 `TypeError` 被差分门抓住——差分门第一次在开发过程中生效。

另加三条：`onabort` 是 accessor（`enumerable: true, configurable: true`），且 **abort
之后 node 不清空 `signal.onabort`**；`Event.prototype` 的 19 个成员除 `constructor` /
`Symbol.toStringTag` 外**全部 enumerable**，且 `Object.getOwnPropertyNames` 的顺序
也被烤进基线；`isTrusted` 是**不可配置**的 accessor。

#### 5.22.5 `AbortSignal` 改动

`AbortSignalPolyfill extends EventTarget`，`_fire` 改成"先置 `aborted`/`reason`
（监听器内要能读到 `signal.aborted === true`，这是 node `abortSignal()` 的顺序）再
`this.dispatchEvent(new Event("abort"))`"。换来的四件事：
`AbortSignal.abort() instanceof EventTarget` / `instanceof Event` 为真；
`addEventListener(type, fn, {signal})` 有了真实现（abort 时自动摘监听器，注册前已
abort 则静默不注册）；`event.timeStamp` 是正数且优先走 `performance.now()`。
`AbortSignal.timeout(ms)` 的 `TimeoutError`（code 23）语义**一字未动**。

`tests/pi_exec.rs` 的 `abort_controller_polyfill_matches_the_dom_subset`、
`tests/timers.rs` 的 `abort_signal_timeout_aborts_with_a_timeout_error`、
`tests/sdk_modules.rs` 的 `loader.signal instanceof AbortSignal`、`tests/fetch.rs` 的
两处 abort、`tests/pi_ai_provider.rs` 的取消路径——全部保持绿。

#### 5.22.6 验收

| 项 | 结果 |
| --- | --- |
| `cargo test -p pi-extensions --offline --no-fail-fast` | **1044 通过 / 0 失败 / 54 suite**（第十八轮 1041 / 53；+1 文件 / +2 用例） |
| `python3 scripts/extension_module_coverage.py --check pi-rust` | `baseline wired: 31   measured wired: 31`，exit 0 |
| `tests/web_events.rs` 差分门 | 48 观测点，**已登记分歧 0** |
| `tests/web_events.rs` clippy | 0 新增告警 |
| prelude | 6,950 → **7,678** 行（+728；唯一变差的数，见 §2.19 F） |
| 宿主全局 | 274 → **294** 个名字；优先级集合 56 个里 33 在 / 23 缺 → **37 在 / 19 缺** |

#### 5.22.7 下一步（顺序不变）

1. **P4d W2** `navigator` / `setImmediate` / `gc` / `reportError` / `performance`
   （`num_cpus 1.17.0` 在缓存；`gc` 用 `Runtime::run_gc`，0 新 crate）。
2. **P5 差分门通用化**（`similar 2.7` + `proptest 1.11`，都离线可得）——要给 W3..W8
   验收，所以提前。
3. **P4d W5** `File` / `Blob` / `FormData`（`mime_guess 2.0.5` 在缓存）。
4. **P2-G `worker_threads`**（rquickjs `AsyncRuntime` + `Ctx::spawn`，不必等 P0''）。
5. **P4d W3** `WebSocket`（`tungstenite 0.28` 在缓存）。
6. **P6a `fs.watch`**（`notify 8.2.0` 在缓存）+ **P6b Brotli**（`brotli 9.0` 在缓存）。
7. **P0'' rquickjs vendored 升级**（独立提交）。

### 5.23 第二十一轮：clippy 归零 + rquickjs 0.13/0.14 的 `unsafe` 边界实测（2026-10-02）

#### 5.23.1 P0 退出标准兑现：343 → 0

计划 P0 一直写着"`cargo clippy --all-targets -- -D warnings` 归零"，
但从未真正达成——接手时 lib 目标有 **343 条**告警。本轮清零：

| 阶段 | 数字 | 手段 |
| --- | --- | --- |
| 接手时 `cargo clippy -p pi-extensions --lib` | 343 | — |
| 非 `missing_docs` 归零后 | 194 | `async_with!` → `async_with()`、`NodeCallDeps`、`Side<'a>`、删陈旧副本 |
| 本轮补完 `missing_docs` 后 | **0** | 18 个文件 194 条公开项补文档 |
| `cargo clippy -p pi-extensions --offline --all-targets` | **0** | 含 tests / benches / examples |
| `cargo test -p pi-extensions --offline --no-fail-fast` | **1044 通过 / 0 失败** | 54 个测试二进制 |

#### 5.23.2 内聚性重构（P0 点名的 `private_interfaces`）

`host_node_call_dispatch` 原来 11 个位置参数，其中 8 个是宿主依赖
（bridge / policy / fs / roots / admit / rollout / actor / facts）。
拆成 `NodeCallDeps<'a>` 借用结构体后降到 4 个。同理
`assert::diff::error_diff` 的 `actual` / `actual_kind` 永远成对出现，
合成 `Side<'a> { text, kind }`——拆成两个位置参数就是等着被写反。
`NodeError` 收窄到 `pub(crate)`，`IsolatedJsExtensionHost::shared_state` 直接删。

#### 5.23.3 库边界复核：rquickjs 0.13 / 0.14 把 typed array 读取推进 `unsafe`

联网复核 crates.io 与上游 CHANGELOG（`DelSkayn/rquickjs`，仓库已从
`Bytedance` 迁走，搜 `Bytedance/rquickjs` 会 404）：

```
0.14.0  2026-09-18
0.13.0  2026-09-08
0.12.2  2026-07-27   <- 当前
```

0.13.0 的 Breaking Changes：

> `TypedArray::as_bytes`、`ArrayBuffer::as_bytes` 和
> `ArrayBuffer::as_slice` 现为 `unsafe fn`，不健全的
> `AsRef<[T]>` impl 被移除。

读上游 `core/src/value/typed_array.rs` 确认 **0.14 没有任何安全替代**：
`as_bytes` / `as_slice` 是 `unsafe`，`as_raw()` 只给
`NonNull<[u8]>`（同样需要 `unsafe` 解引用），写方向的
`new_copy(ctx, src)` 是 Rust → JS，读方向没有。

**影响面**：`pi-extensions` 全仓只有 2 个真实调用点
（`host.rs:6895` 的 `node_call` payload、`host.rs:7267` 的 http 响应体），
都在 `#![forbid(unsafe_code)]` 之下。

**结论与方案**：P0'' 升 0.14 不能只改版本号，需要一个**极小的
`unsafe` 孤岛 crate**（例如 `pi-extensions-ffi`，只暴露
`fn typed_array_to_vec(&TypedArray<'_, u8>) -> Vec<u8>`，内部
`unsafe { array.as_bytes() }` 之后立刻 `to_vec()`，不跨语句持有切片）。
理由是 rquickjs 自己给的安全契约就是"切片在 JS 再跑一次之前有效"，
而这两个调用点都在单次 hostcall 内同步拷贝，契约成立；
把这两行 `unsafe` 关掉不是"更安全"，是让上层用
`Vec<u8>` + serde 重走一遍同样的内存。

**0.14 的收益**（值得为它做孤岛 crate）：
- `Exception::throw_dom` + `intrinsic::DOMException`——DOMException
  是 W3C Web 异常类型，Node 有、Web extensions 会用，0.12 完全没有；
- 修 `Ctx::execute_pending_job` 把抛异常的 job 当成功（异常留在 runtime 上）；
- 修 `Object::instance_of` 在非实例时留下 pending exception；
- 修 `parallel` feature 下持 runtime 锁 drop `Context` 死锁；
- 底层升到 quickjs-ng 0.16.2。

#### 5.23.4 全网库检索（第二十一轮，2026-10-02）

crates.io API 实测（`max_stable_version` / 下载量）：

| 用途 | crate | 最新 | 本仓现状 | 判定 |
| --- | --- | --- | --- | --- |
| JS 引擎 | `rquickjs-core` | 0.14.0 | 0.12.2 | 升，但需 unsafe 孤岛（§5.23.3） |
| serde 桥 | `rquickjs-serde` | 0.8.0 | 未用 | 与 0.14 配套，可在 P0'' 一并评估 |
| 文本差分 | `similar` | 3.2.0 | 缓存 2.7.0 | P5 通用化前必须复核 3.x 破坏性变更 |
| MIME 推断 | `mime_guess` | 2.0.5 | 缓存 2.0.5 | W5 `File`/`Blob` 直接用 |
| 文件监听 | `notify` | 8.2.0 | 根 `Cargo.toml:240` 声明 `"8.2"`，未进 lock（声明未用） | P6a；顺手删死声明 |
| CPU 核数 | `num_cpus` | 1.17.0 | 缓存 1.17.0 | W2 `navigator.hardwareConcurrency` |
| WebSocket | `tungstenite` | **0.30.0** | 缓存 0.28.0 | W3；升 0.30 前读 changelog |
| Brotli | `brotli` | 9.0.0 | 缓存 9.0.0 | P6b |
| 补间曲线 | `diff` | 0.1.13 | 未用 | `similar` 之外的备选，不加 |
| URL | `url` / `url-parse` | — | 自建 `node:url` | 已原生化且过差分门，不换 |

**检索方法学补充**（延续 §2.20 的结论）：crates.io 关键词搜索对本任务
基本无用——`q=javascript` 返回的是 `getrandom` / `wasm-bindgen`。
有效的做法是**按缺口反查**：先从 `runtime/builtins/` 列出宿主还没提供的
全局名（`navigator` / `performance` / `reportError` /
`structuredClone` / `FormData` / `Worker` / `WebSocket`），
再对每个缺口单独查 crates.io 的精确名。

#### 5.23.4a `similar` 2.7 → 3.2 的破坏性变更复核（联网读 CHANGELOG，2026-10-02）

P5 一直挂着"接 `similar` 3.2.0 之前必须复核"。复核完成，结论是**能接，
但要改一处断言**。

**3.0.0 的破坏面**（上游 CHANGELOG 原文归纳）：

| 变更 | 对 P5 差分门的影响 |
| --- | --- |
| `TextDiff` 不再暴露 `old_slices` / `new_slices` | 改用 `old_slice` / `new_slice` / `iter_old_slices` / `old_lookup` |
| `iter_changes` 遇到越界 `DiffOp` 现在 **panic**，不再静默截断 | 更好；但要求差分门喂进去的一定是合法 range |
| `get_diff_ratio` 改名 `diff_ratio` | 改名即可 |
| `utils::diff_lines_inline` 签名改为 `( &TextDiff, options )` | 改调用点 |
| MSRV 提到 1.85、edition 2024 | MSRV 1.85 正好等于 workspace 声明值，无冲突 |
| **`Algorithm::Myers` 改为 Git 风格有界非最小切分** | ⚠️ 差分门的黄金输出会变；要旧行为用新增的 `Algorithm::RawMyers` |

**3.x 新增、且正是 P5 缺的**：

- `TextMerge` —— 结构化三路合并 + diff3 冲突输出。现在差分门只能做
  两路比对并把分歧列出来；三路合并（"宿主输出 / 录制输出 / 新一版期望"）
  是这套门天然该有的第三种模式，`TextMerge` 直接给了。
- `WhitespaceMode` + `TextDiffConfig::whitespace_mode` —— Git 风格
  `-b` / `-w`，扩展作者格式化差异不该算兼容分歧。
- `CachedLookup` —— 虚拟/计算序列的惰性物化。

**判定**：P5 接 3.2.0，但差分门里凡是断言 `Algorithm::Myers` 具体切分的
地方要么改 `RawMyers`（要旧行为），要么把断言从"逐 op 相等"放宽到
"编辑距离相等 + 冲突段落相等"——后者才是差分门真正要断言的东西。

#### 5.23.5 缺口实测（哪些全局还缺）

`runtime/builtins/` 23 个 Rust 拥有的虚拟模块 + prelude 已覆盖
`setImmediate` / `clearImmediate` / `queueMicrotask`。仍然**完全缺失**的：

```
navigator   performance   reportError   structuredClone
FormData    Worker        WebSocket     EventSource
```

`Blob` / `File` 在 `runtime/builtins/buffer.rs` 已有，W5 只需补
`FormData` 与 `mime_guess` 驱动的类型推断。

#### 5.23.6 下一步（顺序调整）

原 §5.22.7 的 1..7 顺序不变，但 **P0'' 拆成两半**：

- **P0''-a（先做，不依赖网络）**：`pi-extensions-ffi` unsafe 孤岛 crate
  + 两个调用点迁移 + 孤岛 crate 自己的 `unsafe` 审计测试；
- **P0''-b（后做）**：升 `rquickjs-core` 0.12.2 → 0.14.0，
  吃掉 `DOMException` 与四个 upstream 修复。

其余顺序：W2 → P5 差分门通用化（先复核 `similar` 3.x）→ W5
`File`/`Blob`/`FormData` → P2-G `worker_threads` → W3 `WebSocket`
（先读 `tungstenite` 0.29/0.30 changelog）→ P6a `fs.watch` → P6b Brotli。


#### 5.23.7 workspace 范围的诚实账（未收口，不在本轮范围）

计划 §2 P5 第 5 条写的是 `cargo clippy --workspace --all-targets -- -D warnings`
归零。实测 workspace 远不止 `pi-extensions`：

| crate | 告警数 | 主要来源 |
| --- | --- | --- |
| `pi-extensions` | **0** | 本轮清零 |
| `pi-tui` | ~120 | `lib.rs` 38 / `core/overlay.rs` 27 / `components/status_indicator.rs` 17 … |
| `pi-coding-agent` | ~30 | `interactive/mod.rs` 24 / `interactive_loop.rs` 4 |
| `pi-ai` | 24 | `providers/discovered.rs` 18 / `registry.rs` 3 / `bedrock_converse.rs` 4 |

这三 crate 不在 pi 插件的改造面内，且 `pi-tui` / `pi-coding-agent`
有各自的收口计划。本轮不越界处理，把这条从"已完成"改回
"按 crate 分批收口，`pi-extensions` 已达成"，避免 P0 的退出标准
继续挂着一个没兑现的 `--workspace` 字样。


### 5.24 第二十二轮：W2 落地（`performance` / `navigator` / `setImmediate`）（2026-10-02）

#### 5.24.1 先说结论：W2 落地，但差分门抓出三个真 bug

差分门第一次运行是 **12 条分歧**。收尾时是 **0 条**。中间三个是实现错，
不是语料错，也不是白名单能解释的——所以先记这三个，它们是这一轮真正的产出。

| # | 现象 | 根因 | 修法 |
| --- | --- | --- | --- |
| 1 | `performance.measure("m", "缺失", "存在")` 不抛异常，返回一个 measure | `measureBound(value)` 忽略 `which`，`startMark` 与 `endMark` **都写成 `startMark` 键**，后一个覆盖前一个；宿主拿到的 start 是"存在"的那个 mark。单参数调用恰好是对的，所以两参数路径上这个 bug 对任何只测一端的用例都隐形 | `measureBound(which, value)`，键名 `[which + "Mark"]` / `[which + "Time"]` |
| 2 | `measure` 抛的 `TypeError` 上 `code === undefined`、`instanceof DOMException === false` | prelude 里 `err.code = envelope.code` 对 `DOMException` 实例赋值——QuickJS 的 `code` 是 `DOMException.prototype` 上**只有 getter 的访问器**，严格模式下赋值抛 `TypeError` | 非 DOM 分支才走字符串 `code`；DOM 分支用 `Object.defineProperty` 装自有属性 |
| 3 | 修完 2 之后 `code` 变成 `-1` 而不是 12 | QuickJS-ng 的 `DOMException` 构造器**不实现 legacy code 表**（`quickjs.c:62150` 的 `js_dom_exception_names_table` 只被 `code` getter 读，构造器把 `s->code` 留在 -1） | 宿主把 legacy code 通过 envelope 的 `domCode` 传出去，prelude 装成自有属性 |

第 3 条是本轮最值得记的一条：**"引擎自带 `DOMException`" 和 "node 的
`DOMException`" 不是同一个东西**。§5.23 已经因为 `DOMException` 排进
P0''-b 的升级理由，本轮又给它加了一条：升级之前必须自己补 code 表。

#### 5.24.2 顺带被 node 实测纠正的四个假设

写 `tests/fixtures/web_platform_probe.mjs` 时按 spec 猜了四处，node 全部
不同意。`probe` 顶部注释逐条记了"这条是实测的"：

| 猜的 | node v24.16.0 实际 |
| --- | --- |
| `measure(name, 未知 mark)` 抛裸 `SyntaxError` | 抛 **`DOMException`**：`instanceof` 为真、`name === "SyntaxError"`、`code === 12`，三者同时成立 |
| 缺 mark 的 message 是 spec 风格的 `Failed to execute 'measure' on 'Performance': …` | `The "x" performance mark has not been set`——不点名 `measure`，且是 "has not been set" 不是 "not found" |
| start 缺失先于 end 缺失被报出 | **end 先**：`measure("m","no-a","no-b")` 报 `"no-b"` |
| duration 应该是非负的 | 不 clamp：`measure("m", mark, 0)` 得到**负** duration |

第 2、3 条直接改变了 `PerformanceState::measure` 的实现（先解析 end）和
`MeasureError::message` 的文本；第 1、4 条进了探针的断言。

#### 5.24.3 一个原本会漏掉的分支：`mark()` 的 TypeError 不是 DOMException

`performance.mark()` 无参在 node 上抛 `TypeError`、`code === "ERR_MISSING_ARGS"`、
`instanceof DOMException === false`。原来的 prelude 判据是"envelope 带 `name`
就抛 `DOMException`"，对这一条会答错——**错误类别的判定依据必须是数值
`domCode`，不是 `name`**。这条已进探针（`marks.markWithoutName`），因为
"类和名字都像"是最容易复发的错。

#### 5.24.4 `NodeError` 撞上 `result_large_err`：值不值得为一个字段付 37 条告警

给 `NodeError` 加 `dom_code` 之后，结构体从 120 字节变成 128，clippy 的
`result_large_err` 阈值是"大于等于 128"，于是 **37 个函数同时开始告警**。
这不是 37 个问题，是同一个问题的 37 个视图。处置：

- 不加字段。`js_error_name` 从 `Option<String>` 换成 `Option<&'static str>`
  （`throwable_name()` 把闭集 intern 掉，集合外的名字直接丢），`dom_code`
  用 `u32` + 0 作哨兵而不是 `Option<u32>`。
- 净效果：**120 → 108 字节**，比加字段之前还小，`clippy` 归零。

顺带修掉 `web_platform.rs:592` 一处 `redundant closure`——上一轮加
`wall_clock_ms` 时留下的，说明 §5.23 记的"clippy 0"是在加这个函数**之前**
测的。

#### 5.24.5 差分门的一个逻辑错误：`accepted_divergence` 的极性反了

`tests/web_platform.rs` 里的 `accepted_divergence` 原本写成"路径在白名单里
就 panic"，注释说这是"规则不再描述现实就失败"。实际效果相反：只要白名单里
的路径**真的**分歧就 panic，所以任何一条白名单都永远写不进去。改成：

- 分歧且不在白名单 → 失败（原有语义）。
- 在白名单里但**没有**分歧 → 失败，并报"这条白名单不再需要"。

现在的 6 条白名单每条都带原因，且 `ACCEPTED` 里没有一条是凑数的。

#### 5.24.6 `tests/host_globals.rs`：把"进度数字"从文档变成测试

写这一轮的数字时发现一件计划层面的事：§5.15.4 说优先级集合 56 个、
"37 在 / 19 缺"（§5.22 的数），但按 §5.15.4 自己写下的名单重数，得到的是
另一个答案，而且方向是"少一个"。**逐轮手抄的进度数字已经不可复现**。

处置：名单搬进 `tests/host_globals.rs`，拆成两张——

- `LANDED`（39 个）必须存在。少一个就是回归。
- `PENDING`（23 个）必须**不存在**，每条注明欠它的计划行（W3/W4/W5/W6/W7/W8…）。

收益是后半张：W3 落地 `WebSocket` 的那天，这个测试会失败并告诉你要销哪一行，
而不是让一个缺口从没人验证的文档里悄悄消失。同一手法已经在
`web_platform_probe.mjs` 的 `uncovered` 块上用过一次。

实测口径（一次性探针，`Reflect.ownKeys(globalThis)` 去 `Symbol(`）：

| 项 | 数字 |
| --- | --- |
| `globalThis` 名字总数 | **306**（§5.22 记 294，口径不同，不可相减） |
| `LANDED` / `PENDING` | **39 / 23**（共 62 个名字，比 §5.15.4 的 56 多 6 个：`File`、`PerformanceEntry`/`Mark`/`Measure`、`gc`、`reportError`） |

#### 5.24.7 验收

| 项 | 结果 |
| --- | --- |
| `cargo clippy -p pi-extensions --offline --all-targets` | **0** |
| `cargo test -p pi-extensions --offline --no-fail-fast` | **1071 通过 / 0 失败 / 56 suite** |
| `tests/web_platform.rs` 差分门 | 6 组观测块，**已登记分歧 6 条且每条都被断言真的存在** |
| `tests/host_globals.rs` | 2 条，LANDED 39 / PENDING 23 |
| `src/web_platform.rs` | 新增，935 行 + 23 个单测 |
| prelude | 7,678 → **8,086 行**（+408） |
| 宿主全局 | `navigator` `setImmediate` `clearImmediate` `Performance` `PerformanceEntry` `PerformanceMark` `PerformanceMeasure` `Navigator` 落地；`gc` `reportError` **未做** |

#### 5.24.8 W2 没做完的两项，以及为什么留到下一轮

- **`gc`**：`Runtime::run_gc` 在 rquickjs 0.12.2 上要 `&mut AsyncRuntime`，而
  `JsExtensionHost` 的 `host_node_call` 是 `&self` 路径。要么把 GC 挂到一个
  已有的独占入口上，要么在 0.14 的 `Ctx::run_gc` 上做。**先做 P0''-a**（把
  rquickjs 升上去）再回来看，否则要在 `&self` 上造一个 interior mutability
  只为一个调试全局。
- **`reportError`**：node 独有，WHATWG 没有对应物。它的行为（把第一个参数
  当未捕获异常抛）需要一条"宿主自造异常"的通路，和 §5.24.3 里
  `err.code = envelope.code` 是同一类问题，但要多一条 `Error` 构造通路。
  语料 21 次引用，排在 W3 之后做。

> **第二十五轮更正（§5.30.2）：上面两条都不做。** node v24.16.0 实测
> `typeof gc === "undefined"`（只有 `--expose-gc` 才有）、
> `typeof reportError === "undefined"`（WHATWG 独有，node 从未实现）。
> 装上它们是与 node 默认全局面的一条新分歧，不是兼容；`tests/host_globals.rs`
> 已把它们移入 `NOT_IN_NODE` 并断言必须缺席。原文保留，作为"只问可行性
> 不问必要性"的实例记在这里。


### 5.25 第二十三轮待办（本轮立下，顺序即优先级）

1. **把生态语料扫描口径固化成 `scripts/` 下的脚本。**
   §4 那一格的 78.7% 是第十六轮手扫的，W1（289 次引用）+ W2（158 次）
   落地后没有重扫，而"没有重扫"的原因是口径从来没被写成代码——所以
   §4 现在只能标"过期"。脚本要输出三列：`node:*` 导入点覆盖、Web 全局
   引用覆盖、合计，并接受一个"已落地全局名单"作为输入，这样 W3 落地
   之后是跑一次脚本而不是重做一次手工统计。
   参照 `scripts/extension_module_coverage.py` 的形态（同样带
   `--check` 与 baseline 文件）。
2. **P0''-a** `pi-extensions-ffi` 孤岛（rquickjs 0.13+ 的
   `TypedArray::as_bytes` 变 unsafe），0 新依赖，可离线做。
3. ~~**W2 尾** `gc` / `reportError`——都等 P0''-a 升到 0.14 之后做，
   理由见 §5.24.8。~~ **第二十五轮取消（§5.30.2）**：两者 node 都没有。
4. **P5** 差分门通用化（`similar 3.2`，已复核 §5.23.5）。`web_platform.rs`
   的 `collect_differences` + `ACCEPTED` 就是这套门的第二个实现，
   三路合并模式（宿主 / 录制 / 新期望）在这里第一次真正需要。
5. **W5** `File` / `Blob` / `FormData`（`mime_guess 2.0.5` 在缓存）——
   语料 310 次引用，是剩余批次里最大的。
6. **P2-G** `worker_threads`（rquickjs `AsyncRuntime`，0 新 crate）。
7. **W3** `WebSocket`（`tungstenite 0.30`，0.28 已在缓存）。
8. **P6a** `fs.watch`（`notify 8.2`）+ **P6b** Brotli（`brotli 9.0`）。
9. **P0''-b** `rquickjs 0.12.2 → 0.14.0`：吃 `DOMException` + 4 个修复，
   **外加验证上游是否补了 legacy code 表**（§5.24.1 bug 3）。


### 5.26 第二十三轮：W5 第一步（`Blob` / `File` 的字节模型进 Rust）（2026-10-03）

#### 5.26.1 为什么先做 W5 而不是 §5.25 的顺序

§5.25 的排期把 W5 排在第五位，理由是"按顺序做"。这一轮把它提到前面，
依据是计划自己在 §P4d 写下的排序规则——"最常被撞到的先做"——重新算了一遍：

| 批次 | 语料引用 | 状态 |
| --- | --- | --- |
| W5 `Blob` / `File` / `FormData` | 310（`File` 334 · `Blob` 132 · `FormData` 96，去重后 310） | 本轮做第一步 |
| W7 streams | 97 | — |
| W8 worker / MessageChannel | 73 | — |
| W3 `WebSocket` | 54 | — |
| W6 `structuredClone` | 49 | — |
| W2 尾 `gc` / `reportError` | 50，但被 P0''-a 阻塞 | 等升级 |

`File` + `Event` 两项就占缺口的 38%（§P4d 原话），而 W5 是剩余批次里最大的。
P0''-a 本身 0 次语料引用但解锁 W2 尾与 P0''-b，仍应优先，只是不该挡在
最大的一项前面。

#### 5.26.2 语料先量，再决定做什么

动手前先数了 `~/.pi/agent/npm/node_modules`（299 包）里这三个名字的实际用法：

| 用法 | 次数 |
| --- | --- |
| `instanceof Blob` | 31 |
| `instanceof File` | 23 |
| `new Blob(` | 19 |
| `new FormData(` | 9 |
| `new File(` | 7 |
| `instanceof FormData` | 2 |
| `.formData()` | **0** |

结论直接改变了范围：**语料要的是"能构造、能 `instanceof`、四个访问器、
身份不变"，不是流式管道。** `.formData()` 零引用意味着
`Response.formData()` 的 multipart 解析这一轮不做——不是砍范围，是
没有证据说它需要。`Blob.prototype.stream` 同理（W7）。

#### 5.26.3 划分：字节进 Rust，对象留在 JS

沿用 `web_platform.rs` 与 Web 事件族同一条判据①：**活值留 JS，行为进 Rust**。

```
  JS, prelude.mjs                  Rust, src/web_binary.rs
  ───────────────                  ────────────────────────
  class Blob / class File          BlobStore（句柄 → BlobRecord）
  SLOT 私有槽（句柄 + 缓存的事实）    Part::{Utf8, Bytes, Nested} 拼接
  BlobPart 归约（String / base64）  normalise_mime（大小写 + 整串作废）
  slice 下标强制转换与 clamp        slice 的排序与字节拷贝
  原型 / Symbol.toStringTag        UTF-8 解码（from_utf8_lossy）
  FinalizationRegistry → release   base64（用 base64 crate 0.22）
```

**为什么字节不放 JS 的 `Uint8Array`**：`Blob` 规范上是不可变的，JS 侧的
buffer 不是。任何拿到该槽引用的人——`bytes()` 的返回值、结构化克隆、调试器
——都能写穿它，在宿主背后改掉一个 `Blob` 的内容。把字节放在 Rust 侧让这件事
**构造上不可能**，而不是靠纪律。

**为什么 `slice` 的下标转换留在 JS**：`undefined` / `NaN` / `"2"` / `1.7`
都是 JS 值，有 JS 的强制转换规则。更具体的原因：`NaN` **根本过不了 JSON
envelope**——`serde_json` 没有 NaN，`json!(f64::NAN)` 是 `null`，一个显式的
`NaN` 会被宿主读成"缺省"而悄悄变成默认值。写了
`resolve_slice_bound` 又删掉就是这个发现的结果；转换表本身交给
`tests/web_binary.rs` 钉住 node，因为要对齐的是 node 而不是本模块。

**为什么 `FormData` 的多张表留 JS**：它的 value 可能是活的 `File` 对象，
`formData.get("f")` 必须交回**同一个对象**。搬进 Rust 就得序列化 `File`，
那是把判据①反过来。顺序规则（`set` 替换首个并删掉其余）留 JS，3 行。

#### 5.26.4 一个 QuickJS 特有的坑：`class File extends Blob` 不能跳过 `super()`

最自然的写法是 `class File extends Blob`，在一个 host call 里把名字和
时间戳一起建好再赋槽——这样省一次往返。但派生类在 `super()` 之前不能碰
`this`，而赋槽就需要 `this`。真按 `extends` 写并调 `super()`，字节会建两遍，
第一遍那个 blob 只能等回收。

QuickJS 报的是 `this is not initialized`（TDZ 文案），不是 V8 的
"must call super constructor"——排查时先撞到的是这个。

处置：`File` 写成独立类，两条原型链接手工接：

```js
  Object.setPrototypeOf(File.prototype, Blob.prototype);
  Object.setPrototypeOf(File, Blob);
```

可观测结果与 `extends` 完全一致：`File` 自身键是 `length, name, prototype`，
`File.prototype` 自身键是 `constructor, name, lastModified`，且
`new File(...) instanceof Blob === true`。

#### 5.26.5 差分门抓出的六条：六处按 spec 读会写错

`tests/fixtures/web_binary_probe.mjs` 在 node v24.16.0 上录制，
`tests/web_binary.rs` 在宿主里逐叶比对。第一次运行 6 条分歧，其中**两条是
实现错**：

| 分歧 | node | 原因 |
| --- | --- | --- |
| `/brand/*/message` | `Value of "this" must be of type Blob` | 我写的是 V8 风格的 `Method get … called on incompatible receiver …`。node 只说类型、不说访问器，且 getter 与 method 共用同一句 |
| `/slice/reversedIsOrdered` | `0` | 我把 `slice(4, 2)` 的两端交换了。node 把它当**空区间**，交换等于回答了另一个问题 |
| `/uncovered/streamUndefined` | `false` | 真实缺口，W7 |
| `/uncovered/formDataUndefined` | `false` | 真实缺口，W5 剩余 |
| `/uncovered/structuredCloneUndefined` | `false` | 真实缺口，W6 |

另有一条是**白名单自己写错**：`blobOwnKeys/length` 与
`filePrototypeKeys/length` 两条登记为分歧，实际两边相同（探针已滤掉
`Symbol(`）。白名单的双向断言立刻抓到并报"不再需要"——这正是上一轮修好
的那个极性的用途。

`slice` 的逆区间在 Rust 侧写成 `match` 而不是 `&v[4..2]`：后者 panic，
而一个坏下标引发的 panic 会掀掉整个宿主。

#### 5.26.6 回收：`FinalizationRegistry` 是唯一的钩子

`BinaryStore` 若不回收，每个 `Blob` 都会在 runtime 生命周期里留下一份
`Vec<u8>`。QuickJS-ng 0.12.2 自带 `FinalizationRegistry`（`quickjs.c:61658`），
所以注册时**只登记句柄**——登记对象本身会让它一直活着，那是这个模式从
"回收"变成"泄漏"的那一步。

`tests/web_binary.rs` 里有一条 `a_dropped_blob_does_not_pin_its_bytes`：
造 50 个 4 KiB blob、丢掉、`gc()`、让回调跑几轮，再建一个新的并确认它
仍然可读。**它证明的是没有崩溃和没有死锁，不是"内存回到了基线"**——
QuickJS 的收集时机不受 JS 侧控制，写一个会偶发失败的断言比不写更糟。

#### 5.26.7 验收

| 项 | 结果 |
| --- | --- |
| `cargo clippy -p pi-extensions --offline --all-targets` | **0** |
| `cargo test -p pi-extensions --offline --no-fail-fast` | **1085 通过 / 0 失败 / 57 suite** |
| `tests/web_binary.rs` 差分门 | 3 条（差分 / 录制完整 / 回收不崩），**已登记分歧 4 条且每条都被断言真的存在** |
| `src/web_binary.rs` | 新增 579 行 + 12 个单测 |
| prelude | 8,086 → **8,462 行**（+376） |
| 新依赖 | `base64 0.22`（**已在 workspace 依赖图里**，只加一条边，不加 crate） |
| 宿主全局 | `Blob` `File` 落地；名字表 **41 在 / 21 缺**（原 39 / 23） |

#### 5.26.8 W5 还剩什么

- **`FormData`**：多张表 + 顺序规则（JS），`append` / `get` / `getAll` /
  `set` / `has` / `delete` / `keys` / `values` / `entries` /
  `Symbol.iterator`，以及 node 上**没有** `size`（实测 `undefined`）这件事。
  值是字符串或活的 `File`。
- **multipart 序列化 / 解析**：`fetch(url, { body: formData })` 与
  `Response.formData()`。**语料里 `.formData()` 零引用**，所以排在
  `FormData` 本体之后，且到时候应当先补一次语料扫描再决定。
- `Blob.prototype.stream()`：W7。


### 5.27 第二十四轮：全网库检索（第二十次）+ 两条实测更正（2026-10-03）

这一轮的目标只有一句话：**把"能复用库就不自己实现"这条原则，从一句口号变成
一张可以逐项核对的表。** 做法是回到源码，而不是回到记忆——对每个待补的能力，
去 crates.io 取当前 `max_stable_version`，去 docs.rs 读签名，去 quickjs-ng
的 `quickjs.c` 读引擎自带了什么。

#### 5.27.1 检索口径

三条同时用，缺一条就会得出错的结论：

1. **crates.io API** —— 版本号与描述。它回答"最新的稳定版是什么"。
2. **docs.rs 源码页** —— 真实签名。它回答"这个 API 到底长什么样"，因为
   版本号会变而文档页是编译出来的那一份。
3. **`~/.cargo/registry` 离线实扫** —— 回答"本机现在能不能拿到"。前两条
   都成立而这一条不成立时，落地当天会卡在 `cargo build`。

`crates.io` 与 docs.rs 都可达（`ustc` 镜像网络通），本机缓存另有 1,180 个
crate。三个口径一起用，才会出现下面 §5.27.3 那两条更正——它们都是只看前
两个口径会漏掉、而源码里写着的事实。

#### 5.27.2 检索结果：能用库的地方

| 待补能力 | 库 | 版本 | 本机 | 判定 |
| --- | --- | --- | --- | --- |
| `FormData` 序列化 / `Response.formData()` 解析 | `multipart` | 0.18.0 | 需一次 fetch | **用**。`FormData` 本体不需要它（§5.26.3），但 multipart 的边界扫描是这台机器上最容易写错的部分 |
| `WebSocket` | `tungstenite` | 0.30.0 | 缓存 0.28.0 | **用**。0.30 的 MSRV 已高于本 workspace，落地时按 0.28 起、升 0.30 单独一步 |
| `fs.watch` | `notify` | 8.2.0 | 缓存 | **用**，与 §5.1 早就写下的排期一致 |
| Brotli（`CompressionStream`/`DecompressionStream`） | `brotli` | 9.0.0 | 缓存 | **用** |
| `Content-Type` 归一 | `mime_guess` / `mime` | 2.0.5 / 0.3.17 | 缓存 | **不用**。`Blob` 的 `type` 走的是 WHATWG 的"整串作废"规则（§5.26.5），与 MIME 嗅探是两件事，套 `mime_guess` 反而会给出错误答案 |
| 差分门三路比对 | `similar` | 3.2.0 | 需一次 fetch | **用**（P5）。当前 `web_platform.rs` 的 `collect_differences` 是自写的，它只能做两路相等比较，登记分歧靠人手维护 |
| `worker_threads` | rquickjs `AsyncRuntime` | 0.12.2 已在用 | 缓存 | **0 新 crate**。rquickjs 自带锁步 runtime 的全部原语 |
| streams | 无 | — | — | **没有可用的 crate**。`futures` 0.3.34 在缓存里，但 Web Streams 是"每 reader 一个队列 + 背压 + 取消"的协议，`futures::mpsc` 只提供其中一件，套上去仍要自己写协议 |
| `structuredClone` | 无 | — | — | **没有可用的 crate**。`serde-wasm-bindgen` / `js-sys` 是 wasm 侧绑定，与本题无关 |
| `MessageChannel` / `MessagePort` | `async-channel` 2.5.0 | 需一次 fetch | — | **不必**。宿主已有 `tokio::sync::mpsc`，用它即可，再加一个 channel 库只是多一条依赖边换同一种东西 |
| `SubtleCrypto` | `ring` 0.17.14 / `sha2` 0.11 / `hmac` 0.13 | 均在缓存 | 缓存 | **用**。`node:crypto` 已经用 `sha2`/`hmac`/`md-5`，`SubtleCrypto` 是同一批算法换一层 API 外壳 |

三处**明确不用**比"能用就用"更重要，因为它们各自的失败模式都很隐蔽：
`mime_guess` 会给出一个看起来合理但与 node 不同的 `type`；`similar` 的
diff 输出与"逐叶比对 + 具名分歧登记"不是同一种东西（W7 的 P5 复核已确认
判据仍成立）；streams 与 `structuredClone` 则根本不存在候选，硬凑只会
写出一个自建实现再声称是"复用了库"。

#### 5.27.3 更正一：`DOMException` 的 legacy code 表，引擎自己就有

§5.24.1 的 bug 3 写着"QuickJS-ng 的 `DOMException` 构造器不实现 legacy code
表，构造器把 `s->code` 留在 -1"，据此 `prelude.mjs` 用
`Object.defineProperty(err, "code", ...)` 装了一个自有属性。

**这条是错的。** 本轮读了 `rquickjs-sys-0.12.2/quickjs/quickjs.c`：

```
  quickjs.c:62150  js_dom_exception_names_table[]   // 25 行 legacy 表
  quickjs.c:62260  js_domexception_get_code()       // 首次读取时查表
  quickjs.c:62292  JS_CGETSET_DEF("code", ...)      // 挂在原型上
```

`js_domexception_get_code` 在 `s->code == -1` 时遍历那张表，命中就 `s->code = i`
再 `s->code++`，所以 `SyntaxError` → 12。**`code` 是懒计算的，不读就不算**，
而上一轮"绕过后 `code` 是 -1"的观测只可能来自没有真正读到 getter 的路径。

宿主实测（node v24.16.0 对照，两边逐项相同）：

| | `SyntaxError` | `InvalidCharacterError` | `QuotaExceededError` | `Error` |
| --- | --- | --- | --- | --- |
| node `code` | 12 | 5 | 22 | 0 |
| 宿主 `code` | 12 | 5 | 22 | 0 |

于是那个 `defineProperty` 不仅多余，**它本身就是一处分歧**：node 的 `code`
在原型上，`Object.getOwnPropertyNames(err)` 只有 `stack`；装了自有属性之后
宿主是 `["code", "stack"]`。删掉它，两边完全一致，`code` 仍是 12。

这一条同时把 `domCode` 从 envelope 里的数值降级为"只是让 prelude 认出
该抛 `DOMException` 的信号"——判据仍是数值，这部分不变。

#### 5.27.4 更正二：升级 rquickjs 0.14 有确定收益，不再是"顺手升"

§5.25 第 9 条写 P0''-b 是"吃 `DOMException` + 4 个修复 + **验证上游是否补了
legacy code 表**"。本轮读 `rquickjs-sys-0.14.0` 内嵌的 `quickjs.c`，两条都有答案：

1. **legacy code 表**：0.12.2 已有，0.14.0 保留（`js_domexception_get_code`
   逐字未变）。所以 §5.24.1 的阻塞不存在，P0''-b 不再被它挡着。
2. **枚举性——这是一条新发现的真实分歧**。0.12.2 的原型描述符是
   `JS_CGETSET_DEF`（不可枚举），0.14.0 改成了带
   `JS_PROP_CONFIGURABLE | JS_PROP_ENUMERABLE` 的 `JS_CGETSET_DEF2`：

   | | node v24.16.0 | 宿主（0.12.2） |
   | --- | --- | --- |
   | `name` 枚举 | `true` | `false` |
   | `message` 枚举 | `true` | `false` |
   | `code` 枚举 | `true` | `false` |
   | `for..in` 命中的键 | 28 个（含 `name`/`message`/`code`） | 25 个（只有 `*_ERR` 常量） |

   语料里 `for..in` 遍历错误对象的写法会被这条打到。所以 P0''-b 从
   "无明确收益的版本跟进"变成"有 1 条可测分歧的修复"。

3. `TypedArray::as_bytes` 在 0.14.0 是 `pub unsafe fn`（0.12.2 是 `pub fn`），
   这正是 P0''-a 那个 `unsafe` 孤岛存在的理由，已在 docs.rs 上核实签名。

#### 5.27.5 顺带销掉一条过期白名单

`tests/node_buffer.rs` 有一条登记分歧 "QuickJS ships no `Blob`/`File` to
re-export"，全量测试里报"这条规则不再覆盖 `/arg/blob-is/value`"。原因是
上一轮 W5 落地了 `Blob`/`File` 全局，`node:buffer` 的重导出自动就对上了——
**这是白名单双向断言该做的事**：缺口关掉那天它报出来，而不是让一条已经不
成立的规则留在文件里。销掉后该文件 7 条规则，全量测试回到全绿。

#### 5.27.6 验收

| 项 | 结果 |
| --- | --- |
| `cargo clippy -p pi-extensions --offline --all-targets` | **0** |
| `cargo test -p pi-extensions --offline --no-fail-fast` | **1,086 通过 / 0 失败 / 57 suite** |
| 改动 | `runtime/prelude.mjs` −6 行（删 `defineProperty` + 改注释）· `tests/node_buffer.rs` 销 1 条白名单 |
| prelude | 8,462 → **8,456 行**（−6） |
| 新依赖 | **0** |

#### 5.27.7 排期（§5.25 的修正版）

本轮把 §5.25 的顺序改了三处，每一处都有理由：

1. **语料扫描脚本提到最前**。理由不变但更硬了：§5.27.2 里有三项
   （`mime_guess` 不用、`streams`/`structuredClone` 无 crate）要靠语料
   频次才能提前判断，把口径写成脚本的收益比第一轮估计的更大。
2. **P0''-b 从"最后"提到"W2 尾之前"**。§5.27.4 已确认它不再被 legacy
   code 表挡着，且它带来一条可测分歧（枚举性）。W2 尾的 `gc` 需要
   `&mut AsyncRuntime`，而 0.14 的 `AsyncRuntime` 才是拿到它的姿势。
3. **W3 `WebSocket` 提到 W7 之前**。`tungstenite` 是同步状态机，接进
   现有的 `hostcall_reactor` 是一次真实的设计；而 streams 没有库、
   要从零写协议，放后面不会更便宜。

| 序 | 项 | 库 | 备注 |
| ---: | --- | --- | --- |
| 1 | ~~语料扫描脚本固化~~ **✔ 5.28** | 0 新依赖 | 把 §4 的口径写成 `scripts/` 下可复跑的一支 |
| 2 | **P0''-b** rquickjs 0.12.2 → 0.14.0 | 0 新 crate | 吃枚举性修复；先在差分门里加断言再升 |
| 3 | **P0''-a** `pi-extensions-ffi` 孤岛 | 0 新依赖 | 0.14 的 `as_bytes` 已 unsafe，两个调用点（`host.rs:6961` / `7335`）要收进孤岛 crate |
| 4 | W2 尾 `gc` / `reportError` | 0 新 crate | 等 3 |
| 5 | W5 尾 `FormData` | 0 新 crate | 多张表留 JS；`size` 在 node 上是 `undefined` |
| 6 | W3 `WebSocket` | `tungstenite` 0.28→0.30 | 先 0.28（离线可取） |
| 7 | W5 尾 multipart | `multipart` 0.18 | 语料 `.formData()` 仍为 0 引用，做之前先重扫 |
| 8 | P6a `fs.watch` | `notify` 8.2 | 缓存已有 |
| 9 | P6b Brotli | `brotli` 9.0 | 缓存已有 |
| 10 | P5 差分门通用化 | `similar` 3.2 | 三路合并 |
| 11 | P2-G `worker_threads` | rquickjs `AsyncRuntime` | 0 新 crate |
| 12 | W7 streams | 无库，自建协议 | 明确记为"无库可用" |
| 13 | W6 `structuredClone` | 无库 | 同上 |

### 5.28 第二十四轮第二步：生态语料口径固化（2026-10-03）

§5.27.7 的第 ① 项落地。这一轮**没有新增任何全局量**——产出是一个能复跑的
测量工具，以及它第一次跑出来的真实缺口。§4 里那格挂了四轮的"ⓘ 78.7% 已过期"
被替换成一组可以当场重算的数。

#### 5.28.1 为什么"写下来"比"再扫一次"重要

§4 的 78.7% 是第十六轮手扫的。W1（289 次引用）与 W2（158 次）落地后没有
重扫，而没重扫的原因不是懒：**口径从来没被写成代码**，所以除了"再手工数
一遍"，没有第二条路。第十六轮、二十二轮、二十四轮各写了一次"需要重扫"，
这是第四次。

工具做了两件手扫做不到的事：

1. **已覆盖集合从仓库读，不从命令行来。** 一个 `node:` specifier 算不算
   覆盖，看 `src/runtime/builtins/*.rs` 有没有登记它；一个全局量算不算覆盖，
   看 `tests/host_globals.rs` 的 `LANDED` 有没有它。改一处，数字跟着动——
   两边不可能漂移，因为一边读的是另一边。
2. **规则是一条能读的 regex，不是一个人的记忆。** 同一份语料，两条规则给出
   两个数：语句级（`require` / `from` / `import()`）是 96.2%（2,255/2,345），
   字面量级是 96.4%（2,836/2,942）。差的 723 次不是噪声，是
   `require.resolve("node:fs")` 与 `createRequire(...)("node:fs")` 这类
   不在语句位置的导入点。

#### 5.28.2 三个反例：口径错了会往哪个方向错

三次都是"数字看起来合理、但测的不是那件事"，记下来因为它们各自都很像对的：

| 反例 | 症状 | 原因 |
| --- | --- | --- |
| 跳过 `node_modules` 目录 | 0 个文件、0% | 语料根本身叫 `node_modules`，一条"路径里有它就跳过"的规则把整棵树跳掉了 |
| 去注释时连字符串字面量一起抹 | `node:` 覆盖 0% | `node:fs` 就住在引号里；同一个函数又必须先整段吃掉字符串，否则 `"https://…"` 里的 `//` 会被当成注释 |
| Web 基线用 `node -e` 取 | 多报 46 个缺口 | `-e` 的求值作用域比模块作用域多 46 个名字：全部懒加载内建加 `__dirname` / `require` / `exports` |

第三个尤其值得记：它错的方向是**缺口看起来更多**，比"更少"更容易被当成工作量
而在下一轮被规划进去。

#### 5.28.3 ECMAScript 内建必须从分母里去掉

平台面若把语言内建算进分母会得到 99.3% —— `Array` / `JSON` / `parseInt`
在语料里出现 14 万次，而它们从来不会出问题。

去掉的方法不是抄规范的名字表，而是测量：`vm.runInNewContext("globalThis")`
给出 67 个名字，那就是语言本身；135（node 模块作用域）− 67 = **68 个平台面
名字**。

分母实际是 **71** 个，因为候选集取的是 node 的 `globalThis` 与
`tests/host_globals.rs` 两份表的并集，多出的 3 个是 `gc` / `reportError` /
`Worker` 这类只在 `--expose-gc` 或某模块被 `require` 之后才出现的名字。写在
这里是因为上一轮刚记过"不可复现的数字不是测量"——一个 68 与 71 的差如果不
写下来源，下一轮就会有人重新推一遍。

缺口列表仍按 node 的全部 135 个名字算，因为"宿主没有"与"哪个规范定义的"
是两个问题：`WebAssembly` 落在 node 的空 realm 里因而算"语言"，但宿主确实
没有它、扩展确实会调到它——所以它在缺口表里，只是不在分母里。

#### 5.28.4 第一次跑出来的真实缺口

`node` 有、宿主没有的 **32 个名字**，按语料引用排序：

| 引用 | 名字 | 引用 | 名字 | 引用 | 名字 |
| ---: | --- | ---: | --- | ---: | --- |
| 204 | `WebSocket` | 43 | `FormData` | 9 | `CompressionStream` |
| 172 | `WebAssembly` | 23 | `CloseEvent` | 6 | `Crypto` |
| 88 | `structuredClone` | 20 | `CryptoKey` | 6 | `MessagePort` |
| 72 | `ReadableStream` | 11 | `TransformStream` | 6 | `TextDecoderStream` |
| 48 | `MessageChannel` | 10 | `WritableStream` | 5 | `DecompressionStream` |

四条本轮才看清的：

- **`CloseEvent`（23 次）不在 62 个追踪名字里。** 它不是"排期未到"，是
  "从未被排期"——按追踪表打分永远看不见它。
- **`Crypto`（6）/ `CryptoKey`（20）。** 宿主有 `crypto`（那个对象），没有
  `Crypto`（那个构造器）。`crypto.constructor` 与 `instanceof Crypto` 现在
  都失败。
- **`WebAssembly`（172）计划里一直挂在 §5.17"`wasmtime 22` 已在树上"** ——
  不是没库，是没做。缺口里第二大。
- 62 个追踪名字里有 6 个（`gc` / `reportError` / `Worker` / …）**不在 node 的
  模块作用域 `globalThis` 里**，只在 `--expose-gc` 或某模块被 `require` 之后
  出现。脚本取两份表的并集，所以两者都能被统计。

#### 5.28.5 库决策复核：`mime_guess` 从 W5 降级

§5.27.2 把 `mime_guess 2.0.5` 列进 W5。第二十三轮实测六条 `Blob.type` 分歧后
确认**不用**：`Blob` 的 `type` 走 WHATWG 的"归一化后整串作废"规则
（`"a\tb"` → `""`），与 MIME 嗅探是两件事，套 `mime_guess` 会给出一个看起来
合理但与 node 不同的答案。W5 的字节模型只用 `base64 0.22`。

W5 剩下的 `FormData` 本体也不需要库（多张表留 JS，§5.26.3）；只有 multipart
序列化/解析才需要 `multipart 0.18`，而语料里 `.formData()` 仍是 **0 引用**。

#### 5.28.6 验收

| 项 | 结果 |
| --- | --- |
| 新增 | `scripts/extension_ecosystem_coverage.py`（4 个轴，`--json` / `--check` / `--write-baseline`）<br>`scripts/ecosystem_globals_probe.cjs`（两个种群的录制探针）<br>`scripts/node_globals_v24.json`（node 135 + 语言 67）<br>`scripts/host_globals_snapshot.json`（宿主 308）<br>`scripts/extension_ecosystem_coverage_baseline.json`<br>`crates/pi-extensions/examples/host_globals.rs`（宿主清单由真装载路径导出） |
| `scripts/ci.sh` | 加一步；语料不在的机器自动跳过，`SKIP_ECOSYSTEM_COVERAGE=1` 强制跳过 |
| `--check` | 双向断言：覆盖率下降是回归，上升而未更新基线是"没记账的改进"。两个方向都实测触发过 |
| `cargo clippy -p pi-extensions --offline --all-targets` | **0** |
| `cargo test -p pi-extensions --offline --no-fail-fast` | **1,086 通过 / 0 失败 / 57 suite** |
| 新依赖 | **0** |

#### 5.28.7 §4 的旧数怎么读

`node:*` 96.3% / Web 78.7% / 合计 85.6%（第十六轮）与新的
96.4% / 95.4% / 95.6% **不可相减**，理由见 §5.28.2 与 §5.28.3。它们是两次
不同定义的测量，把它们连成一条时间序列会读出"这一轮涨了 16.7 个点"——
而实际上一行实现都没写。这是本轮最想防住的误读。

### 5.29 第二十四轮第三步：rquickjs 0.14 + `unsafe` 孤岛（P0''-b + P0''-a）（2026-10-03）

§5.27.7 的第 ②③ 项一次落地。两项一直被认为是绑在一起的一对，本轮证明它们
可以一起做——而且必须一起做：0.14 的 `as_bytes` 是 `unsafe`，不先把孤岛建好，
升级连编译都过不了。

#### 5.29.1 破坏面比"一直以为的"小得多

计划里把这次升级描述成需要"吃 4 个修复 + 验证 legacy code 表 + 处理 unsafe
化"。实测的编译错误数：

```
error[E0133]: call to unsafe function `TypedArray::<'js, T>::as_bytes` is unsafe
  --> crates/pi-extensions/src/host.rs:6961:59
error[E0133]: call to unsafe function `TypedArray::<'js, T>::as_bytes` is unsafe
  --> crates/pi-extensions/src/host.rs:7335:35
error: could not compile `pi-extensions` (lib) due to 2 previous errors
```

**2 个。** 0.12.2 → 0.14.0 的 `rquickjs-core` 公开面对本 crate 的其余部分没有
任何破坏性变化：全量测试 1086 → **1087** 全绿（新增的那条见 §5.29.3），clippy 0。

这两处就是全部，因为字节读入只有两条路径：

| 位置 | 用途 | 0.14 之前 |
| --- | --- | --- |
| `host.rs:6961` | `host_node_call` 的 `payload`（二进制 body） | 本地持有 `TypedArray`，借出 `&[u8]` |
| `host.rs:7335` | `host_http_respond` 的响应 body | 从 `Value` 取 `TypedArray` 再借出 |

#### 5.29.2 孤岛的形状：一个 crate，三个函数，零依赖

新增 `crates/pi-extensions-ffi`（约 90 行，含文档）：

```
  pub fn typed_array_bytes<'js, 'a>(array: &'a TypedArray<'js, u8>) -> Option<&'a [u8]>
  pub fn object_bytes<'js, 'a>(value: &'a Value<'js>) -> Option<&'a [u8]>
  pub fn array_buffer_bytes<'js, 'a>(buffer: &'a ArrayBuffer<'js>) -> Option<&'a [u8]>
```

三条设计约束，每条都对应一种"孤岛会退化成漏洞"的方式：

1. **返回值绑定调用方的生命周期。** `&'a TypedArray` → `&'a [u8]`，调用方
   拿不到比引擎值活得更久的切片。这是 `unsafe` 契约唯一能被类型系统吃掉
   的那一半，所以没有理由不吃。
2. **不泛型化。** 第一个版本写成 `T: TypedArrayItem`，编译失败——
   `rquickjs-core` 0.14 **没有公开导出** `TypedArrayItem`。改名为 `u8` 专用后
   反而更准确：三个调用点要的都是字节，一个填不上的泛型参数只是装饰。
   这正是"先按直觉写，让编译器纠正"的一个例子。
3. **`#![deny(unsafe_op_in_unsafe_fn)]` 与 `#![warn(missing_docs)]`。**
   前者是 workspace lint，这里显式重复是因为这个 crate 的**全部价值**就是
   那三行 unsafe；将来有人加第二个 `unsafe fn` 时，必须在函数体内写出
   `unsafe {}` 并解释它，而不是让 `unsafe fn` 的隐式授权悄悄扩散。

`pi-extensions` 侧只改了两行调用与两处注释，`#![forbid(unsafe_code)]` 保留。
依赖方向上，`pi-extensions-ffi` 只依赖 `rquickjs-core`，不依赖 `pi-extensions`
——孤岛不回头，否则"唯一 unsafe"会变成"unsafe 可以在这里，也可以在那边"。

`Cargo.lock` 净变化 16 行：`rquickjs-core` / `rquickjs-sys` 的版本与 checksum，
加新 crate 一条。**0 个新传递 crate。**

#### 5.29.3 收益：一条可测分歧被关闭，并钉住

§5.27.4 记的那条分歧本轮实测确认并关闭。node v24.16.0 与两个引擎版本：

| `DOMException.prototype` 上 | node | rquickjs 0.12.2 | rquickjs 0.14.0 |
| --- | --- | --- | --- |
| `name` enumerable | true | **false** | true |
| `message` enumerable | true | **false** | true |
| `code` enumerable | true | **false** | true |
| `for..in` 命中键数 | 28 | **25** | 28 |
| `code` 数值 | 12 | 12 | 12 |
| `DOMException.SYNTAX_ERR` | 12 | 12 | 12 |

原因是 quickjs-ng 的 `.c` 文件改了属性描述符（不是规范变更）：

```c
// rquickjs-sys 0.12.2
JS_CGETSET_MAGIC_DEF ("name", js_domexception_getfield, NULL, offsetof(..))
// rquickjs-sys 0.14.0
JS_CGETSET_MAGIC_DEF2("name", js_domexception_getfield, NULL, offsetof(..),
                      JS_PROP_CONFIGURABLE | JS_PROP_ENUMERABLE)
```

新测试 `tests/dom_exception_shape.rs` 把六个数钉住。**关键在于它先被证明是红的**：
单独用一个 `=0.12.2` 的临时 crate 跑同一段探针，得到
`{enumerable:false, forInCount:25, forInHasCode:false}` —— 三条断言在旧版本上
全部失败。一个升级后才补的测试证明不了任何事；一个在旧版本上确定会红的测试
才把"这一轮确实关闭了一条分歧"变成可验证的陈述。

#### 5.29.4 顺带更正两条旧结论

- §5.27.4 已推翻"0.14 补了 legacy code 表"的说法（0.12.2 就有，是懒计算）。
  本轮实测再次确认：两个版本的 `code` 都是 12。
- §5.24.1 bug 3 记的"`code` 是 -1"从来不是引擎行为，是读错了路径。上一轮已
  删掉那个 `defineProperty` 变通（§5.27.3），本轮升级后 `code` 仍是 12、
  `ownProps` 仍是 `["stack"]`——与 node 一致。

#### 5.29.5 验收

| 项 | 结果 |
| --- | --- |
| `cargo clippy -p pi-extensions --offline --all-targets` | **0** |
| `cargo clippy -p pi-extensions-ffi --offline --all-targets` | **0** |
| `cargo test -p pi-extensions --offline --no-fail-fast` | **1,087 通过 / 0 失败 / 58 suite**（连跑 3 次） |
| 新增 crate | `pi-extensions-ffi`（约 90 行，3 个安全函数，1 依赖） |
| 改动 | `host.rs` 2 处调用 + 2 处注释 · `Cargo.toml` ×2 · workspace 成员 1 行 |
| `Cargo.lock` | +12 / −4 行；**0 个新传递 crate** |
| 引擎 | `rquickjs-core` / `rquickjs-sys` 0.12.2 → **0.14.0** |
| 新测试 | `tests/dom_exception_shape.rs`（1 条，旧版本上确定红） |
| 新增具名分歧关闭 | 1 条（`DOMException` 三个访问器的枚举性） |

**一个未修的观察。** 首轮全量测试里有 1 条失败，随后连跑 3 次全量都是 0
失败，`tests/pi_exec.rs` 单跑 5 次也稳定（10/10）。判断是并发负载下
子进程清理的竞态，与本轮改动无关（本轮只碰字节读取路径）。记在这里而不是
修掉：修一个不确定能复现的竞态，比留着一条记录更容易变成猜测。

#### 5.29.6 排期（§5.27.7 的 ① ② ③ 已落地，④起）

| 序 | 项 | 库 | 备注 |
| ---: | --- | --- | --- |
| 1 | ~~语料扫描脚本固化~~ **✔ §5.28** | 0 新依赖 | `scripts/extension_ecosystem_coverage.py` |
| 2 | ~~rquickjs 0.12.2 → 0.14.0~~ **✔ §5.29** | 0 新 crate | 2 处编译错误，孤岛解决 |
| 3 | ~~`pi-extensions-ffi` 孤岛~~ **✔ §5.29** | 0 新依赖 | 3 个安全函数 |
| 4 | ~~W2 尾 `gc` / `reportError`~~ **取消（§5.30.2）** | — | node 没有这两个名字；装上即制造分歧。`NOT_IN_NODE` 已断言缺席 |
| 5 | W5 尾 `FormData` | 0 新 crate | 语料 43 次引用；多张表留 JS |
| 6 | **W3 `WebSocket`** | `tungstenite` 0.28→0.30 | 语料 **204** 次，缺口里最大 |
| 7 | W5 尾 multipart | `multipart 0.18` | 语料 `.formData()` 仍 0 引用 |
| 8 | P6a `fs.watch` | `notify 8.2` | 缓存已有 |
| 9 | P6b Brotli | `brotli 9.0` | `Compression`/`DecompressionStream` 共 14 次引用 |
| 10 | P5 差分门通用化 | `similar 3.2` | 三路合并 |
| 11 | P2-G `worker_threads` | rquickjs `AsyncRuntime` | 0 新 crate |
| 12 | W7 streams | 无库，自建协议 | 缺口 72 + 10 + 11 次引用 |
| 13 | W6 `structuredClone` | 无库 | 缺口 88 次引用 |

### 5.30 第二十五轮：全网库检索（第二十一次）——把 32 个缺口逐个问一遍库（2026-10-03）

这一轮的问题只有一个：`§5.28.4` 列出的 32 个真实缺口里，**每一个有没有现成的
crate**。做法与 `§5.27.1` 同口径（crates.io API 取版本 → docs.rs/版本元数据取
MSRV → `~/.cargo/registry` 实扫缓存），只多一条：**先读依赖树，再决定要不要
接**。因为一条 `eventsource-client` 会顺手带进 `launchdarkly-sdk-transport`，
而 `launchdarkly-sdk-transport` 的传递依赖里就有 WebSocket / SSE / TLS 整条链——
那已经不是"用一个库"，是"换一个传输栈"。

#### 5.30.1 检索结果：缺口 → 库（21 行）

| 缺口 | 语料引用 | 库 | 版本 | MSRV | 本机 | 判定 |
| --- | ---: | --- | --- | --- | --- | --- |
| `WebSocket` / `CloseEvent` | 204 / 23 | `tungstenite` | 0.30.0（0.28 缓存） | 1.85 | 缓存 0.28 | **用**。0.28 → 0.30 的破坏面来自依赖 `rand 0.9→0.10` / `sha1 0.10→0.11`，两个都在树；`CloseEvent` 由同一次握手结果造出（W3 一页做完） |
| `WebAssembly` | 172 | `wasmi` | 2.0.0 | **1.86** | 需一次 fetch | **用，但降为 P7 并按 MSRV 排**：本机工具链 1.95 可编，但 workspace `rust-version = "1.85"`。`wasmtime 22` 已在树且 MSRV 1.85，**先量 `wasmi` 的 .so 体积增益与启动开销**再决定用哪个 |
| `structuredClone` | 88 | 无 | — | — | — | **无库**。语义是"按结构化克隆算法遍历活值图"，任何 Rust 侧的 serde clone 都不碰 `Map`/`Set`/`Date`/循环 memo。留在 JS，用 `own_keys + get + set_prototype` 自建（§2.17 C 已判定） |
| `ReadableStream` / `WritableStream` / `TransformStream` | 72 / 10 / 11 | 无 | — | — | — | **无库**。`web-streams` 0.1.3 是 WASM 绑定，`deno_web` 0.290 是 V8 绑定，都不能在 QuickJS 上跑。自建协议（W7） |
| `MessageChannel` / `MessagePort` | 48 / 6 | 无新依赖 | — | — | — | **不必**。宿主已有 `tokio::sync::mpsc`；`async-channel 2.5` / `crossbeam-channel 0.5.17` / `flume 0.12` 都只是换一条依赖边（§2.17 已判定），用引擎的 `AsyncRuntime` 即可 |
| `FormData` | 43 | `multipart` | 0.18.0 | 未声明（用 `mime_guess` / `tempfile` / `rand`，均在树） | 需一次 fetch | **用，但只给 `.formData()` 解析**。序列化本体按 §5.26.3 留 JS；语料里 `.formData()` 仍是 **0 引用**，所以排在 `WebSocket` 之后 |
| `EventSource` | **40（已确认是真构造）** | `eventsource-client` | 0.18.0 | **1.95** | 需一次 fetch | **不用**。依赖树带 `launchdarkly-sdk-transport`（= 第二个传输栈），MSRV 1.95 卡死 workspace 的 1.85 声明。用法只两处：`pi-web-access/dist/index.js` 与宿主模板的 `new EventSource("/events?session=")`——**都指向宿主自己的 SSE 端点**。应当由宿主侧端点用已有 `http_server` + `fetch` 自建 ~150 行，而不是引整条链 |
| `CryptoKey` / `Crypto` / `SubtleCrypto` | 20 / 6 / 0 | `ring` 0.17.14 · `aes-gcm` 0.11.1 · `hkdf` 0.13 · `pbkdf2` 0.13 · `p256 0.14` · `x25519-dalek 3.0` · `rsa 0.9.10` · `subtle 2.6.1` | 见左 | 缓存 | **分批用**：先把 `Crypto` / `CryptoKey` 两个**构造器形状**接上（0 新 crate，`host.rs` 已有 `node:crypto`），`SubtleCrypto` 的方法族再按引用做 |
| `CompressionStream` / `DecompressionStream` | 9 / 5 | `brotli 9.0.0`（缓存）+ `flate2 1.1.10`（树内） | 9.0 / 1.1 | 1.59 | 缓存 | **用**，原 P6b 保留 |
| `TextDecoderStream` / `DecompressionStream` 的流包装 | 6 | 无 | — | — | — | 与前两行同一件事：包装是 `TransformStream` 的薄壳，库解决的是编解码不是流协议 |
| `Crypto` 的 `ready` 事件 / `CryptoKey` 的 `instanceof` | — | rquickjs `Class` | — | — | 已在用 | **已否决**（§5.3）：`JsClass` 要 `unsafe trait JsLifetime`，与 `#![forbid(unsafe_code)]` 冲突。走 `__pi_node_call` op 表 |
| `PerformanceObserver` / `BroadcastChannel` / `ByteLengthQueuingStrategy` / `CountQueuingStrategy` / `URLPattern` / `ReadableStreamDefaultReader` | 0 / 0 / 0 / 0 / 0 / 1 | `urlpattern 0.6.0`（依赖 `icu_properties 2` / `url` / `regex` / `serde`，全在树） | 0.6.0 | 未声明 | 需一次 fetch | **`URLPattern` 记候选，其余不做**。语料 0 引用就是不做，不是"没排期" |

#### 5.30.2 三条更正（与 §5.24.8 / §5.29.6 相反）

**更正一：`gc` 不应实现。** `pi-extensions` 的目标是兼容 **node 的模块作用域
`globalThis`**，而 node v24.16.0 的 `typeof gc === "undefined"`（本轮实测：普通
/e `-e` 三种入口都是），只有 `--expose-gc` 才有，且那是个调试开关不是生态 API。
计划 §5.24.8 / §5.29.6 写的"`gc` 用 `Runtime::run_gc`，0 新 crate，阻塞已解除"
只回答了"能不能做"，没回答"该不该做"。**装上去会让宿主与 node 的默认全局面
多出一个分歧**，而 `tests/host_globals.rs` 的 `PENDING` 表里它一直躺在"缺口"
那一侧——这一轮把它改成"node 不可用，不实现"。

**更正二：`reportError` 不应实现，理由比 `gc` 更硬。** 本轮实测
`typeof reportError === "undefined"`（node v24.16.0，三种入口同样）；
nodejs.org 的 globals 页搜不到它；WHATWG 规范里有（`WindowOrWorkerGlobalScope`
mixin，浏览器三家已实现），**node 不实现**。§9.4 记的"`reportError` 21 次引用 /
node 独有"两句都要更正：**node 不独有，node 没有**；21 次（新口径 32 次）里
**34 处全是本地函数名或属性**（`ajv`、`@xmldom/xmldom`、`@modelcontextprotocol/ext-tasks`）。

**更正三：`EventSource` 的 40 次引用是真的，但上游库不能用。** §2.21 C 把它
记成"0-1 次引用"，本轮按 `--no-ignore` 重扫：165 处命中里，`eventsource` 包
39 处、`undici` 5 处，**剩下两处是真正的构造调用**，都指向宿主自己的 SSE 端点。
所以它不是"没有引用"，是"引用的是宿主该提供的端点"。做法从"不排期"改成
"由宿主 `http_server` 自建端点 + `fetch` 消费"，见 §5.30.4 第 6 条。

#### 5.30.3 `gc` / `reportError` 的处置（本轮落地）

`tests/host_globals.rs` 的 `PENDING` 是"node 有、宿主没有"的表，而这两个名字
**node 也没有**，所以它们不该待在 `PENDING` 的语义里。处置是：从 `PENDING`
移出，改用表下一行注释记两条"node 不可用，不安装"的理由，`LANDED` 不动。
这样 `LANDED 41 / PENDING 19 / 共 60`，覆盖率脚本的 `plan_list` 分母同步从
21,653 掉到 21,439（−214 = `gc` 182 + `reportError` 32），**95.7% → 96.7%**
（`web_globals` 95.4% → 96.6%、`combined` 95.6% → 96.6%，都只是分母变小），
而这不是"做完了"，是"分母里本来就不该有"。`host_globals.rs` 新增的
`NOT_IN_NODE` 表与 `PENDING` 一起被 `every_pending_global_is_still_absent`
断言必须缺席，所以哪天有人把 `gc` 装上，门会红，理由也写在表里。

#### 5.30.4 排期修正（§5.29.6 的 1–13 重排）

| 序 | 项 | 库 | 理由 |
| ---: | --- | --- | --- |
| 0 | 本轮的文档更正 + `PENDING` 两条移出 | 0 | 先把分母摆正，后面每步的百分比才是可比的 |
| 1 | W5 尾 `FormData` | 0 新 crate | 43 次引用；多张表留 JS |
| 2 | **W3 `WebSocket` + `CloseEvent`** | `tungstenite` 0.28→0.30 | 204 + 23，缺口里最大，`CloseEvent` 顺带做 |
| 3 | W5 尾 `.formData()` multipart | `multipart 0.18` | 语料 0 引用，做前先重扫 |
| 4 | P6a `fs.watch` | `notify 8.2` | 缓存已有 |
| 5 | P6b Brotli + `Compression/DecompressionStream` | `brotli 9.0` + `flate2` | 14 次引用 |
| 6 | **W-EventSource（新）** | 0 新 crate：`http_server` + `fetch` | 40 次引用，两个真调用都指向宿主端点 |
| 7 | `Crypto` / `CryptoKey` 构造器形状 | 0 新 crate（`host.rs` 的 `node:crypto`） | 20 + 6 引用中的 `instanceof` / `constructor` 分歧 |
| 8 | P5 差分门通用化 | `similar 3.2` | 三路合并；3.x 破坏面已复核（§5.23.4a） |
| 9 | P2-G `worker_threads` | rquickjs `AsyncRuntime` | 0 新 crate |
| 10 | W7 streams | 无库，自建协议 | 72 + 10 + 11 |
| 11 | W6 `structuredClone` | 无库 | 88 |
| 12 | **P7 `WebAssembly`** | `wasmi 2.0`（MSRV 1.86）或已在树的 `wasmtime 22` | 172 引用；先量体积/启动再选 |
| 13 | `EventSource` 若第 6 条不够 | `eventsource-client`（**不接**，见 §5.30.5） | MSRV 1.95 + 第二传输栈 |

#### 5.30.5 两条明确不用（及各自的失败模式）

- **`eventsource-client 0.18.0` 不用。** 两个理由各自都能单独否掉它：
  MSRV 1.95 高于 workspace 声明的 1.85（一接就把 MSRV 声明变成谎话），
  且依赖树带 `launchdarkly-sdk-transport`，那是第二个 HTTP/SSE/TLS 传输栈。
  用它替换宿主自己的 150 行端点，等于用一条不可审计的链换一段可审计的代码。
- **`wasmi` 先不接，改 P7。** 它的 MSRV 是 1.86，比 workspace 声明高一个 minor；
  更关键的是本机**没有缓存**（要一次 fetch），而 `wasmtime 22` 已经在树里
  且 MSRV 1.85。收益与代价要在同一个版本上量出来再决定，不能因为
  "`wasmi` 是解释器所以更轻"就跳过测量——它轻的是运行时，不是依赖树。

#### 5.30.6 本轮验收

| 项 | 值 |
| --- | --- |
| 代码改动 | 0 行 Rust（本轮是检索 + 文档 + `PENDING` 两行语义修正） |
| 新依赖 | **0** |
| 库检索 | 12 个候选 crate 取到版本与 MSRV；6 个读了依赖树；缓存实扫 3 次 |
| 语料复核 | `EventSource` 从 0-1 修正为 40；`gc`/`reportError` 确认为非 node API |
| 更正 | 3 条（`gc`、`reportError`、`EventSource`） |


### 5.31 第二十六轮：W5 收口——`FormData` 落地 + 全网库检索（第二十二次）（2026-10-03）

这一轮做两件事：先把排期第 1 项 `FormData` 做完（§5.30.4 的第 1 条），
再把这一轮新选题的 crate 逐个问一遍库。判据与前几轮一致：先问「有没有库」，
再读依赖树，再看 MSRV，最后查缓存；四关全过才写「用」。

#### 5.31.1 落地：`FormData` 本体不需要库

`FormData` 是「函数对象 + 活动值列表 + 一个 2 键迭代器原型」，没有字节要算。
43 次语料引用里没有一次 `.formData()`（那是 W5 的另一半），真实用法只有
`new FormData()` + `append` + 当作 fetch body。所以本体的实现方式是
**§5.26.3 判据①的第三次应用**：活值留 JS（对象身份可观测），字节进 Rust
（被 wrap 的 `Blob`/`File` 走 `webBinary.create`）。新增 0 个 crate。

分工表：

| 层 | 归属 | 内容 |
| --- | --- | --- |
| 列表状态 | **JS** | 模块级 `WeakMap`（不是 Symbol 槽）。node 的实例 `Object.getOwnPropertyNames` / `getOwnPropertySymbols` 都是 `[]`，Symbol 槽会在符号那半暴露 |
| 值转换 | **JS** | `USVString`（`String` + `toWellFormed`）、`instanceof Blob` 前置检查、`File` 身份保留 vs `Blob` 包装 |
| 字节 | **Rust** | 被 wrap 的 `File` 走 `webBinary.create`（`src/web_binary.rs`，本轮 0 改动）|
| 迭代器 | **JS** | 普通对象原型 {next, Symbol.toStringTag} → 引擎 `Iterator.prototype`；活视图 |

#### 5.31.2 六条实测（写完对照 WebIDL 文本全部会写错）

| # | node v24.16.0 实测 | WebIDL/spec 直觉 | 做法 |
| --- | --- | --- | --- |
| 1 | 十个原型方法 **enumerable: true** | `class` 方法默认 non-enumerable | class 体后 `defineProperty` 重描述十个方法 |
| 2 | 方法 `length` 分别是 2/1/1/1/1/2/0/0/0/1 | rest 参数会给 0 | `defineProperty(fn, "length", …)` 显式写回 |
| 3 | 实例 own keys / own symbols 都是 `[]` | 可以放 Symbol 槽 | 模块级 `WeakMap` |
| 4 | `File` 身份保留；`Blob` 每次 append 新建一个 `File` | 都保留 | `formDataEntry` 分两支 |
| 5 | 三参 `append`/`set` 要求值是 `Blob`，两参才 `USVString` | 都转换 | `convertFormDataValue` 前置 `instanceof` |
| 6 | 迭代器原型是**普通对象**，own 键 `[next, Symbol.toStringTag]`，无 `constructor`，`Symbol.iterator` 继承 | 是 class | `Object.create(普通原型)` + `setPrototypeOf(…, Iterator.prototype)` |

原型键序也对齐到 node：`constructor, append..forEach, Symbol(nodejs.util.inspect.custom), Symbol(Symbol.iterator), Symbol(Symbol.toStringTag)`——inspect 符号在 iterator 之前，靠 `defineProperty` 的调用顺序实现（不是属性顺序，是插入顺序）。

#### 5.31.3 一条从前一轮正文里发现的措辞冲突

`util.inspect` 的模块（`runtime/util-module.js`，第十三轮换库时那批）对
`inspect` 的默认开启 `depth` 是 **-1**（不带引号、不展开），而 undici 的消息
渲染走的是默认 **depth: 2**（字符串带引号）。这是同一门课里两个不同的库，
不是自相矛盾：宿主 `inspect` 保持 node 的默认，W5 的错误文案在调用处显式传
`{depth: 0}`，两边各自与 node 对齐。测试**没有**在跑 node 的 `util.inspect`
对照（没有 `util_probe` 覆盖 `inspect`），所以这条只落在这一轮的实测记录里，
不构成对第十三轮那批的改动。

#### 5.31.4 差分门

新增 `tests/form_data.rs` + `tests/fixtures/form_data_probe.mjs` +
`tests/fixtures/form_data_node.json`（node v24.16.0 录制），沿用
`collect_differences` + `ACCEPTED` 双向断言：未登记差异失败、登记差异不再
出现也失败。探针覆盖 shape（构造器 / 原型键 / 描述符 / 实例 / 迭代器）、
constructor 参数、`append`/`set` 转换（含三参拒收的六种渲染）、表操作、
`set` 顺序、`forEach`、`Blob`/`File` 身份、活迭代器、brand check，共
17 个顶层键。唯一登记的差异是 `/uncovered/formDataBodyOnFetch`
（`.formData()` 解析器还没做，见 §5.31.5）。

#### 5.31.5 本轮新发现的一条库更正：`multipart` 候选应换成 `multer`

`§5.30.4` 第 3 条把 W5 尾 `.formData()` 交给 `multipart 0.18.0`。本轮读依赖
树后改判：

| 项 | `multipart 0.18.0` | `multer 3.1.0` |
| --- | --- | --- |
| 发布 | 2021-05-29（五年未动） | 活跃（tokio 生态维护）|
| MSRV | 未声明 | 未声明 |
| 依赖数 | 18 | 19 |
| 依赖形态 | 带 `hyper 0.x` / `iron` / `nickel` / `rocket` 整代旧框架 | `tokio` / `bytes` / `httparse` / `encoding_rs` / `memchr`（全在树或在用）|
| 本机缓存 | **无**（要 fetch 一个 2021 年的包）| **有** |
| 结论 | **不用** | **候选** |

`multipart` 的问题不是"老"，是它的依赖树里有一整代旧 web 框架（`hyper 0.x`
与三个已经不相关的框架适配层），那与 `eventsource-client` 带进
`launchdarkly-sdk-transport` 是同一类失败模式：**用一个不可审计的链换一段可
审计的代码**。`multer` 面向 tokio，依赖几乎都在树内，且已经缓存。

同时记一条语料事实：`.formData()` 的引用是 **0**，W5 尾的排期（§5.30.4 第
3 条）不动——现在换的是选型，不是优先级。

#### 5.31.6 本轮检索的其他候选（十二个，判定列是产物）

| 缺口 / 场景 | 候选 | 版本 | MSRV | 本机 | 判定 |
| --- | --- | --- | --- | --- | --- |
| W3 `WebSocket` | `tokio-tungstenite` | 0.30.0 | 1.85 | 不在缓存 | **用**（与 `tungstenite 0.30` 同轮；现装 0.24 的 `tokio-tungstenite`） |
| W3 `WebSocket` | `tungstenite` | 0.28.0 | 1.63 | **缓存 0.28** | 0.28 可直接离线落地，0.30 需一次 fetch；两者 MSRV 都过 1.85 |
| P2-G `worker_threads` | rquickjs `AsyncRuntime` | — | — | 引擎内 | **0 新 crate**（不变，§5.29.4） |
| P7 `WebAssembly` | `wasmi` | 2.0.0 | **1.86** | 不在缓存 | 先量再选，仍 P7 |
| W5 尾 multipart | `multer` | 3.1.0 | 未声明 | **缓存** | **候选**（替换 `multipart 0.18`，见 §5.31.5）|
| W-EventSource | `reqwest-eventsource` | 0.6.0 | 未声明 | 不在缓存 | **不用**：仍带 `eventsource-stream` + `nom`，且消费侧已有 `fetch`；宿主编端点不变 |
| P6a `fs.watch` | `notify` | 8.2.0 | 1.77 | **缓存** | **用**。根 `Cargo.toml` 的 `[workspace.dependencies]` 里有 `notify = "8.2"`，但 `Cargo.lock` 里**没有**它——那是声明未用，不是已装；`fs.watch` 落地时才会进 lock |
| P6b Brotli | `brotli` | 9.0.0 | 1.59 | **缓存** | **用**（不变）|
| P5 差分门 | `similar` | 3.2.0 | **1.85** | 不在缓存（2.7 在） | **用**；MSRV 恰好卡在 workspace 的 1.85，落地时要一次 fetch |
| P4 `Intl` 剩余 | `icu_calendar` | 2.3.0 | **1.88** | 缓存 | **暂不接**：MSRV 高于 workspace 声明；`Intl.DateTimeFormat` 仍列 P4 尾部 |
| W6 `structuredClone` | `simd-json` / `ruzstd` / `snap` | — | 1.88 / 1.87 / — | 混合 | **不用**：结构化克隆是活值图遍历，任何 serde 类都不碰 `Map`/`Set`/`Date`/循环 |
| SDK 侧文本 / 高亮 / 查询 | `comrak`(1.85) · `pulldown-cmark`(1.71·缓存) · `syntect` · `tree-sitter`(1.90) · `nucleo`(缓存) | — | — | 混合 | **暂不接**：`ctx.ui.markdown` 与 autocomplete 过滤目前由 `pi-tui` 片段承担，语料没有新的调用面；等 W7 之后再评估 |

三条被证伪/推迟的候选，写进"不用"清单免得下一轮重搜：`multipart`（旧依赖
树）、`reqwest-eventsource`（第二传输栈）、`icu_calendar`（MSRV 1.88）。

#### 5.31.7 本轮账

| 项 | 值 |
| --- | --- |
| 代码改动 | prelude.mjs **+330 行**（`FormData` 族，0 Rust 改动——字节路复用 `webBinary.*`）|
| 新依赖 | **0** |
| 新测试 | `tests/form_data.rs`（3 用例）+ 探针 + node 录制；`web_binary.rs` / `web_platform.rs` / `host_globals.rs` 的 `FormData` 行同步（见 §5.31.8）|
| 覆盖率 | `web globals` 16,807 → **16,850 / 17,400（96.8%）** · `plan list` 20,730 → **20,773 / 21,439（96.9%）** · `combined` **96.8%**（分母不变，是分子涨了）|
| 台账 | `LANDED 42 / PENDING 18`（`FormData` 从左移到右）|
| 库检索 | 12 个候选取版本 + MSRV；5 个读依赖树；缓存实扫 |

#### 5.31.8 三条门禁同步（不做就会红）

1. `tests/web_binary.rs` 的 `ACCEPTED` 删 `("/uncovered/formDataUndefined", …)`
   ——探针里 `typeof FormData === "undefined"` 现在为 false，这条已不再描述真
   实差异，双向断言会因"登记差异不再出现"而红。
2. `tests/web_platform.rs` 的 `ACCEPTED` 同样删 `/uncovered/formDataUndefined`。
3. `tests/host_globals.rs`：`FormData` 从 `PENDING` 移到 `LANDED`，
   `scripts/host_globals_snapshot.json` 重跑 `--example host_globals` 刷新，
   `scripts/extension_ecosystem_coverage_baseline.json` 重跑
   `--write-baseline`。**快照不刷新是覆盖率不动的原因**：脚本读的是快照里
   的 308 → 309 个名字，不读这一次的测试进程。

#### 5.31.9 验收

| 项 | 值 |
| --- | --- |
| clippy | `-p pi-extensions --all-targets --offline` **0**（grep 无输出）|
| 测试 | 全量 `1,090` 通过 / 0 失败（本轮的 3 个 form_data + 原有 1,087；web_platform 从红转绿）|
| 覆盖率门 | `--check` **ok — 96.8% combined**（写入基线后通过）|


### 5.32 第二十七轮：W3 落地——`WebSocket` + `CloseEvent`（第二十三次）（2026-10-03）

排期第 2 项。语料里 `WebSocket` 204 次、`CloseEvent` 23 次，这是 W 批次里
引用数最高的一条，也是唯一一条需要**真连接**的：RFC 6455 的握手、掩码、
分片、控制帧和关闭握手全部交给库，本仓只写「事件队列 + `readyState`」这一层。

判据同上：先问「有没有库」。

#### 5.32.1 库检索结论：`tungstenite 0.30` 用，`url 2.5.8` 复用

| 候选 | 版本 | 缓存 | 判定 | 理由 |
| --- | --- | --- | --- | --- |
| `tungstenite` | 0.30.0 | 有（0.24 / 0.28 / 0.30 三份）| **用** | `handshake` = RFC 6455 含开场握手；`rustls-tls-webpki-roots` = 与 node 同一套 Mozilla 根证书；`url` feature 让调用方交 `ws:` 字符串而不是自己拼请求。`default-features = false` 把 `native-tls`（第二套 TLS 栈）挡在树外 |
| `tokio-tungstenite` | 0.24.0 | 有 | **不用** | 异步变体，但缓存里只有 0.24，与 `tungstenite 0.30` 不同代；而且它把 socket 放到 tokio 任务上，会让阻塞握手落在线程池里——本仓选「一条 OS 线程一个 socket」，因为它不与任何扩展的 promise 争同一个执行器 |
| `fastwebsockets` / `soketto` / `async-tungstenite` / `permessage-deflate` | — | **无** | 不用 | `--offline` 下取不到，且没有一个能同时满足「RFC 6455 全握手 + rustls + `ws:` URL 解析」 |
| `url` | 2.5.8 | 有（`reqwest` 已在用）| **复用** | 见 §5.32.3 |

新增 `Cargo.lock` 净增 9 个包（`tungstenite`、`sha1 0.11`、`webpki-roots 0.26`、
`block-buffer`、`const-oid`、`crypto-common`、`digest`、`hybrid-array` 等），
除 `tungstenite` 本身外都是它 `handshake` / rustls 两个 feature 的传递依赖。

#### 5.32.2 一条必须记下来的能力缺口：`permessage-deflate` 拿不到

node 的 `WebSocket` **无条件**在开场握手请求里带
`Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits`
（实测 node v24.16.0 的请求头）。`tungstenite` 从 0.24 起就**没有** `deflate`
feature（0.24 / 0.28 / 0.30 三份 `Cargo.toml` 都没有），缓存里也没有
`permessage-deflate` 这类独立 crate。

后果有两条，都写进 §5.32.6 的偏差表：

1. 本仓不会发出这条扩展头，所以 `ws.extensions` 在「服务端同意压缩」时是
   `""`，node 会是 `"permessage-deflate"`；
2. 帧不压缩。RFC 7692 是**可选**扩展，双方不协商就都不压，互通性不受影响。

按「能使用库就不要自己实现」，手写 RFC 7692 不在本轮范围内：它要接管
`RSV1` 位、`__permessage_deflate` 上下文接管和分片边界，是一个独立的
DEFLATE 状态机，而不是一个 op。

#### 5.32.3 `url` 为什么必须复用

node 的 `ws.url` 报的是 **WHATWG 解析后**的 URL，不是传进去的字符串：scheme
小写、`http:`/`https:` 改写成 `ws:`/`wss:`、任何 URL 都补出至少 `/` 的 path、
带 fragment 直接拒绝（消息是 `"hash"`）。这正好是 WHATWG URL 标准，而 `url`
crate 是它的 Rust 实现——**`reqwest` 已经在依赖树里**，所以这次只加了一条边，
不是一棵子树。自己写会得到「第二个、细节不同的 URL 解析器」，
而 `ws://h/#f` 必须按 node 的方式被拒绝。

#### 5.32.4 与 node 对齐的六条实测（只读 spec 会全写错）

| 规则 | node v24.16.0 实测 | 只读 spec 会写成 |
| --- | --- | --- |
| 服务端没选子协议 | 客户端**失败**（`error` + `close 1006`），消息 `"Server did not respond with sent protocols."` | RFC 允许服务端拒绝全部 offer |
| 子协议重复 | **大小写不敏感**判重（`["a","A"]` 同 `["a","a"]`），一个 `SyntaxError` | 按字节精确比较 |
| `close(code)` 的转换 | WebIDL `unsigned short` **带 `Clamp`**：`close(-1)` → code `0` → 再以 `"invalid code"` 拒绝 | 直接 `% 65536` |
| `CloseEvent.code` 的转换 | WebIDL `unsigned short` **不带 flag**：`{code:-1}` → `-1`，`NaN` → `0`，`70000` → `4464` | 两者用同一个转换 |
| `close` 的 reason 长度 | **> 123 字节**才拒绝（123 允许），尽管消息写的是 "less than 123 bytes" | `>= 123` |
| `close()` 不带参数 | 发**空体**关闭帧（没有状态码），不是 1000 | 发 1000 |
| `close(undefined, "r")` | 发 1000 + reason | 发空体 |
| `send()` 无参数 | `TypeError`「but 0 found.」（无 "only"）| 与构造函数同文案 |
| `new WebSocket(null)` 的 protocols | `null` 走 `DOMString` → 真的发 `Sec-WebSocket-Protocol: null` | 当成空序列 |
| `ws.send(1)` | 转换先跑：数字走 `USVString`，在 CONNECTING 上抛 `InvalidStateError` 而不是 `TypeError` | 只有 Blob/BufferSource 是合法的 |
| `ws.send(Symbol())` | WebIDL 的模板字面量 `ToString` 抛 `TypeError: Cannot convert a Symbol value to a string` | `String(symbol)` 不抛，会静默变成 `"Symbol()"` |
| `close()` 之后再 `send()` | **静默返回**（CLOSING 不是 CONNECTING）| 继续抛 `InvalidStateError` |

#### 5.32.5 一条顺带更正的既有台账：`EventSource` 不是 node 全局

`tests/host_globals.rs` 的 `PENDING` 里原本有一条 `EventSource`（"not scheduled"）。
本轮为了给 `WebSocket` 找邻居，实测了 node v24.16.0：undici 的
`installedExports` 列表里**有** `EventSource`，但 node 的安装器**没有把它装到
`globalThis`** 上——`typeof EventSource === "undefined"`。

按该文件自己的规则（"名字必须在 node 上有才算缺口"），这条应当从 `PENDING`
移到 `NOT_IN_NODE`。已移，`NOT_IN_NODE` 从 2 条变 3 条，`PENDING` 从 18 变 16。
这正是双列表设计想要的效果：一个被写进文档的"缺口"被实测证伪了。

#### 5.32.6 已知偏差（差分门登记在案）

| 偏差 | 原因 | 影响 |
| --- | --- | --- |
| `Object.getOwnPropertySymbols(ws)` node 4 个 / 本仓 0 个 | node 用私有字段（own symbol），本仓用 `WeakMap` 保存状态；own **string** key 双方都是 `[]` | 不可观测，除非扩展自己遍历私有符号 |
| 不发出 `permessage-deflate` 扩展头 | `tungstenite` 无该 feature（§5.32.2）| `ws.extensions` 可能为 `""`，帧不压缩；互通性不受影响 |
| `error` 事件的内层 `TypeError` 带上传输层文案 | node 固定给空串（`new TypeError("")`），本仓把 `tungstenite` 的错因放进去 | 事件本身的 `message` 仍是 `""`，与 node 一致；只有内层 error 的 `message` 更详细 |
| `ReadableStream` 仍缺失 | W7 未做，`WebSocket` 的二进制帧以 `Blob` 返回，与 node 的 `Blob` 分支一致 | 只在扩展主动要流时可见 |

#### 5.32.7 差分门与活体往返

`tests/web_socket.rs` 有两半：

* **构造期差分门**（`fixtures/web_socket_probe.mjs` + `web_socket_node.json`，
  265 行探针 + node 录制）：形状（`prototype` 的**键序**逐键比对，含
  `close` 在 `send` 之前、`onopen` 系列在 `protocol` 与 `binaryType` 之间的
  位置）、descriptor 的四个 flag 与 get/set 形态、URL 15 例、protocols 18 例、
  `CloseEvent` 23 例 code 转换表、方法状态机 5 组。全部**不依赖网络**。
* **活体往返**（Rust 侧起真 `tungstenite` 服务端）：`open` 拿到协商子协议 →
  文本帧是 `string` 的 `MessageEvent` → 二进制帧默认是 `Blob`、
  `binaryType = "arraybuffer"` 时是 `ArrayBuffer` → 服务端 1000/`"bye"`
  关闭 → `CloseEvent{code:1000, reason:"bye", wasClean:true}`；
  外加一条「服务端不选子协议 → `ErrorEvent` + `close 1006`」验证 §5.32.4 第 1 行。

设计上的一个要点：`send()` 的 `readyState` 判断放在 **prelude 的镜像**上，
不读宿主计数器。node 是单线程的，扩展在 `new WebSocket(...)` 后的同步代码块里
永远看到 CONNECTING；本仓的 socket 线程是 OS 线程，`connect()` 被拒的那一刻
就会把状态写成 CLOSED——读宿主状态会让「`send` 抛不抛」取决于
`ECONNREFUSED` 返回得多快。镜像只由**引擎派发过的事件**推进，那正是 node 也
看到的那条边。

#### 5.32.8 本轮的线

| 项 | 值 |
| --- | --- |
| 代码改动 | `src/web_socket.rs` **+702 行**（新）；`src/host.rs` 接线 4 处 + `web_socket_call` + `host_ws_next` 异步 import + `Inner::drop` 兜底；`runtime/prelude.mjs` **+560 行** |
| 新依赖 | `tungstenite 0.30`（workspace 声明 + pi-extensions 直接依赖）、`url 2.5.8`（复用已在树里的） |
| 新测试 | `tests/web_socket.rs`（5 用例）+ 探针 + node 录制；`web_platform.rs` / `host_globals.rs` 同步 |
| 覆盖率 | `web globals` 16,850 → **17,077 / 17,360（98.4%）** · `plan list` 20,773 → **21,000 / 21,422（98.0%）** · `combined` **98.1%** |
| 台账 | `LANDED 44 / PENDING 16 / NOT_IN_NODE 3`（`WebSocket`、`CloseEvent` 进 LANDED，`EventSource` 进 NOT_IN_NODE） |

#### 5.32.9 验收

| 项 | 值 |
| --- | --- |
| clippy | `-p pi-extensions --all-targets --offline` **0** |
| 测试 | 全量 `1,098` 通过 / 0 失败（+8：web_socket 5 + host_globals/其余同步）|
| 覆盖率门 | `--check` **ok — 98.1% combined**（写入基线后通过）|


### 5.33 第二十八轮：W6 落地——`structuredClone`（第二十四次）

判据①的第三刀切在**活值图**上。`structuredClone` 要做四件事：遍历一张对象图、
按身份去重（环与共享引用）、处理 `transfer` 列表、按字节拷 buffer。四件都是宿主
本来就会的，也都不该存在第二份 JavaScript 实现——所以图遍历、memo、错误文案、
字节拷贝全部在 `src/structured_clone.rs`（**857 行**）。

#### 5.33.0 本轮的库检索（第二十四次）

按"先问库"的纪律查了一轮，结论是**没有能用的 crate，而且找到了也不能用**：

- `deepclone 0.3.1`（MSRV 1.85）是唯一真正对题的一个——"copies shared data once:
  an `Rc`/`Arc` reached twice becomes one new `Rc`/`Arc`"，即身份保持的深拷贝。
  不能用是因为它是 derive 宏，要克隆的类型必须是 Rust 的 `Rc`/`Arc` 图，而这里的
  图活在引擎里，只能通过 `rquickjs` 的 `Value`/`Object` 句柄摸到。
- `clone_dyn 0.66.1` / `dyn-clone 1.0.20`：克隆 Rust 的 `dyn Trait` 装箱对象。
- `serde` / `serde_json` / `bincode` / `postcard`：模型是**树**，`structuredClone`
  的语义是**图 + 字节**。用它可以编译，但会静默丢掉身份、共享 buffer 与稀疏数组的洞。
- `oxc`/`swc` 的 AST clone、`wasm-bindgen` 系：克隆的是编译器 AST / 只在 wasm 目标下工作。

**新依赖 0，`Cargo.lock` 净增 0 包。** 复用的是已在本轮之前的库与孤岛：
`pi-extensions-ffi`（buffer 字节）、`webBinary.*`（Blob 字节）、引擎自身的构造器。

#### 5.33.1 唯一绕不过的引擎边界

`rquickjs` 0.14 能建普通对象和数组，但**造不出任何引擎内建**：`Constructor` 的
function 字段是 `pub(crate)`，也没有 `new_instance`，`Ctx::globals()` 只能取不能构。
于是 `Map` / `Set` / `Date` / `RegExp` / `Blob` / `File` / `DOMException` / `Error` /
`WeakMap` 全都建不出来。

解法不是把算法搬到 JS，而是让 prelude 发布一张**冻结的构造表**
`__pi_clone_support`，每项是一行的构造调用：

```js
weakMap: () => new WeakMap(),
map: () => new Map(),
date: (millis) => new Date(millis),
regexp: (source, flags) => new RegExp(source, flags),
```

Rust 侧用 `prototype_method(ctx, "Map", "set")` 取到 `Map.prototype.set`，再用
`Args::{this, push_arg, apply}` 显式给 `this` 调用它——因为 `Function::call` 传的是
`undefined`，而 `Map.prototype.set` / `WeakMap.prototype.get` 这类方法没有接收者就抛。
`__pi_identity` 那个 `WeakMap` 同样由构造表造出：**算法在 Rust，prelude 只出构造原语**。
构造调用是引擎原语，和 `Object.prototype.toString` 是同一类东西。

#### 5.33.2 实测八条（照 node v24.16.0 录，照 WebIDL 写会错）

| # | 实测 | 照规范写会得到 |
| --- | --- | --- |
| 1 | `structuredClone()` 无参是 `TypeError` / `ERR_MISSING_ARGS`，消息把句子嵌两遍：`The "The value argument must be specified" argument must be specified` | 一句普通缺参错误 |
| 2 | `structuredClone(undefined)` **合法**，克隆 `undefined` | 与无参同错 |
| 3 | `options` 可为 `null`；`options.transfer` **不可**为 `null`（只有 `undefined` 表示「没有 transfer」） | 两者都当缺省 |
| 4 | `transfer` 走 WebIDL 的 sequence 转换：字符串/数字/`{}`/`null` 拒，**`Map`/`Set` 过** | 「有没有 `Symbol.iterator`」——字符串有，会被放行 |
| 5 | `transfer` 元素非对象 → `TypeError` `Value is not an object`；`SharedArrayBuffer` → `DataCloneError`(25) `Found invalid value in transferList.` | 统一 DataCloneError |
| 6 | 类实例克隆成**普通对象**：丢原型、`instanceof` 变 false；原型上的 getter 不读，自有 accessor 读成 data 属性 | 保留原型 / 走 getter 报错 |
| 7 | Proxy 消息里的词是 V8 的 `Object::NoSideEffectsToMaybeString`：Map→`#<Map>`、数组→`[object Array]`、Date→`[object Date]`、错误→`TypeError: x` | `String(v)` 或 `Object.prototype.toString.call(v)`，各只对一半 |
| 8 | typed array / DataView 克隆**整个 backing buffer** 再按同 offset/length 重建视图 | 只拷视图窗口 |

第 7 条值得单独记：`token()` 的分支顺序是 `toString` 先解析到
`Error.prototype.toString`（错误与错误的代理）→ 再解析到 `Object.prototype.toString`
（取 constructor 名 → `#<…>`）→ 否则落到 class tag。`String(v)` 给不出 `#<Map>`，
`Object.prototype.toString` 又给不出 `#<{}>`，两者都不够。

#### 5.33.3 两处必须绕开的引擎调用

`Object::is_array_buffer()` 内部走 `JS_GetArrayBuffer`，它对两件事的答案都不能用：

- 对 `SharedArrayBuffer` 也答 **true**（`js_get_array_buffer` 两个 class 都收），
  于是 transfer 元素检查会把 SAB 放行。改为按 tag 判 `[object ArrayBuffer]`。
- 对已 detach 的 buffer 会**顺手抛一个待决 `TypeError`** 并返回 `NULL`。于是先问
  prelude 的 `detached()`（`ArrayBuffer.prototype.detached`，引擎的 getter 在，
  且它不抛），再走 `as_array_buffer()`。

`Object::set` 也被 inherent 方法挡住：`Array::set(idx: usize, val)` 覆盖了
`Object::set(key, val)`，数组上写非索引键必须写 `Object::set(&array, key, val)`。

#### 5.33.4 差分门

`tests/structured_clone.rs`（2 用例）· 探针 `fixtures/structured_clone_probe.mjs` ·
录制 `fixtures/structured_clone_node.json`。探针构造期纯计算（无网络、无宿主回调），
20 个顶层观测点逐键比对，偏差点名到路径。门 2 检查录制完整性，防止「空对象自比自」。

#### 5.33.5 台账同步

- `structuredClone` 从 `PENDING` 移到 `LANDED`：**45 在 / 15 缺**。
- `ACCEPTED` 删 `/uncovered/structuredCloneUndefined`（`web_binary.rs`、`web_platform.rs`）。
- 快照 `312 → 314` 个名字（`+structuredClone` `+__pi_clone_support`）。
- 顺带修 `Headers` / `Request` / `Response` 的 `Symbol.toStringTag`（node 三者都有）：
  没有它俩的 tag 是 `[object Object]`，克隆会把它们当普通对象吞掉，而不是报
  `Cannot clone object of unsupported type.`。

#### 5.33.6 已知偏差（都记录在案，不是遗漏）

| # | 偏差 | 原因 |
| --- | --- | --- |
| 1 | `SharedArrayBuffer` 克隆是**拷贝字节**，node 是共享同一段内存 | 「克隆出一个与原对象共享分配的对象」在 `#![forbid(unsafe_code)]` 下无法表达；字节值一致，只有写穿 clone 是否可见于原对象不同。差分门以一条 ACCEPTED 明确记录 |
| 2 | 深度上限 **256**（node 的引擎栈约 2,000~2,500） | 遍历是 Rust 递归、每层三个栈帧，跑在 2 MiB 线程上；实测 384 层在 debug 下就溢出，而 Rust 栈溢出是 **abort 进程**而不是抛错——敌对载荷能借此打掉宿主。256 留出约 8 KiB/层的余量；失败形态一致：`RangeError` `Maximum call stack size exceeded` |
| 3 | 代理函数的消息是本引擎的 `Function.prototype.toString` → `function () { [native code] }` | node 给的是**目标函数**的源码；JS 侧取不到代理的目标。普通函数（箭头/具名/生成器/类字面量）两边一致 |
| 4 | `token()` 的兜底用 `instanceof Date` / `RegExp` / typed-array 识别 | quickjs 的 `Date.prototype` / `RegExp.prototype` 没有 `Symbol.toStringTag` 数据属性（V8 有）；结果字符串相同 |

#### 5.33.7 本轮的线

| 项 | 值 |
| --- | --- |
| 代码改动 | `src/structured_clone.rs` **+857 行**（新）；`src/host.rs` 接线 1 处（`Function::new` + `with_name` + `with_length(2)`）；`runtime/prelude.mjs` **+336 行**（`installCloneSupport` + `__pi_binary_support` + 三个 polyfill 的 tag） |
| 新依赖 | **0** |
| 新测试 | `tests/structured_clone.rs`（2 用例）+ 探针 + node 录制；`host_globals.rs` / `web_binary.rs` / `web_platform.rs` 同步 |
| 覆盖率 | `web globals` 17,077 → **17,165 / 17,360（98.9%）** · `plan list` 21,000 → **21,088 / 21,422（98.4%）** · `combined` **98.5%** |
| 台账 | `LANDED 45 / PENDING 15 / NOT_IN_NODE 3` |

#### 5.33.8 验收

| 项 | 值 |
| --- | --- |
| clippy | `-p pi-extensions --all-targets --offline` **0** |
| 测试 | 全量 `1,102` 通过 / 0 失败 / 61 suite |
| 覆盖率门 | `--check` **ok — 98.5% combined**（写入基线后通过）|


### 5.34 P6a `fs.watch` 落地（第二十九轮，2026-10-03）

#### 5.34.1 为什么这一项排在 W5 尾与 P6b 前面

排期表（§5.27.7 / §11.5）把 `fs.watch` 记作 ⑧ / ④，是 `fs` 族的最后一面。
「最后一面」是次要理由，主要理由是**语料里已经有人在调它**：

| 消费者 | 位置 | 调用形状 |
| --- | --- | --- |
| `pi-subagents` 的异步结果目录 | `src/runs/background/result-watcher.js:706` | `fsApi.watch(resultsDir, (_event, file) => …)` + `.on("error", …)` + `.close()` |
| `pi-subagents` 的 runner inbox | `src/runs/background/control-channel.js:487` | `fsImpl.watch(dir, check)` + `.on?.("error", …)` |
| `chokidar 4` | 依赖树内 | `FSWatcher` 的整个递归遍历都架在 `fs.watch` 上 |

这三处的共同点很关键：它们**只读 `filename`，不读 `eventType`**。
`result-watcher.js` 甚至显式处理了 `if (!file) …`，说明它们对「偶尔拿不到
名字」是容错的。这决定了本轮的门该断言什么（§5.34.5）。

#### 5.34.2 库检索（第二十一次）：为什么是 `notify 8.2.0`，以及为什么不是别的

本轮先把缺口逐个问了一遍 crates.io（时间 2026-10-03，实时 API）：

| 缺口 / 场景 | 候选 | 最新稳定版 | 本轮查到的状态 | 判定 |
| --- | --- | --- | --- | --- |
| **P6a `fs.watch`** | **`notify`** | **8.2.0**（2026-08-30，1.63 亿下载，MSRV **1.77**） | 离线缓存有；依赖 `libc` / `log` / `notify-types 2.1` / `walkdir` + 平台后端 `fsevent-sys 4.1` / `kqueue`+`mio` / `inotify`，全部已在树或缓存 | **用** |
| P6b Brotli | `brotli` + `flate2` | 9.0.0 / 1.1.10 | 9.0.0 在缓存（2026-09-02，2.77 亿下载）；`flate2 1.1.10` 已进 lock | 用（P6b 原排期） |
| P5 差分门通用化 | `similar` | 3.2.0（2026-08-17） | 不在缓存（2.7 在）；MSRV 1.85 恰好卡在 workspace 声明 | 用，需一次 fetch |
| W5 尾 `.formData()` | `multer` | 3.1.0 | **2024-05-04 之后未更新**；语料仍 0 引用 | 候选（§5.31.5 结论不变） |
| P7 WebAssembly | `wasmi` / `wasmtime` | 2.0.0 / 49.0.2 | `wasmi` MSRV 1.86 高于 workspace 声明的 1.85；树里已有 `wasmtime 22` | 先量再选 |
| P2-G `worker_threads` | rquickjs `AsyncRuntime` | — | 引擎自带 | 0 新 crate |

**为什么必须是 `notify`，而不能自己写。** 文件监听在三个平台上是三套内核接口：
inotify（Linux，`inotify_init1` / `inotify_add_watch`）、FSEvents（macOS，
`FSEventStreamCreate` + CFRunLoop）、`ReadDirectoryChangesW`（Windows）。
三套都要手写 unsafe FFI，而 `pi-extensions` 是 `#![forbid(unsafe_code)]`——
自己写恰好是这条禁令要挡的事。更进一步，即使能写，**递归监听在 Linux 上还要
动态补 watch**，因为 inotify 不是递归的；`notify` 已经在做这件事。

**为什么钉 `=8.2.0` 而不是 `"8.2"`。** 根 `Cargo.toml` 里这一行原本写的是
`notify = "8.2"`（一段范围），而本仓的直接依赖一律钉死版本（`flate2 = "=1.1.10"`、
`tungstenite = "=0.30.0"`、`tiny_http = "=0.12.0"` 都是这个规矩）。落地时顺手
改成 `=8.2.0`。`9.0.0-rc.5` 不取：预发布 + MSRV 1.88。

**顺带扫过、本项目还没问过的生态候选**（留档，下一轮不用重搜）：
`tar 0.4.46` · `zip 8.6.0` · `rusqlite 0.40.2` · `quick-xml 0.42.0` ·
`pulldown-cmark 0.13.4` · `comrak 0.55.0` · `gix 0.88.0` · `image 0.25.10` ·
`portable-pty 0.9.0` · `encoding_rs 0.8.42` · `futures-util 0.3.34` ·
`tokio-util 0.7.19` · `base64 0.23.1` · `data-encoding 2.11.1` ·
`urlencoding 2.1.3` · `percent-encoding 2.3.2` · `serde_yml 0.0.13`。
**一条都不接**：这些面语料里是 0 引用，或者已经被树里的 crate 覆盖。
「能用库就别自己写」的前提是**那个面已经被排期**——提前接进来只是多一棵要审的
依赖树，不是少一行自己写的代码。另一条判据是版本代：`p256 0.14` / `rsa 0.9.10` /
`aes-gcm 0.11.1` / `hmac 0.13` / `sha2 0.11` 全是新一代大版本，而树里是 0.10 代；
真要接 WebCrypto（CryptoKey 20 次引用）时必须先读它们的 changelog。

#### 5.34.3 边界：Rust 做什么、JS 做什么

判据①（§0）是「活值留 JS，行为进 Rust」。`FSWatcher` 两边都占，但占的不是同一块：

| 层 | 内容 | 理由 |
| --- | --- | --- |
| Rust `src/fs_watch.rs` | 事件源、事件队列、`EventKind` → 两个事件类型、`filename` 语义、errno 失败 | 全部是数据与规则，且是本 crate 唯一能安全做的那部分 |
| JS `runtime/fs-module.js` | `FSWatcher` 原型形状、`encoding` 决定字符串还是 `Buffer`、`AbortSignal` 接线、`await` 泵 | 只在「活的 JS 值」上可观察 |
| Rust `src/host.rs` | 能力门（`Capability::FsRead`）、`node_arg_path` 解 `file://`、`code`/`syscall`/`path` 三元组、`Inner::drop` 里的 `abort_all` | 策略与生命周期 |

原型形状这一格是最容易写错、也最值得记的：node 的 `FSWatcher` **不是 `class`**。
`fs.FSWatcher` 在 node 上是 `undefined`；实例的 `constructor.name` 是 `"FSWatcher"`，
而原型上四个方法的 `name` 全是 `""`、`length` 全是 0、**`enumerable` 全是 `true`**，
第五个自有属性是 `Symbol(kFSWatchStart)`（一个 `length` 5 的独立函数）。
`class` 语法给不出其中任何一条，所以整个原型用 `Object.defineProperty` 拼出来，
函数名再显式覆盖成 `""`。

#### 5.34.4 实测出来的四条 node 规则（读规范会写错的地方）

| # | 规则 | 依据 |
| --- | --- | --- |
| 1 | 校验顺序是 **options 类型 → `encoding` → `options.signal` → path → listener** | `fs.watch(123, { encoding: "bogus" })` 报 **encoding**；`fs.watch(123, { signal: {} })` 报 **signal**；`fs.watch(123, {}, 5)` 报 **path** |
| 2 | `options` 收字符串（当 encoding 用），`null` 收 | `fs.watch(dir, "utf8")` 与 `fs.watch(dir, null)` 都成功 |
| 3 | `encoding: "buffer"` 走 `Buffer`，且**不参与** `Buffer.isEncoding` 校验 | `Buffer.isEncoding("buffer")` 是 `false`，但 `fs.watch(dir, { encoding: "buffer" })` 成功 |
| 4 | 非递归报基名（含被监听目录自身），递归报相对路径 | `{recursive:true}` 下 `sub/c.txt` 原样上报；关闭时只报 `sub`；被监听目录自己的名字会在下一次写文件时冒成一条 `change` |

规则 1 的顺序是探针里三条**反例**测出来的（`encodingBeforePath` /
`signalBeforePath` / `pathBeforeListener`），它们是 §5.34.5 门 1 的必答项。

#### 5.34.5 差分门

`tests/fs_watch.rs`（3 用例）+ `fixtures/fs_watch_probe.mjs` +
`fixtures/fs_watch_node.json`（node v24.16.0 录制）。6 个顶层观测点：
`api` / `instance` / `closeLifecycle` / `errors` / `acceptedOptions` / `shorthand`。
`ACCEPTED` 两条、双向断言（未登记的差异失败，登记的差异不再出现也失败）：

- `/instance/instanceOwnKeys/length` —— node 的 `_handle` / `_ignoreMatcher` /
  `_events` / `_eventsCount` vs 本宿主 `EventEmitter` 的 `_listeners` / `_maxListeners` /
  `_warned`。这是**发射器**的分歧，`node:events` 门里已经记过同一条；`fs.watch` 门
  只是把它复述一遍，免得这一门看起来像齐了。
- `/instance/instanceSymbols/length` —— node 的 `Symbol(shapeMode)` /
  `Symbol(kCapture)` vs 本宿主没有自有符号。

**门 3 是实时投递，门 1、门 2 录不了这一半**，理由在 §5.34.4 规则 4：node 与本宿主
落在同一个内核事件源上、都在合并。node v24.16.0 / macOS 实测，一次
`writeFileSync` 连续报出三条 `rename a.txt`。把序列录进基线等于把调度器录进基线，
换台机器就红。门 3 因此只断言契约：**非递归点名 `a.json`、递归点名 `sub/b.json`、
`encoding:"buffer"` 交回 `Buffer`、close 之后不再有事件、`fs.FSWatcher` 仍是
`undefined`、`fs.watch.length` 仍是 3。**

#### 5.34.6 已知偏差

| # | 偏差 | 原因 |
| --- | --- | --- |
| 1 | 一次写入的事件类型：macOS 上本宿主 `change`、node `rename` | 同一份 FSEvents 合并，libuv 读事件标志位、notify 归成 `Modify(Data)`。Linux/inotify 上两边都是 `change`。语料的两个消费者都只看文件名 |
| 2 | 11 条拒绝里有 2 条（`listenerNotFunction` / `missingPath`）在 node 上会把 `FSWatcher` 留在 `process._getActiveHandles()` 里 | 它们在 `FSWatcher` 建好之后才抛；本宿主先校验后开。只有那一个 API 看得见 |
| 3 | 实例自有键 / 自有符号名不同 | 见 §5.34.5 的两条 ACCEPTED |
| 4 | `Buffer` 形态的路径走 `String(path)` 的 utf8 往返，node 用原始字节 | 语料里 `fs.watch` 的路径参数都是字符串 |
| 5 | 非递归的「只报直接子项」过滤器是本宿主自己加的 | FSEvents 后端监听整棵树后自己过滤，node 的契约就是那个过滤器；`filename()` 的单元测试钉住它 |

#### 5.34.7 顺带查出来的一处口径盲区（下一步要补的第四个轴）

本轮**没有**让任何一条覆盖率轴动，原因是口径：

- `node:fs` 这个 specifier 早就 100%（`node: specifier` 轴数的是语料里
  `"node:fs"` 这个**字符串**，不是成员名），所以落地 `fs.watch` 对它不可见；
- `web globals` / `plan list` 两轴数的是 `globalThis` 名字，`fs.watch` 不是全局。

也就是说 `scripts/extension_ecosystem_coverage.py` 的「已覆盖集合」只读
`globalThis` 名字与 specifier 字符串，**读不到 `node:*` 的成员表**。
后果不是「数字没涨」这一件事，而是：每一轮 `node:*` 的活（`node:zlib` 的
Brotli、`node:http` 的客户端、`node:net` 的出站 TCP）都只能靠各自的差分门证明，
覆盖率图上完全看不见这些轮的产出。下一步是给工具补第四个轴：**成员级**——
已覆盖集合从 `src/runtime/builtins/*.rs` 的 `EXPORTS` 常量读（工具已经有读
`src/runtime/builtins/*.rs` 的能力），分母取语料里 `require("x").y` /
`x.y` 的成员名。这件事单独立项，不夹在 `fs.watch` 这一轮里。

#### 5.34.8 本轮的账

| 项 | 值 |
| --- | --- |
| 代码改动 | `src/fs_watch.rs` **506 行**（新，其中 110 行是 6 个单元测试）；`src/host.rs` 接线 6 处；`runtime/fs-module.js` **+254 行**（`watch` / `FSWatcher` / 泵 / finalizer）；`src/runtime/builtins/fs.rs` 导出 +1、拼 `node-errors.js`；根 `Cargo.toml` `notify` 钉版本 |
| 新依赖 | **`notify 8.2.0`**（`notify-types 2.1.0` / `fsevent-sys 4.1.0` 随之进 lock） |
| 新测试 | `tests/fs_watch.rs`（3 用例）+ 探针 + node 录制；`src/fs_watch.rs` 6 个单元测试 |
| 文档 | `docs/NODE_BUILTINS.md` 的 `node:fs` 一节与缺口表；`ARCHITECTURE` 【16】；本文 §5.34；`LIB_MAP` §2.26 |
| 覆盖率 | **不动**（98.5% combined），理由见 §5.34.7 |
| 台账 | `fs.FSWatcher` 仍 `undefined`（不登记任何东西）；`node:fs` 导出 43 → **44** |

#### 5.34.9 验收

| 项 | 值 |
| --- | --- |
| clippy | `-p pi-extensions --all-targets --offline` **0** |
| 测试 | 全量 **1,111** 通过 / 0 失败 / **62** suite |
| 覆盖率门 | `--check` **ok — 98.5% combined**（未动） |
| 语法门 | `node --check` 拼装后的 `node-errors.js` + `fs-module.js` 通过 |


### 5.35 第三十轮第一步：成员级覆盖率轴（口径，不是功能）

#### 5.35.1 为什么先做工具

§5.34.7 记了一处盲区：`extension_ecosystem_coverage.py` 的已覆盖集合只读
`globalThis` 名字与 `node:` **specifier 字符串**，读不到 `node:*` 的**成员表**。
所以第二十九轮落地 `fs.watch` 之后三条轴一个都没动。这不是"数字没涨"，是
工具看不见 `node:*` 的产出。

先补工具再排期，理由是**排期本身要靠它**。下一节会看到：这条轴第一次跑出来
的缺口顺序，和本文件此前二十九轮手排的顺序不一样。

#### 5.35.2 第五根轴的定义

| 项 | 决定 |
| --- | --- |
| 名字 | `node: member` |
| 分母 | 语料里**实际调用**的成员 × node 自己发布的成员（`scripts/node_module_members_v24.json`，由 `scripts/ecosystem_members_probe.mjs` 在 node v24.16.0 上录制，854 个成员 / 25 个 specifier） |
| 分子 | 该成员出现在对应模块的 `EXPORTS` 常量里 |
| 已覆盖集合来源 | `src/runtime/builtins/*.rs` 的 `VirtualModule { specifier, exports }` 字面量 —— **与 specifier 轴同一份解析器** |
| 语料侧识别 | 四种写法全数：具名 import（`import { watch } from "node:fs"`）、`require` 解构、`import * as N` / `import N from` / `const N = require()` 之后的限定访问、`require("fs").watch`；再加**命名空间绑定再解构**（`const { watch } = fs`），这是语料里最常见的写法，漏掉它会让这一轴只测到它声称要测的一部分 |
| 注释与 `.d.ts` | 与其它轴同一套 `_strip_comments`，`.d.ts` 排除 |

两个实现上的选择，都是为了"一处定义"：

1. **注册表只解析一次**。新增 `registered_modules()`，specifier 轴、bare alias
   轴、member 轴都从它读。原来的 `registered_specifiers()` 自己再解一遍
   `specifier:` / `aliases:` 字面量——那是同一个结构体的第二份定义，两份会漂。
2. **`EXPORTS` 常量必须存在**。`exports: FOO` 指向一个本文件没有定义的常量时
   直接退出，而不是当成空集：静默当成空集会让 member 轴报出一个看起来很干净的
   数字，而那个数字什么都没测。

#### 5.35.3 语料侧的"这个成员 node 有没有"

一条成员分两类：`node:fs.watch` 是缺口，`node:fs.notAThing` 不是——后者是语料
自己在写一个不存在的名字，把它算成待办会凭空造出工作。两个计数器分开，缺口表
只列第一类。

#### 5.35.4 门与 headline

`node: member` 进 `combined`。这让 headline 从 98.5% 降到 **97.6%**（第三十一轮
再随 P6c 升回 98.2%）。**这个下降是测量在纠正自己，不是回归**：同一份语料、
同一个宿主，只是第一次被放到一个从未被计过的面上打分。`--check` 双向断言照旧，
所以它同时是"不许倒退"和"涨了必须记账"。



### 5.36 第三十轮第二步：P6c `node:fs` 真实描述符（排期被测量推翻的一轮）

#### 5.36.1 排期被 §5.35 的第一次运行改写

原排期（§5.27.7 第 9 项）把 P6b Brotli 排在描述符之前，理由是"缓存齐、改动小"。
§5.35 的 `node: member` 轴第一次跑出来，头部缺口是：

| 排名 | 成员 | 语料引用 | 原排期里的位置 |
| ---: | --- | ---: | --- |
| 1 | `node:path.win32` | 87 | 从未被排期（`minimatch` 的 `dist/` 里） |
| 2 | `node:fs.openSync` | 76 | 记在 `NODE_BUILTINS.md` 的"not yet native"，**没有计划行** |
| 3 | `node:fs.closeSync` | 73 | 同上 |
| 4 | `node:fs.readSync` | 44 | 同上 |
| 5 | `node:fs.fstatSync` | 21 | 同上 |
| 6 | `node:fs/promises.open` | 21 | 同上 |
| 7 | `node:net.Socket` | 15 | 记在 `NODE_BUILTINS.md`，无计划行 |
| 12 | `node:zlib.createGunzip` | 5 | P6b Brotli 的一部分 |

**fs 描述符族合计约 256 次引用，Brotli 相关的只有 9 次。** 一条被文档记了十二轮
"not yet native" 的面，在任何一条轴上都不可见，因为它不是全局量、也不是
specifier。P6c 因此排在 P6b 前面——这是测量改写排期的一个实例，不是偏好。

真实调用方（逐个核过，不是从引用数推的）：

* `graceful-fs/polyfills.js:186,225` 与 `graceful-fs.js:71-82`：`graceful-fs` 在
  **载入时**把 `fs.closeSync` 包一层（`(function (fs$closeSync) {…})(fs.closeSync)`），
  本宿主不发布它时 `fs$closeSync` 是 `undefined`，包装本身不炸，但每一次
  `fs.closeSync(fd)` 调用都会 `TypeError`。这是**调用时**破裂，不是载入时。
* `detect-libc/lib/filesystem.js`：用 `openSync` 探测。
* `minimatch/dist/*/index.js:81`：`exports.sep = defaultPlatform === 'win32' ?
  path.win32.sep : path.posix.sep`——macOS 上短路，不炸；这是**分支时**破裂。

三个调用方的破裂时机各不相同，所以这一轴数的是"调用"而不是"崩溃"，这一点写在
`scripts/extension_ecosystem_coverage.py` 的模块注释里。

#### 5.36.2 阶段一做什么、不做什么

**做**：生命周期。`openSync` / `closeSync` / `fstatSync` / `fsyncSync` /
`fdatasyncSync` / `ftruncateSync` 加六个 callback 形式。`node:fs` 导出 44 → 56。

**不做，且写明为什么**：

* **`readSync` / `writeSync`（阶段二）**。它们要写进调用方自己的 `Buffer`。
  `rquickjs-core` 只提供 `TypedArray::as_bytes`（不可变，`unsafe`），没有可写
  版本。所以阶段二需要：`pi-extensions-ffi` 新增一个 `unsafe` 可写访问器 +
  一条把 buffer 当**活值**而不是走 JSON op 表的 host import。这是它自己的一轮
  和它自己的门，不夹带。
* **`fs/promises.open`（阶段三）**。node 上它 resolve 的是 `FileHandle` 对象。
  在那里发布一个裸数字，会得到一个"resolve 了、但任何 `FileHandle` 调用都用不了"
  的 promise。差门口的 fixture 明确记录 node 有它，所以缺席是**可见的**而不是
  看不见的。

#### 5.36.3 三个设计决定，都是被 node 的实测逼出来的

**① 描述符号不是内核 fd。** `DescriptorStore` 发一个从 1 开始的单调计数，后面是
`HashMap<u64, File>`。发内核自己的号意味着 `closeSync(1)` 能把宿主的 stdout 关
掉。没发过的号和已关的号都是 `EBADF`——这恰好也是 node 的说法，所以这个差异
对扩展不可见，而爆炸半径是一个 `File`。每开一个必 `fetch_add`，两个扩展同时开
不会拿到同一个号（撞号等于一个能关掉另一个的文件）。

**② flag 语法是表，不是逐字符解析。** node 接受 15 个字符串，实测：

| 合法 | 非法 |
| --- | --- |
| `r` `rs` `r+` `rs+` `sr+` | `s+r` `r++` `a+s` `rw` `ar` `wa` `z` `rz` `1` `+` `x` `""` |
| `w` `wx` `w+` `wx+` | |
| `a` `ax` `a+` `ax+` `as` **`as+`** | |

`as+` 合法而 `a+s` 不合法，`sr+` 合法而 `s+r` 不合法——`s` 必须紧跟基字母。逐字符
读这套语法会把四个都判错，所以 `parse_flags` 是抄下来的表，表就写在
`OpenMode` 的六根轴旁边。数值形式支持 `fs.constants` 里的 `O_*` 位；带表外位的
数值**拒绝**而不是近似（`O_DIRECTORY` 尤其：悄悄丢掉它会把"要目录 fd"变成
"给文件 fd"）。

`O_CREAT` 是 `0o1000`、`O_TRUNC` 是 `0o2000`，与教科书列法相反——所以常量也是
抄 `fs.constants` 的，不是推的。

**③ `creates()` 与 `mutates()` 是两个谓词。** `creates()` 选连接器的哪个 resolver
（建文件的走 `resolve_for_create`，`r+` 走 `resolve`），`mutates()` 选能力轴。
`r+` 是把两者分开的那个 case：文件已经存在，所以按读解析；但它能改内容，所以按写
计费。合成一个谓词会同时错两次。

#### 5.36.4 `op_capability` 第一次依赖参数

`fs.open` 是全表唯一一个能力取决于参数而非名字的 op：按名字填表只有两种填法，
一种会让只读策略拒掉合法读（`FsRead`），另一种会让只读策略放行创建（`FsWrite`）。
所以 `op_capability(op, args)` 收了 `args`，`args_json` 的解析提到门之前——解析
JSON 无副作用，**门之间的先后没变**（§5.36.4 的注释记的就是这件事）。

`ftruncate` 是例外：它改文件长度，按写计费。`close` / `fstat` / `fsync` /
`fdatasync` 不计费，理由与 `fs.watch.close` 相同：只碰一个"开的时候已经按轴付过
费"的句柄，再收一次等于让"允许 open"的策略拒绝"允许 close"。

#### 5.36.5 顺带修掉的一个系统性问题

`callbackify` 返回的包装函数 `.length` 恒为 0，而 node 的计数**不是** `fn.length + 1`：
`fs.close` 报 1，`fs.fsync` 报 2，`fs.open` 报 4。`+1` 规则三条里对两条。

现在 `callbackify(fn, arity)` 逐个调用点写明 node 的数，默认取 `fn.length`。
`ftruncateSync` 的 `length` 声明成默认参数（`length = 0`），因为 node 报 1。
这不只修了这六个新名字——本文件此前每一条 `callbackify` 出来的 `fs.*` / `zlib.*`
导出都带着同一个 `.length` 偏差，只是没有任何一条门去读它。

#### 5.36.6 验收

| 项 | 值 |
| --- | --- |
| clippy | `-p pi-extensions --all-targets --offline` **0** |
| 测试 | 全量 **1,125** 通过 / 0 失败 / **63** suite（新增 `tests/fs_descriptors.rs` 4 用例 + `src/fs_descriptors.rs` 10 个单测）|
| 覆盖率门 | `--check` **ok — 98.2% combined**（member 轴 96.1% → **97.6%**，12,231 → 12,424 覆盖，缺口 64 → 58）|
| 语法门 | `node --check` 拼装后的 `node-errors.js` + `fs-module.js` 通过 |
| 新依赖 | **0**（`std::fs` / `std::fs::OpenOptions` / `File::sync_all` / `set_len` 全在标准库）|

#### 5.36.7 顺带修掉的一个 7% flake（不是本轮引入的）

收尾门连跑三次时出现一次单跑失败，定位到 `tests/meta_pipeline.rs`：六个测试
并行，而 fixture 目录名是 `pid + SystemTime::now().as_nanos()`。那个时钟在目标
平台上只有微秒精度，于是**同一 tick 起步的两个测试拿到同一个目录**，其中一个跑到
末尾的 `remove_dir_all` 把另一个正在读的目录删了。两种表现交替出现：
`build_extension_index` 拿到 0 项，或者 LICENSE 读成空、`classify_from_license_file`
返回 `Unknown`。单跑该二进制 40 次复现 3 次。

改成 `pid + 进程内 AtomicU64` 计数后 60 次 0 失败。**这不是本轮引入的**
（`extension_index.rs` / `meta_pipeline.rs` 都不在本轮改动里，且 `build_extension_index`
不经过任何本轮改过的代码路径），但它让门本身不可信——一个 7% 概率说"你错了"的门
和一个说真话的门不是同一个门，所以顺手修掉并在这里记一笔。

这一轮是"能用库就别自己写"的反例也是正例同时成立的一轮：`fsync` / `fdatasync` /
`ftruncate` 全部走 `File::sync_all` / `sync_data` / `set_len`，**没有**手写
`fsync(2)`，也就没有往 `#![forbid(unsafe_code)]` 的 crate 里塞一个 libc 调用；
而真正需要自己写的只有两件——发号而不是发内核 fd，以及把 node 那张 15 行的
怪表抄下来。


### 5.37 第三十轮第三步：`path.win32`（排期第一位的缺口，库检索给的是"没有"）

§5.35 的 `node: member` 轴把头部缺口排了出来，第一位是 `path.win32.*`，语料里
**87 次引用**。这一轮做它。

#### 5.37.1 先问库：四个候选，四个不同的拒绝理由

`path.win32` 是纯字符串运算，不碰文件系统，所以库检索的门槛比 `fs` / `net` 低得多——
不存在"平台语义不可移植"这种现成的借口，必须逐个查证而不是想当然。

| 候选 | 实测结果 | 结论 |
| --- | --- | --- |
| `nodejs_path` 0.0.8 | 描述就是"Port path module (and tests) of nodejs to rust using the same algorithms"，11,824 下载，2022-02-07 后未更新；0.0.9 已 yank。**下载源码逐行看过**：`src/path/posix.rs` 658 行，`src/path/win32.rs` **49 行**，只有 `sep` / `delimiter` / `is_absolute` | **名字完美、内容残废**。缺的正好是语料要用的九个（`normalize` / `join` / `resolve` / `dirname` / `basename` / `extname` / `relative` / `parse` / `format`）。它的 `is_absolute` 与本移植逐字一致，恰好说明这份代码可信——但可信不等于够用 |
| `normalizefs-win` 0.0.1 | 647 下载，依赖 `windows ^0.52` | 依赖树只在 Windows 上成立，本仓要在 macOS / Linux 上编 |
| `sugar_path` 3.0.0 | 125 万下载，描述逐字是 **"Host-native** lexical path manipulation" | **结构上无法表达**。host-native 意味着走 `std::path::Path`，而它在 posix 上不认反斜杠——`C:\foo\bar` 会被当成单个文件名。语义与需求正交 |
| `path-slash` 0.2.1 | 3,839 万下载，2022-08-06 后未更新 | 只做正斜杠形式的互转，不含任何路径算法 |

crates.io 上以 `win32 path` 检索的 15 条结果里，其余全部无关（`ntfs-reader`、
`win-open`、`wholock` 等）。**判据**：依赖平台限定 / MSRV 超 1.85 / 语义不可移植 /
内容残缺，四者命中其一即拒绝；本轮四个候选各命中一条。

顺带记一条**正例**：本轮新增依赖仍然是 **0**。`Vec<char>` 索引 + `String` 拼接就是
这件事的全部工具，`unicode-segmentation` 之类在这里没有用武之地（node 自己也是按
UTF-16 码元索引，不按 grapheme）。

#### 5.37.2 node v24 的 win32 是两个独立对象字面量，不是共享工厂

`lib/path.js` 184–1222 行是 `const win32 = {…}`（1,038 行），1239–1704 行是
`const posix = {…}`（465 行），中间不共享任何函数体。这一点决定了整个移植的形状。

更要紧的是**四个 root matcher 互不相同**，而且差异是承重的：

| 函数 | 设备根识别 | 保留名分支 | 裸 UNC | 提前退出 |
| --- | --- | --- | --- | --- |
| `resolve` | 仅 `X:` | **无** | 无 | 无 |
| `normalize` | `X:` 或保留名 | 有 | `\\server\share` 直接 `return` 补尾分隔符 | `len === 1` |
| `dirname` | 仅 `X:` | 无 | `return path` 原样 | `len === 1` |
| `parse` | 仅 `X:` | 无 | `rootEnd = j`（不 +1） | `len <= 2` / `len === 3` |

上一版把四个合并成一个 `match_root(chars, for_normalize)`，正是这一条把它做坏了：
`resolve` 因此拿到了它没有的保留名分支。已按 node 的原样拆回四个独立转写。

#### 5.37.3 抄下来的三处反直觉语义

**一、`normalize` 结尾的 `-1` 冒号下标。** node 最后一行是
`isWindowsReservedName(path, indexOf(path, ':'))`，路径里没有冒号时下标是 `-1`，
而 `slice(path, 0, -1)` **去掉末位**。于是 `normalize("CONx")` 答 `.\CONx`
（去掉末位是 `CON`，是设备名），而 `normalize("xCOM1")` 答 `xCOM1`。
已在 node v24.16.0 上实测确认，不是推断。

**二、`resolve` 快路径里的 `!isWindows` 翻转。** 传空参（或只有 `""` / `"."`）
且工作目录以分隔符开头时，node 把 `/` 全翻成 `\` 返回——**正因为宿主不是 Windows**
（问的是 `win32` 对象，那个守卫才成立）。macOS 上 `path.win32.resolve()` 答
`\private\tmp`，Windows 上答 `C:\private\tmp`。本移植不引入 `is_windows` 参数，
翻转留在 `resolve` 内部，两边因此自动一致。

**三、`normalize_string` 的 `code` 必须跨迭代存活。** node 的 `let code = 0` 在循环
**外**，`i === len` 分支读的是上一轮的值。把它挪进循环体，每个字符串都会多一个尾
分隔符。`path_win32.rs` 的单测专门钉这一条。

#### 5.37.4 差分门：92 条路径 × 六个函数，逐字节

`tests/fixtures/path_win32_probe.mjs` 在两处逐字运行：node v24.16.0（实录
`path_win32_node24.json`）和宿主（经真实扩展 `import "node:path"`）。
**无 accepted-divergence 列表**。语料按四个 root matcher 设计，而不是按普通路径设计——
把四个 matcher 合成一个的实现能过所有普通路径，只在这些上失败。

门里另外录了三样东西，因为它们都可观察：

* **身份关系**：`path.win32.posix === path.posix`、`path.win32.win32 === path.win32`、
  `win32._makeLong === win32.toNamespacedPath`。包会 `===` 比较，交叉后 `sep` 答错分隔符
  是个静默故障。install script 因此必须建**两个互相引用的对象**，不能做成两个虚拟模块。
* **`Function.length`** 全部十一个函数。`join` / `resolve` 是 `0`（rest 参数），
  改成固定元数就会静默改变它。
* **`resolve` 快路径**三条（`resolve()` / `resolve("")` / `resolve(".")`）。

#### 5.37.5 探针里一处**删掉**的机制，以及为什么

POSIX 探针（`path_posix_probe.mjs`）有一个 `{ups, tail}` 形状，用来编码
"一路 `..` 回到根"的 `relative` 结果——它的长度依赖工作目录深度，而两次运行的
暂存目录深度不同。

win32 探针**不需要**它，而且这不是"抄近路"，是那条路在 POSIX 宿主上对 win32
**不可达**：工作目录的 Windows 形式是**无盘根**绝对路径（`/var/folders/...` →
`\var\folders\...`，既无盘符也无 UNC 共享），能与它共享前缀的另一个参数必须以同样的
无盘根文本开头，也就是调用方得先知道本机的目录布局。任何可移植的混合参数对都会撞上
`relative` 的提前返回，答绝对参数原样；或者答工作目录本身（带 `<CWD>` 标记）。
两种都逐字节可比，所以本探针里**没有任何深度算术**。

这一点是实测撞出来的：第一版照抄 POSIX 探针的 `{ups, tail}`，`relative("a","C:\\b")`
在 node 侧录成 `ups: -3`、宿主侧 `-7`——差值正好是两次运行 cwd 深度之差
（`/private/tmp/pwgen` 3 层 vs macOS `TMPDIR` 7 层），而这个 case 的答案 `C:\b`
其实**与 cwd 无关**，被无端减掉了深度。

#### 5.37.6 验收

| 项 | 值 |
| --- | --- |
| clippy | `-p pi-extensions --all-targets --offline` **0** |
| 测试 | 全量 **1,138** 通过 / 0 失败 / **64** suite（新增 `tests/path_win32.rs` 3 用例 + `src/runtime/builtins/path_win32.rs` 10 个单测）|
| 差分门 | 92 路径 × 5 函数 + `join` / `resolve` / `basename` / `relative` / `toNamespacedPath` / `format` 矩阵，**逐字节 0 差异** |
| 覆盖率门 | `--check` **ok — 98.4% combined**（member 轴 97.6% → **98.3%**，`path.win32.*` 全部从缺口表消失）|
| 语法门 | 抽出的 `INSTALL_SCRIPT` 过 `node --check` |
| 新依赖 | **0** |
| 源码 | `path_win32.rs` 1,383 行（1,265 实现 + 118 单测）；`path.rs` +110（install script 的第二个对象 + `ParsedPath::empty()`）|

#### 5.37.7 剩下的缺口，以及为什么 `matchesGlob` 不在这一轮

成员轴头部现在是 `fs.readSync`（44 次）、`fs/promises.open`（21）、`net.Socket`（15）、
`url.URL`（13）。

`path.win32.matchesGlob` 和 `path.posix.matchesGlob` **没有**做，这是一个明确的
已知缺口而不是遗漏：node 的 `matchesGlob` 是
`lazyMatchGlobPattern()(path, pattern, true)`，即
`require('internal/fs/glob')` 的懒加载，**不是路径算术**。它的语义在
`internal/fs/glob.js` 里，是一个独立的 glob 匹配器（与 `minimatch` / `picomatch`
的方言都要对齐）。两个 flavour 一起补，且要有自己的差分门，不能塞进本轮。

`fs.readSync` / `fs.writeSync` 排在它前面但属于**阶段二**：它们需要
`pi-extensions-ffi` 新增可写 typed-array 访问器（`TypedArray::as_bytes` 在
rquickjs 0.13 起是 `unsafe`，本仓 `forbid(unsafe_code)` 所以走不到），以及一条
走活值的 host import。这两件是同一个前置，不拆。



## 6. 约束与假设


- `pi-extensions` 保持 `#![forbid(unsafe_code)]`；edition **2021**，
  因此**不使用 let-chains**。
- clippy `cargo clippy --workspace --all-targets -- -D warnings` 必须全绿。
- 迁移参考：`pi_agent_rust/src/extensions_js.rs`（同作者仓、许可一致），
  可移植设计；如许可存疑则只参考设计不复用代码。
- 允许保留少量 Rust 拥有的 JS 片段（类主体重、无宿主副作用）；
  "彻底替换"的判定见 §0。
- 分阶段可独立合并；不得破坏 `host_*` 导入面与既有公共 API。

### 5.38 第三十一轮：P6d 描述符读写族 + 把自建的 base64/hex 退给 crate

本轮两件事，互不相关，但共享一个问法：**已经建好的部分里，哪些是本可以不用自己写的。**

#### 5.38.1 P6d：`fs.readSync` / `writeSync` / `read` / `write`（成员缺口表第二位，55 次引用）

`node:fs` 缺口共 110 次引用，**描述符读写族 = 55 次，是整张表的第二位**
（第一位是 `fs/promises.open` 的 21 次，属阶段三的 `FileHandle` 类）。
`readSync` 44 · `writeSync` 7 · `read` 2 · `write` 2。

##### 排期表里那条"引擎限制"是错的

上一轮 `fs_descriptors.rs` 的模块头写着：

> 它不拥有 `readSync` / `writeSync`，因为它们需要写进调用方自己的 `Buffer`；
> `rquickjs` 只以不可变方式暴露 typed array 的字节，所以可写访问器是
> `pi-extensions-ffi` 里一个新的 `unsafe` 函数，外加一个把 buffer 当活值
> （而不是走 JSON op 表）传入的第二个宿主 import。

前半句已经成立，**后半句是猜的**。rquickjs 0.14 的 `TypedArray::as_raw` 是一个
**safe fn**，文档把契约写得很清楚：指针"在下一次 JavaScript 运行时之前有效"。
所以**不需要新引擎 API**——`pi-extensions-ffi` 做的只是把一个 `NonNull<[u8]>`
变成 `&mut [u8]`，而这一步就是那个 crate 全部的 `unsafe` 预算。

而"第二个宿主 import"也证明是多余的：现有 `host_node_call` 的第三个参数**已经**
是活着的 `Uint8Array`（`NodePayload`，`fs.writeFile` 一直在用）。四个 op 走它，
就只剩**一个入口、一道 admit、一层 `op_capability`、一次归属检查、一次风险计费、
一套错误渲染**——而不是一条平行的、必须自己长出这六样的路径。

**结论：`fills_payload(op)` 按 op 名决定 payload 方向**，`NodePayload` 因此是双向的
（`bytes: Option<&[u8]>` + `storage: Option<&mut [u8]>`）。它不是两个独立的
`Option` 的随意组合：import 闭包里两个分支互斥，恒有且仅有一个为 `Some`，
`DescriptorPayload` 枚举把这件事变成类型层面的事实——一个读被当成源发出去，
是静默的数据丢失而不是崩溃。`descriptor_ops_keep_their_two_payload_tables_aligned`
断言 `fills_payload` 与 `is_descriptor_op` 两张表不漂移。

##### import 的 payload 参数是 `Value` 而不是 `TypedArray<u8>`

`TypedArray::<u8>::from_object` 走的是 `is_typed_array::<u8>()`，那是**元素类型**
比较：它接受 `Buffer` 和 `Uint8Array`，拒绝 `Int8Array`、`Float64Array` 和
`DataView`——而 node 接受全部四种。更糟的是这个拒绝发生在 import 的**参数绑定**
阶段，宿主代码还没跑，于是根本没有机会抛 node 的 `ERR_INVALID_ARG_TYPE`。

`view_window`（`pi-extensions-ffi`）读 `.buffer` / `.byteOffset` / `.byteLength`
再切 `ArrayBuffer`，一条路径覆盖全部形态，**且不新增 `unsafe`**。`byteOffset`
那一半不是防御性的：`new Uint8Array(buffer, 4, 2)` 是扩展会持有的普通东西，
返回整个 backing store 会让每次读偏左四字节——静默错答案，不是失败。

##### 五条实测语义，每条都与直觉相反

| 规则 | 实测 |
| --- | --- |
| 带 position 的读是 `pread(2)`，**不移动**文件偏移 | `seek`+`read` 会把后续 `position: null` 读移到 5，node 仍在 0 |
| `offset` 为 `null` = "整个 buffer"，且**丢弃**显式 `length` | `writeSync(fd, b4, null, 1)` 写 4 字节 |
| `length` 为 `null`/`undefined`，读写**方向不同**：写取剩余全长，读取 **0** | `readSync(fd, b8, 0, null)` 返回 0 |
| `writeSync` 按第二参数**类型**重载，未知编码回落 utf8 而不抛 | `writeSync(fd, "ab", null, "bogus-enc")` 写 `6162` |
| 窗口越界只对**非空**窗口抛 | `len 0` 在 offset 9 返回 0；`len 1` 抛 `must be <= -4` |

第一条是本轮修掉的**真实语义错误**：`/readCursor` 那一行暴露了 seek+read 与
`pread` 的区别。`std::fs::File` 没有定位读，`std::os::unix::fs::FileExt` 才是
`pread(2)` 的映射。非 unix 侧 `std` 无对应物，而够到它需要本 crate 禁止的
`unsafe`，所以那一半是 seek+read 并**登记为平台分歧**（语料与本仓 CI 均为 unix）。

#### 5.38.2 另一半：把自建的 base64 / hex 退给 crate

前三十轮的问法都是"这个面**缺**什么 crate"，这一轮换了个问法。三个轴里
**「已在依赖树里的 crate」是前三十轮从未系统跑过的一个**，而两个命中都在这里。

| 位置 | 自建 | 退给 |
| --- | --- | --- |
| `host.rs` `base64_encode` / `base64_decode` | 57 行（64 字母表常量 + 3 字节分组循环 + 位累加器），**生产代码 15 处调用** | `base64` 0.22 的 `STANDARD` + 一个 `Indifferent` 解码引擎 |
| `buffer.rs` `hex_encode` / `base64_encode(bytes, url)` | 43 行（自带 64 字母表 + "url 就去填充"分支） | `hex::encode` / `STANDARD` / `URL_SAFE_NO_PAD` |

`host.rs` 那份带着这样的注释：

> Hand-rolled to keep `pi-extensions` dependency-free: the workspace has no
> base64 direct dependency.

**这句话现在是假的，而且是被本仓自己的改动推翻的**：workspace 早已 pin
`base64 0.22`，`pi-extensions` 早已 `base64.workspace = true`，而且**同一个 crate 里**
的 `web_socket.rs` / `fs_watch.rs` / `web_binary.rs` 三个文件正在用它解码。
手写的那份和 crate 的那份在同一个二进制里并存，没有任何理由。

**换库不能沿用默认配置**：旧循环比 `STANDARD.decode` 宽容两处——跳过
`

	 `、容忍无填充。所以显式配 `DecodePaddingMode::Indifferent` +
`allow_trailing_bits(true)`，空白过滤留 3 行（`Cow` 借用，无空白时零分配）。
换成 crate 但沿用默认是一个比手写循环**更严格**的行为变化，会把今天能跑的调用
变成 `EINVAL`。

**明确保留的**：`buffer.rs` 的 `base64_decode` / `base64_digit` / `hex_digit`（40 行）。
它们实现的是 crate 没有、且与 `Buffer` 强绑的方言——非字母表字符**跳过**而非报错
（`"héllo wörld"` → `865968c2b95d`，11 字符取 8）、`=` **终止**流
（`"aG=xx"` → `68`）、两种字母表互认。前两条决定它**不能**是 crate 的一次调用。

#### 5.38.3 审计顺带修掉的两处事实错误注释

审计"引擎内建"这个轴时发现的，两处都是把**本宿主的东西**说成了引擎的：

* `buffer.rs` 说 `TextEncoder` / `TextDecoder` 是 "the engine's own"。QuickJS
  没有这两个 intrinsic——rquickjs-core 0.14 的 predefined-atom 表里两个名字都不在。
  它们是 `runtime/util-module.js` 里的 polyfill。**结论不变**（两个类都转发到
  同一批 `buffer.encode`/`buffer.decode` op，所以 WHATWG "maximal subpart" 规则
  只有一份实现），但"引擎自带"这个说法让它看起来不可改，而它其实是本仓拥有的
  两个小类。
* `fs_descriptors.rs` 的 `rquickjs` 只读那条（见 5.38.1）。

#### 5.38.4 方法论：注释里的"依赖不存在"会过期

`nodejs_path` 那一轮（§5.37）的收获是"必须下载源码数行"。这一轮是它的镜像：
**代码里以注释形式记录的理由，同样需要复核**。`host.rs` 那句注释写下时是真的，
后来依赖树变了、同 crate 另三个文件已开始用它，只有这 57 行没跟着改——因为注释
不参与编译，失效时无声。

所以 §2.28 的四条判据要补第五条，且它和前四条不同类：

5. **自建实现的理由要写成可复核的形式。**"这里没有依赖"这类理由会随依赖树
   变化而失效，且失效时没有任何机制会提醒。审计自建代码时，先查理由，再查代码。

**验收**：clippy 0 · `cargo test -p pi-extensions -p pi-extensions-ffi --offline`
**67 suite / 1,155 通过 / 0 失败**（较上轮 +3 suite / +17 用例）·
`extension_ecosystem_coverage.py --check` ok — **98.6% combined**
（成员轴 98.3% → **98.7%**）。**新增依赖 0。**

### 5.39 第三十二轮：两条「能用库 / 能用引擎就别自建」的实测否决（2026-10-03）

第三十一轮（§5.38.2）把两个自建实现退给了 crate。这一轮继续同一条指令，
两个候选**都没退成**。否掉它们花掉的力气比换成它们更多，而产出是两条否定
结论和一条被推翻的前提——覆盖率与上轮持平。

#### 5.39.1 候选一：`assert::diff` 的 Myers diff → `similar`（否决）

**它在名单上的理由很直接。** `myers_diff` 是 `builtins/` 目录里最后一个
"看起来该退给 crate"的候选：算法是 Myers 的 O(ND) 最短编辑脚本搜索，
教科书级的可复用对象。

**先修正一条错误的既有记录。** §5.38 及更早的笔记写的是"`similar` 3.2 的
MSRV 是 1.85，与 workspace 卡线需 fetch"。逐条查证：

| 事实 | 值 |
| --- | --- |
| 离线缓存 | `similar-2.7.0.crate` **已存在** |
| `rust-version` | **1.60**（workspace 1.85，低 25 个版本） |
| 默认 feature 的 required dependencies | **0** |
| `cargo --offline` 构建 | 通过 |

上一轮是拿一个**不存在的版本号**否掉的。判据第 1 条要求"先验证取得到"，
于是装了，跑了差分实验，得到的才是真正的理由。

**实验设计。** 固定 LCG；字母表 7 个字符串（含 `"  a: 1"` / `"  a: 1,"` 这对
逗号反例，用来压 `check_comma_disparity` 那一支）；长度 0–6；该标志开与关各
一遍。共 80,000 组比较。把 `similar` 的 `DiffOp` 流按 node 的操作语义转写
（`Delete(old)` → node 的 `INSERT`+1 带 actual 文本；`Insert(new)` → node 的
`DELETE`−1 带 expected 文本；`Replace` 先 actual 后 expected，与 node
实测的 `+` 在 `-` 前一致）后逐条对比。

**结果：13,382 / 80,000 组不一致，16.7%。**

两条流都是最小的（同 edit distance、同操作数），分歧在于**多个最小脚本之间
挑哪一个**。最小反例是 2 行对 4 行，只有一个字符出现两次：

```js
actual   = ["c", "a"]
expected = ["b", "c", "b", "c"]
```

`node v24.16.0` 本机实跑（`assert.deepStrictEqual` 的 `message`）：

```text
Expected values to be strictly deep-equal:
+ actual - expected

  [
-   'b',
    'c',
+   'a'
-   'b',
-   'c'
  ]
```

`similar` 保留的是**第一个** `'c'`，并把 `+ 'a'` 打在最前面。两者都是
1 插 3 删。扫描里的第一个不匹配就是这四行——所以它同时也是回归测试的输入。

**为什么不是"再调调参数"。** `similar` 的 Myers 没有暴露对角线偏好之类的
旋钮；`Algorithm` 的另两个值 `patience` / `lcs` 语义都不同。

**判定。** 约束不是"这条算法难"，是"这条算法的这个变体是一份**输出契约**"
——`AssertionError` 的文本是扩展会打印、会被快照比对的东西。与 §5.38.4 的
`buffer` base64 容错是同一类：**crate 给得出算法，不等于给得出方言。**

**处置。** 依赖连同 `Cargo.lock` 完全回退（`grep -c similar Cargo.lock` = 0）；
否决理由写进 `assert::diff` 的模块文档（关键是那个四行反例，不写下来下一个人
会再花一个下午）；四行反例钉成回归测试
`the_minimal_script_is_nodes_choice_and_not_just_any_minimal_script`。

#### 5.39.2 候选二：`JsClass` 能不能给 Rust 值挂 Node 原型链（能，前提被推翻）

`runtime/builtins/` 里四个模块的文档写着同一条理由，依据是 **rquickjs 0.12.2**：

> `rquickjs-core` 0.12.2 has no `Class`-free way to give a Rust value a
> Node-shaped prototype chain over `node:events` — so the classes stay where
> the values live.

`ReadStream` / `WriteStream` / `ChildProcess` / `IncomingMessage` /
`ServerResponse` 留在 JS 侧，一半是因为这句话。

**实测（已固化为 `pi-extensions-ffi` 的测试 `rust_value_over_a_javascript_prototype`）：**

| 断言 | 结果 |
| --- | --- |
| `__stream instanceof ReadStream` | `true` |
| `__stream instanceof EventEmitter` | `true` — 继承链是 JS 自己的 |
| `__stream.extra`（原型数据属性） | `"from-js"` |
| `typeof __stream.on`（原型活方法） | `"function"` |
| `Class::instance(...).borrow().fd` | `7` — 数据仍归 Rust |

用的是 `Class::instance_proto(value, proto)`，`proto` 是**任意 live JS 对象**。
`ClassKind::Plain` 共用 runtime 的 plain class id，**不需要注册、不需要
`Constructor::new_class`**（`class_id` 对 Plain 直接返回 `get_class_id()`）。

**推论**：`node:events` 的监听器记账**不需要重写**，是被继承下来的。

**真正的拦路虎是本仓自己的两行：**

1. `JsClass` 的 supertrait 是 `JsLifetime`，而 `JsLifetime` 只能 `unsafe impl`
   —— 这个 trait 存在的意义就是让一个类型声称"我的生命周期派生自某个 JS 值"，
   这个声称编译器无法检查；
2. `pi-extensions` 是 `#![forbid(unsafe_code)]`。

所以这不是引擎缺口，是**一条 lint**。落点与 §5.38.1 的 `NonNull<[u8]>` 同一个：
`pi-extensions-ffi` 持有 `unsafe`，`pi-extensions` 拿回安全构造器。代价是每个类
一个 `unsafe impl` + 一个 `new_instance(proto, data)`，比它要删掉的 JavaScript
小得多。

**测试刻意没有声称的一件事**：原型链不是构造器。`EventEmitter` 的构造器对
Rust 支撑的值从不运行，所以 `this._events` 未初始化、`emit` 会抛。这是真实的
缺口，且可解（Rust 侧初始化字段，或原型方法惰性初始化），但要逐类解决——
所以测试停在上面五条，构造那部分留给调用方。

**五处文档已按实测改写**：`stream.rs` / `child_process.rs` / `http.rs` /
`fs.rs` ×2 / `assert.rs`，`0.12.2` 全部更正为 `0.14`。其中 `fs.rs` 的
`as_date` 那条**结论不变但理由要写准**：0.14 确实仍然没有 `as_date`，而原型
救不了它——`Date` 要被**构造**，从 Rust 构造引擎内建仍是 0.14 没有移动的那条线。

#### 5.39.3 排期被这一轮改写

原来按缺口表引用数排的下一档是 `fs/promises.open` 21 / `net.Socket` 15 /
`url.URL` 13 / `net.createServer` 8 / `fs.linkSync` 7 / `fs.Stats` 7。

本轮之后，凡是 **Node 形状的类**（`fs.Stats` / `net.Socket` / `FileHandle` /
`ChildProcess` / `IncomingMessage`）都有同一条落地路径，而且是一次性的：
`ffi` 里加一个 `new_instance`，之后每个类只差 `unsafe impl`。纯 `std::fs`
单函数的小簇（`linkSync` 7 + `symlinkSync` 2 + `promises.link` 1 +
`promises.symlink` 4 + `readlinkSync` 2 + `promises.readlink` 1 +
`truncateSync` 2 + `fchmodSync` 2 + `cpSync` 1 + `opendirSync` 1 +
`promises.opendir` 2 ≈ 25 次引用）与这条路径无关，仍按 `std::fs` 走，
0 新依赖、0 类构造，可与前者并行。

#### 5.39.4 方法论：否决也要留证据，而且要复核既有否决

§5.38.4 说的是"自建实现的理由会过期"。这一轮是它的第二条：

6. **否决记录和肯定记录一样会过期，而且更容易过期。** 肯定记录过期时，
   代码通常还能编译；否决记录过期时，代码也还能编译，但下一个人会把一个
   可用的库继续排除在外。本轮就是靠重新查证 `similar` 的版本才发现上一轮的
   否决理由是错的——**如果当时信了那条笔记，这个 crate 会一直留在名单上**。
   所以：写否决理由要写**可复核的形式**（版本号 + 缓存状态 + 构建结果），
   不要写"试过，不行"。

**验收**：clippy 0（`-p pi-extensions -p pi-extensions-ffi --all-targets`）·
`cargo test -p pi-extensions -p pi-extensions-ffi --offline`
**67 suite / 1,157 通过 / 0 失败**（较上轮 +2：本轮两个新测试）·
`extension_ecosystem_coverage.py --check` ok — **98.6% combined**
（成员轴 **98.7%** = 12,566 / 12,731，缺 53 个成员）。**新增依赖 0**
（`similar` 为做实验临时加入，实验结束连同 `Cargo.lock` 一起回退）。
### 5.40 第三十三轮：P6f `fs.Stats` 类 + symlink / readlink 族（2026-10-03）

#### 5.40.1 选它不是因为它小

成员缺口表头部是 `fs/promises.open` 21，`fs.Stats` 7。选后者看起来是挑小的，
理由是结构性的：

`Stats` 是「node 形状的类」这个模式**最小且完整**的实例——14 个数据字段、两级
原型、4 个记忆化访问器、7 个谓词，形状全部落在 fragment 一处，数据全部落在
Rust 一处，没有第三样东西。落地它，「Rust 推导数据 / fragment 拥有形状 /
差分门钉两者」这个决策就写死并付清一次，`FileHandle`(21) / `net.Socket`(15) /
`ChildProcess` 变成同一个决策的三次应用，而不是三份平行论证。

它也是唯一能验这个决策**对不对**的类：`FileHandle` 的行为一半在 promise 生命周期
里，两次运行很难落在同一个观测点上；`Stats` 的全部行为都能通过反射看见——两层原型
上的属性名与描述符、`Object.keys` 的顺序、`util.inspect` 打印什么。

#### 5.40.2 旧实现错在哪（差分门不是走过场）

1. **6 个字段而不是 14 个**。`dev` / `nlink` / `uid` / `gid` / `rdev` /
   `blksize` / `ino` / `blocks` 八个字段不存在。
2. **谓词是实例上的箭头函数**，因此进了 `Object.keys` / `JSON.stringify` /
   `util.inspect`——node 三处都不放；另外四个谓词
   （`isBlockDevice` / `isCharacterDevice` / `isFIFO` / `isSocket`）没有。
   根因不是"少写了四个函数"，是**谓词被做成了数据**：node 里 7 个谓词是
   `StatsBase.prototype` 上的方法，读 `mode`。连带结论是 `mode` 必须带文件
   类型位（`0o170000`），否则所有 `is*()` 对普通文件都答 false。
3. **`ctimeMs` 填的是 `meta.created()`**。于是每个文件都满足
   `ctimeMs === birthtimeMs`，而 `chmod` 只动 inode 变更时间——**`chmod` 在这个
   宿主上完全不可见**。旧代码把它注释成"最接近的可移植替身"，注释让 bug 看起来
   像有意的近似。

第 3 条是全套断言里唯一一条"看起来合理的数字也造不出来"的：任何时间戳都过不了
「chmod 之后 `ctimeMs` 变了而 `birthtimeMs` 没变」这一对。探针里专门有一段
`chmodMovesCtime` 盯它。

#### 5.40.3 形状的归属：fragment，数据归属 Rust

```text
  fs.statSync(p)
        │
        ├─ Rust   src/fs_stats.rs (333 行)
        │          stat(2) 的结果 → 14 个数字
        │          纯数据 · 文件里没有任何一处知道 Stats 类存在
        │
        └─ JSON   {"dev":…,"mode":…}    ⚠ serde_json 没开 preserve_order
                    ↕                   键到这里已经是字母序
           JS    runtime/fs-module.js
                  Object.create(Stats.prototype) + 按 STAT_FIELDS 赋值
                        │
                        ▼
                  Stats { 14 个自有字段 · 两级原型 · util.inspect 16 行 }
```

**两份字段名单（Rust `FIELD_NAMES` / JS `STAT_FIELDS`）在两个文件里，谁也不连接
谁**，所以有 `the_field_order_is_written_down_once` 把它们对着比。方向是**单向**
的：`serde_json` 的 `Map` 是 `BTreeMap`，线上顺序完全由 fragment 的数组决定。

时间戳的算术也写死在这里，因为它是可验证的：

```text
  seconds as f64 * 1000.0 + nanoseconds as f64 / 1e6
```

两个半边**不能先合并**。`SystemTime::as_secs_f64() * 1000.0` 是另一个 double
（它先把纳秒整体除以 1e9，舍入位置不同）。公式用 node 自己的 `bigint: true`
（`*Ns` 逐位）反推验证过。

`Stats` 在 node 里是 deprecation shim：`name === "deprecated"`、`length === 14`、
`getOwnPropertyNames` 恰好 `[length, name, prototype]`，而 `x.constructor.name === "Stats"`。
照抄，因为有扩展在读它。四个日期访问器是记忆化的，而**记忆化会改形状**：getter 是
`this.atime = dateFromMs(this.atimeMs)`，setter 走
`Object.defineProperty(this,'atime',{value,writable:true})`，读过一次之后自有属性
描述符变成 `[-w-]`——`enumerable` 与 `configurable` 双双变 false，这个字段从
`for...in` 里消失。

**为什么不用 rquickjs 的 `Class`**：`Stats` 需要的是一个 JS 类，而 JS 类就是 JS 写的，
这和 node 自己的实现一致。顺带记一条限制，因为它否掉了"一族类一锅端"：
`ClassKind::Plain` 在 0.14 共用 plain class id 不需要注册，但 **`ClassKind::Exotic`
只有一个共享槽位**。

#### 5.40.4 `String(path)` → `pathArgument`（顺带修掉的真 bug）

`statSync` / `lstatSync` 原来写 `String(path)`：描述符数字 `3` 被变成路径 `"3"`，
回来一个看起来很正常的 `ENOENT`（node 抛 `ERR_INVALID_ARG_TYPE`）；`Buffer` 路径被
当成它的 UTF-8 文本，只在 ASCII 路径上恰好是对的。node 全部走同一个
`getValidatedPath`，fragment 里的 `pathArgument` 就是它的等价物（symlink 族已在用）。
改完之后六条一起对上（`statSync` / `lstatSync` + 各自的 callback 与 promise 形式），
因为后面四条是前两条的 `callbackify` / `promisify`。

#### 5.40.5 方法论：这一轮改的门比实现的行数还多

1. **探针里有一条会摇的断言**。原版 `Math.abs(mtimeMs - date) <= 0.5`，注释说
   `new Date(float)` 四舍五入。实测 `TimeClip` 走 `ToIntegerOrInfinity`，是**截断**：
   `new Date(1790989163273.646).getTime() === 1790989163273`，差 0.646。于是那条断言
   成不成立取决于这次写入的亚毫秒尾数落在毫秒前半还是后半——**抛硬币**，与宿主无关；
   录制那次恰好成立。改成断言恒成立的两件事（截断；尾数落在 `[0, 1)`），
   基线**重录两次并 diff** 相同才采信。
2. **反向检查极性写反**。`ACCEPTED` 表的反向断言写的是"这一行必须**不**出现在差异里"，
   失败信息却写"这一行不再需要"，两句话互相矛盾，于是每一行一旦如实描述它覆盖的
   东西，测试就失败。正确极性是"必须出现"——豁免不再适用就该删。
3. **一次报全部差异而不是撞到第一条就停**。一条差分修一个循环，一次只报一条等于
   一次只付一个 rebuild 的钱。

§5.39.4 是"否决记录会过期"，这一轮是它的第三条：

7. **门本身也会过期，而且比实现更隐蔽。** 实现过期了会编译失败或测试变红；门的
   一条断言过期了，它可能**一直是绿的**——直到某次录制恰好落在 favourable 那一侧。
   所以差分探针里的每一条断言都要问一句"它在两次独立录制之间稳定吗"，
   录完必须重录一次并 diff。

#### 5.40.6 顺带查出来的族级缺口：相对路径永远到不了文件系统（→ P6h）

本轮三个单测最初全挂在同一个错误上，而它和 `Stats` 无关。`fs.statSync("x.txt")`
送出去的是相对路径，连接器为做作用域检查会先 canonicalize 父目录——裸文件名的父
目录是 `""`，`""` 没有 canonical 形式 → 固定 `ENOENT`。

node 是在 syscall 里相对 `process.cwd()` 解析的；本仓没有那个 syscall 可依赖，
而 `_pi_cwd` 明明在 `ToolContext` 里、`node_arg_path` 却是个不带 cwd 的自由函数。
后果是族级的：`path.resolve("src/x.ts")` 指向 A，`fs.readFileSync("src/x.ts")`
打开 B（宿主进程真实 cwd），`process.cwd()` 报 A。

本轮**只取证未改**：它动每一个 `fs.*` op 的路径解析，混进一个 `Stats` 轮次会让这次
差分门的结论不可归因。落点已清楚——`NodeCallDeps` 加 `cwd`，进连接器之前把相对
路径锚到 `_pi_cwd`——记为 **P6h**，优先级高于它自己的引用数（0 次）。

#### 5.40.7 剩下的缺口与编号变更

**编号**：本轮的 `Stats` + symlink 族占用了 **P6f**，而 P6f 原先指的是
「`std::fs` 单函数小簇」。两者重叠了四个成员（`symlinkSync` / `readlinkSync` /
`promises.symlink` / `promises.readlink`），就地占用同一个字母比新造一个省事，
剩下的小簇改号 **P6i**。写在这里是因为一个编号同时指两件事时，下一个读到的人
不会知道哪个是哪个。

| 编号 | 内容 | 状态 |
| --- | --- | --- |
| P6e | `fs/promises.open` 的 `FileHandle` 21 + `net.Socket` 15 + `fs.Dir`（`opendirSync` 返回的也是类，建议从 P6i 并过来） | 下一档 |
| P6f | `fs.Stats` 类 + symlink / readlink 族（16 次引用） | **✔ 本轮** |
| P6g | `BigIntStats`：`bigint: true` 现在被接受并忽略，返回比 `Stats` 窄的 `Stats`。`*Ns` 是精确纳秒数而 `*Ms` 已折进 `f64`，所以要在 op 通道开第二个信封，不是加宽字段 | 未开始（语料 0 次引用） |
| P6h | `fs` 族相对路径解析（族级） | 未开始，**优先级高于自己的引用数** |
| P6i | `linkSync` 7 + `promises.link` 1 + `truncateSync` 2 + `fchmodSync` 2 + `cpSync` 1 ≈ 13 次引用，0 依赖 0 类构造 | 未开始，可与 P6e 并行 |
| — | `url.URL` 13 · `net.createServer` 8 · zlib 流 9 | 未开始 |

**验收**：clippy 0（`-p pi-extensions -p pi-extensions-ffi --all-targets`）·
`cargo test -p pi-extensions -p pi-extensions-ffi --offline`
**68 suite / 1,166 通过 / 0 失败**（较上轮 +1 suite / +9 用例）·
`extension_ecosystem_coverage.py --check` ok — **98.6% combined**
（成员轴 **98.7% → 98.8%** = 12,582 / 12,731，缺 53 → **48** 个成员）。
**新增依赖 0**。缺口表里消失五个成员：`fs.Stats` 7 · `promises.symlink` 4 ·
`symlinkSync` 2 · `readlinkSync` 2 · `promises.readlink` 1；**连带退掉三行豁免**
（`tests/fs_descriptors.rs` 的 `/fstat/ownKeys/length` / `/fstat/protoKeys/length` /
`/arity/Stats`）——同一个 `Stats` 对象服务 `statSync` 与 `fstatSync`，**在源头修
形状，三个入口一起好，它们不可能漂移**，这三行是反向检查自己要求删的。
### 5.41 第三十四轮：P6h `fs` 族相对路径解析（族级缺口，0 个成员在缺口表上）（2026-10-03）

#### 5.41.1 它为什么排在缺口表头部之前

上一轮（§5.40.6）只取证未改，理由是"它动每一个 `fs.*` op，混进一个 `Stats`
轮次会让那次差分门的结论不可归因"。这一轮把它做完，因为它是当时已知的、
影响面最大的一个洞：

| 现象 | 原因 |
|---|---|
| `fs.statSync("x.txt")` → `ENOENT`，文件就在工作目录里 | 连接器为做作用域检查先 canonicalize **父目录**；裸文件名的父目录是 `""`，`""` 没有 canonical 形式 |
| `path.resolve("x.txt")` / `process.cwd()` 报 A，`fs.readFileSync("x.txt")` 打开 B | 前两者用会话目录，后者用**宿主进程**的目录 |
| 沙箱没有发现 | 作用域检查看的是同一个错路径 |

第二条比第一条危险：扩展可以 stat 一个文件、再读另一个，而检查跟着一起错。
**族级缺口不是缺口表上的一格，是每一格。**

#### 5.41.2 一个模块、一个类型、两种形态

路径参数要经过三步，第三步以前不存在：shim 字符串化 → `file:` URL 解码 →
**相对工作目录解析**。放在调用点做，就是 23 处各自记得锚定，而且**必须一起
锚定的两处不在同一个函数里**（连接器调用 / 按扩展的归属预检查）。所以是
`src/fs_paths.rs` 一个模块：

```text
  fs.statSync("src/x.ts")
        │
        │   src/fs_paths.rs（370 行，含 8 个单测）
        ▼
   NodePath ┌──────────────────────────────────────────────────┐
            │ spelled   "src/x.ts"        ← err.path 回显这个     │
            │ resolved  "<cwd>/src/x.ts"  ← 连接器/作用域/归属用这个│
            └──────────────────────────────────────────────────┘
        │  Deref → resolved，23 处 fs.something(&path) 一行没改
        ▼
   FsConnector::resolve  →  stat(2)
```

两种形态必须都在：**node 的 `err.path` 报的是调用方写的拼写**（URL 解码之后、
cwd 解析之前）。扩展拿 `err.path` 和自己传进去的比对，在 node 上对得上；
这里如果先解析就对不上。归属检查同理——它比对的是一组**绝对**根前缀，所以
检查用 resolved、拒绝消息用 spelled。

`node_arg_path_unanchored` 是第二个入口，给**不锚定**的路径用。全文只有一处
调用者，下一节说为什么它必须不锚定。

#### 5.41.3 为什么不用 `path::resolve`（这一轮最要紧的一条）

`crate::runtime::builtins::path::resolve` 就在旁边、过了差分门、签名正好
`resolve(parts, cwd)`——最顺的复用对象。它是**错的函数**：

```text
  path::resolve(cwd, "allowed/../etc/passwd")   →  "<cwd>/etc/passwd"
  交给 FsConnector::resolve 时已经没有 `..` 了
  → contains_parent_dir 查不到 → 放行
```

`FsConnector::resolve` 拒绝 `..` 是**有意的**作用域防线：它在解析**之前**拒绝
原始路径，而不是剥掉 `..`——剥掉会让 `allowed/../etc/passwd` 悄悄变成
`allowed/etc/passwd`，一个调用方没写过、作用域检查没授权过的路径。先 normalize
等于把证据销毁。

所以锚定是**一次普通 join**。没有 `..` 的相对路径能到达文件系统（全部修复），
带 `..` 的仍然被拒，一字未改。由 `a_parent_component_is_still_refused_after_anchoring`
钉住，它同时断言 `path.resolve` **仍然**折叠 `..`——两个函数有权不同意，这才
说明这是策略不是 bug。

#### 5.41.4 门抓到的三件事，两件是这一轮自己造出来的

1. **`symlink` 的 `target` 被无差别锚定**（本轮引入）。`"target.txt"` 被改写成
   绝对路径。这个链接**在它被创建的目录里照样能用**——本地测试全绿——但在
   别处指的是另一个文件。抓住它的不是"能不能读通"，是 `stillRelative`。
2. **`glob` 的字面量模式永远匹配不到自己**（既有洞）。`Path::join("")` 不是
   空操作，它补一个分隔符：`"notes.txt".join("")` = `"notes.txt/"`。相对模式
   以前走不到这里（正是本轮修的），所以一直藏着；绝对字面量模式也中招。
3. **`rm` 少一个 syscall**（既有分歧）。node 先 `lstat` 再决定 unlink/rmdir，
   所以缺失路径报 `ENOENT … lstat`，这里报 `rm`。

第 1、2 条的共同点是**"能跑、但意思变了"**。任何"读通了就算过"的测试都会放
它们过去。§5.40.5 的第 7 条在这里可以再写一条：

8. **门的判据要断言性质，不是断言结果。** "链接能读到内容"是一个结果，
   "链接的 target 还是相对路径"是一个性质；前者对后者失败时的状态完全无感。
   凡是"能跑但意思可能变了"的改动（路径、句柄、游标、编码），门要断言
   能被观察到的那个**不变量**。

#### 5.41.5 两处 fallback，和一处必须一起锚定的预检查

- **`globSync` 不带 `cwd`、`mkdtempSync` 带裸前缀**：两处都把 `.` 解析到宿主
  进程目录。它们**不经过路径参数**，锚定那一遍看不到，必须单独修。只测
  `statSync` 的门看不见这两处，所以 `the_fallbacks_use_the_session_directory_too`
  是为它们单写的。
- **`check_extension_fs_ownership`** 在连接器**之前**跑。锚定了连接器却忘了它，
  失败模式**不是安全漏洞，是每一个带 scope manifest 的扩展里每一条相对 `fs.*`
  调用都被拒**（拼写形态匹配不到任何绝对根 → `EACCES`）。响亮的失败，但前提是
  有人手上有带 scope 的 manifest 去试。

#### 5.41.6 一个族级缺口对记账的三条影响

1. **覆盖率一个字都没动**，这是对的：成员轴数的是"宿主 publishes 了多少成员名"，
   而本轮修的是一族成员全都指向错的地方。§5.39.3 那一轮也是数字持平。
2. **族级缺口不进任何一条轴**，所以它只能靠人读代码发现——而它正是在写上一轮
   文档时发现的。**工具看不见的洞，工具的绿色也证明不了它不在。** 这是本轮
   最该被记住的一条。
3. **顺带修掉一个 flaky**：`tests/fs_watch.rs` 的实时投递测试用宿主默认 5 秒
   deadline，而它等的是操作系统 watcher 的合并延迟。两次全量跑各挂一次、
   隔离跑 3/3 通过。改成 30 秒——真正坏掉的 pump 根本不会投递事件，30 秒照样
   响亮地失败，只是不再取决于机器当时有多忙。

#### 5.41.7 剩余缺口

| 编号 | 内容 | 状态 |
| --- | --- | --- |
| P6e | `fs/promises.open` 的 `FileHandle` 21 + `net.Socket` 15 + `fs.Dir` | 下一档 |
| P6f | `fs.Stats` 类 + symlink / readlink 族（16 次引用） | ✔ 第三十三轮 |
| ~~P6g~~ | `BigIntStats`：`bigint: true` 被接受并忽略。`*Ns` 是精确纳秒数而 `*Ms` 已折进 `f64`，要在 op 通道开第二个信封 | 未开始（0 次引用） |
| ~~P6h~~ | `fs` 族相对路径解析（族级） | **✔ 本轮** |
| P6i | `linkSync` 7 + `promises.link` 1 + `truncateSync` 2 + `fchmodSync` 2 + `cpSync` 1 ≈ 13 次引用 | 未开始，可与 P6e 并行 |
| — | `url.URL` 13 · `net.createServer` 8 · zlib 流 9 | 未开始 |

**验收**：clippy 0（`-p pi-extensions -p pi-extensions-ffi --all-targets`）·
`cargo test -p pi-extensions -p pi-extensions-ffi --offline`
**69 suite / 1,180 通过 / 0 失败**（较上轮 +1 suite / +14 用例，**连续两次全量跑
全绿**）· `extension_ecosystem_coverage.py --check` ok — **98.6% combined**
（成员轴 **98.8%** = 12,582 / 12,731，缺 48 个成员，**与上一轮一字未变**）。
**新增依赖 0**。

### 5.42 第三十五轮：689 行手写 WHATWG URL 退给 `url` crate（2026-10-03）

**排期上这一轮不在表里。** §5.41.7 的下一档是 P6e / P6g / P6i；本轮做的是写
§5.41 文档时读 `runtime/util-module.js` 读出来的。**它同时是三十五轮里第一处
「库已经在树里、缺口却开着」**，因此既属于「能用库就别自建」，又一次性关掉了
缺口表上第一位的 `node:url.URL`。

#### 5.42.1 找到的东西

`runtime/util-module.js` 第 2882–3570 行，**689 行**，一整套手写的 WHATWG URL
实现：

```
parseUrlRecord / parseWithScheme / resolveRelative / parseAuthority
normalizePath / applyTail / urlEncode / canonicalPort / isSpecialScheme
URLPolyfill（10 getter + 9 setter + 2 static + searchParams 活视图）
URLSearchParamsPolyfill（+ 自写 percentEncode / percentDecode）
```

而 `url = "=2.5.8"` 在 `Cargo.toml` 里，全仓只用了 `web_socket.rs:290` 一行
`Url::parse`。**同一个标准在本仓有两份实现，规范那份已经编译进二进制。**

#### 5.42.2 为什么前 24 轮的判据都没抓到

| 判据 | 漏在哪 |
|---|---|
| 缺口表 | `node:url` 85.6% 看着像「差 16 个成员」，实际是 `URL` / `URLSearchParams` **从来没进过导出表**——缺口记的是成员名 `node:url.URL`（13 次引用），不是「这个类不存在」 |
| 自建可换库清单 | 清单扫 `src/**.rs`；这 689 行在 `runtime/*.js`，而该目录被当成「prelude 残留」跳过 |
| 离线 registry 检索 | 问的是「有没有 crate 能做 X」，没人反问「树里的 crate，API 面用到了几成」 |

**判据要补的反向问句**：读 `Cargo.toml` 时，把每一行依赖当成一份**本机已可用的
能力清单**。`url` 是为了一行 `Url::parse` 引进来的，它的 `set_scheme` /
`set_host` / `set_port` / `origin` / `form_urlencoded` 一直在本机没人用。

#### 5.42.3 边界：算法退给 crate，类留 JavaScript

- **退给 crate**：解析、序列化、相对解析、IDNA、默认端口折叠、scheme setter
  状态机、form-urlencoded 编解码。
- **留 JS**：类身份。rquickjs 0.14 注册 Rust 类需要 `unsafe`，本 crate
  `#![forbid(unsafe_code)]`——与 `buffer.rs` / `events.rs` / `stream.rs` 同一
  条边界，所以这不是「还没做」，是**做不了**。

`A URL` 持有十字段 record 而非 `url::Url`：href 就是全部真相，一次 setter 是
「送 href 与字段、拿回 record」；record 让 10 个 getter 不必各走一次桥。

#### 5.42.4 `url` 2.5.8 不覆盖、要自己补的六条

三条是 crate **比规范严格**（规范与 node 一致），一条是 crate **结构上带不了**，
两条是 getter / 序列化的建模差异。全部对着 fixture 写，各带一个定点单测。

| # | 规则 | 补法 |
|---|---|---|
| 1 | `port` setter 取前导数字后即停（`"8080abc"` → `:8080`） | `parse_port` 用 `take_while(is_ascii_digit)`——`set_port(Option<u16>)` 结构上带不了 |
| 2 | `protocol = "file"` 只在有凭据或非空端口时拒 | 先复述规范三条否决，再用「换 scheme 重解析」补齐 |
| 3 | `hostname` setter 遇端口分隔符即 no-op | `split_host_port` 先拆，出端口即 no-op |
| 4 | 空 query / fragment 的 getter 报 `""` | `record()` 加 `filter(!is_empty)` |
| 5 | `pathname` 打在 cannot-be-a-base URL 上是 no-op | `url.cannot_be_a_base()` 早退 |
| 6 | `pathname = ""` 打在无 host 非特殊 URL 上是 `"/"` | 无 host 时把 `""` 写成 `"/"` |

#### 5.42.5 差分门抓到的第四类分歧：门抓的是我自己

172 条路径的分歧逐条收敛到 0。其中一条是**实现错**：2023 年新增的
`delete(name, value)`，我按「删第一个匹配」写，node 是**删掉所有 name 与
value 都匹配的项**（`b=1&b=2&b=1` → `a=1&b=2`）。探针的 list 特意放重复项，
就是为了让这个区别可见。

**这是不接受 divergence 清单的直接理由**：清单会把一个实现错误合法化成
「已知分歧」。

#### 5.42.6 验收

```
clippy -p pi-extensions -p pi-extensions-ffi --all-targets --offline   0
cargo test -p pi-extensions -p pi-extensions-ffi --offline            70 suite / 1,208 通过 / 0 失败
extension_ecosystem_coverage.py --check                                exit 0 — 98.7% combined，成员轴 98.9%
新增依赖 0（url 早就在树里；form_urlencoded 由 url 自带）
```

**成员轴 12,582 → 12,595（+13，缺口 48 → 47）**，合计 98.6% → 98.7%，
`node:url` 从最差覆盖榜消失。基线已 `--write-baseline`。

#### 5.42.7 对下一档的影响

- **`pathToFileURL` 的分歧关闭**（§2.33 F），`node:url` 只剩 `url.default === url`
  一条，而那一条是 loader 的 ESM facade 决定，改它要动 loader 而不是 URL 族。
- **P6e / P6g / P6i 不变**：`fs/promises.open` 的 `FileHandle` 21 +
  `net.Socket` 15 + `fs.Dir` 仍是缺口表前三位。
- **新增一条排期判据**（见 §5.42.2）：每轮开工前先读一遍 `Cargo.toml`，把已在
  树的依赖列成能力清单，与本轮要做的族交叉。**本轮 689 行自建躲过 24 轮，
  靠的不是漏看，是没人做过这个交叉。**
- 📌 **P6e 已由 §5.43 落地**（第三十六轮），所以下一档是 `node:net.Socket` 15 +
  `net.createServer` 8 + P6i（13 次引用）+ P6g（`BigIntStats`）。§5.42.7 写下的
  「`fs/promises.open` 的 `FileHandle` 21 + `net.Socket` 15 + `fs.Dir` 仍是缺口表
  前三位」里，**前两位中的第一位已关**（`FileHandle` 与 `Dir` 一起）。

### 5.43 第三十六轮：P6e `FileHandle` + `Dir`（缺口表第一位坐了二十五轮的那一格）

**排期上这一轮就是 P6e**——§5.42.7 写下的下一档第一位。做的顺序是
`src/fs_dir.rs` → `fs_descriptors.rs` 的三个 `f*` op → `host.rs` 接线 →
`fs-module.js` 的两个类 → `events-module.js` 的跨族修复 → 差分门。

#### 5.43.1 为什么它能在 P6c 之后还排第一位

P6c 已经把 `fs.openSync` / `fs.closeSync` / `fs.fstatSync` 这一族做成真描述符了。
`fs/promises.open` 却仍然开着，**而且是有意开着的**：node 上
`fs/promises.open` 解析成的是一个 **`FileHandle` 对象**，不是描述符号，所以
`promisify(openSync)` 只会得到一个「每个 `FileHandle` 调用者都用不了的
promise」。这和 `access` 只查存在性是同一类判断——**在错误的高度上补齐，比不补
更糟**。语料里这一个成员名被 `pi-web-access` 引用 **21 次**（读文件走
`open`/`stat`/`readFile`/`close`，走目录走 `opendir` + `for await`），
连续二十五轮挂在缺口表第一位。

#### 5.43.2 库检索的结论：三条能用，一条结构上不能用

开工先做 §5.42.2 新立的那道交叉——把 `Cargo.toml` 当能力清单读一遍：

| 需求 | 树里已有 | 结论 |
|---|---|---|
| `fchown(2)` | `nix 0.29`，**但没开 `fs` feature** | ✅ 开 feature 即可，**新增依赖 0**（`nix 0.29.0` 早已作为传递依赖在 `Cargo.lock` 里，加的是一条 edge） |
| `fchmod(2)` | `std::fs::Permissions::from_mode` | ✅ 够。`mode` 掩 `0o7777`——setuid / setgid / sticky 是 `chmod` 的合法位 |
| `futimes(2)` | `filetime`（P2 为 `fs.utimesSync` 引进） | ✅ `set_file_handle_times` 就是正路；秒值复用 `host::unix_seconds` |
| `ReadDir` | `std::fs::read_dir` | ✅ 没有 crate 更快 |
| `FileHandle` / `Dir` 的**类身份** | — | ❌ 结构上不能换，见 §5.43.3 |

`nix::unistd::fchown` 收 `BorrowedFd`，而 `AsRawFd` 是**安全** trait——这就是本
crate 一直在 `nix` 而不是 `libc` 的理由，`libc::fchown` 要一个 `unsafe` 块。
`Cargo.lock` 一个字节未动。

#### 5.43.3 边界：形状留 JavaScript，资源留 Rust

rquickjs 0.14 注册 Rust 类要走 `JsClass`，而 `JsClass` 要求
`unsafe impl JsLifetime`——本 crate 是 `#![forbid(unsafe_code)]`。**第三十二轮
验证过前置**（`Class::instance_proto` 能给 Rust 值挂任意 JS 原型，
`instanceof` 与继承方法实测成立），**第三十六轮的实测结论是前置成立、仍然不能
做**。这两句话不矛盾，区别要说清：原型链能挂 ≠ 类能注册。

所以分工是：

```
形状  FileHandle 18 个成员 / Dir 7 个成员  →  runtime/fs-module.js（+1446 行）
资源  std::fs::File                         →  src/fs_descriptors.rs（已有）
资源  std::fs::ReadDir                       →  src/fs_dir.rs（新增 423 行，7 个单测）
```

`src/fs_dir.rs` 的 `DirStore` 与 `DescriptorStore` / `WatchStore` 同构：
`AtomicU64` 计数器（**从 1 起**——0/1/2 在任何真实进程里都被占着，而本宿主没
发过的号应当长得像 `EBADF` 而不是像打错的真实目标）→ `(ReadDir, PathBuf)`，
由 `host.rs` 的 `Inner` 拥有、被 op 表借用，宿主的 `Drop` 里显式
`directories.clear()`。`for await (const e of dir)` 会跨挂起点持有这个流，
所以「给扩展一个号、把流存在表里」是 `close()` 能有意义的前提。

**`Dirent` 只建一次。** `readdirSync(path, {withFileTypes: true})` 与
`opendir(path).read()` 在 node 上返回同一个类，而扩展比较两者就是在检查它们一致。
两个手写 JSON 字面量会一直一致到有人给其中一个加第八个谓词——所以抽成
`fs_dir::Dirent` + 一个 `to_json`，`parentPath` 也只有一处（macOS 上
`opendir("./sub")` 必须报 `./sub` 而不是内核走过的 `/private/var/...`；
用 `NodePath` 的 `spelled` 那一半，存在流旁边而不是每条重算）。

#### 5.43.4 差分门抓到的三个真 bug，抓的是索引基准与 `undefined`

门跑到收敛的过程中抓到的是**实现错**，不是分歧：

| # | 症状 | 根因 | 修法 |
|---|---|---|---|
| 1 | `(buf, 0, 6, 0)` 读出 0 字节 | `__pi_read_window` 按 `fs.readSync(fd, buffer, …)` 索引（buffer 在 `args[1]`），`FileHandle.read` 的 buffer 在 `args[0]`——**整个下标基准差一** | `__pi_read_window([undefined, ...arguments], buffer)` |
| 2 | void op 的 fixture 与 node 不同 | 通道对无返回值 op 答 `null`，node 解析成 `undefined`；`JSON.stringify` **丢** `undefined` 键、**留** `null` 键 | `voidOp()` |
| 3 | `FileHandle.prototype` 有 19 个成员而不是 18 | `__write` / `__close` 写成了原型方法 | 提为模块级 `writeAt` / `closeHandle`（node 的 `close` 本来就是**自有**属性——一个绑定的 `FileHandleRef` 闭包） |

第 1 条值得单说，因为它**不是错一个数而是错一个基准**：`arguments` 不带洞地传
过去，会让 `(buffer, 0, 6, 0)` 被读成 offset 6 / length 0。这种错误在只测
「返回值是不是 Buffer」的门下完全不可见，只有逐字节的差分门能抓到。

第 3 条是**门在抓形状而不是抓行为**：18 这个数来自 fixture 里的
`Object.getOwnPropertyNames(Object.getPrototypeOf(handle))`。同一条约束顺带定下
了描述符必须存在 `WeakMap` 里——node 的自有名恰好是
`["_events", "_eventsCount", "_maxListeners", "close"]` 四个，而 `this.fd` 会变成
五个。`Dir` 的自有名是零个。

#### 5.43.5 四条测出来的行为（都不是设计出来的）

| 行为 | 测量 |
|---|---|
| `readFile` 从**游标**读，不是从路径读 | `readFile("utf-8")` 吃掉 11 字节后，第二次 `readFile()` 解析成空 buffer |
| 带 position 的读是 `pread(2)`，**不**移动游标 | `write` 后定位读回六个字节而不是零个 |
| `close()` 在 `FileHandle` 上**幂等**、在 `Dir` 上**不** | 两次 `close()` 解析两次；`Dir.close()` 两次是 `ERR_DIR_CLOSED` |
| `for await (const e of dir)` **关闭句柄**，显式 `read` 循环不关 | 循环后再 `read()` 是 `ERR_DIR_CLOSED` |

`close` 的不对称是 node 自己的，源码形状看得见：`FileHandle` 包着一个引用计数的
`FileHandleRef`，它的 close 是「放掉我的引用」；`Dir` 翻一个布尔，第二次 close
是 use-after-close。把一个复刻成另一个，要么是泄漏要么是多余的 reject。

`readFile` 分块读而不是「一次 `stat` + 一次定长读」，理由也是测出来的：一个
`FileHandle` 在 node 上**可以是管道**，而 `stat` 一个管道报 size 0；「读到短读
为止」是两条路都对的唯一规则。

#### 5.43.6 两条已登记分歧，以及为什么这轮接受「有分歧清单」

分歧写成 `is_accepted_divergence` 谓词（点名两条精确路径），并且测试**断言它们
仍然发生**——一个「修好」的补丁会先失败，直到有人删谓词并重新判断当初的理由还
成不成立。这与 `node_string_decoder.rs` 同一条纪律。

1. `fileHandle/argumentErrors/badFlagsNumber` — node 把 `1 << 30` 直接交给
   `uv_fs_open` → `open(2)`，内核以 `EACCES` 拒；本宿主
   `ERR_INVALID_ARG_VALUE`（`OpenOptions` 表达不了任意 `O_*` 位，转发要
   `libc::open` 的 `unsafe`）。**故意姿态**：flag 表自己的规则是「不被兑现的位
   拒绝而不是丢弃」。
2. `fileHandle/fsync/message` — node 是 `handle.fsync is not a function`（V8 报出
   接收者与属性名），QuickJS 是 `not a function`。**加 `fsync` 才是错的**：那会让
   `typeof fh.fsync === "function"` 变 true，而 node 的 `FileHandle` 只有
   `datasync` 没有 `fsync`——一个常见记错，探针里这一条就是为它写的。

⚠ 另有 **5 个声明缺口**（`FileHandle` 的 `getAsyncId` / `readableWebStream` /
`sync`，`Dir` 的 `processReadResult` / `readSyncRecursive`）：**原型成员缺席**
而不是打桩。fixture 把它们记下来，`src/runtime/builtins/fs.rs` 里的测试断言它们
**仍然缺席**——所以补任何一个都会让那个测试失败。这比「登记一条分歧」好，因为
分歧清单会把实现错合法化（§5.42.5）。

#### 5.43.7 顺带修的一个跨族 bug

`runtime/events-module.js` 此前把监听器表叫 `_listeners`，而 node 的
`EventEmitter` 内部字段是 `_events`——所以 `emitter._events` 一直是
`undefined`。P6e 的类需要真实 `EventEmitter` 记账（`FileHandle extends
Emitter`），这个 bug 就在差分门的路径上被踩到。改法：`_listeners` → `_events` +
新增 `_eventsCount`（模块函数 `__pi_events_count` 维护），`_warned` 移进
`WeakMap`；`process.rs` 里手搓的 `ProcessPrototype` 同步改名。

**这类 bug 只有跨族复用才会暴露**——`events` 片段是第六轮写的，写的时候没有一个
需要读 `emitter._events` 的调用方。

#### 5.43.8 验收

```
clippy -p pi-extensions -p pi-extensions-ffi --all-targets --offline   0 issues
cargo test -p pi-extensions -p pi-extensions-ffi --offline   1,221 通过 / 71 suite / 0 失败
extension_ecosystem_coverage.py --check                            exit 0
成员轴 12,595 → 12,619（+24，缺口 47 → 44）· 合计 98.7% 持平
新增依赖 0（nix 加 fs feature，Cargo.lock 未动）· 2 条已登记分歧 · 5 个声明缺口
```

⚠ **合计 98.7% 持平是对的**：`node: specifier` 早就 100%、Web 全局一个没加，
只有成员轴动了。`node:fs` 整族**离开最差覆盖榜**。

⚠ **24 个成员 ≠ 24 次引用**：`fs.promises.open` 这个成员名被引 21 次，但成员轴
按「宿主 publishes 了多少个成员名」计，语料写 `promises.open` / `opendir` /
`fs.Dir` 时记的是**导出名**本身。两个数不是同一件事的两种说法（§4 D 行末）。

#### 5.43.9 对下一档的影响

- **缺口表新顶换人了**：`node:net.Socket` 15、`node:net.createServer` 8、
  `node:fs.linkSync` 7、`node:zlib.createGunzip` 5。
- **P6i 缩到 13 次引用**（`opendirSync` 1 + `promises.opendir` 2 已并入本轮），
  且 `fchmod` 的 op 已经在树里，剩下要补的是入口不是 syscall。
- **P6g（`BigIntStats`）仍排最后**：0 次引用，而它要 op 通道开第二个信封。
- **§5.42.2 那道交叉本轮又用了一次，结果是「树里有一个 feature 没接线」**：
  `nix` 早就在树里（为了 `kill` / `getrusage` / `getuid`），但 `fs` feature 没开，
  所以 `fchown` 只能被写成 `libc::fchown` + `unsafe`。**读 `Cargo.toml` 时要把
  feature 也当能力读**——只看依赖名会把一个已解决的问题当成待办。
- **`net.Socket` 比 `FileHandle` 多一维**：`FileHandle` 的状态由内核对象驱动，
  Rust 已经完全拿下；`Socket` 的状态由**活连接**驱动，而第五节里 `stream` /
  `child_process` / `http` 三处「原型链做不到」的注释**仍然不能删**。P6c/P6d 把
  **内核资源**这一维解决掉了（描述符、字节），P6e 走完的是**同一个决策的第二次
  应用**（`Stats` 是第一次），**活连接**这一维还没有任何一轮碰过——所以 `net`
  那一族的下一步不是「照抄 P6e」，而是先答「活对象在 JSON 桥两侧怎么活」。

### 5.44 第三十七轮：P6i `link` / `truncate` / `fchmod`（11/13 引用）+ 全族错误消息

**排期上这一轮是 P6i**，§5.43.9 写下的那一档。11 次引用落地，剩 `cpSync` 1 次。

#### 5.44.1 库检索：0 新依赖，以及判据的第三类

| 需求 | 落点 | 结论 |
|---|---|---|
| `link(2)` | `std::fs::hard_link` | ✅ 无需 crate。`nix::unistd::link` 也在树里，但它换来的是一层 `Errno` → `io::Error` 转换，而 `errno_code` 直接读 `raw_os_error()`，换库是纯成本 |
| `ftruncate(2)` 按路径 | `OpenOptions::read+write` → `File::set_len` | ✅ 无需 crate。⚠ **刻意不查 `max_write_bytes`**——truncate 永不增加字节 |
| `fchmod(2)` | `nix::unistd::fchmod`（P6e 已接线） | ✅ op 早就存在，本轮补的是**入口** |
| `fs.cp` 的递归复制 | `fs_extra 1.3.0` 在本地缓存里 | ❌ **结构上不能用**，见下 |

`fs_extra` 的否决理由要按重要性排序，因为第一条和后两条不是一个性质：

1. **它收裸路径，递归复制会走出 scope。** 本仓每一条 fs op 的第一件事是
   `FsConnector::resolve` 做作用域检查；`fs_extra::copy` 对传入路径直接 walk，
   中间没有任何一次检查。`fs.cp` 是**唯一一个会自己发明一串路径**的 fs 成员，
   所以它对作用域检查的依赖比其他任何成员都强——**这正是「能用库」这条判据在
   边界不同时失效的样子**。库没有错，是两条边界不是同一条。
2. `filter` 是它自己 walk 的回调，`fs.cp` 的 `filter(source, destination)` 是
   用户的**活 JS 谓词**；`copy_with_progress` 的钩子按字节，签名不匹配。
3. `preserveTimestamps` / `dereference` / `verbatimSymlinks` / `errorOnExist`
   四个选项都不在 `CopyOptions` 里。

所以 §1 的判据要补第三问：**这个库的边界和本仓的边界是不是同一条**。前两问
（「有没有库」「够不够得着」）在这一仓各被否过一次（§2.30），第三问是第一次，
而且是唯一一个**用了库反而更不安全**的。

#### 5.44.2 `fs.link` 的 `err.path` 指向源

实测 v24.16.0：`linkSync(src, dst)` 在 `dst` 已存在时 `err.path` 是 **`<src>`**，
消息是 `EEXIST: file already exists, link '<src>' -> '<dst>'`。所以 op 按
`existingPath` / `newPath` **按名字**解码，不按位置——按位置读会把「源不存在」
说成「目标不存在」，而目标那条路径调用方根本没写错。

#### 5.44.3 跨全族的错误消息 bug（本轮真正的产出）

`fs_error` 原来这么写：

```rust
NodeError::io(std::io::Error::new(source.kind(), err.to_string()), syscall, path)
```

两处后果，都是全族的：

1. **`Error::new` 丢掉 `raw_os_error()`。** 它造的是 custom error，带 `kind` 和
   字符串、没有 OS 码。于是任何没有粗粒度 `ErrorKind` 的 errno 都掉进兜底
   `EIO`。开目录是 errno 21，没有对应 `ErrorKind` →
   `fs.truncateSync(dir)` 报 `EIO`，node 报 `EISDIR`。
2. **`err.to_string()` 是连接器自己的诊断文本。** 全族每个 fs 失败都长这样：
   `ENOENT: host_fs_read: open \`/private/var/folders/.../x\`: No such file or directory (os error 2), open '<path>'`
   —— 一句关于本宿主内部结构的话，带着调用方从没写过的 canonicalize 路径，
   出现在扩展作者唯一会去看自己路径的那个位置。

改法三件：`errno_message(err)` 给一张 libuv `uv_strerror` 的小写散文表（和
`errno_code` 同一套跨平台一致的 errno 号，因为跨平台不一致的号会报出一句**自信
的错误**）；原始 `io::Error` 直接传下去不再重建；`link` 是唯一渲染**两个**路径
的 syscall。

⚠ **为什么活了二十九轮**：此前没有任何一个 fs 差分门比较过错误的 `message`
字段——它们比的是 `code` / `syscall` / `path`，而这三个恰好都是对的。

> **一个只覆盖新代码的差分门，会把旧代码的错误一起判成通过。**
> 本轮的 probe 是按「对整族跑一次」写的，不是按「对新成员跑」写的。
> 这条要写进 §5.42 那套门禁的规矩里。

#### 5.44.4 全族 `cb` 规则

node v24.16.0 实测：**27 个** callback 入口全部要求 callback，只有 `close` / `rm`
例外（后续 tick 报）。本仓的 `callbackify` 原来在**没有 callback 时回落同步形式**
——`fs.stat(path)` 静默跑同步版并返回一个 `Stats`。扩展忘了 callback 时在这里
拿到合理答案、在 node 上拿到 `TypeError`，bug 留在扩展里而排查方向是错的。

修的过程中量出一条更细的规则：node 描述的是**声明形参槽**里的值，不是最后一个
实参。`fs.read(fd, buf, 0, 1, 0)` → `Received undefined`（声明 6 个形参，只给 5 个，
槽是空的），不是 `Received type number (0)`。

**唯一例外是 `fs.open`**，因为 node 自己的函数体里有：

```js
if (arguments.length < 3) { callback = flags; flags = 'r'; mode = 0o666; }
```

它把 callback 槽从 `flags` 重新赋值了。所以 `fs.open(path, "r")` 报
`Received type string ('r')`，而 `fs.open(path, "r", 0o600)` 和 `fs.open(path)`
都报 `Received undefined`。这条规则**不能从 arity 推出来**——`fs.stat.length` 是 2
而它声明 3 个形参——所以 `callbackify` 多了一个 `declared` 参数，26 个调用点
逐个写明，`fs.open` 单独手写。

#### 5.44.5 两条已登记分歧

| 分歧 | 为什么关不掉 |
|---|---|
| 宿主发布 74 个名字，node 发布 105 个 | 移植进行中的**子集**是目的本身。缺口表上 `fs` 族只剩 `fs.cp` 1 次引用与 P6g 0 次引用 |
| `writeFileSync` 换 inode，切断硬链接 | 连接器是 temp+rename 写，代价是「写失败时原内容完好」。原子性是扩展**观察不到丢失**的属性，链接数是它**能观察到**的。要关掉它得放弃原子写，这个取舍不该由一轮补三个小成员顺手做掉 |

#### 5.44.6 验收

```
clippy -p pi-extensions -p pi-extensions-ffi --all-targets --offline   0 issues
cargo test -p pi-extensions -p pi-extensions-ffi --offline   1,225 通过 / 72 suite / 0 失败
extension_ecosystem_coverage.py --check                            exit 0
成员轴 12,619 → 12,631（+24，缺口 44 → 40）· 99.1% → 99.2% · 合计 98.7% → 98.8%
新增依赖 0 · 2 条已登记分歧 · 修 2 个跨全族 bug（错误消息 / cb 规则）
```

⚠ **成员 +24 而导出只加了 6 个名字**（`node:fs` 68 → 74，`node:fs/promises`
22 → 24）。成员轴按「宿主 publishes 了多少个成员名」计，而
`fsp.link(...)` / `fsp.truncate(...)` 在语料里各记成一个独立成员名。
**成员名与导出名不是一一对应的**（与 §5.43.8 同源）。

⚠ **覆盖率不度量「对不对」，只度量「有没有」**：本轮改的代码远多于加的成员，
而全族错误消息的修复在 D 口径上**一个计数单位都不动**。这是这个口径的盲区，
也是为什么它只能当门、不能当结论。

#### 5.44.7 对下一档的影响

- **`fs` 族即将离开最差覆盖榜**：缺口表新顶是 `node:net.Socket` 15、
  `node:net.createServer` 8、`node:zlib.createGunzip` 5。
- **P6i 剩 `cpSync` 1 次引用，0.5 档的活**：遍历用已在树的 `walkdir`，时间戳用
  已在树的 `filetime`，`filter` 用 `host_fs_cp_filter(id, src, dst) -> Promise<bool>`
  反问 JS（与 `host_fs_watch_next` 同构），**每个条目都过连接器的作用域检查**。
  ⚠ **1 次引用 ≠ 1 天**——按引用数估工是本计划反复写下的一个错，别在这里再犯。
- **`net.Socket` 仍然比 `FileHandle` 多一维**（§5.43.9 那条没有因为本轮而变）：
  `Socket` 的状态由**活连接**驱动，`stream` / `child_process` / `http` 三处
  「原型链做不到」的注释**仍然不能删**。下一档在 `net` 上之前，先答
  「活对象在 JSON 桥两侧怎么活」。

### 5.45 第三十八轮：P6j `fs.cp`（1 次引用）—— 计划预测的接缝形状是错的

#### 5.45.1 开工前的状态

HEAD 编译不过。上一轮把 `fs_cp.rs` 和一段 host 脚手架一起提交了，脚手架里
引用了两个不存在的函数（`cp_sync_options_from_source`）并有死代码，8 个
`E0599` / `E0425` / `E0063`。**先修构建，再谈别的**——一个编译不过的树里
任何覆盖率数字和进度百分比都是假的。

#### 5.45.2 §5.44.7 的预测 vs 实测

§5.44.7 写下的下一档方案是 `host_fs_cp_filter(id, src, dst) -> Promise<bool>`。
**形状是错的**，而且错得有代表性，所以这一节把它记下来。

问题不在「能不能反问 JS」——能，而且很直接。问题在 id 那一层：它唯一的作用
是把调用方本来就有的函数原样还回去，却换来一张表、这张表的生命周期，以及它
和 runtime / 并发 / 扩展卸载的三处耦合。rquickjs 一次调用里就能持有活 `Function`：

```rust
let mut filter: Box<dyn crate::fs_cp::Filter> = match filter.0 {
    Some(function) => Box::new(SyncFilter {
        ctx: function.ctx().clone(),   // 引擎自带，不需要单独传 Ctx
        func: function,
    }),
    None => Box::new(crate::fs_cp::KeepAll),
};
```

`KeepAll` 而不是 `Option<dyn Filter>`：遍历是递归的，在中间写一个
「有没有 filter」的分支，是那种「一边被测了另一边被忘了」的写法。

#### 5.45.3 rquickjs 0.14 实际提供的（和它不提供的）

| 需要 | rquickjs 0.14 给了吗 | 实际做法 |
|---|---|---|
| 在 import 里收一个活函数 | ✅ `Opt<Function<'js>>` | 直接收 |
| 从函数拿 `Ctx` | ✅ `Function::ctx()` | **不传 `Ctx` 参数** |
| 高阶闭包 | ⚠ 行内闭包写不出 `for<'a>` | 由一个返回 `impl for<'a> Fn(..)` 的函数生成 |
| 非 `Send` 的 boxed future | ✅ `LocalBoxFuture` | 复用 `fs_cp::Boxed`（`BoxFuture` 要求 `Send`，引擎里不可能满足） |
| `Value::is_truthy` | ❌ **没有** | 按 ECMAScript 假值集合写一遍（见 §2.36） |
| 数组参数展开 | — | `.apply(null, cpArgs(..))`；直接传数组会被当成 1 个参数 |

`Opt<T>` 的语义是**参数缺失**才算 `None`，显式 `undefined` 会按 `T` 转换并
失败。所以无 filter 时必须**不传**第四个参数，不能传 `undefined`。

#### 5.45.4 实测推翻的四条草稿假设

| 草稿 | 实测（v24.16.0） |
|---|---|
| filter 必须返回 `boolean` | **真值判断**；`42`/`"yes"`/`{}`/`[]` 都复制 |
| 消息写死 `an instance of Promise` | 写**构造器名**，子类报 `an instance of MyPromise` |
| 根 filter false → `ENOENT` / `scandir` | **静默 no-op**，目的地不创建 |
| node 只有一套 `fs.cp` | **两套**，错误信封整个不同 |

第四条影响最大：同一个拒绝条件，`cpSync` 给 `Error` + `src and dest cannot
be the same <p>`，`fsp.cp` 给 `NodeError` + `Invalid src or dest: cp returned
EINVAL (src and dest cannot be the same) <p>`。**两种都复现**，因为挑一个
「更整齐」的说法会同时在两个方向上产生分歧。

#### 5.45.5 三条已登记分歧

见 `crates/pi-extensions/docs/NODE_BUILTINS.md` 与
`tests/fs_cp.rs::DIVERGENCES`，其中两条是 node 自己的两套实现之间的一致性问题
（悬空根链、目录 mode），一条是连接器按 `Path::file_name` 归一化时丢掉尾分隔符
（`cpSync('f.txt/', dst)`）。**第三条没有自己补**——连接器是三十多个成员共用的，
为其中一个改解析路径，等于把另外三十个的地基挪了。

#### 5.45.6 门

```
cargo test    1234 通过 / 73 suite / 0 失败（P6i 是 1225 / 72）
clippy        0（pi-extensions 与 pi-extensions-ffi）
coverage      exit 0；成员轴 99.1% → 99.2%，缺口 40 → 39；合计 98.8%
```

⚠ 顺带修掉一个 P6i 遗留：`NodeError::io_ref` 的 `second` 参数文档悬在函数体
之后，是个不挂任何东西的 doc 注释（`empty line after doc comment`）。**HEAD 的
clippy 并不是 0**，所以「上一轮四门全绿」这个前提本身当时就不成立。

#### 5.45.7 下一档

```
15  node:net.Socket        ← 新顶
 8  node:net.createServer
 5  node:zlib.createGunzip
 5  node:async_hooks.AsyncResource
 5  node:os.uptime
```

**`fs_cp::Filter` 就是为它准备的接缝**，而且这一轮已经把它做成与 rquickjs
无关的一个 trait：`fs_cp.rs` 里没有一行 `use rquickjs`。`net.Socket` 的活
对象要用的正是同一个形状——遍历中途反问一个活值。

`stream` / `child_process` / `http` 三处「原型链做不到」的注释**仍然不能删**：
`Socket` 的状态由**活连接**驱动，比 `FileHandle` 多一维。

### 5.46 第三十九轮：P6k `node:net` 出站 TCP（23 次引用）—— 先答「活对象在 JSON 桥两侧怎么活」

#### 5.46.1 §5.44.7 留下的开放问题，及其判据与答案

§5.44.7 写下的约束是：下一档在 `net` 上之前，**先答「活对象在 JSON 桥两侧怎么活」**。
本节是那个答案，连同它被选中之前先写下来的判据。

**问题**。`fs.Stats` 和 `FileHandle` 都是「值」：一次 op 过去，Rust 算完，JSON 回来，
两端都不再持有对方。`net.Socket` 不是值，是一个**跨两个线程的活连接**：Rust 侧有
一个 `TcpStream` 和一个读线程，JS 侧有 `on('data')` 的活回调和 `pipe()` 的活下游。
JSON 桥两边各自要活，问题是「谁持有谁」。

**三个候选**。

| 形状 | 描述 | 出处 |
|---|---|---|
| (a) handle + pump | Rust 按 handle 存连接；每次 `await host_net_next(h)` 取一条事件 | `web_socket.rs` |
| (b) `Class::instance_proto` 嫁接 | Rust 值当数据，`instance_proto` 挂上真 JS 原型链 | `pi-extensions-ffi` 的测试 |
| (c) 活 `Function` + `ctx.spawn` | Rust 存连接；一个 runtime task 直接调 JS 回调 | `http_server.rs` 的 `host_http_listen` |

**判据**（先写，再选）：

1. `s instanceof net.Socket` 为真；
2. `s instanceof Duplex` 为真，且 `pipe()` / `for await` / `read()` / `readable` /
   `writable` / 高水位 / 背压**全部**可用；
3. `readyState` / `connecting` / `pending` / `localAddress` / `remotePort` /
   `bytesRead` / `bytesWritten` / `timeout` 可**同步**读；
4. 事件**按序**到达，且没有「每个事件一拍延迟」；
5. 事件记账（`node:events` 的 listener accounting）**一行都不重写**；
6. 实测到的错误文本逐字对齐（`ECONNREFUSED` / `ERR_SOCKET_BAD_PORT` / …）。

**答案：(c)，而且 (b) 被判据 2 直接否掉。**

- 判据 5 排除「在 JS 里重写一遍 `EventEmitter`」这一整类做法——本宿主已经有
  真的 `node:events`，`Socket` 应当 `extends` 它，而不是像早期 prelude 那样
  自己维护 `_events`。
- 判据 2 排除 (b)：**原型链不是构造函数**。`Class::instance_proto` 挂的是原型，
  构造器不跑，于是 `this._readableState` / `_writableState` / `_events` 全是
  `undefined`，`emit` 和 `push` 第一步就抛。`pi-extensions-ffi` 里那个测试的文档
  段落自己写着这句话。`fs.Stats` 能用 (b) 是因为它没有状态；`Socket` 有。
- 判据 4 排除 (a)：`host_ws_next` 是**轮询**，一次 `await` 换一条事件，
  `s.on('data')` 与 `s.pipe(dst)` 之间会差一拍。本宿主已经有更好的形状——
  `host_http_listen` 就是 (c)：Rust 把 `Function<'js>` 收进 `ctx.spawn` 的 future，
  由**引擎自己的 job 队列**在安全点回调 JS，不从外部线程进运行时。
- 判据 2 的正面答案来自一个已经存在的东西：**`node:stream` 在本宿主里已经是
  一个真的 `Duplex` 类**（`runtime/stream-module.js:580`，带 `_readableState` /
  `_writableState` / `push()`）。`net.Socket extends Duplex` 于是不是「实现一个
  流」，而是「继承一个已经正确的流，只覆盖传输相关的四个钩子」。

所以分工是：

```
┌─ runtime/net-module.js（Rust 拥有的片段，类主体） ─────────────┐
│  class Socket   extends <node:stream>.Duplex                   │
│      connect/write/end/destroy/pause/resume → host_net_*       │
│      _write / _read / _destroy        → 上面四个的流钩子         │
│      Rust 事件 → push() / push(null) / emit()                   │
│  class Server   extends <node:events>.EventEmitter              │
│  class SocketAddress                                                 │
└──────────────────────────────┬───────────────────────────────────┘
                     __pi_node_call("net.*")   host_net_*(fn)
                               ▼                 ▲
┌─ src/net_tcp.rs（与 rquickjs 无关的传输） ──────────────────────┐
│  TcpRegistry { conns, listeners }                               │
│    每连接一个 OS 线程跑阻塞 std::net::TcpStream                  │
│    每监听一个 OS 线程跑阻塞 std::net::TcpListener                │
└──────────────────────────────────────────────────────────────────┘
```

**库复用**：DNS 是 `ToSocketAddrs`（`std`），连接是 `std::net::TcpStream`，监听是
`std::net::TcpListener`——`std` 已经全给了，所以 `net_tcp.rs` 里**没有一行
TCP 状态机**，和 `http_server.rs` 把 HTTP/1.1 交给 `tiny_http` 是同一个道理。
`SocketAddress` 的地址解析复用 `builtins/net.rs` 已有的 `IpAddr` 分类。

### 5.46.2 第四十一轮：P6k 落地并做完 —— 出站 + 入站 + AF_UNIX 管道

§5.46.1 选定了 (c) 活 `Function` + `ctx.spawn`，这一节记的是把它真正写完时，
**实测推翻了实现草稿里的五条**。它们都不是设计选择，是 node v24.16.0 的行为
和本宿主第一版实现对不上，而只有差分门能把它们抓出来。

#### 5.46.2.1 实测推翻的五条

| 草稿假设 | 实测（node v24.16.0） |
|---|---|
| `connect` 在返回前已经把连接建好，`pending` 只是给 DNS 解析阶段用的 | **`connect` 返回时连接尚未建立**。`readyState === "opening"`、`pending === true`、无 local/remote 地址，三项都在 `connect` 事件到达时才变。v1 实现在调用线程上同步 `dial`，于是三个 getter 在 `net.connect()` 返回时就已经是 `open` + 有地址 |
| accept 后的连接事件可以走 listener 的通道，`Server` 收到后再转交 | **不行，结构性缺陷**。accepted 的 `Socket` 是在 JavaScript 收到 `Accepted` 事件**之后**才构造的，它的事件不能骑在 listener 的通道上——否则 listener 会把它们送给一个没有 `Socket` 槽位的 `Server`，字节永远到不了那个 socket |
| `end()` 之后立刻发 `close` | **不是**。`end()` 只关写半；`close` 要等对端 `FIN` 到达、`end` 事件发出、`autoDestroy` 判定两半都结束之后才发。v1 的 `Writable.prototype.end` 在 `_final` 里直接 `emit("close")`，于是 `once("close")` 抓到的第一次 `close` 参数是 `undefined`、`readyState` 还是 `open` |
| `Readable.push(null)` 会把 `end` 事件发出去 | **v1 的 `push(null)` 是无限递归**（`if (chunk === null) this.push(null)`），QuickJS 抛栈溢出被宿主 pump 吞掉，`end` 事件静默丢失 |
| `getConnections` 在连接线程退出时递减就够 | **不够，是竞态**。`getConnections` 由「客户端已收到 `close`」的扩展读，而服务端自己的 teardown 在**另一个**线程上；按线程退出计数让这个数依赖机器负载，同一个差分在空闲时过、满载时挂 |

#### 5.46.2.2 改掉的两个跨族 bug（在 `node:stream` 里，不在 `net` 里）

上面第 3、4 条的根都在 `runtime/stream-module.js`，是本宿主 `Duplex` 的两个真 bug，
被 `net` 的差分门顺带照出来：

- **`push(null)` 无限递归**。改为置 `state.ended` 并交给 `__drain` 发 `end`。
- **`close` 的归属**。`close` 是 `destroy` 的事件、`autoDestroy` 的判定，不是
  `end()` 或读侧 drain 的事件。`Stream.prototype.destroy` 成了唯一的 `close` 出口，
  并且它按 node 的顺序发 `error` → `close`（v1 是 `close` → `error`）。
  `Socket` 通过 `__pi_emit_close` / `__pi_on_destroy` 两个下划线钩子接进流里，
  所以 `Socket.prototype` 仍然只有 node 的 27 个 public 名字（`destroy` 继承自
  `Duplex.prototype`，和 node 一样）。
- **`Writable[Symbol.hasInstance]`**。`Duplex extends Readable`，`Writable` 不在
  可见原型链上，但 `socket instanceof Writable` 在 node 上是 `true`；用
  `Function.prototype[Symbol.hasInstance]` 捕获的递归安全实现补上。

#### 5.46.2.3 六条实测对齐（node 的反直觉处）

| 事实 | 位置 |
|---|---|
| `errno` 是 libuv 的**负**伪 errno（`ECONNREFUSED` 报 `-61`），不是 C 库的 `61` | `NetError::from_io` 取负 |
| 管道 bind 的 `syscall` 是 `listen` 不是 `bind`；IP 端口才是 `bind` | `bind_pipe` |
| 管道错误消息没有 `:0`，带系统自己的 strerror 小写文本：`listen EADDRINUSE: address already in use /tmp/taken` | `NetError::from_io_pipe` + `os_description` |
| `timeout` 是 `setTimeout` **懒创建的 own property**（新 socket 是 `undefined`，`setTimeout(0)` 后 own `timeout = 0`），不在任何 prototype 上 | `Socket.prototype.setTimeout` 写 `this.timeout` |
| `maxConnections` 是实例普通属性（`Server.prototype` 上没有 accessor，新 server 读 `undefined`） | `Server` 构造函数 |
| `Socket.prototype` 的 public 名字是 **27** 个；`destroy` / `asyncIterator` 都在继承链上 | 差分门 `/shape/socket_proto` |

#### 5.46.2.4 库复用：这一轮没有一行 TCP 状态机

DNS 是 `ToSocketAddrs`（`std`，即系统 `getaddrinfo`），连接是 `std::net::TcpStream`，
监听是 `std::net::TcpListener`，管道是 `std::os::net::UnixStream` / `UnixListener`，
两个 socket option（`setNoDelay` / `setKeepAlive`）是 `socket2`。**AF_INET 和
AF_UNIX 两族用同一个 `socket2::SockRef`（走 `AsFd`）**，所以「支持管道」不是
第二套实现，是同一套 `Stream` 枚举多一个变体。`rquickjs` 负责把 `Function` 收进
`ctx.spawn` 的 future 回调 JS（判据 4 的正面答案），本文件不写任何 `unsafe`。

#### 5.46.2.5 门

| 门 | 结果 |
|---|---|
| `cargo test -p pi-extensions -p pi-extensions-ffi` | **1237 通过 / 74 suite / 0 失败**（P6j: 1234 / 73） |
| `cargo clippy -p pi-extensions --all-targets` | **0** |
| `extension_ecosystem_coverage.py` | **exit 0** · 成员轴 99.2% → **99.4%**（12,632 → 12,655，+23 成员） |
| `cargo fmt --check`（本轮动的文件） | 干净（`host.rs` 的 import 区有既有 diff，未动） |
| 新增依赖 | **0** |

`node:net` 的 socket 半部（`Socket` / `Server` / `SocketAddress` / `createServer` /
`connect` / `createConnection`）全部落地并逐条对齐 node v24.16.0。缺口表上不再有
`net.Socket` / `net.createServer`。

### 5.47 第四十二轮：P5 示例门从 78/79 回到 79/79 —— 三个独立的分析层缺陷

这一轮没有新功能。起点是 P5 的一条退出标准不成立：
`tests/upstream_corpus_loads.rs` 报 `78/79`，唯一失败的是
`custom-provider-anthropic/index.ts`，消息是 `duplicate exported name 'default'`。

一个 `duplicate exported name` 是**解析期**错误，而该文件的编译产物里只有一处
`export default`（实测 `defaults=1 as_default=0`）。所以错的不是这个文件，
是喂给它的三个分析器。追下去是**三个互相独立的缺陷**，每一个都会独立地
毁掉一类真实扩展，且只有第一个会报出可见的错误。

#### 5.47.1 缺陷一：`exports.default` 被导出两次

`@anthropic-ai/sdk` 在上游 monorepo 的 `node_modules` 里真实存在（不是
stub），是 CJS，写了两次 `exports.default`。`runtime/cjs.rs` 把
`module_export_names` 逐个变成具名 re-export，`default` 也在里面，于是生成

```js
const __pi_cjs_export_default = module.exports["default"];
export { __pi_cjs_export_default as default };   // ← 第一个
…
export { __pi_cjs_default as default };          // ← 第二个，epilogue
```

两个 `default` 声明 = SyntaxError，整个模块图不链接。

**为什么 `default` 不该在那个列表里**：CJS 的 `default` 不是具名导出。
`exports.default = X` 是在 `module.exports` 上挂属性，node 的互操作把它暴露为
`ns.default` / `module.exports.default`；模块自己的 `default` 导出仍然是
`module.exports`，而那正是 epilogue 已经发布的那一个。

#### 5.47.2 缺陷二：`mask_source` 把 `/\//g` 里的 `//` 当成行注释

`runtime/mask.rs` 的模块文档写着「Regex literals are deliberately not
masked」，理由是调用方只找整词标识符。正文里留着两个被
`let _ = (last_code, last_word_end);` 丢弃的变量，是一套没接上的正则判定。

后果不是「多看见几个标识符」，而是**深度计数永久错位**：

```ts
.replace(/\//g, "_")     // masker: / \ 之后遇到 // → 当行注释，吞到行尾
```

被吞掉的文本里包含 `.replace(` 的**右括号**。从那以后 `scan.rs` 的
`depths()` 一直少 1，于是同一文件里第 575 行的
`export default function (pi) {` 被判成 `depth == 2`，
`has_default_export` 为 false——尽管它字面上就在顶层。

所以缺陷二同时打坏了下游的每一个「是否顶层」判定：
`has_default_export` / `has_static_module_syntax` / `declared_names` /
`imported_locals` / `module_export_names` / `require_specifiers`。

修法是接上那套判定，并加两条约束让它不敢吞代码：
`/` 只在**前一个 token 无法结束操作数**时才算正则开头（`Prev::allows_regex`），
且只在**同一行内找到闭合 `/`** 时才遮罩（`regex_literal_end`）——
找不到就原样放过，一个误判的除号只留下一个没遮罩的正则，而不是半个文件。

遮罩正则体顺带修好了字符类里的括号：`/[{}]/` 的 `{` `}` 不再进深度计数。

#### 5.47.3 缺陷三：`__importStar(require(...))` 不算顶层 require

`scan.rs` 用 `depth_before(...) == 0` 判定「可提升的 require」。但
`tslib_1.__importStar(require("./core/error.js"))` 是**调用实参**，括号深度 1，
于是被跳过——而这是每一个 TypeScript 编译出来的 CJS 包都有的形状。
实测 `@anthropic-ai/sdk/client.js` 的 21 个 require 只收到 15 个，
缺的 6 个全是 `__importStar(...)` 形；运行时由生成的 `require` shim 兜底，
抛 `Cannot find module './core/error.js'`。

真正该问的不是括号深度，而是「**这块代码会不会被跳过**」。所以新增
`hoist_depth`：只有**会推迟执行的块**（函数体、箭头体、
`if` / `for` / `while` / `switch` / `catch` / `try` / `else` / `finally` / `do`）
才 disqualify；对象字面量、`return { … }` 都是 eager。
原有的「不提升 `try { require("./optional") } catch {}`」语义由
`opens_deferred_block` 保留，并有单测锁住。

#### 5.47.4 写测试时又抓到的第四个

给缺陷二写「除号不能被误判成正则」的单测时，测试自己红了：
`10 / 2 / 5` 里 `10` 走的是标点分支，前一个 token 变成 `Punct('1')`，
于是第一个 `/` 被当成正则开头，把 ` 2 ` 遮掉了——**一个后面还要用的标识符**。
数字字面量现在单独成支，落在 `Operand` 上。

这条是本轮唯一一个「测试比实现先发现」的问题，记在这里是因为它说明
差分门和单测各有各的盲区：门跑的是 79 个文件，单测跑的是这一类形状。

#### 5.47.5 顺带清掉的过期豁免

`tests/web_socket.rs` 的 `ACCEPTED` 里有
`/uncovered/readableStreamUndefined`（W7 未落地时留下的）。W7 已落地，
该行不再分歧，测试的**双向**断言（每条豁免都必须仍然必要）把它点出来。
按 `tests/web_binary.rs` 里同一条的既有写法删除并留下原因注释——
过期的豁免比没有豁免更糟，因为它会把下一个真分歧藏在一条已经不对的说明后面。

| 类别 | 数量 |
|---|---|
| 新增 `pi-extensions` 回归测试 | 9（mask 5 / scan 3 / cjs 1） |
| 修改文件 | `mask.rs` `scan.rs` `cjs.rs` `tests/web_socket.rs` |
| 新增依赖 | **0** |

P5 的示例门恢复 79/79。剩下的 P5 条目仍然没动：
`tests/virtual_export_tables.rs` 不存在，`scripts/extension_diff.py` 不存在，
`similar` / `proptest` 未引入，`ext_conformance/artifacts` 为 0。

### 5.48 第四十三轮：把 SDK 导出门的语料从 79 个示例换成 15107 个真实文件

§5.45 之后 P5 一直有一处「绿得没有意义」：`tests/sdk_modules.rs:1036` 的
`upstream_sdk_imports_are_all_bridged_or_documented` 声称「上游示例 import 的每个
值要么已实现、要么是有记录的缺口」。它确实绿。问题是它量的东西：

- 语料是 `packages/coding-agent/examples/extensions` 的 **79 个文件**；
- 真实装机的语料是 `~/.pi/agent/npm/node_modules` 的 **15107 个文件 / 299 个包**；
- 两者的交集是 **0**——那 16 个装不上的具名导出，**79 个示例一个都没碰过**。

所以这一轮新增 `tests/sdk_corpus_imports.rs`，把同一道门换到真实语料上。

#### 5.48.1 门为什么这样写

- **提取用 `typed_import_names_for`**，也就是 `check_virtual_imports` 用的同一个
  函数。门说「已实现」的名字，就是链接器真的放行的名字，两者无法漂移。
- **只算值位置**。`type`-only 子句、命名空间导入、`default` 都不算——
  它们不会因为缺一个名字而链接失败。
- **语料缺失时 skip 并打印**，不是失败。没有装机的 checkout 照跑，装了的
  checkout 没法沉默。
- **双向断言**。未登记的名字失败（并列出 import 它的文件）；已登记的
  `PENDING` 行如果**已经落地**也失败，并点名要关掉哪一行。后一半是让这张表
  不变成坟场的前提——过期的一行和没写的一行一样坏，只是它会把下一个真缺口
  藏在一句已经不对的说明后面。

耗时 3.5 s。

#### 5.48.2 门立刻照出的两个提取器 bug

把语料换真之后，噪声从 137 条掉到 16 条，中间掉的两段都是**提取器自己的错**，
而且两个都会让真实扩展在链接期假失败：

| 缺陷 | 后果 | 修法 |
|---|---|---|
| `collect_import_names` 跳过 `type` 关键字但仍收下它后面的名字 | `import type { Model } from "@earendil-works/pi-ai"` 被报成值导入。`Model` 是 interface，模块根本没有这个值 → 链接期拒绝**最常见的 import 形状** | 括号内的 `type` 只标记它后面那一个名字；括号外的 `type` 整个子句都是 type-only，直接不收 |
| `typed_import_names_for` 不认 `import.meta` | `createJiti(import.meta.url, { tryNative: false })` 里的 `import` 被当成 import 语句，于是向后一路找下一个字符串字面量，把中间的 `tryNative` / `false` 全报成从那个 specifier 导入 | 沿用 `scan` 第一遍已有的 `import.` / `import(` 判定 |

`check_virtual_imports` 跑在**编译后**的 body 上，SWC 已经擦掉 type 子句，
所以今天没被打到；但它读的是**原始 `.ts`**，这两个形状在真语料里天天出现。
门的作用不止于数缺口，也在于把「没被打到」变成「被打到」。

另外语料扫描排除了 `.d.ts`（与 `scripts/extension_ecosystem_coverage.py` 同规则）：
`jiti/lib/types.d.ts` 一个文件就贡献了 `virtualModules` / `tryNative` /
`moduleCache` 三个假缺口。

#### 5.48.3 机器列出的 16 行

| specifier | 缺的名字 | 规模 |
|---|---|---|
| `pi-tui` | `isFocusable` `sliceByColumn` | 2 个小helper |
| `pi-agent-core` | `Agent` | **整包未实现**（`__pi_sdk_module(…, {}, {})` 传的是空表） |
| `pi-coding-agent` | `AgentSession` `createAgentSession` `SessionManager` `SettingsManager` `ModelRegistry` `DefaultResourceLoader` `DefaultPackageManager` `createExtensionRuntime` `buildSessionContext` | 9 个，**整个 session 栈** |
| `pi-coding-agent` | `getLanguageFromPath` `highlightCode` `renderDiff` `copyToClipboard` | 4 个，渲染 / 文本 |

16 行全部进 `PENDING`，每行写「缺的是哪块」而不是「什么坏了」。

受影响的是 **6 个真实装机包**：`@quintinshaw/pi-dynamic-workflows`、
`pi-subagents`、`pi-background-tasks`、`pi-web-access`、
`@narumitw/pi-tui-kit`、`pi-goal-x`、`pi-mcp-adapter`。

#### 5.48.4 顺带

磁盘被 `target/` 占满（50 G，剩 158 MiB），表现为 `ld` 链接失败和
`tests/event_timeout.rs` 的 `create_dir_all` 失败。清掉
`target/debug/incremental`（19 G，纯可再生缓存）后两者都消失。这类失败与代码
无关，但会伪装成回归，值得记一笔。

| 类别 | 数量 |
|---|---|
| 新增门 | `tests/sdk_corpus_imports.rs`（2 个测试） |
| 新增单测 | 3（`scan.rs`：type-only / `import.meta` / 动态 import） |
| 修改文件 | `scan.rs` `tests/sdk_corpus_imports.rs` |
| 新增依赖 | **0** |

P5 现状：示例门 79/79 ✔、SDK 导出门（真实语料）✔ 且缺口已具名；
`tests/virtual_export_tables.rs`、`scripts/extension_diff.py`、
`similar` / `proptest`、`ext_conformance/artifacts` 仍未动。

---

### §5.49 P3：SDK 注入端口 `SdkToolkit`，PENDING 16 → 11

§5.48 的 16 行里有 5 行根本不需要新算法——Rust 侧早就有实现，缺的只是一条
「扩展宿主够得到它们」的路径。本轮补上那条路径。

#### 5.49.1 问题：依赖方向反了，端口就得声明在用得着的那一层

`sliceByColumn` 在 `pi-tui`、`highlightCode` 在 `pi-tui`、`renderDiff` 在
`pi-coding-agent`，而 `pi-extensions` 是这两者的**下游**。`pi-coding-agent`
依赖 `pi-extensions`，所以没法把依赖反过来让 `pi-extensions` 去调它们。

三种走法，只有一种站得住：

| 走法 | 问题 |
|---|---|
| `pi-extensions` 加 `pi-tui` 依赖 | 把 ratatui / crossterm / rustix 拖进任何嵌入 pi-extensions 的程序，为 5 个纯文本函数付整个 TUI 库的代价 |
| 把实现复制进 `pi-extensions` | `segments.rs`（ANSI + 字素簇切分）和 `highlight.rs`（高亮器）复制一份，两边必然漂移 |
| **在 `pi-extensions` 声明端口，嵌入方注入** | 选这个 |

`crates/pi-extensions/src/sdk_toolkit.rs` 声明 `SdkToolkit` trait。这不是新
发明——`UiRegionHost`、`AutocompleteBaseProvider`、`KeybindingResolver`、
`BuiltinToolRunner` 已经是同一个形状，端口属于需要它的那一层，方向由
`HostOptions` 传进来。`HostOptions::with_sdk_toolkit` 是第五个这样的槽。

#### 5.49.2 缺 toolkit 时必须**抛错**，不能返回默认值

`install_imports` 只在 `inner.sdk_toolkit` 是 `Some` 时安装 4 个
`host_sdk_*` 全局；shim 侧 `__pi_sdk_host_fn` 先看
`typeof globalThis[hostName]`，没有就抛上游同形的
`ERR_PI_SDK_UNIMPLEMENTED`。

为什么不给默认值：`highlightCode` 的「默认」是**不着色**，扩展无法把它和
「主题坏了」区分开；`getLanguageFromPath` 的「默认」是 `undefined`，那恰好
就是它对未知扩展名的正确答案，混在一起就成了一个静默的错误答案。抛错是
唯一一个扩展能处理的失败形态。

#### 5.49.3 `isFocusable` 故意**不**走端口

上游是结构化类型守卫（`packages/tui/src/tui.ts:158`）：

```ts
return component !== null && "focused" in component;
```

被测的是**活的 JavaScript 对象**，属性探测只能在这侧做。把它 marshall 到
Rust 再搬回来换不到任何东西——`Object(component)` 装箱原始值只是让类型守卫
在调用方传了原始值时不至于崩成 TypeError，答案本来就是同一个 `false`。

这条写进 shim 注释，因为「为什么这个没走 host」看起来像遗漏。

#### 5.49.4 渲染要**真 Theme**，不能要 `UiEnvironment`

`renderDiff` 给每个改动过的 token 打 `inverse`。`UiEnvironment.palette` 是
「槽名 → ANSI 前缀」的线上快照，**表达不了属性**——只有前景/背景。

所以 toolkit 拿的是活的 `pi_tui::theme::Theme`，渲染走 App 自己的
`SpanStyle::ansi`。这才是 `highlightCode("…")` 和 `renderDiff(…)` 的输出与
屏幕上逐字节一致的原因；自己写第二套 ANSI 编码器则要维护两份 SGR 常量。

代价是一条新槽：`TuiRegionHost::theme` + `theme_slot()`，由
`publish_environment` 在**同一个指纹守卫内**发布——指纹已经哈希了全部 65 个
槽和 `is_plain`，所以稳态零成本，主题变了才多一次 `Arc` clone。

`ThemeColor::from_key` 提升为 `pub`：桥那头收到的是**槽名字符串**
（`host_sdk_highlight_code(code, lang, "mdCodeBlock")`），不转回枚举就无从
着色。反查是全覆盖的，单测逐槽断言。

#### 5.49.5 三个形状差异，测试逐条钉住

| 导出 | 上游返回 | 桥上形态 |
|---|---|---|
| `getLanguageFromPath` | `string \| undefined` | `Option<String>`，**未知扩展名 ≠ 空串** |
| `highlightCode` | `string[]` | 宿主返一个 `\n` 拼接串，**shim 侧 split**（上游 split 的是高亮器的输出，不是输入） |
| `renderDiff` | `string` | 宿主返一个串，shim **不得**再 join |

`highlightCode` 的分割放在 shim 侧是有意的：宿主不知道高亮器吐了几行，
shim 也不知道，但上游的 `.split("\n")` 作用在高亮结果上，两者顺序不能反。

#### 5.49.6 headless 也注入

`--print` 没有帧循环，没有主题。但 `sliceByColumn` / `getLanguageFromPath`
**不需要主题**，在这里和 TUI 里一样正确。因为「没有 TUI」就让 print 模式
的扩展比交互模式严格更弱，是没有理由的。两个渲染 helper 退化成纯文本——
没有主题时这是诚实的答案，不是静默降级。

#### 5.49.7 现状

| 类别 | 数量 |
|---|---|
| 新端口 | `crates/pi-extensions/src/sdk_toolkit.rs`（1 个 trait） |
| 新实现 | `crates/pi-coding-agent/src/extensions/sdk_toolkit.rs`（`HostSdkToolkit`） |
| 新门 | `crates/pi-extensions/tests/sdk_toolkit_bridge.rs`（2 个测试，双向） |
| 新单测 | 4（`HostSdkToolkit`）+ 1（trait object 可用性） |
| 落地导出 | `isFocusable` `sliceByColumn` `getLanguageFromPath` `highlightCode` `renderDiff` |
| PENDING | **16 → 11** |
| 新增依赖 | **0** |

剩下的 11 行是 `pi-agent-core` 整包（`Agent`）、`pi-coding-agent` 的 9 个
session 栈对象、以及 `copyToClipboard`。最后一行和前十个不同类：它不是缺
算法，是一个**终端写副作用**——OSC 52 要写到 stdout，而帧循环的
`terminal.backend_mut()` 不在 toolkit 能碰的地方。下一轮单独处理。

§5.48.3 那张表的 `pi-tui` 2 行和 `rendering / text` 4 行现在应当读作
「5 行已落地、1 行待办」。

| 检查 | 结果 |
|---|---|
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `cargo test -p pi-extensions --offline --locked` | 1293 passed / 0 failed |
| `cargo test -p pi-coding-agent --offline --locked` | 全绿（`cli_tools` 见下） |
| `sdk_corpus_imports` | 2/2 |
| `sdk_toolkit_bridge` | 2/2 |
| clippy（新增 / 修改文件） | 0 warning |

`cli_tools.rs` 的 4 个测试在并行下**非确定性**失败（三次连跑 1 过 1 败 1 过，
`--test-threads=1` 稳定 4/4）。四个测试共用一个 `ModelServer`，与本轮改动
无关，是既有 flake；记在这里以免下一轮误判成回归。

---

### §5.50 P3：`copyToClipboard`，PENDING 11 → 10，渲染/文本组清零

§5.49 留下的最后一行。它和前十个不是一类：不是缺算法，是一个**终端写
副作用**，所以要单独设计一条投递路径。

#### 5.50.1 上游的链条有四步，顺序有意义

```ts
// packages/coding-agent/src/utils/clipboard.ts:46
if (p !== "linux")  native.setText(text)        // 1. 原生剪贴板
for (cmd of commands) runClipboardCommand(cmd)   // 2. 平台工具
if (isRemoteSession() || !copied) emitOsc52(text) // 3. 转义序列
if (!copied) throw new Error("Failed to copy to clipboard")
```

第 3 步的 `||` 是最容易做错的一处：**远程会话下即使平台工具成功了也要发
OSC 52**。SSH 里工具写的是**跑 `pi` 那台机器**的剪贴板，用户看的是另一台，
一次"成功"的复制用户根本看不到。这条写进了
`HostSdkToolkit::copy_to_clipboard` 的注释和一条专门的测试。

#### 5.50.2 整个链条收进**一个** port 方法

没有拆成 `try_platform_tool` / `emit_osc52` 两个方法。拆了就等于把上游的
**顺序**推给每个实现者——而顺序正是这段代码的全部内容。端口上只有
`copy_to_clipboard(&str) -> bool`，链条在 `HostSdkToolkit` 里。

#### 5.50.3 队列里放**文本**，不是成品转义序列

`TuiRegionHost::clipboard_outbox: Arc<Mutex<Vec<String>>>`，帧循环在
`app.take_clipboard_request()` 旁边抽干。放文本而不是序列，有两个理由：

1. 编码发生在**写终端的那一侧**——和鼠标选区复制走的是同一段代码，不是第二份；
2. 上限判定也在那里。`try_osc52_sequence` 抽干时再判一次，所以一个超长
   payload 不会先进队列再被丢弃。

`osc52_fits(text)` 是**算术**不是编码：base64 每 3 字节出 4 字符，所以
长度只看 `text.len()`。这让"要不要提供转义序列"这个决定不用先分配一兆字节
再扔掉。

#### 5.50.4 headless 没有帧循环 → 队列不存在 → 报失败

`--print` 没有终端，`clipboard_outbox` 是 `None`。toolkit 在这种情况下
**不发** OSC 52，于是 `copy_to_clipboard` 在工具也失败时返回 `false`，
shim 抛上游那句 `Failed to copy to clipboard`。

这是有意的：把文本塞进一个永远没人读的队列，然后 resolve 成"复制成功"，
是这一整轮里最容易写出来的静默谎言。

#### 5.50.5 唯一 async 的 `host_sdk_*`

`host_sdk_copy_to_clipboard` 返回 Promise，走 `Async(...)` +
`tokio::task::spawn_blocking`。理由是具体的：`wl-copy` 撞上死掉的 X 连接会
挂满自己的超时（上游给 5 秒），同步化等于把这 5 秒交给 JavaScript 线程——
也就是唯一负责让 TUI 继续画的那条线程。

`run_with_stdin` 的超时是安全的：剪贴板工具读完 stdin 就退出，不会留下
需要 drain 的输出管道；写侧丢在 helper 线程上，被 kill 的子进程关掉读端，
helper 以 `EPIPE` 结束而不是挂住。三条测试钉住：正常/非零/不存在、
`sleep 30` 必须在超时内返回、1 MiB 载荷（超出 OS 管道缓冲）必须成功。

#### 5.50.6 `remote_session` 是测试缝，不是配置

`is_remote_session()` 读三个环境变量（`SSH_CONNECTION` / `SSH_CLIENT` /
`MOSH_CONNECTION`）。测试若依赖它们，就会在"跑测试的机器有没有 ssh 祖先"
上决定绿红——那是一种没有意义的绿。所以 toolkit 上有一个
`Option<bool>` 覆盖，生产路径读环境，测试注入。

#### 5.50.7 现状

| 类别 | 数量 |
|---|---|
| 新增导出 | `copyToClipboard`（PENDING 16 → **10**） |
| 新增能力 | `pi_tui::try_osc52_sequence` / `osc52_fits` / `MAX_OSC52_ENCODED_LENGTH` |
| 新增能力 | `ClipboardWriter` / `SystemClipboardWriter` / `is_remote_session` / `run_with_stdin` |
| 新增槽 | `TuiRegionHost::clipboard_outbox`（与 `theme` 同形） |
| 新单测 | 5（clipboard 写入三态 + 超时 + 1 MiB）+ 2（`osc52_fits` 与有界形式一致）+ 1（帧循环抽干）+ 5（toolkit 剪贴板链） |
| 桥接门 | `sdk_toolkit_bridge` 扩到 5 个导出，`copyToClipboard` 走 async 探针 |
| 新增依赖 | **0** |

PENDING 剩下的 10 行是 `pi-agent-core` 整包（`Agent`）+ `pi-coding-agent`
的 9 个 session 栈对象（`AgentSession` `createAgentSession` `SessionManager`
`SettingsManager` `ModelRegistry` `DefaultResourceLoader`
`DefaultPackageManager` `createExtensionRuntime` `buildSessionContext`）。
这 10 行是同一件事的两面：**会话栈整个不在扩展宿主里**。

| 检查 | 结果 |
|---|---|
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `cargo test -p pi-tui --offline --locked` | 2184 passed / 0 failed |
| `cargo test -p pi-extensions --offline --locked` | 1293 passed / 0 failed |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | 1202 passed / 0 failed |
| `sdk_corpus_imports` | 2/2 |
| `sdk_toolkit_bridge` | 2/2 |
| clippy（本轮文件） | 0 warning |

`pi-coding-agent` 这次用 `--test-threads=1` 跑：§5.49 记下的 `cli_tools`
并行 flake 还在，单线程下稳定 1202/1202。

### §5.51 输入保真：原始字节穿过 `RegionProxy` 到 JS `handleInput`

这一轮处理的是上一轮分析里排在第一位的缺口：**UI 层的输入保真**。上一轮
只写了字节解码器（`pi-tui/src/terminal/input_decoder.rs`）但没接线；这一轮把
字节从 `App` 一路送到 JS 组件的 `handleInput(data)`。

#### 5.51.1 根因不是"少传一个字段"，是字节在更早的地方就没了

```
终端 → crossterm::event::read() → CtKeyEvent → From<CtKeyEvent> for InputEvent → App
                                     ↑ 原始字节在这里被消费并丢弃
```

`ui_bridge.rs` 的 `key_to_input_data(key)` 是从**解码后的 `Key` 反推**字节，
这条回路不可能无损：

| 终端发的 | 解码成 | 反推回去 |
|---|---|---|
| `ESC [ 97;1:1u`（按下 a） | `Char('a')` | `a` |
| `ESC [ 97;1:3u`（松开 a） | `Char('a')` | `a` |
| `CSI D`（←） | `KeyCode::Left` | `ESC [ D` |
| `CSI 1;5D`（Ctrl+←） | `KeyCode::Left` | `ESC [ D` |

上游 `tui.ts:120` 是 `handleInput?(data: string)`，扩展拿到的就是序列本身。
`isKeyRelease(data)`（`packages/tui/src/keys.ts:527`）判断的是 `data.includes(":3u")`——
反推回去的字符串里根本没有 `:3u`，所以**每一次松开事件都被判成按下**。
上游示例扩展 `space-invaders.ts` 整个拖拽循环挂在这个谓词上。

#### 5.51.2 端口设计：`handle_input_with_raw`，默认转发而不是默认忽略

`crates/pi-tui/src/component.rs`：

```rust
fn handle_input_with_raw(&mut self, key: Key, raw: Option<&str>) -> bool {
    let _ = raw;
    self.handle_input(key)
}
```

新方法而不是改 `handle_input` 的签名：仓库里已有约 40 个组件实现
`Component`，改签名要全部改一遍，且它们**只关心和弦**（`Esc` / `Ctrl+C` /
方向键），给它们一个用不上的参数是纯噪音。默认实现转发，所以它们一行不改
就继续工作——而 `RegionProxy` 因为需要字节，单独覆写。

`raw: Option<&str>` 而不是 `String`：`None` 的含义是**"宿主没拿到字节"**
（测试合成的键、重放的绑定），不是"legacy 编码"。让组件自己去猜等于让它对
一个没人发过的字符串回答 `isKeyRelease`。这一点单独有一条测试。

链路：

```
App::step_key_at_with_raw(key, raw, now)     ← 新增入口，step_key_at 转调它并传 None
  → ExtensionUi::handle_overlay_input(key, raw)
  → ExtensionUi::handle_editor_input(key, raw)
    → Component::handle_input_with_raw(key, raw)
      → RegionProxy::handle_input_with_raw   （pi-coding-agent）
        → pending_keys.push(input_data_for(key, raw))
```

`App::step`（`InputEvent` 版本）同样拆出 `step_with_raw` / `step_inner`，
因为 overlay 的键盘优先级在 `step` 里也有一份。

#### 5.51.3 `input_data_for` 把"有字节"和"猜字节"分开成可测的纯函数

```rust
fn input_data_for(key: Key, raw: Option<&str>) -> String {
    match raw {
        Some(bytes) => bytes.to_string(),
        None => key_to_input_data(key),
    }
}
```

没有把这个 `match` 内联进 `RegionProxy::handle_input_with_raw`，因为
`RegionProxy` 的构造要 QuickJS 句柄，单测里建不起来；提成自由函数后，
"有字节时用字节 / 没字节时退回 legacy"这条决策可以脱离运行时验证。

`raw` 存在时**无条件优先**。反推不是等价实现，是有损 fallback——只在宿主
真的没有字节时用，比丢掉键强，但绝不能盖过真字节。

#### 5.51.4 测试：证明这条链路真的有牙

三条，层级递进：

1. `pi-tui/src/components/extension_ui.rs` 单元级——`Probe` 组件改成实现
   `handle_input_with_raw`，记录 `(Key, Option<String>)`，覆盖 overlay 与
   editor 两个区域，外加一条"`None` 就是 `None`"的断言
2. `pi-coding-agent/src/extensions/ui_bridge.rs` 单元级——kitty 松开/按下、
   Ctrl+← / ←、`None` 时的退回编码
3. `pi-coding-agent/tests/extension_ui.rs` 端到端——真 JS 扩展，
   `setEditorComponent` 的 `handleInput` 内联上游的 `isKeyRelease` 谓词，
   断言 JS 侧收到 `data == "\x1b[97;1:3u"` 且 `release === true`

第 3 条做过一次反向验证：把 `input_data_for` 改成忽略 `raw`，测试立刻红在
`left: String("a") / right: "\u{1b}[97;1:1u"`。改回来即绿——说明这条断言
测的是"字节有没有过桥"，不是"测试能不能跑"。

#### 5.51.5 诚实边界：**生产路径的保真度还没有变**

解码器（§5.50 之前那一轮写的）和这一轮的链路都已就绪，但
`interactive_loop.rs:598-599` 仍然：

```rust
if ct_event::poll(poll_interval)? {
    for event in drain_ready_events(ct_event::poll, ct_event::read)? {
```

也就是说真实按键到达 `App` 时仍然只有 `Key`、`raw` 恒为 `None`，
`input_data_for` 走的是退回分支。**这一轮修的是"字节一旦存在就不会被丢
掉"，不是"字节已经存在"。** 下一步是切驱动读 stdin，把 `InputDecoder`
接进帧循环，风险与验证方式：

- `resize`（SIGWINCH）、mouse capture enable、kitty 键盘握手要重新接
- 必须用 `scripts/pty_capture.py` + `scripts/pty_scenarios/input-surface.json`
  在 pty 里跑真实字节流验证，不能只靠单元测试

| 检查 | 结果 |
|---|---|
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `cargo test -p pi-tui --offline --locked` | 2200 passed / 0 failed |
| `cargo test -p pi-extensions --offline --locked` | 全绿 |
| `cargo test -p pi-coding-agent --offline --locked --test extension_ui` | 12 passed / 0 failed |
| clippy（本轮文件） | 0 warning |

新增依赖 **0**。`cargo clean -p pi-tui` 之外还剪掉了 `target/debug/deps` 里
2795 个同 crate 的旧 hash 产物（4.20 GB）——磁盘只剩 180 MiB 时链接器
开始报 `No space left on device`，这是唯一的腾挪手段，不影响产物正确性。

### §5.52 `WebAssembly`：语料第一大 web 全局缺口，172 处引用

上一轮的分析把 `WebAssembly` 排第一，理由是实测数字而不是印象：
`scripts/extension_ecosystem_coverage.py` 在 15,107 个语料文件上量到的
web 全局缺口里，`WebAssembly` **172 处**，第二名 `MessageChannel` 48、
第三名 `CryptoKey` 20。`wasmtime 22` 早就在树里（`pi-server` 同用），
所以这一档没有"拿不到库"的问题，是纯粹的接线与形状问题。

语料里的真实消费者是两个生产包，不是玩具：

| 包 | 用法 | 探测点 |
| --- | --- | --- |
| `@shikijs/engine-oniguruma` | 语法高亮的 WASM 正则引擎 | `typeof WebAssembly.instantiateStreaming === "function"`、`instance instanceof WebAssembly.Module` |
| `web-tree-sitter` | WASM 解析器 | `binary instanceof WebAssembly.Module`、`new WebAssembly.Module(new Uint8Array(bytes))`、`WebAssembly.Module.customSections` |

#### 5.52.1 先量形状：探针纠正了本轮自己的六处假设

`tests/fixtures/webassembly_probe.mjs` 在 node v24.16.0 上跑，断言全部是
**形状**而不是值（`add(2,3) === 5` 记成布尔，`Module` 记成 toStringTag
和原型链），这样宿主侧不可能因为数值对不上而假失败。写探针时按 spec
猜的地方，node 全部给了别的答案：

1. **`WebAssembly.Module.prototype` 没有 `byteLength`。** 不是访问器，是
   属性根本不存在——`Object.getOwnPropertyDescriptor` 返回 `undefined`。
2. **原型链是 `Module → AbstractModuleSource → Object`。** `AbstractModuleSource`
   是 spec 里两种 BufferSource-or-Module 形状的共享基类。
3. **`Module` 和三个错误类不是 `Function.prototype` 基的**（V8 的构造
   细节），而 `Instance` 和四个自由函数是。
4. **`WebAssembly.Function` 在 node 里不存在**（JS-BigInt 集成还是提案），
   所以正确答案是 `typeof === "undefined"`。这条是**必须不实现**的：
   `web-tree-sitter` 用 `typeof WebAssembly.Function === "function"` 选
   路径，装上它会让扩展走进本宿主没有实现的那条分支。
5. **导入缺失分两种：缺 import *module* 是 `TypeError`，缺 import *member*
   是 `LinkError`。** 合成一种会让消费者写的
   `catch (e) { if (e instanceof WebAssembly.LinkError) }` 在真正该走的
   分支上不走。
6. **导出函数是真正的 `Function.prototype` 函数，`name` 是导出*索引***
   （`"0"` 而不是 `"add"`），`toString()` 是
   `function 0() { [native code] }`。Emscripten 的 `getCFunc` 就是正则
   匹配这串字面量的。

第 3 条试过对齐：把构造器的 `[[Prototype]]` 换成一个 null 原型对象确实
能让 `Object.getPrototypeOf(WebAssembly.Module) === Function.prototype`
变成 `false`，但同一个操作让这些类**不可构造**（本引擎报
`not a constructor`）。所以这一条进 `ACCEPTED` 表记录分歧，理由写明
"试过对齐，代价是更严重的错"，而不是留在代码里假装对齐。

#### 5.52.2 `Store` 是 `!Send`，所以引擎有自己的线程

wasmtime 的 `Store` 持有 `UnsafeCell` 和线程局部 VM 记账，是 `!Send`；
而宿主的 `Inner` 必须 `Send + Sync`，因为每个 `host_node_call` 闭包都
捕获了它的一份 clone。两者放进同一个值里无解，用 `unsafe impl Send`
撒谎是未定义行为。所以：

- `src/webassembly.rs` 的 `WasmState` 只活在它自己的线程上；
- `WasmHandle` 是两条 `mpsc` 通道，`Inner` 存的是这个；
- 线程在最后一个 `Sender` drop 后 `recv` 返回 `Err` 而退出，`Store`
  随之 drop——和 `http_server` / `net_tcp` 对文件描述符的保证同构。

这个线程同时也是**导入回调桥的前置条件**（§5.52.5），不是桥本身。

#### 5.52.3 落地了什么

Rust 侧 `src/webassembly.rs`（约 900 行 + 13 个单测）：

| op | 对应 |
| --- | --- |
| `wasm.validate` | `WebAssembly.validate` |
| `wasm.compile` | `WebAssembly.compile` / `new Module` |
| `wasm.module.exports` / `.imports` / `.customSections` | `Module.exports` / `.imports` / `.customSections` |
| `wasm.module.meta` | 导出索引与 arity（预lude 建可调用对象要） |
| `wasm.instantiate` | `instantiate` / `new Instance` |
| `wasm.instance.exports` | 实例导出清单 |
| `wasm.call` | 调用导出函数 |
| `wasm.global.new` / `.get` / `.set` | `new Global` 与 `value` 读写 |
| `wasm.memory.new` | **具名拒绝**，见 §5.52.4 |

JS 侧 `runtime/prelude.mjs` 的 `installWebAssembly`：命名空间、三个错误类、
`Module` / `Instance` / `Global` 构造器与原型、`Symbol.toStringTag`、导出可
调用对象、`compile` / `compileStreaming` / `instantiate` /
`instantiateStreaming` / `validate`。

三处形状是照着探针而不是照着直觉写的：

- **导出函数是普通 JS 函数**，`name` 重写成 `String(index)`、`length`
  重写成 wasm arity、`toString` 返回 `function N() { [native code] }`。
  `Function.prototype` 基是必须的，用 Proxy 或 bound wrapper 都会让
  `Object.getPrototypeOf(fn) === Function.prototype` 变 false。
- **`instance.exports` 是 null 原型对象。** `exports.toString` 和
  `exports.hasOwnProperty` 是消费者探测未知导出的两种方式，
  `Object.prototype` 支撑的对象会让两者都答"是函数"和"true"。
- **四个自由函数不是 `async function`。** `async function` 挂在
  `AsyncFunction.prototype` 上（proto 检查变 false），而且
  `async function f(a, b)` 的 `length` 是 2，node 这四个都是 1。
  `Function.length` 是消费者在调用前读的元数。
- **错误类显式写了 `constructor(message)`**，否则 `length` 是 0 而不是 1。
- **`instantiate(module, imports)` 返回裸 `Instance`**，不是
  `{ module, instance }`；返回错了是**静默**的——结果对象的 `.exports`
  是 undefined。`instantiate(bytes, imports)` 才返回二元组。

参数强制转换在 Rust 侧做而不是预lude，因为规则是 wasm 的、预lude 看不到
声明的参数类型：浮点向零截断、非数值是 0、缺参是 0、多余参数丢弃、
`i64` 走十进制**字符串**过桥（JSON number 在 2^53 以上丢精度，而探针
钉的就是 `typeof exports.big() === "bigint"` 对 2^53+1）。

#### 5.52.4 两个成员是"具名不做"，不是"假装做了"

| 成员 | 语料引用 | 为什么不能做 |
| --- | --- | --- |
| `Memory` | 8 | `memory.buffer` 必须和 wasm 侧读到的是**同一块内存**。Emscripten 持一个 `Uint8Array` 逐字节写，wasm 之后才读，中间没有宿主调用。node 里 `ArrayBuffer` 和线性内存是同一块分配；跨 op 边界做不到，拷贝多少都保不住不变式。 |
| `Table` | 6 | 槽位装的是 **wasm 函数对象**，`table.get(i)` 必须交回实例导出时那个**同一个** JS callable。wasmtime 的 `Val::FuncRef` 不带能映射回去的 handle，于是每次 `get` 都会产生一个新的函数对象，破坏 Emscripten 间接调用路径依赖的 `if (fn) fn(...)`。 |

两者的选择是**不发布**，不是发布一个会错的：`typeof WebAssembly.Memory`
为 false 时消费者走它的 JS 正则回退分支，那个分支是能用的；发布一个
`new Uint8Array(memory.buffer)[0] = 1` 看起来成功、实际不生效的 `Memory`
比没有更糟。`ACCEPTED` 表里有 10 行记录这两个缺席，测试双向校验。

#### 5.52.5 导入回调：仍然是缺口，原因已定位到架构层

wasm 的函数导入要在 `Func::call` 内部被调用，那时运行在引擎线程上；
JS 只在持有 rquickjs context 的线程上可达，而那条线程正阻塞在
`WasmHandle::call` 的 `send` 上。rquickjs-core 的 `Context::with` 取的是
**不可重入**的锁，没有重入路径。

所以：一个**声明了函数导入**的模块可以被实例化（缺失检查照常做，
`TypeError` / `LinkError` 的区分也照 node），但一旦调用到那个导入，
会以 `__pi_unresolved_import__: env.boom` 的形式 trap。这是**响亮的、
具名的失败**，不是一个错答案。

修它需要的是：把 wasm 调用改成 JS 侧驱动的两段式——`call_begin` /
`poll` / `reply` 三个非阻塞 op，prelude 里跑一个循环，在 wasm 线程请求
回调时由 JS 线程代为执行。§5.52.2 的引擎线程是这件事的前置，已经就位。
在那之前，`@shikijs/engine-oniguruma` 这类带 Emscripten import 的模块
仍然起不来。

#### 5.52.6 门禁

`tests/webassembly.rs` 三个测试：fixture 逐叶差分（含 `ACCEPTED` 双向
校验）、两个真实包的特征探测、缺席成员是缺席而不是抛异常。
`tests/host_globals.rs` 的 `PENDING` 把 `WebAssembly` 移到 `LANDED`。

#### 5.52.7 覆盖率脚本的数字为什么没动（这一条比数字本身重要）

跑完 `scripts/extension_ecosystem_coverage.py` 之后：

| 口径 | 变化 |
| --- | --- |
| `node has, host does not` 的第一位 | **172 `WebAssembly` 消失**，新的第一位是 48 `MessageChannel` |
| `absent from the host` | 18 → **17** |
| `plan list (64)` | 21183/21423 → **21355/21423**（+172） |
| `web globals` 比率 | **17260/17360，纹丝不动** |

最后一行是重点，而且是**正确的**。`scripts/node_globals_v24.json` 是
node 自己的 globals 探针跑出来的，它把 `WebAssembly` 归在
`ecmascript`（67 个语言内建）而不是 `node`（135 个平台全局）里，而
`web globals` 那一档的分母**只统计平台名**（`platform = [n for n in
candidates if n not in ecmascript_names]`）。所以那 172 处引用从一开始
就不在 17360 的分母里。

也就是说：**99.2% 的 combined 数字从来没有算过 WebAssembly。** 这一轮
动的是"node 有、宿主没有"那张可执行的排序表，不是那个好看的比率——
而那张表的第一位本来就是真正该修的地方。脚本头部注释里"the vm split
files it under language"那句话说的就是这件事。

`scripts/host_globals_snapshot.json` 是录制文件，本轮只并入本轮新增的
两个名字（`WebAssembly` 与 `__pi_error_constructors`）。重跑
`cargo run -p pi-extensions --example host_globals` 还会多出
`__pi_ui_interactive`，那是别的 session 在飞的改动，不该被烘进录制快照
里——否则这个数字会依赖一棵还没进树的代码。

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked --no-fail-fast` | **1309 passed / 0 failed** |
| `cargo test -p pi-extensions --offline --locked --test webassembly` | 3 passed / 0 failed |
| `cargo test -p pi-extensions --offline --locked --test host_globals` | 2 passed / 0 failed |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `cargo clippy -p pi-extensions --offline --locked --all-targets`（本轮文件） | 0 warning |

一次全量跑里 `net_tcp::node_net_tcp_matches_node_on_every_recorded_case`
偶发失败过一次；单独跑与之后两轮全量都通过，端口是 `0` 由 OS 分配，
与本轮改动无关（`node:net` 的五个 host import 走的门和能力都没动）。

新增依赖 **0**（`wasmtime 22` 已在树里）。

### §5.53 导入回调桥：wasm 回调 JS，驱动循环搬到 JS 侧

§5.52 落地时，`WebAssembly` 的函数导入是**声明即 trap**：
`linker.func_new` 绑的闭包直接返回 `UNRESOLVED_IMPORT_TRAP`，
理由写进模块文档——「wasm 导入要在 `Func::call` 内被调用（引擎线程上），
JS 只在持有 rquickjs context 的线程上可达，`Context::with` 取不可重入锁，
native op 内回调 JS 会死锁」。

那句话是对的，但结论下早了：**不可重入的是锁，不是 op**。把驱动循环
从 Rust 搬到 JS，三段式就成立。

#### 5.53.1 为什么必须是「Rust 跑、JS 等、JS 答、Rust 续」

三个线程事实同时成立，且互相锁死：

| 谁 | 在哪 | 被什么占着 |
| --- | --- | --- |
| 引擎线程 | `pi-wasm` | `Func::call` 内部，import 闭包里 |
| JS 线程 | 发起调用的那个 | `__pi_node_call` 的 native 帧（`Context::with` 持锁） |
| 导入函数 | JS 线程的 `Map` 里 | 只有 JS 线程能看见 |

引擎线程等 JS 答，JS 线程在 native 帧里等引擎线程答。所以**任何一个
Rust op 都不能在栈上跨越回调**。唯一可行的顺序是：

```
wasm.call.begin   入队即返回 token，引擎线程继续跑 Func::call
wasm.call.poll    直接读共享 Arc<Mailbox>，阻塞等（唯一会等的 op）
wasm.call.reply   写 mailbox + notify_one
```

prelude 侧的循环：

```js
const token = begin(...)
for (;;) {
  const step = poll(token)
  if (step.kind === "done") return decode(step.result)
  if (step.kind === "failed") throw ...
  reply(token, step.id, callTheImport(step))   // 栈上无 native 帧
}
```

`callTheImport` 是纯 JS 调用，栈下没有任何 native 帧——这是它在这里
合法、在 `wasm.call` 单 op 里非法的全部差别。

关键实现约束：**`poll` 和 `reply` 不经引擎线程的 mpsc**。引擎线程整个
调用期间都停在 import 闭包里，往它队列里塞东西等于等一个正在等你的
消费者。mailbox 因此是 `Arc<Mutex<…>> + Condvar`，两边共享。

#### 5.53.2 三处踩坑，每一处都是先写错测试才发现的

**一、token 生命周期是竞态，不是顺序问题。**
第一版在引擎线程跑完 `begin` 之后立刻把 token 从注册表摘掉，理由是
"调用结束了没人会再等这个 mailbox"。结果 `webassembly_matches_node_on_every_recorded_case`
当场挂掉，报 `this call has already finished; its token is dead`：
**无导入的调用瞬间完成，引擎线程在 JS 侧第一次 `poll` 之前就摘了**。
改成：`Done` 被 `poll` 读走的**那一刻**才摘，注册表在 `begin` 开头清扫
所有 `is_settled()` 的条目（宿主超时掐断的情况）。

**二、wasmtime 22 给 import 闭包的 `results` 切片是未初始化的。**
写完桥之后 `answerIsUsed` 断言拿到 `0` 而不是 `21`，加诊断打印：

```
DIAG import params=[I32(7)] results_len=1 types=[(ref null nofunc)]
DIAG returned answer=21
DIAG after decode [I32(0)]
```

`types` 是从**槽当前值**读的 `Val::ty`，而未初始化的槽读回来是
`ref null nofunc`。`decode_results` 于是把 i32 的答案塞进了一个引用类型的
槽，模块读到的是垃圾，而且**完全静默**。正确来源只有一个：模块 import
类型里声明的 `FuncType::results()`，在 `func_new` 之前取出来 move 进闭包。
`decode_results` 因此改成显式收 `types: &[ValType]`，并在文档里写明原因。

**三、node 调用 import 时 `this` 是 `undefined`，不是 import module。**
`fn.apply(module, args)` 是最自然的写法，也是错的。node v24.16.0 实测
`this === undefined`。改成 detached 调用
（`fn(...args)`），fixture 记成 `receiverIsUndefined`。
Emscripten 生成的 import 依赖这个 `undefined` 是缺席的。

#### 5.53.3 抛错的 import 传播它自己的错误

实测：`boom() { throw new TypeError("threw on purpose") }` 在 node 上
出来是 `TypeError`，`e instanceof WebAssembly.RuntimeError === false`。

这一条影响架构选择：**错误类名不需要跨边界**。导入函数是 prelude 调用的，
错误对象就在 prelude 手里。所以 `reply` 只带一个 `ok: false`，prelude 把
catch 到的对象按 token 存下来，等 `poll` 报 `failed` 时**重抛它自己**。
Rust 侧完全不需要 `WasmError` 序列化，也不需要给 `NodeError.js_error_name`
的白名单开口子。

Emscripten 的 `abort()` 导入就是抛异常，所以这是桥的**正常路径**而不是
边角情况——把它包成 `RuntimeError` 会破坏每一个在 catch 里检查自己错误
类型的消费者。

#### 5.53.4 已知边界：`(start)` 函数调导入

`(start)` 函数在 `instantiate` 阶段跑导入。此时**没有驱动循环**——
`instantiate` 是同步 op，JS 侧拿不到 token。引擎线程会 park 在一个永远
不会来的 reply 上。

选 trap 而不是别的：park 是把分歧变成挂死，trap 至少是响的失败。
`UNRESOLVED_IMPORT_TRAP` 在导入闭包里 `mailbox` 为 `None` 时返回，
进 `ACCEPTED` 表，路径 `/importCallbacks/startFunctionCallingAnImport`，
理由写明"instantiate 是同步的，没有驱动在循环应答"。

#### 5.53.5 fixture 扩到能区分「链接成功」和「回调真的跑了」

`IMPORTS_BOOM`（只 import 不 export）**测不出回调**。它没有调用点，
所以"把导入解析成 trap stub"的宿主和"真的回调了"的宿主在它上面记录
完全一样。加了 `CALLS_BOOM`：

```wat
(module
  (import "env" "boom" (func (param i32) (result i32)))
  (func (export "go") (param i32) (result i32) local.get 0 call 0))
```

手写字节（`call 0` 是导入索引 0，本地函数是 1），无构建步骤、无二进制
blob。fixture 新增 `importCallbacks` 5 个叶子，逐叶差分。

#### 5.53.6 门禁

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked --no-fail-fast` | **1319 passed / 0 failed**（lib 747 + 集成） |
| `cargo test -p pi-extensions --test webassembly` | 6 passed / 0 failed（原 3 + 新 3） |
| `cargo test -p pi-extensions --lib webassembly` | 20 passed（原 13 + 新 7） |
| `cargo test -p pi-extensions --test host_globals` | 2 passed / 0 failed |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `cargo clippy -p pi-extensions --all-targets --offline --locked`（本轮文件） | 0 warning |

lib 层新增 7 个 mailbox 单测，因为桥的排序规则从外面看不见：先到的
reply 不丢、回调按序且 `Done` 在最后、超时是 `pending` 而不是答案、
`finish` 之前不算 settled、**poison 过的锁不拖累后续调用**、
`decode_results` 按声明类型写而不是按槽内容、短答案留零。

覆盖率数字与 §5.52.7 解释一致，**不动**：`WebAssembly` 从来不在
`web globals` 的分母里（node 自己的探针把它归 `ecmascript`），
这一轮动的是那张"node 有、宿主没有"的排序表——172 处引用已经在 §5.52
清零，本轮把表里的 `WebAssembly` 那一行从"能链接"变成"能回调"。

新增依赖 **0**。

### 5.54 第四十四轮：会话级 `pi.*` 八个方法接线闭环 + 真实装机语料的差距实测（2026-10-04）

#### 5.54.1 本轮补的最后一格：交互循环的 apply + republish

上一轮落了端口（`crates/pi-extensions/src/session_state.rs`）、shim 的八个方法、
`AgentState.active_tools` 与 `SessionBridge`，但**没有人调用 `drain`**——桥的两半
都在，队列无人读，扩展写的 `setActiveTools` 会永远排着。本轮补上。

`SessionBridge::drain(apply, snapshot)` 的双闭包签名**编译不过**，改成两个普通方法：

```rust
pub fn take_batch(&mut self) -> Vec<SessionOp>   // 取本帧排队的全部变更
pub fn publish(&self, snapshot: SessionSnapshot) // 回填会话真实状态
```

问题：调用方（`interactive_loop.rs`）在 async 帧里已经持有 `&mut App` 与
`&Agent`，把它折进闭包意味着 future 捕获这两个借用，而 `FnMut` 不允许引用逃逸
出闭体（E0507）。示例：把整帧工作交给 `drain(|batch| async { … })` 会在
`apply_thinking_level(&mut app, …)` 处报 "captured variable cannot escape
`FnMut` closure body"。

解法：`take_batch` / `publish` 是同步方法，在**已经拿到那些借用的那一帧里**
顺序调用。代价是"先排空、再回填"的顺序保证从类型上移到调用点——而调用点是
唯一能看到它的地方。

`interactive_loop.rs` 的落点与既有节奏一致：紧跟 `region_pump.pump` 之后
（`ctx.ui` 变更与 `pi.*` 变更都是"只能在帧间落地的会话写入"），且 `tool_infos` /
`command_infos` 每帧取一次而不是在 `publish` 里两次进 host 锁。

`switch_session_model` 有两个与上游不同的判断，都是有意的：

| 上游 | 本轮 | 理由 |
|---|---|---|
| `await this.setModel(model)` 直接吃扩展给的对象 | 按 `(provider, id)` 查目录 | 扩展控制 `contextWindow` / `maxTokens` / `api`；伪造的 `contextWindow` 会让状态栏的压缩计量错到会话结束。查表意味着扩展只能选用户本来就能选的模型 |
| `!hasConfiguredAuth(provider)` → `false` | `router.require(&target).is_err()` → `false` | 同一个可达性问题，`login.rs` 已经在问它；`require` 还区分"无凭据"与"无此 provider"，两者上游都答 `false` |

#### 5.54.2 修 `registered_tool_infos()` 的两个编译错

`ExtensionRegistry` 有 `entries` **字段**但没有 `entries()` **方法**；已有的是
`extensions()`。`tool_pairs()` 产出 `(String, String)`，所以 owner 表的键必须是
`String` 而不是 `&str`（`HashMap<&str, _>` 无法从 owned 迭代器 `collect`）。

补 `registered_command_infos()`（与 tool 对称）。它**不走 shim**：
`pi.getCommands()` 必须报告**谁**注册了每条命令，而 shim 的 `_pi.commands`
map 没有 owner——只有 `host_register_command` 有，因为那一刻 host 知道正在加载
哪个扩展。走 registration log 同时是同步的，帧循环里不必进 isolate。
空 description 映射成 `None` 而非 `""`：shim 把缺失的 description 归一化成
`""`（`prelude.mjs:2890`），而上游 `SlashCommandInfo.description` 是可选的。

#### 5.54.3 差距实测：真实装机语料，不是 79 个示例

前 43 轮的度量基线是 `packages/coding-agent/examples/extensions` 的 **79 个示例**。
本轮改用 `~/.pi/agent/npm/node_modules`（299 包），并按 §5.48 的教训收窄到
**手写源码**（排除 `dist/` / `build/` / `lib/` / `*.min.js` / `doom.wasm`），
否则 bundle 的局部变量会污染 `ctx.*` 的统计。

| 口径 | 示例语料 (79) | 装机语料 (299 包 / 294 手写文件) |
|---|---|---|
| 扫到的文件 | 86 | 12k+（含 dist），**294 手写** |
| `pi.*` 缺口 | 1（`setLabel`） | **13** |
| `ctx.ui.*` 缺口 | 0 | **1**（`onTerminalInput`，6 文件） |
| `ctx.*` 缺口 | 10 | **22** |
| 被缺口触及的包 | — | **16** |
| 被缺口触及的文件 | 36 / 86 | **91 / 294** |

**最重要的三个发现**：

1. **`ctx.hasUI` / `ctx.cwd` / `ctx.model` / `ctx.sessionManager` / `ctx.modelRegistry`
   在示例语料里就被判为"缺"，在装机语料里是缺口前五名（38/37/28/34/30 文件）。**
   示例语料把这些排在"低频"，是因为示例很少真的去读它们；装机语料里
   每个 plan-mode / codegraph / reflect 类扩展的第一行就在读。
   **结论：按示例语料排优先级会系统性低估会话面。**

2. **`ctx.waitForIdle` 在装机语料里出现（3 文件 / 4 包）**，`ctx.newSession`、
   `ctx.compact`、`ctx.getContextUsage` 同理。这些属于会话栈，
   上一轮排序把它们放在"优先级 7 / 成本高"——装机语料证明它们的
   触及面比排序假设的大。

3. **组件协议层是比 API 面更大的洞。** 按包计：

| 特性 | 触及的包数 | 宿主现状 |
|---|---|---|
| `invalidate()` | 5+ | shim 全部 `invalidate() {}` 空实现（`prelude.mjs:4519` 起 12 处） |
| `requestRender()` | 5+ | `tuiStub.requestRender = () => {}`（`:2425`） |
| `renderCall` / `renderResult` | 6+ | `ToolDefinition` **无此字段**（`pi-protocol/src/tool.rs:22-34`） |
| `prepareArguments` | 5+ | 同上 |
| `executionMode` | 4+ | 只在 `sdk_agent.rs` 读，定义侧缺 |
| `overlayOptions` | 5+ | shim **只读静态字段**（`:2378-2382`），函数形式静默落 null |
| `Marked` | 3 | shim 无 |
| `handleMouse` | 1 | 透传缺失 |

`invalidate` 空实现是最严重的一个：扩展的组件**能注册、能渲染**，但它调
`invalidate()` 通知宿主重画时什么也不会发生。一个自己计时的组件（spinner、
进度条、动画）会停在第一帧，而**表面上一切正常**——这是"沉默失败"，
比 `TypeError` 难查一个数量级。

`overlayOptions` 函数形式同理：`opts.overlayOptions` 是对象时正常，
是函数（上游支持的 lazy 形式）时 `typeof overlayOptions.width === "number"`
恒假，width / maxHeight / anchor 全部落 null，overlay 静默用默认值打开。

#### 5.54.4 下一轮优先级（按装机语料的触及面重排）

| 序 | 项 | 触及包数 | 成本 | 失败模式 |
|---|---|---|---|---|
| 1 | `invalidate` / `requestRender` 真透传 | 5+ | 中 | **沉默**：组件停在第一帧 |
| 2 | `ToolDefinition` 补 `renderCall`/`renderResult`/`prepareArguments`/`executionMode` | 6+ | 中高 | 工具退化为默认渲染，扩展的自定义 UI 不出现 |
| 3 | `ctx` 会话面：`hasUI`/`cwd`/`model`/`sessionManager`/`modelRegistry` + `waitForIdle`/`newSession`/`compact`/`getContextUsage` | 16 | 高 | `TypeError` 硬崩，整包不可用 |
| 4 | `overlayOptions` 函数形式 | 5+ | 低 | 静默落 null |
| 5 | `STABLE_API` 加实现校验（96 项声明，声明≠实现） | — | 低 | 虚假信心 |
| 6 | `ctx.ui.onTerminalInput` | 1（6 文件） | 中 | 键入捕获失效 |
| 7 | `Marked` | 3 | 中 | markdown 渲染降级 |
| 8 | `pi.setLabel` | 1 | 低 | 标签写入丢失 |

#### 5.54.5 门禁

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked --no-fail-fast` | **全绿**（lib 759 + 全部集成，0 failed） |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | **全绿**（lib 777 + 全部集成，0 failed） |
| `cargo test -p pi-coding-agent --lib extensions::session_bridge` | 11 passed / 0 failed |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `rustfmt --edition 2021`（本轮 6 个文件） | 已跑 |

修 `drain_republishes_over_an_optimistic_write_the_session_refused` 的中途回归：
批量替换把该测试里"循环取出并拒绝"改成了 `assert!(take_batch().is_empty())`，
而这个测试的语义**恰恰是队列非空**。已改回并加注释说明为什么这里必须非空。

### 5.55 第四十五轮：组件 `invalidate()` 透传 + 装机语料度量的一处自我更正（2026-10-04）

#### 5.55.1 先更正 §5.54 的一个错误结论

§5.54 写 `invalidate()` 是"通知重画"，这是错的。读上游源码后的准确语义是：

| | 上游 | 含义 |
|---|---|---|
| `Component.invalidate()` | `packages/tui/src/tui.ts:873-876` | 遍历**当时已挂载**的 root 与 overlay，让每个组件丢弃自己的缓存 |
| `Tui.requestRender(force?)` | `packages/tui/src/tui.ts:952-961` | 请求重绘，排程到 `process.nextTick` |

`invalidate()` 的唯一真实触发点是终端 cell 尺寸变化（`tui.ts:1135`）。所以
`tuiStub.requestRender = () => {}`（`prelude.mjs:2425`）**不是缺口**：宿主每帧
无条件重绘，`requestRender` 在这里没有可买的东西，`pi-background-tasks` 转发
`invalidate → tui.requestRender()` 的效果由帧循环天然提供。

真正的缺口只有一个，而且比 §5.54 描述的更窄：宿主每帧调 `component.render(width)`，
但**组件自己缓存的渲染结果不会被清**。装机语料里缓存自己行的组件是多数
（`pi-background-tasks` fusion selector、`pi-mcp-adapter` compact result），
上游自己的 `Text` 组件在 `packages/tui/src/components/text.ts:39-43` 也缓存。
没有 `invalidate`，一个 40 列的 header 在 resize 到 100 列之后仍然画 40 列的文本。

**这个失败是沉默的**：组件确实 render 了、确实返回了行、区域没有报错、
没有 `TypeError`、没有日志。屏幕上只是有一段不动的文本。

#### 5.55.2 落地的三处

| 位置 | 内容 |
|---|---|
| `runtime/prelude.mjs:1541` | `__pi_ui_component_invalidate(id)`，与 `__pi_ui_render_component` / `__pi_ui_component_input` 同形 |
| `crates/pi-extensions/src/host.rs` | `JsComponent::invalidate()`，与 `render` / `handle_input` 对称，返回"有没有这个 hook" |
| `crates/pi-coding-agent/src/extensions/ui_bridge.rs` | `RegionPump` 在**排空本帧变更之前**对已挂载组件调用它 |

顺序是这一轮最难的一处。第一版把 `invalidate` 放进 `refresh(width, invalidate)`，
结果**新装的组件在安装那一帧就被失效了**——测试直接把它照出来：

```
DBG after first pump: calls=None      # status 还没落地
assertion failed: an unchanged frame must not invalidate
  left: Some("1")  right: None        # 第一帧就调了
```

上游的 `Tui.invalidate` 遍历的是**调用那一刻**已挂载的组件，本帧刚装上的不在其中
（它就是对着这一帧发布的新几何构造的，缓存是空的）。对有副作用的 `invalidate`
更糟：spinner 会立刻跳一帧。所以改成 `pump` 里排空之前的一步，并用
`invalidated_environment` 记住上次失效时的 fingerprint，用 `fresh: HashSet<u64>`
排除本帧新装的（按 shim 侧 registry id 排除，而不是 `Arc` 指针——同一帧
清掉再装同一个 widget 会是两个不同的 `Arc` 指向同一个东西）。

顺带修掉一个真实副作用：**主题**切换也走同一条路。中途 `RegionOp::Theme` 改调色板
时，第二次 `publish_environment` 才发现，所以那之后的失效要排除本帧到达的组件。

#### 5.55.3 测试

| 文件 | 数量 | 覆盖 |
|---|---|---|
| `crates/pi-extensions/tests/component_invalidate.rs`（新） | 5 | 无 hook 返回 `false` 而非报错 / 清缓存后按新宽度重新测量 / 转发给子组件 / 抛异常不带走整帧 / dispose 后安全 |
| `crates/pi-coding-agent/tests/extension_ui.rs` | 2 | 尺寸不变不失效、resize 恰好失效一次且重新测量 / **本帧新装的组件不被自己这一帧失效** |

第二个测试是这个顺序 bug 的守门人：它用一个 `invalidate` 有可见副作用
（计数画进渲染行）的 fixture，所以"被多调了一次"是能看见的，而不是只能靠
计数断言间接推断。

fixture 把计数画进渲染行（`HEADER@100#1`）而不是走 `ctx.ui.setStatus`，
因为 `setStatus` 是 region 变更、下一帧才落地——要读回它就得再 pump 一次，
而多 pump 一次就分不清是哪一帧导致的变化了。

#### 5.55.4 顺带销掉一行 PENDING

`tests/sdk_corpus_imports.rs` 的 `every_pending_sdk_row_is_still_a_real_gap` 报
`@earendil-works/pi-agent-core::Agent` 已落地——上轮的 `sdk_agent.rs` 加
`prelude.mjs:6708` 的 `class Agent` 把它做完了，但台账没跟上。这条测试的
**第二半断言**就是干这个的：一行 `PENDING` 描述的缺口一旦不再存在，
它和"缺口从没被记下来"一样错。已删该行并留注释说明它为什么不再是缺口。

#### 5.55.5 门禁

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked` | **1338 passed / 0 failed** |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | **1219 passed / 0 failed** |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `rustfmt --edition 2021`（本轮 4 个文件） | 已跑 |

`relative_imports` 的一次瞬时失败是磁盘将满时 scratch 目录写入失败
（当时只剩 154 MiB），单独跑与全量重跑均 3/3 通过。随后另一个 pi session 对
本仓库跑了 `cargo clean`，target 从零重建后三个门禁重新全绿。

### 5.56 第四十六轮：`STABLE_API` 去虚构 + 事件名编译期派生（2026-10-04）

#### 5.56.1 先更正上一轮分析里的两处错误结论

上一轮把 `STABLE_API` 的问题归为"11 项查无实现"，其中两项判断是错的：

| 上一轮的结论 | 实际情况 |
|---|---|
| `lifecycle.*` 六项是"纯臆造，上游 grep 不到" | **错**。上游确有这 6 个事件（`types.ts:689-742`：`context` / `before_provider_request` / `before_provider_headers` / `after_provider_response` / `before_agent_start` / `agent_settled`）。真实问题是 `STABLE_API` 写 `lifecycle.beforeProviderRequest`（点分驼峰），而 shim 事件表只认 `before_provider_request`——**同一批事件的两种拼法** |
| `user_message` 是臆造项 | **错**。`crates/pi-extensions/src/events.rs:64` 明确登记为 `RUST_ONLY_EVENT_NAMES` |

真虚构只有 **2 项**：`cache_warming_decision`、`provider_stream`（上游全仓 grep 为空，
`events.rs` 与 shim 都没有）。

#### 5.56.2 比"缺几项"更严重的问题：分类轴本身错了

把上游 `ExtensionUIContext`（`types.ts:130-283`，27 个方法）与 `STABLE_API` 的
`ui.*` 项逐条比对，发现误分类与漏列同时存在：

| 类别 | 具体 | 后果 |
|---|---|---|
| 误分类 | `ui.registerShortcut` / `ui.registerFlag` / `ui.registerMessageRenderer` / `ui.registerEntryRenderer` | 上游这四个声明在 `ExtensionAPI`（`types.ts:1320/1329/1352/1358`），`ctx.ui` 上**根本没有**。清单把作者指到了错误的对象上 |
| 漏列 | `pi.getCommands` / `pi.registerCommand` / `pi.registerProvider` / `pi.unregisterProvider` / `pi.events` | 这些 shim **真实实现**了，清单里一个都没有 |
| 声称有但没有 | `toolRenderer.register` | 上游 `types.ts` grep 不到 `toolRenderer`，shim 与 host 两端都没实现 |
| 声称有但没有 | `ui.onTerminalInput` / `ui.registerMarkdownTransformer` | 上游有（`types.ts:147` / `1355`），shim 无实现 |
| 声称有但没有 | `navigate_tree` / `new_session` / `switch_session` / `wait_for_idle` / `fork` / `compact` / `get_model` / `is_streaming` / `follow_up` | 上游是 `ExtensionCommandContext` 的方法或根本无此名，shim 的 `buildCtx` 只有 11 个键（`prelude.mjs:1158-1194`），这些都不在里面 |

净效果：`validate_required_api` 会告诉插件作者"你的 `required_api` 已被支持"，
然后那个方法在**第一次调用时**抛 `TypeError: ... is not a function`——
而且是在用户会话中间，不是在加载时。

#### 5.56.3 落地：事件名不再手工维护

问题的根因是同一份事件名被抄了三遍（`events.rs`、shim 的 `UPSTREAM_EVENT_NAMES`、
`STABLE_API`），三份各自漂移。修法是让 `STABLE_API` 的事件半边**从
`pi-extensions::events` 编译期派生**，`STABLE_API` 手工表里只留方法：

```rust
const EVENT_NAMES: &[&str] = &{
    let mut names: [&str; UPSTREAM_EVENT_NAMES.len() + RUST_ONLY_EVENT_NAMES.len()] =
        [""; UPSTREAM_EVENT_NAMES.len() + RUST_ONLY_EVENT_NAMES.len()];
    // ...逐个拷贝
};

pub fn is_stable(name: &str) -> bool {
    STABLE_API.contains(&name) || EVENT_NAMES.contains(&name)
}
```

`pi_extensions::lib.rs:111` 已有 `pub use events::*`，所以
`pi-extensions/src/events.rs` 那个私有模块的表本来就在 crate 根导出，
不需要改动 `pi-extensions`。

这样 `pi.on` 认得的名字和 `required_api` 认得的名字**由同一份数据决定**，
点分驼峰别名这类漂移在结构上不再可能发生。

#### 5.56.4 新增的门禁测试

| 测试 | 位置 | 钉住什么 |
|---|---|---|
| `every_stable_method_exists_in_the_shim` | `api_surface.rs` | 每个 `STABLE_API` 方法名（snake_case 转 camelCase 后）必须真实出现在 `PRELUDE_SOURCE` 里。这条直接堵住"清单有、实现无" |
| `event_names_come_from_the_host_event_table` | `api_surface.rs` | `EVENT_NAMES` 每一项 host 都真能投递（`is_known_event_name`） |
| `no_entry_uses_a_dotted_lifecycle_alias` | `api_surface.rs` | 点分别名不得重新混入 |
| `a_dotted_event_alias_is_not_accepted` | `required_api_manifest.rs` | 6 个 `lifecycle.*` 别名必须被拒 |
| `an_event_name_upstream_never_had_is_rejected` | `required_api_manifest.rs` | 2 个虚构项必须被拒 |
| `a_register_method_is_not_a_ui_method` | `required_api_manifest.rs` | 4 个 `register*` 必须在 `pi` 上而非 `ui.` |
| `a_ui_method_the_shim_lacks_is_reported_as_missing` | `required_api_manifest.rs` | 真实上游方法但 shim 缺的，必须报 missing 而不是谎称支持 |

#### 5.56.5 清单的净变化

- 删除 2 项虚构：`cache_warming_decision`、`provider_stream`
- 删除 6 项 `lifecycle.*` 点分别名（等价事件已由派生表提供）
- 删除 `toolRenderer.register`（纯臆造）
- 删除 4 项误分类：`ui.registerShortcut` / `ui.registerFlag` /
  `ui.registerMessageRenderer` / `ui.registerEntryRenderer`
- 删除 9 项声称有但 shim 无：`ui.onTerminalInput` /
  `ui.registerMarkdownTransformer` / `navigate_tree` / `new_session` /
  `switch_session` / `wait_for_idle` / `fork` / `compact` / `get_model` /
  `is_streaming` / `follow_up`
- 新增 5 项真实存在但漏列的：`get_commands` / `register_command` /
  `register_provider` / `unregister_provider` / `on`
- 新增 `ui.theme`（上游 `types.ts:268` 的 `readonly theme`，shim `prelude.mjs:2117` 有）

方法项从 66 降到 49，事件项从 32（其中 8 项拼错）变成 38 项全部由派生表保证正确。

#### 5.56.6 门禁

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked` | **1338 passed / 0 failed** |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | **1226 passed / 0 failed** |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `rustfmt --edition 2021`（本轮 4 个文件） | 已跑 |

`cli_tools` 在全量跑里失败过一次（`print_mode_runs_the_read_tool_against_a_real_file`
的本地 HTTP server 连接被拒），单独连续重跑 5 次全过，且该文件不引用本轮
改动的任何符号——是既有的端口竞争 flake，与本轮无关。

#### 5.56.7 顺带确认的一件事

`required_api` 这个 manifest 字段**上游根本不存在**（`packages/*/src` 全仓 grep
为空），装机语料 299 个包里 0 个使用它。也就是说 `required_api.rs` 整套机制是
pi-rust 自造的。本轮的价值不在于"修一个上游机制"，而在于**让自造的机制不再
说谎**：清单现在每一项都有实现或被显式报为 missing。是否保留这套机制
（因为它对生态无用）留待后续决策。

### 5.57 第四十七轮：`ctx.model` 与 `ctx.sessionManager` 的标量半边（2026-10-04）

#### 5.57.1 为什么先做这个

装机语料里这是**唯一会导致进程崩溃**的一类缺口，其余缺口都是降级：

| 字段 | 触及文件 | 触及包 | 失败形态 |
|---|---|---|---|
| `ctx.model` | 47 | 6 | `ctx.model.id` → `TypeError`，扩展的整个 turn 死掉 |
| `ctx.sessionManager` | 41 | 11 | `ctx.sessionManager.getSessionId` → 同样 `TypeError` |

`TypeError` 不降级，它中止扩展正在做的事。`ctx` 的其余缺口（`hasUI` 缺失、
`onTerminalInput` 缺失）最坏也只是功能少一块。

#### 5.57.2 两个 wire 错配（这是本轮真正的坑）

直接把 `pi_protocol::Model` 序列化过去会**静默**产生两个错误值：

| 字段 | `pi_protocol` 的 serde | 上游 `Model` | 扩展看到 |
|---|---|---|---|
| 上下文窗口 | `context_window` | `contextWindow`（`packages/ai/src/types.ts:859`） | `undefined` |
| API 家族 | `anthropic_messages` | `anthropic-messages`（`types.ts:17-27`） | 比较永远不成立 |

第二个尤其隐蔽：`pi_protocol::Api` 的 `Serialize` 用 `rename_all = "snake_case"`，
而上游 `Api` 联合类型用连字符。扩展写 `ctx.model.api === "anthropic-messages"`
会静默走错分支——不报错，只是行为不对。

修法是新增 `pi_extensions::session_state::ModelInfo`（只服务于跨越 ABI，
所以序列化成上游拼写），并强制用 `pi_protocol::Api::api_id()` 取 api 值。
`Api::api_id` / `Api::from_api_id` 本来就是这一映射的唯一真相来源
（`crates/pi-protocol/src/model.rs:52-91`），扩展桥和 host 都已经走它。

#### 5.57.3 范围：`ReadonlySessionManager` 的 6 / 14

上游 `ReadonlySessionManager`（`core/session-manager.ts:190-206`）是 14 个方法的
`Pick`。本轮做了 6 个标量方法，8 个条目树方法没做：

| 已做 | 未做 |
|---|---|
| `getCwd` / `getSessionDir` / `getSessionId` / `getSessionFile` / `getSessionName` / `getLeafId` | `getHeader` / `getEntry` / `getEntries` / `getLeafEntry` / `getLabel` / `getBranch` / `getTree` / `buildContextEntries` |

未做的原因不是省事：**这个 build 没有会话条目的内存镜像**。交互会话通过
`pi_session::SessionWriter` 把条目直接写进 SQLite，不保留可供投影的列表。
要做这 8 个，得先在 `pi-coding-agent` 里维护一份条目镜像，那是独立的一步。

未做的 8 个**抛具名错误**（`ERR_PI_SDK_UNIMPLEMENTED`）而不是返回 `[]`：
上游 `getEntries()` 在空会话上真的返回 `[]`，返回空数组会让扩展无法区分
"真的空" 和 "没实现"，然后默默按空会话行事。

按语料实际调用统计，本轮覆盖了 `sessionManager` 82 次调用中的 63 次
（`getSessionId` 44 + `getSessionFile` 18 + `getSessionName` 1），
未覆盖 18 次（`getBranch` 14 + `getEntries` 2 + `getEntry` 1 +
`buildSessionContext` 1）。

#### 5.57.4 惰性求值：为什么是 getter

`buildCtx` 在**每次工具执行和每次命令执行**时都会被调用
（`prelude.mjs:3871` 的 `_pi_execute_tool`、`:3612` 的 `_pi_execute_command`）。
如果在 `buildCtx` 里直接 `__pi_session_snapshot()`，就是每次工具调用多一次
host 跨界——而绝大多数扩展根本不读这两个字段。

所以做成 getter + 记忆化：第一次读才拉快照，之后缓存。测试
`the_snapshot_is_pulled_once_and_only_when_read` 钉住两点——读三次跨一次界，
完全不读则零次跨界。

`Object.freeze` 不会让 getter 失效，它只是把 accessor 变成 non-configurable。

#### 5.57.5 数据来源

| `ctx` 字段 | 来源 |
|---|---|
| `ctx.model` | `Agent::model()`（`pi-agent-core/src/agent.rs:294`），与工具白名单**同一次加锁**读出，避免 `queue_model_switch` 落在两者之间 |
| `ctx.sessionManager.getSessionId` | `options.session_id` |
| `.getSessionFile` / `.getSessionDir` | `options.session_database` 及其父目录 |
| `.getSessionName` | `app.status_data().session_name` |
| `.getCwd` | `app.status_data().cwd`（`App::set_status_cwd` 启动时已写入，不为快照再付一次 `current_dir()` 系统调用） |

投影函数 `model_info` / `session_info` 放在 `extensions/session_bridge.rs`
而不是帧循环里，这样能不依赖终端做单元测试。

#### 5.57.6 测试

| 文件 | 数量 | 覆盖 |
|---|---|---|
| `crates/pi-extensions/tests/ctx_session_view.rs`（新） | 6 | wire 拼写（且断言 snake_case **不存在**）/ 无快照时 `undefined` / 六个标量 / 标量缺席不是空串 / 8 个树方法抛具名错 / 惰性与身份稳定 |
| `crates/pi-coding-agent/src/extensions/session_bridge.rs` | 4 | `model_info` 的 camelCase 与 `api` 连字符 / 9 个 `Api` 变体全部经 `api_id` 往返 / `session_info` 派生目录且缺席保持缺席 / 无数据库时不猜路径 |
| `crates/pi-coding-agent/tests/required_api_manifest.rs` | 1 | `ctx.model` / `ctx.sessionManager` 在稳定面上 |

写测试时踩的一个坑值得记下来：上游 `execute` 是**五个位置参数**
`(toolCallId, params, signal, onUpdate, ctx)`（`types.ts:482`）。写成
`execute: async (args, ctx) => ...` 会把 `ctx` 绑到 `params` 上，于是
`Object.keys(ctx)` 是空的、`ctx.model` 是 `undefined`——看起来像实现坏了，
其实是测试签名错了。这条已写进测试文件的头注释。

#### 5.57.7 门禁

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked` | **1344 passed / 0 failed**（1338 基线 + 6） |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | **1231 passed / 0 failed**（1226 基线 + 5） |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `rustfmt --edition 2021`（本轮 6 个文件） | 已跑 |

`STABLE_API` 同步加了 `ctx.model` / `ctx.sessionManager` 两项，并且
`every_stable_method_exists_in_the_shim` 的实现检查扩了一种拼写
（`get model(`），否则惰性 getter 定义的两个字段会被误判为"清单有、实现无"。

#### 5.57.8 下一步

1. **会话条目内存镜像** — 解锁 `getEntries` / `getBranch` / `getTree` 等
   8 个方法（语料 18 次调用），同时是 `/fuzzy`、会话树、`/resume` 的共同前置。
2. **`ctx.modelRegistry`** — 语料 36 文件 / 11 包，但 `getApiKeyAndHeaders`
   触及凭据，需要先定语义（上游是有意不把它放进 `ctx` 的）。
3. **`prepareArguments` + `executionMode`** — 各 3 包，无架构障碍。
4. **`ctx.ui.onTerminalInput`** — 4 包，单一方法透传。

### §5.58 第四十八轮：会话条目镜像 —— `ctx.sessionManager` 从 6/14 到 14/14（2026-10-04）

**问题**：交互模式从不持久化 transcript。库里只有 header / name / label 三种行，
所以 `/resume` 恢复出一个空会话、`/tree` 没有内容，`ctx.sessionManager` 的
`getEntries` / `getEntry` / `getTree` / `getBranch` / `getHeader` / `getLabel` /
`getLeafEntry` / `buildContextEntries` 八个方法只能抛具名缺口。

**改动**（`pi-session` + `pi-coding-agent` + `pi-extensions` 三层）：

- `pi-session`：`SessionEntry` 增加公开的 `RowBody` / `row_body()`（重建已存行的
  payload，不能用依赖写入状态的 `preview`）；`tree.rs` 的 `SessionTreeNode` 泛型化，
  新增 `pub trait TreeEntry { node_id / node_parent_id }`（`StagedEntry` 与
  `DecodedEntry` 都实现）；`reader.rs` 补上 `"label"` 行分支（否则 label 行
  round-trip 成 custom entry，重载后标签丢失）。
- `pi-coding-agent`：新增 `session_transcript.rs`。`TranscriptStore` 是内存里的
  条目树镜像 —— `open()` 走 writer + resume（没有 sessions 行时先写 header 再
  resume），`append()` 用 `preview()` 拿 id/parent 后落盘（单一映射真相），
  `append_label()` 追加 `label` 条目（上游是 append-only，未知 id 报上游原文
  `Entry <id> not found`），另有 `branch()` / `tree()` / `context_entries()`
  （上游 `buildContextEntries` 的语义）/ `commit()` / `project()`。
  `TranscriptWriter` 实现 `AgentEventHandler`，只写 user/assistant（与
  `print_mode.rs` 的契约一致，工具调用与结果不进 transcript）。
  `session_bridge.rs` 的 `with_transcript()` 把 store 投影成 wire 形状。
- `pi-extensions`：`SessionInfo` 增加 `entries` / `branch` / `tree` /
  `context_entries` / `header`；`SessionStateHost` 增加 `set_label`；
  `prelude.mjs` 的 `makeSessionManager` 由"6 个标量 + 8 个抛错"改成
  **14 个全部可用**，并新增 `pi.setLabel(entryId, label)`。

**实测**：`extension_api_coverage.py` 的 sessionManager 轴 43% → **100%**，
总覆盖 67.5% → **74.8%**（92 covered / 6 gap / 25 missing）；
`cargo test -p pi-extensions` 1347 passed / 0 failed；
`cargo test -p pi-coding-agent -- --test-threads=1` 1242 passed / 0 failed。

**同时修正**：`UPSTREAM_EVENT_NAMES` 里混进了上游 `types.ts` 没有的
`session_fork`，移到新增的 `RUST_ONLY_EVENT_NAMES`；新增门禁测试从上游
`types.ts` 用 `grep -oE 'event: "[a-z_]+"'` 反向推导，双向断言（invented /
missing 都失败）。

### §5.59 第四十九轮：扩展组件行的 SGR 复原 —— 颜色不再被画成字面文本（2026-10-04）

**问题（实测确认，不是推测）**：上游 `Theme` 的访问器把文本包进 SGR 转义
（`theme.fg("accent", x)` = `ESC[38;…m` + `x` + `ESC[39m`），而扩展组件的
`render(width)` 返回的是这种**字符串**。pi-rust 的帧缓冲是槽位制
（`SpanStyle` 指 `ThemeColor` 槽，单元格里永远没有转义），而 `ESC` 在宽度规则里
是零宽控制字符，于是 `RegionProxy` 原来把整行当**一个 PLAIN span** 塞进缓冲，
屏幕上是字面文本。

一次临时探针（已删除）在 `pi-tui` 上直接验证：

```
write_styled_line("\x1b[31mred\x1b[39m tail")  →  行内容 = "[31mred[39m tail"
```

**修法**（三层，全部在 Rust 侧）：

- 新增 `pi-tui/src/utils/ansi_spans.rs`：`PaletteSpans` 是"宿主自己生成的
  SGR 前缀 → 槽位"的反向表（`Theme::get_fg_ansi` / `get_bg_ansi`，与
  `snapshot_palette` 发布的完全是同一批字符串，所以反查是精确的），
  `line()` 用现成的 `segments::extract_ansi_code` 扫描并还原成
  `Vec<StyledSpan>`：颜色回槽位、`1/22/3/23/4/24/7/27/9/29` 回属性、
  `0/39/49` 回重置。**认不出的序列（手写 truecolor、OSC、非 SGR 的 CSI）
  一律丢弃**——不着色比满屏 `[38;5;…m` 好，文本永不丢。
- `pi-coding-agent/src/extensions/ui_bridge.rs`：`RegionPump` 增加 `palette`
  字段，只在 `publish_environment` 真正重发布（主题或几何变化）时重建；
  `refresh()` 用 `self.palette.line(text)` 取代原来的 PLAIN 包装。
- `pi-coding-agent/src/interactive/mod.rs`：`render_custom()`（
  `registerMessageRenderer` / `registerEntryRenderer` 的渲染路径）同样走
  `PaletteSpans`。

**测试**：`ansi_spans` 7 个单测（含"解析后重新渲染的字节与原串一致"的往返
断言、属性/重置、未知转义不落屏、plain 主题）；`extension_ui.rs` 新增
`an_extension_components_theme_colours_become_cell_styles`，用真实 JS 组件
（`ctx.ui.setWidget` + `theme.fg`）驱动到帧缓冲，断言：帧里没有转义字面量、
`COLORED` 所在单元格的前景色等于 accent 槽解析出的颜色。测试夹具
`load_regions` 改成用 `RegionPump::with_hosts` 接到 `TuiRegionHost` 的真实
槽位（此前 `RegionPump::new` 的私有槽位让 `ctx.ui.theme` 停在占位值 —— 这正是
第一版测试失败的原因），`extension_ui.rs` 15/15 通过。

**未做（本轮明确记下）**：OSC 8 链接被解析后仍是丢弃（扩展区域的绘制走
`write_styled_line_ellipsized`，`hyperlinks: false`），要么给绘制加
"ellipsized + hyperlinked"变体，要么先做能力探测；手写 truecolor 的近似色
也不做。

### §5.60 真实装机语料的差距复核（2026-10-04）

`scripts/extension_ecosystem_coverage.py` 的语料是本机 `~/.pi/agent/npm/node_modules`
（15,107 个源文件，其中 10 个真正的 pi 插件包：`pi-lens` / `pi-subagents` /
`pi-mcp-adapter` / `pi-background-tasks` / `pi-goal-x` / `pi-memory` /
`pi-web-access` / `pi-typesafe` / `pi-cache-optimizer` / `pi-rtk-optimizer`）：

| 轴 | 实测 |
|---|---|
| `node:` specifier | 96.4%（缺 `worker_threads` 18 refs、`perf_hooks` 13、`test` 12、`https` 10、`vm`/`v8`/`sqlite`/`http2` 各 7） |
| 裸别名 `require("fs")` | 100% |
| node 成员 | 99.5% |
| web globals | 99.4%（缺 `MessageChannel` 48、`CryptoKey` 20、`CompressionStream` 9、`Crypto`/`MessagePort` 各 6、`TextDecoderStream` 6、`DecompressionStream` 5） |
| combined | 99.2% |

10 个真实插件对**缺失 API** 的实际引用（去掉 `.d.ts` 的实测计数）：

| 缺失项 | 引用它的插件 |
|---|---|
| `ctx.modelRegistry` | pi-subagents（`getAvailable()` / `find()` / **`streamSimple()`**，硬依赖）、pi-background-tasks、pi-cache-optimizer、pi-goal-x、pi-mcp-adapter、pi-memory、pi-web-access |
| `ctx.thinkingLevel` | pi-subagents、pi-goal-x、pi-background-tasks、pi-cache-optimizer、pi-web-access |
| `renderCall` / `renderResult` | 7 个插件 / 29 个文件 |
| `overlayOptions` / `onHandle` | 5 / 3 个插件 |
| `prepareArguments` | pi-mcp-adapter、pi-typesafe、pi-background-tasks、pi-lens |
| `executionMode` | pi-goal-x、pi-subagents |
| `renderShell` | pi-background-tasks、pi-mcp-adapter |
| `ctx.ui.editor()` | pi-background-tasks（`await ctx.ui.editor(...)`，宿主目前恒返回 `null`）、pi-mcp-adapter、pi-subagents、pi-typesafe |
| `ctx.ui.onTerminalInput` | pi-goal-x、pi-memory、pi-subagents |
| `ctx.compact` / `waitForIdle` / `hasPendingMessages` | pi-subagents、pi-lens、pi-goal-x |
| `getContextUsage` | pi-goal-x（`?.()` 可选，会优雅降级） |
| `registerMarkdownTransformer` | pi-lens |
| `newSession` / `switchSession` | pi-lens |
| `handleMouse` | pi-subagents |

**覆盖率门的两个假阳性**（`is_gap` 的子串规则太粗）：`pi.exec` 与
`pi.unregisterProvider` 被记成 `gap`，实际都实现了 —— 命中的是
`"is not available in this host build"` 这句**能力守卫**。`pi` 轴的三个 `gap`
（exec / setModel / unregisterProvider）里只有 `setModel` 的
`__pi_session_unavailable` 是"没有活会话时的兜底"，也就是说 `pi` 轴实际是
26/26 可用，唯一真缺口是 `registerMarkdownTransformer`。

### §5.61 第五十轮：`prepareArguments` 落地 + 覆盖率门的一个真实盲点（2026-10-04）

**本轮实现（`tool.prepareArguments`，4 个真插件引用：pi-mcp-adapter /
pi-typesafe / pi-background-tasks / pi-lens）**。上游语义是"原始模型参数先进
`prepareArguments`，再进 schema 校验"（`packages/agent/src/agent-loop.ts:594-597`）。
本宿主的链路因此是：

- `prelude.mjs` 的 `registerTool` body 读 `definition.prepareArguments`（只接受
  函数，其余静默忽略，与上游"可选字段"一致），存进 `_pi.tools` 的
  `_prepareArguments`；
- 新增 JS 全局 `_pi_prepare_tool_arguments(name, argsJson)`：无 shim →
  `{ok:true,prepared:false}`；shim 抛错或返回不可序列化值 → `{ok:false,error}`；
  正常 → `{ok:true,prepared:true,arguments}`（`undefined` 编码为 `null`，即上游
  交给校验器的东西）；
- 新增 `JsExtensionHost::prepare_tool_arguments`（原生工具直接 `Ok(None)`，
  不绕引擎也要绕开 shim；其余走 `drive_call`，与 `execute_tool_with_id` 同一
  套 interrupt/audit 处理）；
- `ExtensionToolExecutor::execute` 在 `coerce_tool_arguments` **之前**调用它，
  用返回值替换原始参数。顺序与上游的差异如实记下：上游是
  prepare → TypeBox 校验，本宿主没有 TypeBox 校验步，只有 Rust coercion
  （`tool_validation.rs`），所以是 prepare → coerce；shim 抛错时整个调用以
  `AgentError::Tool` 失败，这正是上游 prepare/校验失败的可观察形状。

测试：`wiring.rs` 新增
`prepare_arguments_rewrites_the_raw_arguments_before_coercion`，用真实扩展验证
两件事 —— 模型发的 `{"legacyCount": "7"}` 被 shim 改写成 `{"count": "7"}`，
再被 coercion 变成数字（断言 `count=7:type=number`，证明"先 prepare、后
coerce"），以及 shim 抛错时 `execute` 根本不跑、错误消息保留。

**`executionMode` 明确留在缺口里，理由是工程性的**：
`ExtensionToolExecutor::execution_mode` 对所有扩展工具一律报 `Sequential`，
因为扩展工具共用一个 `JsExtensionHost`，interrupt deadline 是**共享状态**
（`arm_deadline`），两个并发 `execute_tool` 会互相覆盖 deadline。要让
`executionMode: "parallel"` 真正生效，得先把 deadline 改成按调用隔离或可嵌套，
那是独立的一轮，不是"读一下 `definition.executionMode`"就能收的。`renderShell`
同理先不做：它只在 `"self"` 时有意义，而 `"self"` 要求 `renderCall`/
`renderResult` 已经能渲染，本轮之前它们是 `missing`（见下）。

**覆盖率门的一个真实盲点（实测，本轮记录、未改门）**：`ctx.ui.editor()` 的
body 只有 `reportDenied("editor", …)` + `return null`，却被门算成 `covered`。
`reportDenied(` 不能直接加进 `GAP_MARKERS`：`confirm` / `input` / `select` 的
body 同样含 `reportDenied`（只在 `hasUI === false` 的兜底分支走），一刀切会把
三个**已实现**成员误判成 gap。要精确判定得看"除拒绝之外还有没有任何
`host_ui_*` 通道"，这是门的一次独立改造。同一门还有两个反向假阳性
（§5.60）：`pi.exec` / `pi.unregisterProvider` 因子串规则被记成 gap。

**门禁实测（本轮，全绿）**：

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked --no-fail-fast` | 全绿 |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | 全绿（含新用例） |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `extension_api_coverage.py --check`（已刷新 baseline） | **93 covered / 6 gap / 24 missing = 75.6%** |
| `rustfmt --check`（本轮 Rust 文件） | clean |

**已知噪声（非本轮引入）**：`tests/extension_ui.rs:565` 有一个未使用的
`want_release` 绑定，属上一轮的遗留 warning，未动。

### §5.62 第五十一轮：`ctx.modelRegistry` 落地（2026-10-04）

**问题**：覆盖率门里 `ctx` 轴 11 个 `missing` 中，`ctx.modelRegistry` 是真实插件
引用数最多的一个（7 个真插件直接读它，见 §5.60 的调用点统计）。上游
`packages/coding-agent/src/core/extensions/types.ts:321` 把它声明成一个 20 成员的
对象，插件用它做四类事：查模型目录（`getAll`/`getAvailable`/`find`）、查凭据状态
（`hasConfiguredAuth`/`getProviderAuthStatus`/`getApiKeyForProvider`）、发起补全
（`stream`/`streamSimple`/`complete`）、以及自注册 provider
（`registerProvider`/`unregisterProvider`/`getRegisteredProvider*`）。

**端口分层（为什么不是"全部走 Rust"）**：20 个成员按副作用半径拆成三层。

1. **纯读视图 → 同步导入** `host_model_registry(op, payloadJson)`，4 个 op：
   `snapshot` / `configured` / `authStatus` / `displayName`。这里 host 必须先做一件事：
   把扩展自己用 `pi.registerProvider` 注册的模型**合并进快照**，否则
   `getRegisteredProviderConfig` 与 `getAll` 会互相矛盾（扩展注册完立刻 `getAll`
   必须看得见）。合并逻辑放在 Rust 侧（`registered_provider_table` /
   `registered_provider_models`），JS 侧只消费结果。
2. **异步副作用 → 异步导入** `host_model_registry_call(op, payloadJson)`，4 个 op：
   `apiKeyAndHeaders` / `providerAuth` / `apiKeyForProvider` / `refresh`。这些要么
   读凭据存储、要么探测环境变量、要么重读 `models.json`，都可能阻塞，不能占住
   QuickJS 线程。
3. **`stream` / `streamSimple` / `complete` 留在 JS**。它们不是"注册表查询"，而是
   "用解析出来的凭据发一次真实请求"，链路已经在 `__pi_sdk_compat_stream[_simple]`
   里（P4a 的 `BuiltinPiAiStreamRunner` 接管）。如果搬到端口上，等于把流式事件
   编解码再跨界一次，纯增成本。JS 侧这三个成员直接转发，`complete` 是
   `stream(...).result()`（上游注释已核：api 变体，**不是** JSON）。

**`configured_providers()` 为什么必须新增**：`is_configured` 需要知道"哪些 provider
在凭据存储里有条目"。`FileCredentialStore` 的读接口是异步的，在 JS 线程里 await
它会死锁。因此 `crates/pi-ai/src/auth/file_store.rs` 新增同步方法
`configured_providers() -> BTreeSet<String>`，直接同步读缓存文件并解析。这是本轮
唯一动 `pi-ai` 的地方。

**凭据解析顺序**（`RuntimeModelRegistry::is_configured` / `provider_auth_status`）：
扩展自注册 key（`registered_key`，解 `$VAR` / `${VAR}` 两种写法）→ 注入后的环境变量
（`api_key_env_vars`，再叠 `get_env_api_key`，覆盖 bedrock 这类多来源 provider）→
存储凭据（`configured_providers()`）。**`!command` 形式的 key 被显式拒绝**，与上游
`resolve_extension_api_key`（`pi-coding-agent/src/provider.rs:163`）一致：允许扩展
在配置里写 shell 命令等于给了任意执行权。

**`input: ["text"]` 契约**：`all_models()` 先走 `BuiltinModelCatalog`（生成表，带
curated cost/reasoning），再补 `pi_ai::Models` 里生成表没有的 provider（`models.json`
覆盖 + TS 侧发现的 gateway），`HashSet` 去重；`enrich()` 给缺 `input` 的模型补
`["text"]`。上游模型对象是**结构化**的（`input` 是数组、`contextWindow`/`maxTokens`
是数字），不是字符串，JS 侧测试专门断言这三个字段原样透传。

**`refresh()` 的范围**：只重读 `~/.pi/agent/models.json`，把 warning/error 装进
`{aborted:false, errors:{...}}`；**网络刷新明确不做**，留给 `--update-models`。理由
是插件调用 `refresh()` 的语义是"我刚写进 models.json，请重新加载"，不是"去网上抓"。

**`ResolvedRequestAuth` 的"缺省 ≠ null"**：wire 类型带
`skip_serializing_if`，字段缺省时不序列化（而非序列化成 `null`）。扩展里常见写法是
`if (auth.baseUrl) ...`，`null` 与"字段不存在"在 JS 里都是 falsy，但上游类型是
`baseUrl?: string`，两种形状必须可区分。

**测试**：`crates/pi-extensions/tests/ctx_model_registry.rs` 7 个用例，覆盖 20 个成员
全是函数、`getAll`≠`getAvailable`、`find` 命中/未命中、`input`/`contextWindow`/
`maxTokens` 透传、`hasConfiguredAuth` 与 `getProviderAuthStatus` 的 env/stored
区分、`getApiKeyAndHeaders` 两臂都返回不 reject、空 host 返回空视图、
`pi.registerProvider` 的模型并入 `getAll`/`find`、`streamSimple` 对未注册 api 报上游
原文 `No API provider registered`。`crates/pi-coding-agent/src/extensions/
model_registry_bridge.rs` 4 个单测。

**探针写法的坑（记录）**：探针工具的 `execute` 必须是五参位置签名
`async (_toolCallId, _params, _signal, _onUpdate, ctx)`；body 里要拿 `ctx` 必须用
`const details = await (async function(){ ... })()` 包一层再 `return`，否则
`details` 为 `null` 或报 `ctx is not defined`。

**门禁实测（本轮，全绿）**：

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked --no-fail-fast` | 全绿 |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | 全绿 |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `extension_api_coverage.py --check`（已刷新 baseline） | **94 covered / 6 gap / 23 missing = 76.4%** |
| `rustfmt --check`（本轮 Rust 文件） | clean |

**本轮之后 `ctx` 轴剩余 11 个 missing 的按引用排序**：`renderCall`/`renderResult`
（其实是 `tool` 轴，7 插件 / 29 文件）→ `ctx.thinkingLevel`（5 插件）→
`ctx.getContextUsage`（pi-goal-x，可选链降级）→ `ctx.ui.editor`（4 插件，目前恒
`null`）→ `ctx.ui.onTerminalInput`（3 插件，目前 `is not a function`）→ 命令 ctx 7 方法
（`waitForIdle`/`getSystemPromptOptions`/`newSession`/`fork`/`navigateTree`/
`switchSession`/`reload`）。

### §5.63 第五十二轮：`ctx.thinkingLevel` + 插件生态差距复核（2026-10-04）

**本轮实现（`ctx.thinkingLevel`，5 个真插件引用：pi-subagents / pi-goal-x /
pi-background-tasks / pi-cache-optimizer / pi-web-access）**。上游声明它是
**可选**成员（`thinkingLevel?: ThinkingLevel`，`types.ts:330`），loader 的
pre-init stub 干脆不带它。所以正确语义是两层：字段必须**在对象上**（`"thinkingLevel" in
ctx === true`，否则扩展的 `if ("thinkingLevel" in ctx)` 与类型声明矛盾），值缺省时
**是 `undefined`**（不是 `""`，也不是 `pi.getThinkingLevel()` 会兜底的 `"off"`）。

实现走**同一次快照读取**：`buildCtx` 里的 `sessionContext()` 已经在拉
`__pi_session_snapshot()`，`ctx.thinkingLevel` 直接从同一个 snapshot 取值并做
七值白名单校验（`__PI_THINKING_LEVELS`），不新开一条会与 `pi.getThinkingLevel()`
不一致的通道。校验失败的字符串（含空串）落到 `undefined`。

这一条与 `pi.getThinkingLevel()` 的差异是**刻意的**：后者不是可选的，必须回答一个
确定值，所以它对未知值兜底成 `"off"`；前者是可选的，撒谎比缺席更糟。

测试：`ctx_session_view.rs` 新增
`ctx_thinking_level_is_the_snapshot_spelling_or_absent`（发布 `"xhigh"`，
断言 `ctx.thinkingLevel === "xhigh"`、`pi.getThinkingLevel() === "xhigh"`、
`"thinkingLevel" in ctx`）与
`ctx_thinking_level_is_undefined_when_the_host_has_no_level`（发布空串，断言
`ctx.thinkingLevel === undefined` 但 `pi.getThinkingLevel() === "off"`）。该文件
10/10 通过。

**覆盖率门**：`ctx` 轴 12 covered / 2 gap / 11 missing → **13 / 2 / 10**；
总计 94 → **95 covered / 6 gap / 22 missing = 77.2%**（baseline 已刷新，
`--check` exit 0）。

#### 插件生态差距复核（本轮实测，非估算）

用三个脚本对着本机真实装机语料（`~/.pi/agent/npm/node_modules`，15,107 个源文件，
去掉 `.d.ts`）重跑，结论如下。

**1. 覆盖率门的诚实读数**

| 门 | 读数 | 说明 |
|---|---|---|
| `extension_api_coverage.py` | 95/123 = **77.2%** | `pi` 轴 22/26，`ctx` 轴 13/25（**最低**），`ctx.ui` 26/28 |
| `extension_event_coverage.py` | **36/36 = 100%** | 事件面无缺口；2 个 rust-only 变体无生产发射点 |
| `extension_module_coverage.py` | wired **49/64 = 76.6%**，advertised 4，silent **11** | silent 是完整实现但宿主从不调用的岛 |
| `extension_ecosystem_coverage.py` | node 族 96.4%，成员 99.5%，web globals 99.4%，combined **99.2%** | |

**2. `pi-tui` 兼容面（新发现，此前没有被任何门覆盖）**。上游
`packages/tui/src/index.ts` 导出 **145** 个名字；prelude 的
`@earendil-works/pi-tui` 模块对象只发布 **29** 个。但把 145 个当缺口是错误的：
真实插件里 **只有 22 个名字是运行时导入**（其余是 `import type`，擦除后不产生
导入），而这 22 个全部已发布：

```
truncateToWidth 42  visibleWidth 35  Text 32  matchesKey 27  Key 18
wrapTextWithAnsi 16  Container 15  Spacer 10  Markdown 9  Input 6
fuzzyFilter 4  Box 4  Editor 3  SelectList 3  stripTerminalSequences 2
isKeyRelease 2  CURSOR_MARKER 2  parseKey 2  isFocusable 1  sliceByColumn 1
Loader 1  isKeyRepeat 1  SettingsList 1
```

13 个仅类型导入（`Component` / `TUI` / `EditorTheme` / `OverlayHandle` /
`SelectItem` / `MarkdownTheme` / `KeyId` / `Focusable` / `AutocompleteItem` /
`SettingItem` / `SelectListTheme` / `OverlayAnchor` / `Editor`）在 JS 里不会
产生绑定。因此 **`pi-tui` 的运行时面是 22/22**，缺的 116 个是给
Rust 侧 `pi_tui::*`（`tui_export_coverage.py` 报 145/145、0 hollow、
1 renamed）和类型检查用的，不是插件加载阻塞项。

**3. 按真插件引用量排序的真实缺口（去掉标注/假阳性后）**

| 缺口 | 引用它的真插件 | 阻塞形态 |
|---|---|---|
| `tool.renderCall` / `renderResult` | 7 包 / 29 文件（`registerTool` 目前**直接丢弃**这两个字段） | 静默：工具能跑，但扩展的自定义渲染永不出现 |
| `ctx.ui.editor()` | 4 包（body 只有 `reportDenied` + `return null`） | 静默降级为 `null` |
| `ui.custom` 的 `overlayOptions`/`onHandle` | 16 / 3 文件 | `addHandle` 回调永不触发；动态 `overlayOptions` 函数不被求值 |
| `ctx.ui.onTerminalInput` | 8 文件（`pi-goal-x` / `pi-memory` / `pi-subagents`） | **`TypeError: ctx.ui.onTerminalInput is not a function`** |
| `ctx.abort` / `ctx.hasPendingMessages` | pi-goal-x / pi-plan-mode | **刻意抛错**（不撒谎），但调用方会崩 |
| `ctx.waitForIdle` / `newSession` / `switchSession` / `getSystemPromptOptions` | pi-plan-mode / pi-dynamic-workflows | 命令上下文缺失 |
| `component.handleMouse` / `wantsKeyRelease` | pi-subagents / pi-tui-kit | 桥接函数不读这两个钩子 |
| `theme.getColorMode` / `getThinkingBorderColor` / `getBashModeBorderColor` | 仅 `dist`（第三方包） | 真插件 0 引用，最低 |
| `pi.registerMarkdownTransformer` | 仅 `dist` | 真插件 0 引用 |
| `tool.executionMode` / `renderShell` / `constrainedSampling` | pi-goal-x / pi-background-tasks / 0 | 上一轮已记录理由（共享 deadline） |

**4. `node:*` 与 web globals 的剩余缺口**（真插件引用量）：
`worker_threads` 18、`perf_hooks` 13、`test` 12、`https` 10、`vm`/`v8`/`sqlite`/
`http2` 各 7；成员级 `async_hooks.AsyncResource` 5、`os.uptime` 5、
`crypto.createDecipheriv` 4、`module.register`/`registerHooks` 各 3；
web globals `MessageChannel` 48、`CryptoKey` 20、`CompressionStream` 9。
这些是**库下载依赖**的传递引用多于插件直用，`pi-lens` 之外的插件很少真的
`import { Worker } while running`。

#### TS/JS → Rust 转化还剩哪些问题

1. **UI 渲染是最后一块，因为它**不能**纯 Rust 化**。扩展的 `renderCall` /
   `renderResult` / `factory(tui, theme)` 返回的是**活组件对象**，只能留在 QuickJS
   里；Rust 侧只有 `ToolRenderer`（同步 trait）和 `Component`（同步 trait），
   两次跨越必须是"注册组件 → Rust 每帧拉一次行"的缓存泵。`ctx.ui.custom` 的
   区域通道已经这么做了（`JsComponent::render` +
   `__pi_ui_render_component`），**工具渲染器还没接上这条路**——这是当前最大
   的结构性缺口，也是 7 个插件的引用面。
2. **11 个 silent 模块**（`auto_repair` / `event_coalescer` / `extension_inclusion` /
   `extension_license` / `extension_popularity` / `extension_preflight` /
   `extension_replay` / `extension_scoring` / `hook` / `secret_broker` /
   `ui_leases`）是"写了但没接线"的 Rust 代码。这与 P0 的判定标准直接冲突：
   高内聚低耦合的前提是模块确在路径上。
3. **prelude 规模已反转上升**（13,621 行，见 §5.58）。原因是新面（会话 `pi.*`、
   Web Streams、WebAssembly、modelRegistry、thinkingLevel）都先落在这里。
   真正的收敛路径是把 `makeUiContext`（约 430 行）与 `buildCtx`（约 130 行）
   也做成 Rust 拥有、Rust 装配的 `runtime/*.js` 片段，而不是继续长在 prelude 里。
4. **`tool` 轴 61.5% 是结构性最低**：5 个 missing 里 3 个（`renderCall` /
   `renderResult` / `renderShell`）都指向同一个缓存泵；`executionMode` 需要先把
   `arm_deadline` 共享状态改成按调用隔离。

**门禁实测（本轮，全绿）**：

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked --no-fail-fast` | 全绿 |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | 全绿 |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `extension_api_coverage.py --check` | **95 covered / 6 gap / 22 missing = 77.2%** |
| `extension_event_coverage.py` | 36/36 wire tags + production sites |
| `rustfmt --check` | clean |

### §5.64 第五十三轮：工具渲染器缓存泵 + `renderShell: "self"` 真语义（2026-10-04）

**问题（7 个真插件 / 29 个文件）**：`pi.registerTool` 的 `renderCall` /
`renderResult` 此前被**直接丢弃** —— 工具能跑、模型能看到输出，扩展作者写的自定义
行**永不出现，且没有任何诊断**。这是本次审计里唯一一个"静默失败"的缺口。

**为什么不能纯 Rust 化**：两个渲染器是**组件工厂**，不是数据。上游签名是
`renderCall(args, theme, context)` / `renderResult(result, options, theme, context)`
（`types.ts:491`），返回的是**活 JavaScript 组件对象**（`render(width)` 方法 +
可写 `state`）。它无法跨 Rust 边界，只能在 QuickJS 里活。因此端口是"**JS 侧保留组件 →
Rust 每帧拉一次行**"的缓存泵，和 `ctx.ui.custom` 已经用的
`JsComponent` + `__pi_ui_render_component` 是同一条路。

**四层接线**：

1. **`prelude.mjs`（shim）**：`registerTool` 保留 `_renderCall` / `_renderResult` /
   `_renderShell`；新增 `__pi_tool_render(name, slot, payloadJson, contextJson)`
   按上游四参签名调用，`state` / `lastComponent` 以 `name\0toolCallId` 为键存在
   `__pi_tool_render_rows` 里**跨两次渲染保持 identity**（渲染器可以 memoise 或往
   `state` 写东西）；新增 `__pi_tool_render_release` 让宿主在行结束后释放该键。
2. **`pi-extensions/src/host.rs`**：`pub enum ToolRenderSlot { Call, Result }`、
   `pub enum ToolRender { NotRegistered { shell }, Failed(String), Rendered { component, shell } }`、
   `pub enum ToolRenderShell { Default, SelfRender }`；`render_tool` / `release_tool_render`
   两个异步方法（`render_tool` **不 dispose**，工具行长生命周期）。
3. **`pi-tui`**：`MessageView` 新增 `finished_tools: HashMap<String, usize>` +
   `attach_tool_header` / `attach_tool_body` / `set_tool_self_shell` /
   `tool_stream_name` / `pending_tool_ids` / `forget_finished_tool`；
   `App::take_finished_tool_results()` 把 `ToolExecutionEnd` 的 name/result/duration
   交给泵。
4. **`pi-coding-agent`**：`interactive/bash_runner.rs` 的
   `ExtensionToolRenderPump` 在 frame loop 每帧调一次 `pump(&mut app, host, width)`：
   先处理刚结束的行（`renderResult` → 写 body → dispose → release），再对仍在
   in-flight 的行逐个问 `renderCall` 组件并把行写回 header。JS 返回的 SGR 字符串用
   `PaletteSpans::from_theme(app.theme())` 解析回 span，颜色不丢（§5.59 的教训）。

**`renderShell: "self"` 的语义（本轮补真，不是只读字段）**：上游
`renderShell: "self"`（`tool-execution.ts:129 getRenderShell`）表示"**不要画标准彩色
外壳，我的组件自己画边框**"。本轮之前它只是被读进 `_pi.tools` 而无人消费 —— 覆盖率门
因此把它算成 covered，是**真实的假阳性**。现在它在三层各自落地：

| 层 | 行为 |
|---|---|
| shim | `__pi_tool_render` 的**每个**应答都带 `renderShell`，包括 `componentId: 0`（该 slot 没渲染器）——因为"谁拥有外壳"是**声明**的属性，不是 slot 的属性；一个只声明 `renderResult` 的 `"self"` 工具在 call 阶段也已经拥有外壳 |
| `host.rs` | `ToolRender::NotRegistered { shell }` 也带 shell，`ToolRenderShell::from_wire` 只在**恰好** `"self"` 时返回 `SelfRender` |
| `pi-coding-agent` | 泵把 shell 写进 `TrackedToolCall` 并在 header/body 落盘**之前**调 `set_tool_self_shell`，所以第一帧就已经正确 |
| `pi-tui` | `MessageItem::tool_self_shell`：block 不加 `* ` 前缀、不盖 `Tool{Pending,Success,Error}Bg` 背景、不折叠（折叠会切断渲染器自己画的边框）、不加 `Took Xs` footer；渲染器还没产出内容时整行不占布局（对应上游 `hideComponent`，`tool-execution.ts:397-399`） |

**`componentId: 0` 为什么不是 error**：它表示"这个 slot 没有渲染器"，而不是渲染失败。
把它当失败会让一个**陈旧 call id**（会话中途 reload、工具注册表里已经没有这个名字）
把正在绘制的帧弄崩；上游对没有渲染器的工具就是保留宿主自己的渲染。同理，渲染器抛错返回
`Failed(reason)` 给调用方记日志，**绝不 panic**——一帧画不出来不该拖垮整个 TUI。

**测试**：

- `crates/pi-extensions/tests/custom_renderers.rs` 新增 3 个 →
  `a_tool_renderer_supplies_the_component_the_call_and_result_slots_paint`（两槽都渲染、
  `state` 跨槽可见、release 后从新 state 开始）、
  `a_self_rendered_shell_travels_with_the_renderer_answer`（两槽都报 `SelfRender`）、
  `a_self_shell_is_reported_even_when_a_slot_has_no_renderer`（`NotRegistered` 也带
  `SelfRender`）、`a_throwing_tool_renderer_is_reported_and_does_not_propagate`、
  `a_tool_without_renderers_reports_not_registered`。该文件 **18/18** 通过。
- `crates/pi-tui/src/components/message.rs` 新增 4 个：
  `a_self_owned_shell_keeps_the_prefix_background_and_fold_off`、
  `an_empty_self_owned_shell_takes_no_layout_space`、
  `setting_a_tool_shell_on_an_unknown_call_id_is_a_no_op`（外加上一轮的
  `a_late_renderer_can_still_write_into_a_finished_tool_block` /
  `a_finished_tool_is_forgotten_once_no_renderer_can_want_it` /
  `an_in_flight_tool_header_is_writable_by_call_id`）。`cargo test -p pi-tui --lib`
  **1083 passed**。

**覆盖率门与它的一次假阳性（重要）**：门在**本轮之前**就把 `renderCall` /
`renderResult` / `renderShell` 记成 covered —— 因为它按"prelude 里出现过这个标识符"
判定，而 shim 早就把 `_renderShell` 存进了 `_pi.tools`（只是没人消费）。所以本轮
门读数**不变**（`tool` 轴 11 / 0 / 2，总数 98 / 6 / 19 = **79.7%**），但三个成员的
**语义从假变成真**。这正是 §5.60 记过的"子串规则太粗"的同类盲点：**门数是上限，
不是完成度**。`tool` 轴剩余 missing 只有 `constrainedSampling` / `executionMode`
（都为真缺）。baseline 已刷新，`--check` exit 0。

**门禁实测（本轮，全绿）**：

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked --no-fail-fast` | 全绿 |
| `cargo test -p pi-coding-agent --offline --locked -- --test-threads=1` | 全绿 |
| `cargo test -p pi-tui --lib` | 1083 passed |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `extension_api_coverage.py --check` | **98 covered / 6 gap / 19 missing = 79.7%** |
| `extension_module_coverage.py` | wired 49/64，silent 11（未动） |
| `rustfmt --check`（本轮 Rust 文件） | clean |

**仍待做（下一轮候选，按真插件引用量）**：`ctx.ui.editor()`（4 插件）、
`ctx.ui.onTerminalInput`（8 文件）、`ctx.abort` / `ctx.hasPendingMessages`
（目前刻意抛错）、`ctx.scopedModels`（2 插件）、`component.handleMouse` /
`wantsKeyRelease`；`tool.executionMode` 需要先解决 `arm_deadline` 共享状态。

### §5.65 第五十四轮：`registerMarkdownTransformer` 全链路 + mermaid 接线 + 布局缓存收尾（2026-10-10）

**覆盖率门禁的一次误报修正（先做）**：`pi.setModel` 被计为 gap，但它
的宿主导入 `host_session_set_model` 早已完整接线（host.rs 会话态表）。
原因是 prelude 的拒绝信封故意复用 `__pi_session_unavailable`（与全部
gap 错误同码，一次 `catch` 覆盖——`tests/session_state.rs` 的
cannot-switch 用例记录了这个契约），门禁的子串规则把它读成了"已声明
缺口"。修正方向是**改门禁而不是改 prelude**：成员体内出现
`globalThis.host_*` 调用即视为已接线，标记符只是拒绝路径。读了
98.4% 中的第一分。教训与 §5.60 的"子串规则太粗"同族：**标记符有两
种角色（构建缺口 vs 运行期拒绝），按调用面判别比按文本判别可靠**。

**`pi.registerMarkdownTransformer`（上游 `types.ts:1355`）四层落地**：

1. **prelude**：`__pi_markdown_transformers` 数组 + `pi.registerMarkdownTransformer`
   成员（非函数 TypeError，与其余 register* 同款）+ `__pi_markdown_transform`
   桥（链序应用、抛错保留当前文本、非字符串返回拒绝，照抄上游
   `markdown-transform.ts:24-39` 的 swallow-and-continue）+
   `__pi_markdown_transformer_count`（驱动侧决定是否建适配器）。
   reload 语义安全：/reload 重建整个 runtime，数组不存在累积路径。
2. **host.rs**：`markdown_transformer_count()` / `markdown_transform()`
   两个异步传输方法（`render_tool` 旁，同款 `AsyncContext::async_with`
   + 超时 + 全失败路径退化为输入原文——调用方在画帧，不能不画）。
3. **pi-tui**：`markdown.rs` 新增 `MarkdownMessageKind`（user /
   assistant / assistant-thinking，`as_str()` 即上游线格式）与
   `MarkdownTransformer` trait（同步、Send+Sync，与 `MermaidRenderer`
   同一纪律）；`MessageView` 注入点两条——assistant 正文
   （`item_lines`）与可见 thinking 段（`thinking_lines`），都在
   markdown 渲染器**之前**，`None` 路径零分配零调用。setter 走
   `invalidate_layout`（Arc 身份语义，knob 比较看不见）。**布局缓存
   对 transformer 天然正确**：输出是 `(text, kind, streaming, width)`
   的确定函数，恰好是缓存键已含的输入，无需新增失效路径。
4. **pi-coding-agent**：`markdown_transform/transformer.rs` 的
   `ExtensionMarkdownTransformer`——mermaid 的 worker 线程 +
   `current_thread` bridge 同款；`ExtensionRuntime` 新字段（derive
   Default 兼容）在扩展加载完成后计数非零才构建，**未注册扩展的会话
   零线程零运行时零往返**；`run_loop` 启动段接到
   `set_markdown_transformer`。

**mermaid 接线（本轮审计发现的真实 silent module）**：`wiring.mermaid()`
访问器存在、`GrokMermaidRenderer::load` 在加载期已跑、`set_mermaid` 管
道齐全——但**全仓无人调用 `mermaid()`**，实时 TUI 里 ```mermaid 栅栏一
直按普通代码块渲染。补上 `run_loop` 启动段的 `set_mermaid` 接线 +
MessageView 级集成测试钉住视图层缝隙（组件级包装已有
`markdown_mermaid.rs`）。

**布局缓存收尾（上一轮的遗留）**：上一会话落地的 per-item 布局缓存
（`ViewLayout` / `ViewKnobs` / `touch` 版本号）补了三件事：mutator 全量
审计（脚本比对 ~30 个 mutator：knob 类由 ViewKnobs 比较覆盖、item 类
经 push→touch_last 覆盖、theme/mermaid 走 invalidate_layout、pending
不在日志内——不变量成立）、一个端到端失效回归测试（knob 移动 / 流式
增量只重写自身 / clear 后索引重键 / 双宽度槽互不污染四段断言）、以及
`PI_RENDER_TRACE` 临时插桩清理。**实测（探针，120×40）**：627 →
15,507 行的会话，每帧恒定 **~0.67 ms**（流式帧 ~0.98 ms）；改造前
每帧 14–16 次整份 transcript 布局，15K 行时单帧 140–160 ms——
**规模无关，约 200 倍**。

**门禁实测（本轮，全绿）**：

| 检查 | 结果 |
|---|---|
| `cargo test -p pi-extensions --offline --locked --no-fail-fast` | **1482 通过 / 0 失败**（91 套件，含新增 `markdown_transform.rs` 4 例） |
| `cargo test -p pi-tui --lib` | **1096 passed**（含新增 2 例） |
| `cargo test -p pi-coding-agent -- --test-threads=1` | **1277 通过 / 0 失败** |
| `cargo check --workspace --all-targets --offline --locked` | 0 error |
| `cargo clippy -p pi-extensions -p pi-tui -p pi-coding-agent --all-targets -- -D warnings` | 0 warning |
| `extension_api_coverage.py --check` | **121 covered / 1 gap / 1 missing = 98.4%** |
| rustfmt（本轮触碰文件） | clean |

**仍待做**：`ctx.ui.setWorkingIndicator`（gap——frame table 在 Spinner
后面，footer busy 行/工具条/加载器共享，是独立改动；与进行中的
工具条计时工作同区，避让）、`component.handleMouse`（missing——需要
`__pi_ui_*` 桥 + pi-tui 鼠标分发两侧，后者与进行中的输入面工作同区，
避让）；`tool.executionMode` 仍需先解决 `arm_deadline` 共享状态。
