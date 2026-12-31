# pi 插件生态兼容：库地图、设计判据与进度（2026-10-02 第二十轮）

本文回答一个问题：**把 `pi-ext-shim.mjs` 彻底换成 Rust 的过程中，哪些活儿该
交给现成的库、哪些必须自己写，以及 pi 插件生态还有哪些面没接上。**

配套文档：

- `docs/PLAN_PI_EXT_RUST_NATIVE.md` —— 分阶段计划与每个阶段的事实基线（§5.5 是
  本文 §2 的原始实测记录）。
- `docs/ARCHITECTURE_PI_EXT_RUST.ansi.txt` —— 分层架构的完整 ANSI 图。
- `crates/pi-extensions/docs/NODE_BUILTINS.md` / `SDK_MODULES.md` —— 逐族的
  实现范围与具名分歧。

---

## 0. 一页结论

1. **架构不用再讨论**。`deno_node`（Deno 的 `ext/node`，119 个 polyfill 文件）
   把 Node 自己的 `lib/**` 近乎原样 vendor 成 JS 片段，再把 C++ binding 换成
   Rust ops —— 和本仓"Rust 拥有算法与表、JS 片段保留 Node 的形状"是同一个
   分工。`llrt`（awslabs，Apache-2.0，QuickJS + Rust node builtins）是第二份
   独立证据，逐族都能和本仓对上号。差别只有引擎（V8 vs QuickJS）。
2. **"上游有、本机没有"这一档到本轮清零**。第四轮查到 `notify 8.2.0` +
   `notify-types 2.1.0` + `inotify 0.11.5`、`globset 0.4.20`、`filetime 0.2.29`、
   `icu_*` 2.3 的 properties / segmenter / plurals / decimal / datetime /
   normalizer / locale 数据（`icu_collator` / `icu_list` / `icu_provider_blob`
   仍需一次 fetch）、`ropey 1.6.1`、`wax 0.7.0`、`ignore 0.4.33`、
   `memmap2 0.9.11`、`tempfile 3.27.0`、`wait-timeout 0.2.1`、`os_pipe 1.2.3`、
   `portable-pty 0.9.0`、`signal-hook 0.4.4` 已在 `~/.cargo/registry`；第七轮的
   `cargo fetch` 把最后一项 `tiny_http 0.12.0` / `httparse 1.10.1` /
   `chunked_transfer 1.5.0` 也拉进缓存（`ustc` 镜像，见 §2.8 P3）。现在每个
   候选要么已在缓存，要么只需一次 `cargo fetch`，没有"拿不到"的候选。
3. **真正的边界收窄成三条，全部是本仓或工具链的硬约束**：
   `oxc_parser 0.152` 要 MSRV 1.96（本机 1.95），`rquickjs` 升到 0.13+ 会把
   `ArrayBuffer::as_bytes` 变成 `unsafe fn`（本仓 `#![forbid(unsafe_code)]`），
   以及"库算出来的形状不是生态在读的那串字节"（纪律④）。
4. **不能复用的是"行为形状"**：`util.diff` / `assert` 的 diff、`inspect` 的
   换行、`node:url` 的转义、`typebox` 的错误形状、SDK 的 `fuzzyMatch` 打分、
   `Intl.NumberFormat.formatToParts` 的分段。这些不是"没有库"，是"库的输出
   不是生态在读的那串字节"。
5. **进度**：`node:*` **24 族全部已 Rust 化**（第八轮把 `http` 的**服务端半边**
   落地：Rust 侧 `tiny_http 0.12` 持有 listener 生命周期，JS 侧只留 Node 形状的
   `Server` / `IncomingMessage` / `ServerResponse`；第六轮把 `events` / `stream` /
   `readline` / `module` / `timers` / `timers/promises` / `async_hooks` 一并搬出
   prelude，加上第五轮的 `fs` 原生面与 `child_process`）；第九轮把 P3 的第一个
   面 `typebox` 按"规则进 Rust、顺序留 JS"搬成 Rust 拥有的虚拟模块；第十四至
   十六轮再把 `pi-tui` 文本面（`src/tui/` 1,976 行，4 个导出，差分 0）与
   `Intl`（`src/intl/` 3,335 行，Segmenter / PluralRules / NumberFormat /
   getCanonicalLocales）搬进 Rust；虚拟模块总数 **25**（24 个 `node:*` + `typebox`）；
   prelude 从 17,631 行降到 **6,950 行**（−61%）；
   `cargo test -p pi-extensions --offline --no-fail-fast` 实测 **1,038 通过 /
   0 失败**（53 个 suite）；`node:*` 差分门全绿（`http` / `typebox` 按效果断言，
   见 §2.9 / §2.10）。剩余的 Rust 侧可复用能力（`ModuleDef` / `BuiltinLoader` /
   `Bundle` / `AsyncRuntime`）逐条复核，见 §2.8 P5。

   **第十六轮新增一个不靠估计的口径**：把兼容性换算成"生态语料里有多少个触点
   被覆盖"——`node:*` 导入点 **96.3%**（3,067 里 2,954）、Web 全局量引用
   **78.7%**（4,839 里 3,810），合计 **85.6%**。方法、语料与全部缺口明细见
   §2.16 E。这个数字取代了此前所有"阶段等权百分比"里的估计成分。
6. **兼容性的排序依据本轮第一次变成实测**：对 npm 语料（299 包）统计
   `require`/`import` 的模块频次，得到
   `path 933 · fs 874 · crypto 316 · os 197 · child_process 159 · url 127 ·
   stream 98 · util 82 · assert 81 · http 80 · net 73 · buffer 60 · module 51 ·
   worker_threads 39 · events 36 · process 28 · async_hooks 28 · zlib 20 ·
   readline 14 · tls 11 · string_decoder 10 · https 9 · vm 8 · dns 5 · timers 1`。
   现在前 15 位**全部由 Rust 拥有**（本轮把 159 次的 `child_process`、98 次的
   `stream`、36 次的 `events`、51 次的 `module` 收进来）。**第十六轮用更大的
   语料和更严的统计法重跑**（`from` / `require(` 两种形态分别匹配，41 个
   specifier / 3,067 个导入点，见 §2.16 E1），排序结论一致；**并且第一次把
   Web 全局量也纳入同一个口径**，得到的结论是排期要改：缺口的大头不在
   `Intl`（语料 0 次）而在 Web 平台面（1,029 次引用，§2.16 E2/E3）。

   下一张按频次排的表属于 Web 面：`http`（80）是第一方阻塞（`pi-mcp-adapter` 的 OAuth 回调
   server 只用到 8 个名字），`net`/`tls`/`dns`/`worker_threads` 是它之后的
   自然顺序。
7. **第七轮的新事实有两条改变了排序**：`tiny_http` 已进缓存，`node:http` 的
   实现成本从"要联网 + 要选型"降到"只差写 op"；`rquickjs 0.14.0` 新增了
   `DOMException` intrinsic 与两个真实缺陷修复，升级的**唯一**挡路石仍是
   0.13 起的 `ArrayBuffer::as_bytes` unsafe 化，而本仓已有 `[patch.crates-io]`
   的 vendored 口子可以解掉它（§2.8 P4）。
8. **第九轮把 P4b 的一个假设变成了实测事实：引擎侧根本没有 `Intl`。**
   解包 `rquickjs-sys-0.14.0.crate` 后确认它 vendor 的是 **quickjs-ng 0.16.2**
   （不是 Bellard 原版），`quickjs.c` 里 `Intl` 出现 **0 次**、`quickjs.h` 无
   任何 `intl` 符号；quickjs-ng master（0.17.0）同样为 0。这条把 P4b 从
   "找一个现成的 Intl 实现" 改写成 "`icu_* 2.3` 是唯一数据来源、ECMA-402
   形状 100% 自建" —— 库从"可选"变成"必需"，工作量估算要上调（§2.10 Q1）。
9. **第十轮把第九轮的推论兑现了**：`Intl.Segmenter` 已从 `unicode-segmentation`
   换成 `icu_segmenter` 2.3.0，与 Node 的对拍从 40/42 变成 **42/42**，
   `granularity: "sentence"` 也从"具名抛错"变成可用，`isWordLike` 从字符集
   推断变成 ICU 的 `Word_Break` 标签。分歧表 33 → **32**，无新增（§2.11）。
10. **第十一轮把 `Intl.PluralRules` 也接上了 CLDR**（`icu_plurals`）。分歧表
    32 → **21**，同样零新增。`fr` / `ru` / `lt` / `zh` / `sr` / `de` 不再抛错，
    而且是对着自己语言的真实规则回答，不是英文规则的猜测（§2.12）。
11. **第十二轮推翻了第十一轮对 `Intl.NumberFormat` 的库估算**：ICU4X 2.3 **没有
    `NumberFormatter`**。真实分工是 `icu_decimal`（decimal + compact）+
    `icu_experimental::dimension`（currency / percent / unit）+ `fixed_decimal`
    （全部数值选项的预舍入），scientific 与 range **全生态无库**。同时，
    `shapes.absent` 那八个缺失构造器**全部有库**（§2.13）。
12. **第十二轮第一次量化了宿主全局面：61 个名字里 27 在 / 34 缺。** 最刺眼的是
    `Event` / `EventTarget`——`AbortController` 已经装上了，却依赖一个没装的
    全局。`WebAssembly` 缺失同样反直觉：本 crate 已用 wasmtime 托管 `.wasm`
    扩展，JS 侧却看不到这个全局。这条把"下一刀砍哪"从阶段编号改回生态压力。

13. **第十七轮把"不用自己实现"落到了两条硬结论上。** 其一，`DOMException` **是引擎自带的类**——`rquickjs-sys 0.12.2` vendor 的 quickjs-ng 0.15.1 在 `JS_AddIntrinsicAToB`（和 `atob`/`btoa` 同一条初始化链）里安装它，规范级 `code`（AbortError 20 / TimeoutError 23），于是 abort 理由与 `getRandomValues` 的错误改用真 `DOMException`，**关闭 1 条具名分歧**；其二，TS→JS 的类型擦除可以直接用 `swc_ts_fast_strip 58.0.0`（Deno 的 strip pass），它的 SWC 依赖与本仓 workspace pin 逐条相同，**只加 1 个 crate** 就能退役 `src/ts_transpiler.rs` 686 行里的自建驱动。同一轮把 LLRT（已发布、Apache-2.0、但 pin `rquickjs ^0.11`）登记为 W1/W4/W5/W7 的**语义参照**，把 `deno_ast`（会拉第二棵 SWC 树）与 `deno_web`/`deno_node`（V8）排除。

---

## 1. 判据：什么叫"能用库"

"能复用库就不要自己实现"要能落地，得先把"能"字拆成三个互不相同的判据。
上一轮把第②条写成"离线够得着"，于是把"镜像缓存里没有"误判成了"上游没有"，
本轮把第②条改回它本来的意思：

| # | 判据 | 怎么验 | 本轮实测 |
|---|---|---|---|
| ① | **上游存在** | `https://crates.io/api/v1/crates/<name>` 有 `max_version` | 候选全部成立 |
| ② | **本机能取到** | 缓存命中，或 `/tmp` 探针跑 `cargo add` + `cargo fetch`（`ustc` 镜像，网络可达） | 15 个候选全部 `cargo fetch` 成功 |
| ③ | **本仓允许用** | `#![forbid(unsafe_code)]` + MSRV 1.95 + edition 2021，族内往往只有部分 API 可达 | `oxc_parser 0.152` 要 1.96 → 不可用；`rquickjs 0.13` 把 `ArrayBuffer::as_bytes` 变 `unsafe` → 不可升 |

第①条成立、第②条不成立 → **是缺口，要写进边界**（本轮只剩网络不可达的环境）。
第①条与第②条成立、第③条不成立 → **是设计约束，要写进选型理由**。
三条都成立 → 才是"能用库"。

另外还有第④条，它不是判据而是纪律：**库能算，但算出来的形状不是生态在读的
那一串字节时，也不能用**（§2.3）。判据②只回答"拿不拿得到"，不回答"能不能用"。

---

## 2. 库地图（判据实测；2.1–2.5 为第三轮，2.6 为第四轮，2.20 为第二十轮联网复核，2026-10-02）

### 2.1 A 表：已采纳（现 `pi-extensions/Cargo.toml`）

已采纳（现 `pi-extensions/Cargo.toml`）：

| 库 | 离线版本 | 用在哪 |
|---|---|---|
| `regex` | 1.13.1 | `util.stripVT` 的 VT/OSC 模式、`MIMEType` 字符类 |
| `encoding_rs` | 0.8.35 | WHATWG 编解码（`string_decoder` / `buffer`） |
| `base64` / `hex` | 0.22 / 0.4 | Node 的两种字节渲染 |
| `flate2` / `crc32fast` / `zstd` | — | `node:zlib` |
| `sha1` / `sha2` / `hmac` / `md-5` | — | `node:crypto` |
| `ipnet` | 2.12.2 | `BlockList.addSubnet` 的前缀判定 |
| `icu_segmenter` | 2.3.0 | `Intl.Segmenter`（UAX #29，grapheme / word / sentence；**第十轮从 `unicode-segmentation` 换入**，见 §2.11） |
| `icu_plurals` / `icu_locale_core` / `fixed_decimal` | 2.3.0 / 2.0.0 / 0.7.2 | `Intl.PluralRules`（CLDR 基数/序数规则，**第十一轮迁入 Rust**，见 §2.12） |
| `nix`（`signal`） | 0.29.0 | `process.kill`；`forbid(unsafe_code)` 下唯一安全的 `kill(2)` |
| `walkdir` / `reqwest` / `swc_*` / `wasmtime` | — | 目录遍历 / `fetch` / 转译 / `.wasm` |
| `globset` / `filetime` | 0.4.20 / 0.2.29 | 第四轮为 `fs.globSync` / `fs.utimesSync` pin；`walkdir` 复用 |
| `tempfile`（`Builder::permissions`） | 3.27.0 | 第四轮 `fs.mkdtemp`：`tempdir_in` + 0700 权限 + `keep()` |
| `sysinfo`（`system`） | 0.39.6 | `process.memoryUsage().rss` / `availableMemory()`（`getrusage` 给的是高水位，不是当前值） |
| `nix`（`signal` `process` `user` `resource` `time`） | 0.29.0 | `process.kill` / `getppid` / `getuid` / `getrusage` / `clock_gettime` |

实测可加（等 P2-B..F、P3、P4 落位时直接进依赖表）：

| 库 | 拟用于 | 备注 |
|---|---|---|
| `nix`（`process` `term` `resource` `user` `hostname` `poll`） | `process` / `readline` | 只加 feature，不加包；`getrusage` 的 `ru_maxrss` 单位随平台变（macOS 字节 / Linux KiB） |
| `os_pipe` 1.2.3 + `wait-timeout` 0.2.1 | `child_process` 的双向管道与带超时的 `wait` | `std::process` 只给单向管道 |
| `filetime` 0.2.29 | `fs.utimes` | `std::fs` 没有设置 mtime 的 API |
| `memmap2` 0.9.11 | 大文件 `readFile` 零拷贝 | crate 内部 unsafe 不影响本仓 |
| `globset` 0.4.20 + `ignore` 0.4.33 | `fs.glob` / `node_modules` 遍历 | `ignore` 比 `walkdir` 重，只在真需要 `.gitignore` 语义时用 |
| `signal-hook` 0.4.4（`flag`） | `process.on("SIGINT")` | 只置 `AtomicBool`，由 reactor 轮询，形状与 Node 一致 |
| `event-listener` 5 | `EventEmitter` 的唤醒记账 | 替代自建 wait/notify |
| `tokio-stream` 0.1 | `Readable.from(asyncIterable)` | 现成适配 |
| `blake3` 1.x / `glob` 0.3.4 | （非 Node 内建）加密哈希 / 轻量匹配 | 记着，暂不加 |
| `num_cpus` / `home` | `os.availableParallelism()` / `homedir()` 兜底 | `os` 已自建，这里是第二来源 |
| `unicode-linebreak` / `unicode-display-width` / `unicode-truncate` | `pi-tui` 与 SDK 组件的宽度截断 | **不**用于 `inspect` 换行（§2.3） |
| `ropey` 1.6.1 | Editor 的数据通路 | 只解决"别反复搬内存" |
| `notify` 8.2.0 | `fs.watch` / `fs.watchFile` 的内核事件源 | 本轮 `cargo fetch` 实测通过；FSEvents/kqueue 全在 crate 内部 |
| `icu_plurals` `icu_decimal` `icu_datetime` `icu_segmenter` `icu_locale_core` `icu_collator` `icu_list` `fixed_decimal` | `Intl.*` 的数据与算法（ICU4X 2.3，MSRV 1.88） | 数据可复用，**形状**仍要自己写（判据④） |
| `tempfile` 3.27.0 | `fs.mkdtemp` / 原子写 | **已采纳**（第四轮，见 A 表） |
| `shared_child` 1.1.2 / `command-group` 5.0.1 | `child_process` 的多线程读管道 / `detached` 进程组 | 与 `os_pipe` 二选一，先做 `os_pipe` 探针 |
| `sourcemap` 9.3.2 | `module` 的 stack trace 来源映射 | 只在扩展真的带 sourcemap 时启用 |
| `brotli` 9.0.0 | `zlib.createBrotliCompress/Decompress` | Node 有这一族，本仓现在缺 |
| `tungstenite` 0.30.0 | WebSocket 全局（生态里的 `ws` 包） | 边界清单里的最后一条，可从"缺"改"可加" |
| `dirs` 7.0.0 / `whoami` 2.1.3 | `os.homedir()` / `os.userInfo()` 的第二来源 | `os` 已自建，仅在自建与 Node 不符时启用 |
| `nucleo` 0.5.0 / `fuzzy-matcher` 0.3.7 | autocomplete 的候选排序 | **不**能替换 SDK `fuzzyMatch` 的打分（§2.3） |
| `chardetng` 1.0.0 | 编码嗅探（Node `Buffer` 没有，`iconv-lite` 有） | 非 Node 内建，记着 |
| `oxc_parser` 0.152.0 | 更快的 TS 解析 | MSRV 1.96 > 本机 1.95 → **不可用**，转译继续 SWC |
| `portable-pty` 0.9.0 | 真 pty（`node-pty` 类扩展） | readline 不需要；生态里若出现 `node-pty` 再评估 |
| `rquickjs` 0.13 / 0.14 | 引擎自身升级 | 0.13 起 `ArrayBuffer::as_bytes` 变 `unsafe fn` → `forbid(unsafe_code)` 下不可升 |
| `flume` 0.12.0 | 内部 mpsc（非 Node 语义） | 已有 tokio，不需要 |

### 2.2 B 表：上游存在、本机需一次网络 fetch（第四轮已把 `notify 8.2` / `icu_* 2.3` 等降级为缓存命中，见 §2.6 E1）

2026-10-02 第三轮的探针（`/tmp/probe-net2`）：`cargo add` 后 `cargo fetch`
一次拉齐，无失败、无版本冲突。上一轮记的"索引里没有 / 传递依赖缺"全部是本机
缓存的现象，不是上游的事实 —— 网络可达时**不再构成缺口**。

| 库 | fetch 到的版本 | MSRV | 判据③ 结论 |
|---|---|---:|---|
| `notify` | 8.2.0（9.0.0-rc.5 未采纳） | 1.77 | 可用；`fs.watch` 的边界解除 |
| `icu_plurals` `icu_decimal` `icu_datetime` `icu_segmenter` `fixed_decimal` `icu_collator` `icu_list` `icu_locale_core` | 2.3.0 / 0.7.2 | 1.88 | 可用；`Intl` 的数据边界解除，形状边界保留 |
| `dirs` / `whoami` | 7.0.0 / 2.1.3 | — | 可用 |
| `sourcemap` / `wax` / `brotli` | 9.3.2 / 0.7.0 / 9.0.0 | ≤1.85 | 可用（已 fetch） |
| `tungstenite` | 0.30.0 | — | 上游在（crates.io 元数据）；未进本轮 fetch 探针，接入前重测 |
| `nucleo` / `fuzzy-matcher` | 0.5.0 / 0.3.7 | — | 可用但选型上让位给"形状"纪律（§2.3） |
| `chardetng` / `portable-pty` / `flume` | 1.0.0 / 0.9.0 / 0.12.0 | — | 可用，暂无接入点 |
| `oxc` / `oxc_parser` | 0.152.0 | **1.96** | **不可用**：本机 toolchain 1.95；转译继续 SWC |
| `oxc_resolver` | 11.24.3 | 1.95.0 | **可用**（MSRV 恰好等于本机）：Node 的 ESM/CJS 解析算法现成；本仓的 `loader.rs` 解析可以只保留"路径作用域检查"，把裸名解析交给它 —— 改动大，列为 P5 备选 |
| `resolvo` / `nodejs-resolver` / `swc_ecma_loader` | 0.12.1 / 0.1.1 / 27.0.0 | ≤1.85 | 可用；`swc_ecma_loader` 已在 swc 图里，`resolvo` 是通用 SAT 解析不是 Node 语义 |
| `rolldown` | 1.2.12 | — | 可用但是 bundler（打包器），本仓不打包，不需要 |
| `rquickjs` 0.13 / 0.14 | 0.14.0 | 1.87 | **不可升**：0.13 起 `ArrayBuffer::as_bytes` 是 `unsafe fn`，与本仓 `forbid(unsafe_code)` 冲突 |
| `deno_core` / `deno_node` / `napi` / `boa_engine` / `rusty_v8` | 0.412 / 0.197 / 3.14 / 0.22 / 0.32 | — | **架构证据**，不是候选依赖（§2.5） |
| `llrt_*`（`llrt_fs` / `llrt_child_process` / `llrt_stream` …） | 0.8.1-beta（无 stable） | — | 只有预发布、且绑 `rquickjs ^0.11`，**只作参照源码**，不进依赖 |
| `ferrijs` / `ferrijs-std` / `ferrijs-bundle` | 0.5.0 | — | QuickJS 上的 Node/web stdlib，绑 `rquickjs 0.13`、单人维护 → 高风险的**参照**，需 spike 才谈采纳 |
| `node-builtins` | 0.1.0 | — | 名册类 crate；本仓已手写导出表 + 一致性门禁，不需要 |

### 2.3 C 表：能取到但刻意不用（理由比"没有库"重要）

| 候选 | 为什么不 |
|---|---|
| `url` / `idna` / `percent-encoding` 做 `node:url` | 实测三处与 Node 不同（转义集合、`file://host/…`、相对解析）。**规范一致 ≠ 行为一致** |
| `similar`（离线 2.7.0）/ `imara-diff`（离线 0.1.8）做 `util.diff` 与 `assert` 的 diff | Node 的 `diff` **就是**它自己那份 `Int32Array` Myers 的逐行输出；两个实现都能算"最小编辑"，但 hunk 边界与行标记不同 |
| `textwrap` 做 `inspect` 换行 | Node 的换行由 `isBelowBreakLength`（条目数算两次 + `start` 里 `+ 10`）与数组的 `groupArrayElements` 列打包决定 |
| `jsonschema` 做 `typebox` 校验 | 生态要的是 `typebox` 自己的 `TypeBoxError` 与 `path` |
| `similar` / `diff` / `strsim` 做 SDK 的 `fuzzyMatch` | pi 的打分是"连续命中 + `[\s\-_./:]` 词边界 + 前缀"模型，不是编辑距离；排序就是用户看到的列表顺序 |
| `ropey` 替换 prelude 的字符串拼接 | 只解决"别反复搬内存"，不解决"怎么断行" |
| `icu4x` 做 `Intl.NumberFormat` / `PluralRules` / `DateTimeFormat` 的**形状** | 数据本轮已可取（§2.2），但 ECMA-402 的 `formatToParts` 分段、`notation` / `signDisplay` / `roundingMode` 选项、`resolvedOptions()` 的字段名与默认值都是 V8 那份实现定死的；`icu4x` 给的是 skeleton + `FixedDecimal`，不是这套形状。**数据进 Rust，形状自己写** |
| `notify` 做 `fs.watch` 的**事件折叠** | notify 给 `EventKind::{Create,Modify,Remove,Access}`，Node 只给 `"rename" \| "change"` 两个字符串，且 macOS FSEvents 的批量延迟要按 Node 的 `filename` 语义收口。事件源用库，映射与去重必须自建并进差分门 |
| `nucleo` / `fuzzy-matcher` 做 SDK `fuzzyMatch` | 同 `strsim` 一行：库会给一个"更好的"排序，而产品要的是 pi 那条排序 |
| `procfs` / `heim` / `sysctl` 做 `memoryUsage` | 本仓已采纳 `sysinfo`（唯一在 macOS+Linux 同时给出当前 rss 与可回收内存的库）；`getrusage` 的 `ru_maxrss` 是高水位，不满足 `memoryUsage` 语义 |

### 2.4 D 表：逐族选库（第八轮更新：`node:*` 23 族全部完成）

| 族 | 库 | 陷阱 / 边界 |
|---|---|---|
| `process`（已完成，12 族之一） | `sysinfo`(`system`) + `nix`(`resource`,`user`,`process`,`time`) | `ru_maxrss` 无公共字段、单位随平台变（macOS 字节 / Linux KiB）；`nix 0.29` 的 `getgroups` 在 Apple target 被 `cfg` 掉，macOS 只返回主组 |
| `fs` / `fs/promises`（**所有权已完成 2026-10-02**，原生面 P2-C2） | `walkdir` `globset` `memmap2` `filetime` `tempfile` + `notify 8.2`（watch） | 模块对象与校验层已进 Rust（`builtins/fs.rs` + `runtime/fs-module.js`）；剩下的活是 `globSync`/`utimesSync`/`constants` 全表/`watch` 事件折叠（§2.3、§2.6 E1） |
| `child_process`（**已完成 2026-10-02**） | `std::process` + 宿主的 `host_child_read` / `host_child_wait`；`os_pipe` / `wait-timeout` 是下一刀的备选 | 8 个导出已进 Rust 常量表；`fork` 是具名抛错（要 worker 层）。**缺口：Node 的 `spawn` 事件流（`exit`/`close`/`error` 顺序与 stdio 交错）没有库能直接给，只能照 Node 的记账搬** |
| `events` / `stream`（**已完成 2026-10-02**） | 无新依赖（类主体就是实现）；`event-listener` `tokio-stream` `ropey` 只在真要改状态机时用 | 两个片段搬出 prelude；`events` 由 registry 排在其余片段之前 |
| `readline`（**已完成**） | 无新依赖；raw mode 仍是未接的面（`nix(term)::cfmakeraw`） | `terminal: true` 继续是具名抛错；输入走 `host_ui_input` |
| `timers` / `timers/promises`（**已完成**） | 无新依赖：调度早在 `host_timer_after` / `host_timer_clear` | 读 prelude 安装的 `globalThis.setTimeout`，不依赖 prelude 词法绑定 |
| `async_hooks` / `module`（**均已完成**） | 无库，也不该找 | `AsyncLocalStorage` 是栈纪律；`module` 只回答虚拟模块表的问题 |
| `module`（补充） | `sourcemap` 9.3.2 | 只有扩展真带 sourcemap 时启用；QuickJS 的 stack 文本形状仍要自建 |
| SDK（P3，5,021 行） | 无库 | 权威来源改成 Rust 常量表 + 指纹门禁；只有 TUI 组件类留 JS 片段 |
| Web globals + Intl（P4，1,575 行） | `reqwest` / `http` / `bytes`（已在图） + `icu_*` 2.3（数据） + `tungstenite` 0.30（WebSocket） | `DOMException` 在 QuickJS 里没有，记为边界；`Intl` 数据进 Rust但形状自建 |

### 2.5 参照实现：读源码，不引依赖

| 项目 | 它是什么 | 为什么只作参照 |
|---|---|---|
| `awslabs/llrt`（Apache-2.0） | QuickJS + Rust 实现 Node/web builtins；`llrt_fs` / `llrt_child_process` / `llrt_stream` / `llrt_events` / `llrt_timers` / `llrt_process` / `llrt_modules` / `llrt_crypto` / `llrt_dns` / `llrt_tty` / `llrt_intl` / `llrt_buffer` / `llrt_path` / `llrt_encoding` / `llrt_compression` 逐族都对应本仓剩余 10 族 | 只有 `-beta` 预发布、绑 `rquickjs ^0.11`（与本仓 0.12.2 不兼容，两份 QuickJS 不能共存）；**API.md 的兼容矩阵可直接当我们的差分清单** |
| `deno_node`（MIT） | Deno 的 `ext/node`：119 个 polyfill + Rust ops | 需要 V8；是架构证据不是依赖 |
| `ferrijs` / `ferrijs-std` 0.5.0 | QuickJS 上完整的 Node + web stdlib（WHATWG Streams / Abort / Events / crypto） | 单人维护、发布 <1 个月、绑 `rquickjs 0.13`；值得一次 spike 评估它的 stream/events 实现能否借思路 |
| `salamaashoush/ferrijs` / `pi_agent_rust` | `pi_agent_rust` 的 `extensions_js.rs`（36,549 行）是行为参照 | 同源项目，导出表可直接对照；不能直接搬（本仓 edition 2021 + `forbid(unsafe_code)`） |

**rquickjs 0.12.2 已经在手、但还没用足的能力**（本轮查 `_autodocs` + CHANGELOG）：

| 能力 | 现在 | 可以怎么用 |
|---|---|---|
| `module::{ModuleDef, Declarations, Exports}` | 已有 API，未用 | 数据表类导出（常量、errno、信号名）可直接由 Rust 声明成原生模块，省掉 `install_script` 里手写 `Object.defineProperty` 这一段 |
| `loader::{Bundle, BuiltinLoader, Resolver}` | **已启用**（`loader` feature 已开），未用 | 内建模块的解析与装载可由 rquickjs 承担；本仓现在的 `ExtensionModuleResolver` 还要管路径，可只把"内建模块查找"切过去 |
| `#[rquickjs::module]` 宏、`embed!` | 未启用：`rquickjs-core` 不 re-export 宏 | 要用得把依赖从 `rquickjs-core` 换成 `rquickjs` + `macro` feature。收益是导出表与实现同源；成本是依赖形态变化，需要一次独立提交 |
| `WriteOptions` / `WriteOptionsEndianness` | 未用 | 字节码可跨端序复用（与 `embed!` 配套） |
| `NativeLoader`（`dyn-load`） | 未启用 | 与 `pi-native-loader` 重叠，暂不需要 |
| `intrinsic::DOMException` + `Exception::throw_dom`（0.14 新） | 不可用：0.13 起 `ArrayBuffer::as_bytes` 变 `unsafe fn` | 若将来能升引擎（需先绕开 `unsafe` 约束），`DOMException` 边界可直接消掉 |

---

### 2.6 第四轮：全网实测（crates.io API + 本地缓存 + 生态语料）

三轮结论都是"候选存在、能取到"，本轮把它压成可复算的三张表。原始数据：对 149 个
crate 直接打 `https://crates.io/api/v1/crates/<name>`（148 个 200，唯一 404 是
`import-maps` —— 仓库名，不是 crate 名）。

**E1 本轮候选的 crates.io 实况**（`max_stable_version` / 该版本 `rust_version`）：

| crate | 最新稳定 | MSRV | 本地缓存 | 决定的族 |
|---|---|---|---|---|
| `globset` | `0.4.20` | 1.88 | 命中 | `fs.globSync` 的模式语言（minimatch 方言） |
| `filetime` | `0.2.29` | 1.75 | 命中 | `fs.utimesSync`（`std` 只读不写 mtime） |
| `notify` | `8.2.0` | 1.88 | 命中（+`notify-types 2.1.0`、`inotify 0.11.5`） | `fs.watch` 事件源；根 `Cargo.toml` 里那条 `notify = "6.1"` 是死声明，落地时改 `=8.2.0` |
| `ignore` | `0.4.33` | 1.88 | 命中 | `fs.globSync` 的 gitignore 语义（Node 不读 ignore，故只作备选） |
| `wax` | `0.7.0` | 1.85 | 命中 | 备选 glob 方言（比 globset 更严格，不是 minimatch） |
| `memmap2` / `tempfile` | `0.9.11` / `3.27.0` | 1.65 / 1.63 | 命中 | `fs.readFile` 大文件快路径 / 原子写 tmp |
| `os_pipe` | `1.2.3` | 1.63 | 命中 | `child_process` 双向管道（`std::process` 只有单向） |
| `wait-timeout` | `0.2.1` | — | 命中 | `spawnSync` 的超时 kill |
| `shared_child` / `process-wrap` / `command-group` | `1.1.2` / `10.0.1` / `5.0.1` | 1.74 / 1.77 / 1.68 | 未命中 | `child_process` 备选：进程组与并发写 stdin/stdout |
| `signal-hook` | `0.4.4` | 1.66 | 命中 | 已有（`process.on("SIGINT")` 的 flag） |
| `portable-pty` | `0.9.0` | — | 命中 | 备选（readline 不需要；`node-pty` 才需要） |
| `ropey` | `1.6.1` | 1.65 | 命中 | `readline`/编辑器的行缓冲（不是断行算法） |
| `rustyline` / `reedline` | `18.0.1` / `0.52.0` | — / 1.95 | 未命中 | **不用**：行编辑是宿主 TUI 的职责，JS 侧 `readline` 只暴露 Interface |
| `tiny_http` / `httparse` | `0.12.0` / `1.10.1` | — | 未命中 | `node:http` server（`pi-mcp-adapter` 的 OAuth 回调 server）|
| `tungstenite` / `tokio-tungstenite` | `0.30.0` | 1.85 | 0.24/0.28（旧） | `WebSocket` 全局 |
| `icu_properties` / `icu_decimal` / `icu_plurals` / `icu_segmenter` | `2.3.0` | 1.88 | 命中 | `Intl.*` 的**数据**（形状自建，见 §2.3） |
| `oxc_resolver` | `11.24.3` | **1.95.0** | 未命中 | 备选：npm 忠实解析（rolldown/vite 用的是它）；本轮**可用**，与第三轮 `oxc_parser 1.96` 的阻塞不是同一个包 |
| `deno_ast` / `node-resolver` | `0.53.3` / `0.97.0` | — | 未命中 | 备选解析器；本仓 `package_resolver` 自建的部分可对照 |
| `wasmi` | `2.0.0` | 1.86 | 未命中 | 备选：`wasmtime 49` MSRV 1.96 不可用；本仓已 pin `wasmtime 22`，暂不换 |
| `nucleo` / `nucleo-matcher` | `0.5.0` / `0.3.1` | — | 命中 | **不用**做 SDK `fuzzyMatch`（§2.3），只可能做 TUI 候选排序 |

结论一：**MSRV 已经漂到 1.95**。`sysinfo 0.39.6`（1.95）、`globset 0.4.20`（1.88）、
`icu_* 2.3`（1.88）都高于 workspace 里写的
`rust-version = "1.85"`；本地 `rust-toolchain.toml` 已经是 1.95，所以这个数字该
跟着改，否则"1.85 可用"是一句没人验证过的话。

结论二：**`fs` 的库现在只剩"要不要用"**：`globset` + `walkdir`（globSync）、
`filetime`（utimes）、`notify 8.2`（watch）三者都已在本地，实现 `fs.*` 剩下的
原生面不需要任何联网动作。

**E2 生态语料：谁真的在被 import**（299 个包，`require`/`import`/`import()` 三种
形态、裸名与 `node:` 双拼写都算）：

| 排名 | 模块 | 次数 | 状态 |
|---|---|---|---|
| 1 | `path` | 933 | Rust 拥有 |
| 2 | `fs` | 874 | Rust 拥有（第四轮，含原生面） |
| 3 | `crypto` | 316 | Rust 拥有 |
| 4 | `os` | 197 | Rust 拥有 |
| 5 | `child_process` | 159 | Rust 拥有（第四轮） |
| 6 | `url` | 127 | Rust 拥有 |
| 7 | `stream` | 98 | Rust 拥有（第六轮） |
| 8 | `util` | 82 | Rust 拥有 |
| 9 | `assert` | 81 | Rust 拥有 |
| 10 | `http` | 80 | **未接，且是第一方扩展在用** |
| 11 | `net` | 73 | Rust 拥有 |
| 12 | `buffer` | 60 | Rust 拥有 |
| 13 | `module` | 51 | Rust 拥有（第六轮） |
| 14 | `worker_threads` | 39 | 未接 |
| 15 | `events` | 36 | Rust 拥有（第六轮） |

`http` 的位置不是统计噪声：`pi-mcp-adapter/dist/mcp-callback-server.js`（440 行）
就是 `import { createServer } from "http"` 的 OAuth 回调服务器，用到的面极小 ——
`createServer(handler)` / `listen(port, host, cb)` / `close(cb)` / `unref()`，
加上 `req.url` / `req.headers.host` / `res.writeHead` / `res.end`。这 8 个名字
就是 `node:http` 的**第一交付集**；`@hono/node-server`、`@modelcontextprotocol/sdk`、
`express`、`undici` 也在同一张表里，说明它不是可选面。

`worker_threads` 的 39 次集中在 `synckit`、`node-pty`、`undici`、`pi-mcp-adapter`
的 `mcp-script-worker.mjs`（与 `vm` 一起用）。这里没有可复用的库：正确做法是
rquickjs 自己的 `AsyncRuntime` + `Runtime::spawn`（`parallel` feature 已开）起一个
独立 QuickJS runtime，再用 `host_call` 之外的 `MessagePort` 形状把两边连起来 ——
是**引擎能力**，不是 crate。

**E3 rquickjs 0.12.2 的可用面**（直接读 `~/.cargo/registry/src/*/rquickjs-core-0.12.2/src/`，
不是读文档）：

| 能力 | 位置 | 对本仓的意义 |
|---|---|---|
| `Module::declare_def` + `ModuleDef` | `value/module.rs:281` | 数据表族（`constants` / errno / signal 名）可以声明成原生模块，省掉手写 install script 里的 `Object.defineProperty` |
| `loader::BuiltinLoader` / `Resolver` 组合 | `loader/builtin_loader.rs` | 内建模块查找可交给引擎；路径解析仍归本仓 `package_resolver` |
| `Bundle` + `HasByteCode` + `WriteOptions` | `loader/bundle.rs` | `include_str!` 的片段可换预编译字节码（跨端序复用） |
| `Class` / `Trace` / `JsLifetime` | `class.rs` | 想把 Rust struct 变成 JS 类时的唯一安全路径（本仓尚未用到） |
| `ArrayBuffer` / `TypedArray` / `Proxy` / `Promise` / `BigInt` | `value/*` | 已有，`node:buffer` 在用 |
| **没有** `as_map` / `as_set` / `as_date` / `as_regexp` / `get_own_property_descriptor` | `value/object.rs` | 这是 `assert` 比较器与 `ReadStream` 类壳留在 JS 的**唯一**理由（§2.3） |
| `macro` feature（`#[rquickjs::module]` / `embed!`） | `rquickjs` 0.12.2 是薄壳 crate；本仓只依赖 `rquickjs-core` | 换依赖形态是独立提交（P0'），不阻塞任何族 |


### 2.7 第五轮：全网库检索（crates.io API 实测 MSRV，2026-10-02）

第四轮把"能不能取到"钉死了；本轮换一个问法：**剩余族的候选，本机工具链
（1.95）能不能装下**。直接打 `https://crates.io/api/v1/crates/<name>`，取
`max_stable_version` 与该版本的 `rust_version`，40 个候选一次跑完（原始输出
见 `docs/ARCHITECTURE_PI_EXT_RUST.ansi.txt` 的【3】第五轮）。

| 候选 | 最新稳定 | MSRV | 决定的族 | 结论 |
|---|---|---|---|---|
| `tiny_http` / `httparse` | `0.12.0` / `1.10.1` | 未声明 | `node:http` server（`pi-mcp-adapter` 的 OAuth 回调） | 可用；第一交付集 8 个名字 |
| `mio` / `socket2` | `1.2.3` / `0.6.5` | 1.71 / 1.70 | `net` 的事件源与 socket 选项 | 可用（`net` 目前只有地址面） |
| `rustls` / `rustls-pemfile` | `0.23.45` / `2.2.0` | 1.71 | `tls` 握手 | 可用；根证书走 `webpki-roots`，不引 OpenSSL |
| `hickory-resolver` | `0.26.3` | 1.88 | `dns.lookup` / `dns.resolve` | 可用；纯 Rust、async |
| `wasmi` | `2.0.0` | 1.86 | `vm` 的隔离执行 | 可用；`wasmtime 49` 要 1.96，本仓已 pin 22 |
| `tungstenite` / `tokio-tungstenite` | `0.30.0` | 1.85 | WebSocket 全局（生态里的 `ws`） | 可用 |
| `icu_properties` / `icu_decimal` / `icu_plurals` / `icu_segmenter` / `icu_collator` / `icu_datetime` / `icu_list` | `2.3.x` | 1.88 | `Intl.*` 的**数据** | 可用；形状仍按判据④自建 |
| `oxc_resolver` | `11.24.3` | **1.95.0** | npm 解析的第二来源 | 可用（与 `oxc_parser 0.152` 要 1.96 不是同一个包） |
| `event-listener` / `tokio-stream` | `5.4.2` / `0.1.19` | 1.60 / 1.71 | `EventEmitter` 唤醒 / `Readable.from` | 可用 |
| `ropey` | `1.6.1` | 未声明 | `readline` 行缓冲 | 可用（断行算法仍自建） |
| `brotli` / `zstd` | `9.0.0` / `0.14.0` | 1.59 / 1.64 | `zlib` 家族缺口（Node 有 brotli） | 可用 |
| `memmap2` / `signal-hook` / `portable-pty` | `0.9.11` / `0.4.4` / `0.9.0` | 1.65 / 1.66 / — | 大文件 / 信号 / 真 pty | 可用 |
| `shared_child` / `command-group` / `process-wrap` | `1.1.2` / `5.0.1` / `10.0.1` | 1.74 / 1.68 / 1.87 | 子进程备选（真双向管道与进程组） | 可用 |
| `encoding_rs` / `url` / `mime` / `http` | `0.8.42` / `2.5.8` / `0.3.17` / `1.5.0` | 1.88 / 1.63 / — / 1.57 | 已用族的第二来源 | 可用 |
| `camino` / `percent-encoding` / `form_urlencoded` / `serde_urlencoded` | `1.2.6` / `2.3.2` / `1.2.2` / `0.7.1` | 1.61 / 1.51 / 1.51 / — | 路径与表单 | 可用 |
| `rustyline` / `reedline` | `18.0.1` / `0.52.0` | — / 1.95 | 行编辑 | **不用**：行编辑是宿主 TUI 的职责 |
| `globset` / `filetime` / `tempfile` / `notify` / `ignore` | `0.4.20` / `0.2.29` / `3.27.0` / `8.2.0` / `0.4.33` | 1.88 / 1.75 / 1.63 / 1.77 / 1.88 | `fs` 族 | 三个已 pin，`notify` 待 `watch` |

三条结论：

1. **没有"上游有、装不下"的候选**：唯一超过 1.95 的是 `oxc_parser 0.152`（1.96）
   与 `reedline 0.52.0` 的等号边界，两者都不在产品路径上。剩下 38 个候选全部
   ≤ 1.95。
2. **`notify 8.2.0` 的 MSRV 是 1.77**（第四轮记的 1.88 是错的；1.88 是
   `globset` / `ignore` / `icu_*` / `encoding_rs 0.8.42` 的数字）。修正后
   `fs.watch` 不受 MSRV 约束。
3. **"用库"的边界仍然只有判据③与判据④**：MSRV 已经不是门槛，剩下的全是
   形状问题（`EventKind → "rename"/"change"`、`formatToParts`、
   `fuzzyMatch` 打分）。

### 2.8 第七轮：全网库检索（crates.io 全量 + rquickjs 0.14 变更 + 缓存复核，2026-10-02）

第六轮把 `node:*` 收口后，剩下的 prelude 只有四块（SDK 2,625 / pi API +
autocomplete + typebox 3,094 / Web+fetch 323 / Intl 955），本轮的问法因此换成
"**把每一块落到最合适的 crate 上，并说清哪一块没有可复用的 crate**"。三条实测：

| 探针 | 做法 | 结果 |
|---|---|---|
| P1 版本 | 150 个候选逐打 `crates.io/api/v1/crates/<name>`，取 `max_stable_version` / `updated_at` | 全部 200；无"上游没有"的候选 |
| P2 MSRV | 其中 105 个取目标版本的 `rust_version`，与本机 1.95.0 比 | 只有 `oxc_parser 0.152`（1.96）与 `reedline 0.52.0`（1.95 边界）越线，都不在产品路径 |
| P3 缓存 | scratch crate `cargo fetch`（`ustc` 镜像） | `tiny_http 0.12.0` + `httparse 1.10.1` + `chunked_transfer 1.5.0` 落缓存，P4a 最后一个联网成本清零；第八轮实测 `tiny_http` 够用，`httparse` / `chunked_transfer` 未被引用 |

#### P2 关键 MSRV（目标版本 / MSRV / 用在何处）

| 面 | crate | 版本 | MSRV | 结论 |
|---|---|---|---|---|
| `node:http` server | `tiny_http` | 0.12.0 | 未声明（edition 2018） | **已接线**（第八轮）：`Server::http` / `server_addr` / `recv_timeout` / `unblock` / `request.respond` 就是全部所需面 |
| 同上（解析） | `httparse` | 1.10.1 | 未声明 | 已在 `Cargo.lock`（hyper 传递依赖） |
| 并发/事件源 | `mio` / `socket2` | 1.2.3 / 0.6.5 | 1.71 / 1.70 | 可用；`net` 出站 TCP 的前置 |
| TLS | `rustls` / `webpki-roots` / `rcgen` | 0.23.45 / 1.0.9 / 0.14.10 | 1.71 / 1.70 / 1.88 | 可用；纯 Rust，不引 OpenSSL |
| DNS | `hickory-resolver` | 0.26.3 | 1.88 | 可用；async、纯 Rust |
| WebSocket | `tungstenite` | 0.30.0 | 1.85 | 可用；缓存里仍是 0.24/0.28，要一次 fetch |
| WASM 沙箱 | `wasmi` | 2.0.0 | 1.86 | 可用；`wasmtime 49` 要 1.96，本仓 pin 22 |
| npm 解析 | `oxc_resolver` | 11.24.3 | 1.95.0 | **可用（= 本机）**；与 `oxc_parser 1.96` 不是同一包 |
| Intl 数据 | `icu_properties` / `icu_decimal` / `icu_plurals` / `icu_segmenter` / `icu_collator` / `icu_datetime` / `icu_list` / `icu_locale` / `fixed_decimal` / `icu_provider_blob` | 2.3.x / 0.7.2 | 1.88 | 可用；`icu_provider_blob` 让数据打成单 blob |
| 转译 | `swc_ecma_*`（已在用）/ `swc_core 81.0.2` | 45.x 等 | - | 继续 SWC；`oxc_parser` 被 MSRV 挡住 |
| 文件匹配 | `globset` / `walkdir` / `ignore` | 0.4.20 / 2.5.0 / 0.4.33 | 1.88 / - / 1.88 | `globset`+`walkdir` 已用；`ignore` 只在要 `.gitignore` 语义时加 |
| fs 元数据 | `filetime` / `tempfile` / `notify` | 0.2.29 / 3.27.0 / 8.2.0 | 1.75 / 1.63 / 1.77 | 前两个已 pin；`notify 8.2.0` 是 `fs.watch` 的候选 |
| 子进程 | `os_pipe` / `wait-timeout` / `shared_child` / `command-group` / `process-wrap` | 1.2.3 / 0.2.1 / 1.1.2 / 5.0.1 / 10.0.1 | - / - / 1.74 / 1.68 / 1.87 | 双向管道与进程组备选，全部可用 |
| 事件/流 | `event-listener` / `tokio-stream` / `futures` | 5.4.2 / 0.1.19 / 0.3.34 | 1.60 / 1.71 / 1.71 | 可用；只在改状态机时才用 |
| 文本 | `ropey` / `memchr` / `unicode-width` / `icu_segmenter` / `regex` / `fancy-regex` | 1.6.1 / 2.8.3 / 0.2.2 / 2.3.0 / 1.13.1 / 0.19.2 | - / - / 1.66 / 1.88 / 1.65 / 1.66 | `icu_segmenter` 已在用（第十轮）；`unicode-segmentation` 退回 `pi-tui` 独占 |
| 编码 | `encoding_rs` / `base64` / `hex` | 0.8.42 / 0.23.1 / 0.4.3 | 1.88 / 1.71 / - | 已用；workspace pin 是 0.8.35 / 0.22（升级是独立决定） |
| 压缩 | `brotli` / `zstd` / `flate2` / `crc32fast` | 9.0.0 / 0.14.0 / 1.1.10 / 1.5.2 | 1.59 / 1.64 / 1.67 / 1.63 | `brotli` 补 `zlib` 家族缺口；`brotli 9.0.0` 已在缓存 |
| 时间 | `chrono` / `jiff` / `time` | 0.4.45 / 0.2.37 / 0.3.55 | 1.62 / 1.70 / 1.88 | 已用 `chrono`；`jiff` 是备选 |
| 系统 | `nix` / `libc` / `sysinfo` / `dirs` / `home` / `which` | 0.31.3 / 0.2.189 / 0.39.6 / 7.0.0 / 0.5.12 / 8.0.6 | 1.69 / 1.65 / - / - / 1.88 / 1.70 | `nix`+`sysinfo` 已用；`dirs` 已在 workspace 但 pin 5.0 |
| 并发容器 | `dashmap` / `parking_lot` / `once_cell` / `crossbeam-queue` | 6.2.1 / 0.12.5 / 1.21.4 / 0.3.11 | 1.65 / 1.71 / 1.65 / - | 后两个已用；`dashmap` 只在热更新注册表时用 |
| 终端 | `crossterm`（已在用）/ `console` / `indicatif` | 0.29.0 / 0.16.6 / 0.18.6 | 1.63 / 1.71 / 1.85 | 扩展宿主不用；TUI 是宿主职责 |
| 行编辑 | `rustyline` / `reedline` | 18.0.1 / 0.52.0 | - / 1.95 | **不用**：行编辑是宿主 TUI 的职责 |
| 图形 | `resvg` / `usvg` / `tiny-skia` / `image` | 0.48.1 / 0.48.1 / 0.12.0 / 0.25.10 | 1.85 / 1.85 / - / 1.88 | 扩展里出现图片生成/渲染时再评估 |
| 结构化数据 | `quick-xml` / `roxmltree` / `toml` / `json5` / `yaml-rust2` / `csv` | 0.42.0 / 0.21.1 / 1.1.6 / 1.3.1 / 0.13.0 / 1.4.0 | 1.86 / 1.60 / - / - / 1.85 / 1.73 | 生态里出现对应解析需求时再加 |
| 哈希/密码 | `sha2` / `sha1` / `hmac` / `md-5` / `blake3` / `pbkdf2` / `scrypt` / `aes` | 0.11.0 / 0.11.0 / 0.13.0 / 0.8.1 / 1.8.7 / 0.13.0 / 0.12.0 / 0.9.3 | 1.85 | 前四个已用（pin 0.10/0.10.7/0.12.1/0.10.6）；后四个等 key-based WebCrypto |

#### P4 rquickjs 0.14 变更复核（"能不能升"这个问题的完整答案）

逐条读 `delskayn/rquickjs` 的 `CHANGELOG.md`（master，2026-10-02）：

- **0.13.0（breaking）**：`TypedArray::as_bytes`、`ArrayBuffer::as_bytes`、
  `ArrayBuffer::as_slice` 变成 `unsafe fn`，并删掉了 `AsRef<[T]>` 的安全
  impl（为了修 #736 的真实 UB：安全引用可被同时运行的 JS 改掉）。本仓
  `#![forbid(unsafe_code)]` 直接挡住 —— `node:buffer` / `node:crypto` 的
  TypedArray 通路全依赖这个安全引用。
- **0.14.0（2026-09-17，MSRV 1.87）**：新增 `DOMException` intrinsic
  （`PredefinedAtom::DOMException` / `intrinsic::DOMException` /
  `Exception::throw_dom`），修了 `Ctx::execute_pending_job` 把抛异常的 job
  当成功、`Object::instance_of` 留下挂起异常两个真实缺陷，并支持
  `wasm32-unknown-unknown`。
- **结论**：0.14 的两条硬收益（`DOMException`、pending-job 修复）正好是本仓
  边界清单上登记的两个具名缺口；挡在前面的只有 `as_bytes` 的 unsafe 化。
- **出路不是自己写引擎，而是本仓已经用过的 vendored patch**：
  `[patch.crates-io]` 现在只挂 `vendor/cpufeatures`；第五轮之前挂过
  `vendor/rquickjs-core`（0.9.0 的 `WithFuture::poll` double-drop，见
  `vendor/rquickjs-core/PATCH.md`）。同一个口子可以把 0.14 的 `as_bytes`
  重新暴露成安全 API（unsafe 只存在于 vendored crate 内部，
  `pi-extensions` 的 `forbid(unsafe_code)` 不受影响），或至少钉住 0.12.2
  的行为做 diff。这是一次独立提交，排 **P0''**，不阻塞 P3 / P4。

#### P5 复用 rquickjs 能力的最佳方式（能引擎就引擎，不自己写）

| rquickjs 能力 | API | 用在哪 | 为什么优于自建 |
|---|---|---|---|
| 原生模块声明 | `ModuleDef::declare/evaluate` + `Module::evaluate_def` | 数据表族（`constants` / errno / signal / SDK 命名空间表） | 省掉 install script 里的 `defineProperty` 循环；导出在链接期就是真 ESM 绑定 |
| 内建解析 / 装载 | `loader::{BuiltinResolver, BuiltinLoader}` + `ModuleLoader` | 虚拟模块查表 | specifier 解析交给引擎；路径解析仍归 `package_resolver` |
| 预编译字节码 | `Bundle` + `HasByteCode` + `WriteOptions` / `Module::load::<Declared>` | `prelude.mjs` 与 11 个片段 | 启动期不再解析 16k 行 JS；跨端序复用 |
| 独立 runtime 并发 | `AsyncRuntime` + `ContextBuilder::build_async` + `Ctx::spawn` | `worker_threads`（39 次 import） | 39 次的正确解法是引擎自己的并发原语，不是线程池 |
| Rust 类 | `Class` / `Trace` / `JsLifetime` | 想把 Rust struct 变成 JS 类时 | 唯一安全路径；目前尚未用到 |
| 值类型桥 | `ArrayBuffer` / `TypedArray` / `Proxy` / `Promise` / `BigInt` | `node:buffer` / `node:crypto` | 已在用 |
| 缺失面 | 无 `as_map` / `as_set` / `as_date` / `get_own_property_descriptor` | `node:assert` 比较器 | 这就是比较器留在 JS 片段的唯一理由 |

`rquickjs-core 0.12.2` 已开 `futures` / `parallel` / `loader` 三个 feature，所以
上表第 1/2/4 行今天就能用；第 3 行与第 5 行是独立提交。

#### P6 没有可复用 crate 的地方（不是缺口，是形状）

| 面 | 为什么没有 crate |
|---|---|
| `Intl.*` 的 `formatToParts` / `resolvedOptions` | 数据可以来自 `icu_*`，但分段与选项形状是 ECMA-402 / V8 定的 |
| SDK `fuzzyMatch` 的打分 | `nucleo` / `fuzzy-matcher` 只服务 TUI 候选排序，不暴露 JS 可见的分数序列 |
| `util.inspect` 的换行 / `util.diff` 的 UTF-16 码元 | 库的输出不是生态在读的那串字节 |
| `node:assert` 的比较器 | 要读活值（`Symbol` 身份、`-0`、稀疏 hole），活值不能过 JSON 桥 |
| `fs.watch` 的事件折叠 | `notify` 给 `EventKind`，Node 给 `"rename" \| "change"`，映射要自建并录制差分 |
| `worker_threads` 的 `MessagePort` 形状 | 引擎给 runtime 并发，消息端口的形状要自建 |

**本轮选型映射（剩余面 → crate 决定与成本）**

| 剩余面 | 决定 | 成本 |
|---|---|---|
| P4a `node:http` server | `tiny_http 0.12`（同步、线程/连接，面最小） | **已落地**（第八轮）：`src/http_server.rs` + `runtime/http-module.js` + `host_http_*` 三个同步 import |
| P4b `Intl` 数据 | `icu_* 2.3` + `icu_provider_blob`（数据打成单 blob） | 形状自建 + 差分门 |
| P4b WebSocket | `tungstenite 0.30` | 缓存要一次 fetch |
| P4b DNS | `hickory-resolver 0.26` | async，纯 Rust |
| P2-G `worker_threads` | rquickjs `AsyncRuntime` + `Runtime::spawn` | 引擎能力，无新 crate |
| P3 SDK 命名空间表 | **无 crate** | Rust 常量表 + 指纹门禁 |
| `fs.watch` | `notify 8.2.0`（workspace 现在写 `notify = "6.1"`，要 bump） | 事件折叠自建 |
| `zlib` Brotli | `brotli 9.0.0` | 已在缓存 |
| P0'' rquickjs 升级 | vendored patch（`[patch.crates-io]` 已有先例） | 独立提交，不阻塞 |

---

### 2.9 第八轮：P4a `node:http` 落地（2026-10-02）

**做了什么。** 第七轮把 `tiny_http 0.12` 拉进缓存并把选型定死；这一轮把
listener 那一半真正接上：Rust 持有 socket 生命周期，JS 片段只留 Node 形状。

| 层 | 文件 | 职责 |
|---|---|---|
| 传输 | `src/http_server.rs`（801 行） | `HttpServers` 注册表 + 每 server 一个 OS 线程 + 请求/响应 channel 握手 + 8 MiB body 上限 + 120 s 响应超时 + `bind_addr` / `bind_error` 映射 |
| 模块对象 | `src/runtime/builtins/http.rs` | specifier / aliases / `EXPORTS`（17 项，boot 逐项比对）/ `constants_json()`（63 个状态码 + 35 个方法 + `maxHeaderSize`） |
| 片段 | `runtime/http-module.js`（580 行） | `Server` / `IncomingMessage` / `ServerResponse` / 两个 header 校验器 / 六个客户端半边具名抛错 |
| 接线 | `src/host.rs` | `host_http_listen` / `host_http_respond` / `host_http_close` 三个**同步** import + `http.constants` op + `op_capability` 的 `Http` 门 |

**为什么三个 import 是同步的而不是 async。** `tiny_http` 是阻塞、面向线程的；
把它塞进 `tokio::task::spawn_blocking` 会让一个 blocking-pool 槽位被 listener
终身占住，而那个池是给短阻塞调用用的。所以线程数由"扩展调了几次
`createServer().listen()`"决定，而不是由并发连接数决定 —— 这是该 crate 被写出来
的形状，也是本仓能给它 `#![forbid(unsafe_code)]` 的原因。

**四个实测踩到的点（都不是设计问题，是边界问题）：**

1. **请求体不能 `read_to_end`。** 无 `Content-Length` / `Transfer-Encoding`
   的请求，`as_reader()` 就是裸连接，`read_to_end` 等对端关闭 —— 而每个真实
   keep-alive 客户端都不关，于是 accept 线程 park 满 120 s 响应超时，回一个
   `504` 给一个完好到达的请求。判据必须是头部，不是读。
2. **body 到达不能骑 microtask。** 本仓没有事件循环阶段，两次宿主调用之间
   没人 drain microtask。`data` / `end` 的投递因此是**监听器驱动**的：挂上
   `on("data")` / `on("end")` / `resume()` 才发出，与 Node "handler 先跑、
   body 后到"的顺序一致，但机制不同。
3. **`end(chunk)` 必须先 `write` 再置 `writableEnded`。** 反过来写，
   `write` 会抛 `ERR_STREAM_WRITE_AFTER_END`，`end("…")` 永远发不出去。
4. **body 跨 JSON 边界是 base64。** 片段里用 `Buffer.from(text, "base64")`
   解（`node:buffer` 的 Rust 实现），不再手写第二套解码规则。

**测试口径与其它族不同。** socket 不是能靠"对着 Node 录基线"判定的对象，
所以 `tests/node_http.rs` 断言**效果**：真绑一个端口、用 `reqwest` 真发请求、
看 handler 看到了什么、客户端收到了什么、`close()` 之后端口是否释放。加上
capability 拒绝、客户端半边具名抛错、常量表三组。

**选型复盘（第八轮的库结论）。** `tiny_http 0.12` 够用且是最小面：它只需要
`Server::http` / `server_addr` / `recv_timeout` / `unblock` / `Request::respond`
五个方法，缓存里的 `httparse` / `chunked_transfer` 一个都没用上。`hyper 1.x`
虽然已经在 `reqwest` 图里（不新增包），但要 async 生命周期，且会把 listener
挂到 runtime 上 —— 对"一个扩展起一个回调 server"这个真实形状来说更重。

### 2.10 第九轮：P3 `typebox` 落地 + 全网库复核（2026-10-02）

第八轮把 P2 的 `node:*` 收口到 23 族，第九轮的问题回到"剩下的面该落到哪个
crate 上"。本轮换了三个探针：不再只查 crates.io 的 `max_stable_version`，
而是**把候选 crate 的源码包解包读一遍**（`static.crates.io` 的 `.crate` 是
tar.gz），因为版本号回答不了"它到底带不带这个能力"。

| 探针 | 做法 | 结果 |
|---|---|---|
| Q1 引擎真相 | `curl` 下 `rquickjs-sys-0.14.0.crate` → `tar xzf` → grep vendor 目录 | vendor 的是 **quickjs-ng 0.16.2**（`QJS_VERSION_MAJOR/MINOR/PATCH = 0/16/2`，`quickjs/README.md` 自述是 Bellard 原版的 fork）；`quickjs.c` 中 `Intl` 命中 **0** 次，`quickjs.h` 无 `intl` 符号，无 `intl.c` / `CONFIG_INTL`；quickjs-ng master（0.17.0）的 `quickjs.h` 同样 0 命中 |
| Q2 0.14 打破面 | 读 `rquickjs-core-0.14.0/src/context/ctx.rs:423`、`src/runtime/async.rs` | `Ctx::spawn<F>(&self, future: F) where F: Future<Output = ()> + 'js` —— 与 0.12 同形，`worker_threads` 的选型（`AsyncRuntime` + 独立 runtime）**不变**；`AsyncRuntime` 的 `drive()` / `idle()` / `execute_pending_job()` / `set_loader()` 面也没变 |
| Q3 版本复核 | `index.crates.io` 稀疏索引逐个取 `max_stable`（绕开 crates.io API 的限流） | 与第七轮完全一致：`tungstenite 0.30.0` / `hickory-resolver 0.26.3` / `icu 2.3.1` / `icu_segmenter 2.3.0` / `icu_collator 2.3.1` / `notify 8.2.0`（9.0.0-rc.5 不取）/ `similar 3.2.0` / `nucleo-matcher 0.3.1` / `textwrap 0.16.4` / `crokey 1.5.0` / `cap-std 3.4.6` / `ropey 2.0.0-beta.1`（不取 beta） |
| Q4 生态语料重测 | 对 `packages/coding-agent/examples`（79 示例 + 13 sdk + 1 plugin）与 `packages/**` 源码统计 `import` / `require` specifier | 见下方两张表；**结论是"扩展面只差 5 个内置"，不是十几个** |

#### Q4-A：79 个上游示例实际 import 什么

| specifier | 次数 | 归属 |
|---|---|---|
| `@earendil-works/pi-coding-agent` | 109 | prelude（`@earendil-works/*` 六族之一） |
| `@earendil-works/pi-tui` | 29 | prelude |
| `@earendil-works/pi-ai` | 16 | prelude（部分族已跨进 Rust） |
| `typebox` | 14 | **第九轮搬进 Rust** |
| `node:path` / `node:fs` / `node:child_process` / `node:url` | 13 / 10 / 6 / 4 | Rust |
| `@earendil-works/pi-ai/compat` | 3 | prelude（子路径导出） |
| `@earendil-works/pi-agent-core` / `@earendil-works/chord` | 3 / 3 | prelude |
| `@earendil-works/chord/context` / `pi-coding-agent/experimental/plugin` | 2 / 1 | prelude（**深子路径导出**） |
| `node:os` / `node:readline` / `node:zlib` / `node:util` / `node:module` / `node:fs/promises` | 2 / 2 / 1 / 1 / 1 / 1 | Rust（`fs/promises` 是子路径 specifier，已注册） |
| `@anthropic-ai/sdk` / `@anthropic-ai/sandbox-runtime` / `@earendil-works/gondolin` / `ms` | 2 / 1 / 1 / 1 | **真 npm 依赖，走 `node_modules` 解析** |

**这一栏才是 P5 的真正验收线。** 前 12 行都是本仓自己拥有的模块；最后一行是
生态里真实存在的第三方包，它们在 `node_modules` 里，需要"真解析 +
`node:tls` / `node:https` / `node:zlib` / `node:stream` 全套 + 字节级一致"
才能跑起来。`@anthropic-ai/sdk` 一家就同时要求 `fetch` 的流式 SSE 响应体、
`AbortSignal`、`Headers`、`FormData`，以及 `node:https` 或 `node:tls`。

#### Q4-B：`packages/**` 里 `node:` 的真实频次（哪些是扩展面，哪些不是）

| specifier | 次数 | 是不是扩展面 | 处置 |
|---|---|---|---|
| `node:test` | 37 | ❌ pi 自己的测试，扩展不 import | **不实现**（`assert` 已覆盖扩展需要的部分） |
| `node:perf_hooks` | 4 | ❌ pi 包内部性能埋点 | 不实现 |
| `node:inspector` / `node:inspector/promises` | 1 / 2 | ❌ 调试用 | 不实现（`node:sqlite`、`node:vm`、`node:tls`、`node:https` 各 1–2 次同理） |
| `node:worker_threads` | 2 | ✅ 生态第 14 位（npm 语料 39 次） | P2-G，`AsyncRuntime`，无新 crate |
| `node:tls` / `node:https` | 1 / 1 | ✅ `https` 生态第 17 位（9 次） | 与 P4a 客户端半边同批 |
| `node:stream/promises` | 1 | ✅ | 随 `stream` 族补子路径（`pipeline` / `finished` / `text`） |
| 其余 14 个高频（`path 213` / `fs 158` / `os 134` / `url 50` / `child_process 44` / `assert 35` / `crypto 26` / `net 19` …） | — | ✅ | **已全部 Rust 化** |

**净结论：真正要补的 `node:*` 只剩 `worker_threads` / `https` / `tls` /
`stream/promises` 四个族**，其余高频全在 Rust。这把 P4 的范围从"Web 面一大片"
收成"一个 http 客户端半边 + 两个 TLS 薄包装 + 一个子路径"。

#### 本轮新增的选型判定

| 面 | 候选 crate | 判定 | 理由 |
|---|---|---|---|
| P4b `Intl` 数据 | `icu` 2.3.1 + `icu_properties` / `icu_segmenter` 2.3.0 / `icu_collator` 2.3.1 / `icu_decimal` 2.3.0 / `icu_plurals` 2.3.0 / `icu_datetime` 2.3.0 / `icu_provider_blob` | **必需，且是唯一来源** | Q1 证明引擎侧 0 支持；数据只有 ICU4X 一家 |
| P3 SDK 键解析（`__pi_sdk_parse_key` 3064–3168，约 105 行手写 ANSI 序列解析） | `crokey` 1.5.0 | **可搬，但要过一道对齐** | crokey 的输出是 `KeyEvent`，`pi-tui` 已在用 `crossterm 0.29` 且键名空间与之同源，能直接对齐；不成立就退回自建（判据：库的键名 ≠ pi 的键名） |
| P3 SDK 模糊匹配（3172–3243，约 72 行） | `nucleo-matcher` 0.3.1 | **不搬** | 打分的**字节序列**对扩展可见（返回 index 数组），nucleo 的 score 是 `f32` 且 tie-break 不同 → 纪律④"库的输出不是生态在读的那串字节"。与 §2.8 结论一致，本轮只是复核确认 |
| P3 SDK 换行（3042–3058） | `textwrap` 0.16.4 | **不搬** | 首词不动 / Knuth-Plass 与 pi 自己的 TUI 不同；换行结果逐字节可见 |
| P6c `fs` 越界防护 | `cap-std` 3.4.6 | **可选，不进 P4** | 它是 ambient-authority 拒绝模型，与本仓现有的 capability 清单 + `op_capability` 重构；换它要动 `fs_connector`，收益低于成本 |
| P0' 依赖面收敛 | `swc_core` 81.0.2 | **可做，独立提交** | 现在是 6 个 `swc_ecma_*` 直接依赖（版本各不相同），`swc_core` 是官方聚合包，少 6 条边且版本自动对齐；需先实测 MSRV |
| 独立评估 | `jsonschema` 0.18 → **0.58.4** | **要做，独立提交** | 0.18 是 draft-07 时代；`registerTool` 的 schema 校验遇到 `prefixItems` / `$dynamicRef` 只有新版认。落后 40+ 个 minor，属"能升就升"的 AGENTS 规则范围 |
| 明确不引入 | `deno_core 0.412` / `deno_runtime 0.267` / `boa_engine 0.22` / `v8 152` / `quick-js 0.4.1` / `extism 1.30` | **不用** | 前两个会把整个 `ext/node` polyfill 树与另一套 async 模型拖进来并与 rquickjs 冲突；`boa` 慢且无 node 形状；`v8` 与 QuickJS 二选一；`quick-js` 是另一个 QuickJS 绑定、无 loader / async 生态；`extism` 是另一套 wasm ABI，而本仓已 pin `wasmtime 22` |
| 保持 | `oxc_resolver` 11.24.3 | **可用** | MSRV 1.95 = 本机（与被 MSRV 挡住的 `oxc_parser 0.152` 不是同一个包） |

#### P3 `typebox` 的落地（第九轮代码）

分工一句话：**规则进 Rust，顺序留 JS。**

| 层 | 文件 | 职责 |
|---|---|---|
| 规则 | `src/runtime/builtins/typebox.rs`（315 行，11 个单测） | `MODULE`（specifier `typebox`，alias `@sinclair/typebox`，`EXPORTS = ["Type","Kind"]`）、`enum_members(order, values)`、`literal_keys_of(schema)` |
| 形状 | `runtime/typebox-module.js`（230 行） | `Type.Enum` / `Type.Record` 委托给 Rust op；其余 builder 与 `Optional` / `Readonly` 的 `Symbol.for` 活值标记留 JS |
| 接线 | `src/host.rs` | `typebox.enum` / `typebox.recordKeys` 两个 op（`op_capability` 显式 `=> None`，纯计算无可扣留） |
| 差分 | `tests/typebox_schema.rs`（7 个端到端） | TS 数值枚举反向映射、字符串枚举**声明顺序**、union-of-literals、混合 union 退回 pattern、`Type.Partial`、`pi-ai` 惰性重导出 |

**为什么 `Type.Enum` 不能整个搬。** `serde_json::Map` 是 BTreeMap（没开
`preserve_order`），枚举成员的声明顺序会丢，而扩展读的就是那个顺序。所以
`Type.Enum` 把调用方的 `Object.keys` 顺序当作 `order` 参数一起过桥，Rust 按它
迭代 —— 规则在 Rust、顺序由调用方给。

**为什么 `Optional` / `Readonly` 必须留 JS。** 它们的非枚举 `Symbol.for` 标记
绑在调用方对象的**身份**上；`host_node_call` 往返一次是 `JSON.stringify` /
`JSON.parse`，`Symbol` 身份与 `-0` 都过不去。而 `registerTool` 需要的恰恰是
**丢失**这些标记之后的 `JSON.stringify` 结果，所以这半必须留在能看见活值的
地方。

**为什么其余 builder（`{type:"string"}` 之类）不搬。** 搬过去只换来一次 JSON
往返、零规则收益。

**对 `@earendil-works/pi-ai` 的影响。** `__pi_sdk_module` 新增第 4 个参数
`lazy`（getter 装在 target 上，`enumerable: true`），lazy 名字进 `declared`
集合与 `__pi_sdk_manifest_data[specifier].implemented`；`pi-ai` 的 `Type` 从
`implemented` 移到 `lazy`，写法是
`__pi_sdk_module(name, {…}, {}, { Type: … })` —— **第三个参数是 gaps，第四个
才是 lazy**。

### 2.11 第十轮：P4b-1 `Intl.Segmenter` 换用 ICU4X（2026-10-02）

第九轮证明了引擎侧 `Intl` 命中为 0，于是"库"这件事只剩一个含义：ICU4X 是唯一
数据来源。第十轮把该说的话做完——`Intl.Segmenter` 从 `unicode-segmentation`
换成 `icu_segmenter` 2.3.0，**分歧表从 33 条降到 32 条，且没有新增任何一条**。

#### 为什么换（这是本轮唯一的设计决定）

`unicode-segmentation` 实现的是 UAX #29 的**边界**；UAX #29 不把 CJK / 泰 /
高棉 / 老挝 / 缅甸切分成**词**。这个差别在 Node 上是可见的：

| 输入 | Node（ICU） | `unicode-segmentation` |
|---|---|---|
| `中文分词` | `中文` / `分词` | `中` `文` `分` `词` |
| `ภาษาไทย` | `ภาษา` / `ไทย` | 每字符一段 |

上一轮把它记成"刻意接受的分歧"，理由是 ICU 属于"带数据文件的重依赖"。那条理由
在今天不再成立：数据已经在 `~/.cargo/registry`（`icu_* 2.3` 全套），而这个宿主
要回答的问题**就是** ICU 回答的问题。

#### 选型细节（三条，都是实测）

- **`new_dictionary` 而不是 `new_auto`。** 前者是词表裁剪、确定性、无推理；后者
  是 LSTM 推理引擎，慢且不是 Node `Intl.Segmenter` 的默认行为。配合
  `default-features = false`（不开 `lstm`），`core_maths` 整棵子树不进依赖图。
- **`compiled_data`。** 表烘焙进二进制，没有运行时数据目录要定位、没有
  `DataProvider` 管道，也就没有"数据文件缺失导致分段静默降级"这个失败模式。
- **对拍。** 本仓探针的 20 个输入 × 2 粒度 = 42 条，Node v24.16.0 与
  `icu_segmenter` **42/42 逐条一致**（含 `中文分词` / `ภาษาไทย` / 组合记号 /
  区域指示符 / 全角 / 换行 / 数字）。换之前是 40/42。

#### 顺带多支持了一个粒度：`sentence`

`granularity: "sentence"` 之前在 shim 里被显式拒绝，理由同样是
"`unicode-segmentation` 没有句子裁剪"。`SentenceSegmenter::new` 不需要 lstm，
所以现在三种粒度全部在 Rust 里算，shim 只做参数校验。

`tests/fixtures/intl_node.json` 因此重新录制过一次，并且**录制可证明是纯增量**：
`difflib` 对新旧文件做行级比对，21 个 opcode **全部是 `insert`**，没有 `delete`
也没有 `replace`。基线仍然是一次测量，不是第二次复述。

#### `isWordLike` 从"推断"变成"读取"

旧实现用"这段里有没有 alphanumeric 字符"近似 UAX #29 的 `Word_Break` 派生规则，
对"字母全是组合记号的脚本"是错的。`icu_segmenter` 直接给出 `Letter` / `Number` /
`None` 标签，word-like 就是"非 `None`"——即规范定义本身。

#### 依赖图的变化

`unicode-segmentation` 从 `pi-extensions` 的依赖里**移除**，但没有离开工作区：
`pi-tui` 的 `segments.rs` / `word_navigation.rs` / `components/search.rs` /
`app/mod.rs` 仍在用它，而且那是另一个问题（光标移动的断点），`icu_segmenter`
并不比它更合适。这条边从"两个 crate 共用"变成"各取所需"。

### 2.12 第十一轮：P4b-2 `Intl.PluralRules` 迁 Rust（2026-10-02）

第十轮把 `Intl.Segmenter` 接到 ICU4X 之后，PLUGIN_ECOSYSTEM 里的下一条计划项
就是"`Intl.PluralRules` / `Intl.NumberFormat` 从 JS 迁到 Rust"。本轮做前者，
**分歧表 32 → 21，零新增**。

#### 为什么这条必须搬，而不是"位置对齐"

搬进 Rust 本身没有价值——上一轮的记录里已经写明"只为位置对齐的搬迁违反纪律④"。
搬的理由是另一条，而且是上一轮**证伪了旧理由**：

| | 旧状态（英文限定） | 新状态（CLDR） |
|---|---|---|
| `fr` 的 `0` | 抛 `RangeError` | `one` |
| `fr` 的 `1.5` | 抛 `RangeError` | `one` |
| `ru` 的 `5` | 抛 `RangeError` | `many`（`en` 根本没有这个类） |
| `lt` 的 `0.5` | 抛 `RangeError` | `many`（小数进复数类） |

旧实现里那两张手写表（`__pi_en_cardinal` / `__pi_en_ordinal`）是**按 `en` 写的
规则表**。留着它，"不支持 `fr`"是一个诚实的拒绝；一旦要支持 `fr`，就必须有
CLDR 的全部语言规则——而那正是 `icu_plurals` 的内容。所以"英文限定 → 全语言"
这一步在逻辑上就要求数据进宿主。

#### 一条容易被忽略的坑：操作数不是 double 的属性

ECMA-402 不把 double 交给规则集。它先用该对象自己的 `NumberFormat`
（带 `maximumFractionDigits: 3`）**格式化**，再从那个字符串导出 `n` / `i` /
`v` / `f`。所以舍入必须发生在"这个 double 打印出来的十进制"上，而不是它的
二进制精确值上：

| 输入 | 二进制精确值 | 保留 3 位小数 | Node |
|---|---|---|---|
| `1.0000000001` | `0.99999999989…` | `1.00` → `v=0` | **`one`** |
| `1.005` | `1.00499999999999989…` | `1.00` → `v=0` | **`other`** |

`Decimal::try_from_f64(v, FloatPrecision::RoundTrip)` 拿到的正是最短往返十进制
（`1.005` 就是 `1.005`），再 `round(-3)` / `trim_end()` 就得到与 Node 相同的
位数。直接按 `Magnitude(-3)` 舍入会得到上表第三列，也就是 `toFixed` 那一列——
这正是 `intl.rs` 模块文档里那张表的右边一列。

对拍：探针的 38 个数值 × 基数/序数 = **68/68 与 Node v24.16.0 逐条一致**。

#### `pluralCategories` 是有序的，不能排序

Node 的返回值是**该语言 CLDR 声明顺序**，不是字典序：

| locale | Node |
|---|---|
| `en` 序数 | `["one","two","few","other"]` |
| `en` 基数 | `["one","other"]` |
| `ru` 基数 | `["one","few","many","other"]` |
| `ar` 基数 | `["zero","one","two","few","many","other"]` |

`en` 序数恰好长得像某种排序，但那只是巧合：`ru` / `fr` / `lt` 的顺序都不同。
`PluralRules::categories()` 在实测的 8 个语言（`en`/`ru`/`fr`/`ar`/`lt`/`pl`/
`cy`/`ja`）上与 Node 完全一致。旧 shim 把这两个数组写死成常量，`en` 对上了，
其它语言会错——而 `en` 是探针唯一测的语言，所以这个 bug 本来不会自己暴露。

#### 分歧表为什么是"只减不增"

删掉 11 条（`locales.plural|*` 10 条 + `locales.supportedPlural` 1 条）之后，
`unlisted` 仍然是空的。如果宿主只是把 `RangeError` 换成了别的错误，这 11 条会
变成"错误文案不同"的 11 条新分歧；正因为规则搬进了 CLDR，这 11 个路径变成
**与 Node 一致**，而不是变成 11 条新的登记项。这是"数据进宿主"与"行为留在
shim"在验收上的区别。

#### 明确没做

- **`Intl.NumberFormat` 仍留在 shim**。它的 English-only 限制靠的是**分隔符与
  货币符号表**（`INTL_CURRENCY_SYMBOLS` 等），那是 CLDR 的 *pattern* 数据，
  `icu_decimal` 只给舍入不给分隔符。要迁它需要 `icu` 元 crate 的
  `NumberFormatter`（含 currency / percent / unit / compact / scientific），
  那是下一个量级的改动，不该和这一条混在一个提交里。
- **`supportedLocalesOf` 对无数据语言会报错支持**。ICU4X 的 baked data 无法
  枚举"哪些语言有数据"，而"某语言的规则集等于 root"和"该语言没有规则集"这两
  种情况在本宿主里不可区分。探针覆盖的 `["en","fr"]` 与 Node 一致；`["xx","en"]`
  会分歧。这一条写进了代码注释，没有藏起来。

### 2.13 第十二轮：Intl 构造器全覆盖的库选型 + 宿主全局面实测（2026-10-02）

原始记录在 `PLAN_PI_EXT_RUST_NATIVE.md` §5.15；本节只留库地图视角的结论。

**A 表新增行（全部实测 MSRV 1.88 ≤ 本机 1.95，标 ⇣ 的是要一次 `cargo fetch` 的）**

| 领域 | crate | 版本 | 供给什么 | 谁负责剩下的形状 |
|---|---|---|---|---|
| `Intl.Collator` | `icu_collator` ⇣ | 2.3 | `Collator` + 7 个已建模的选项 | `resolvedOptions` / `compare` 的活值 |
| `Intl.ListFormat` | `icu_list` ⇣ | 2.3 | `ListFormatter` + `ListLength` | `formatToParts` 的 `literal` / `element` 切分 |
| `Intl.DateTimeFormat` | `icu_datetime` | 2.3.0（已在树） | 日历 / 时区字段 | `formatRange` / `formatToParts` |
| `Intl.Locale` | `icu_locale` ⇣ | 2.3.1 | `LocaleCanonicalizer` / `LocaleExpander` / `Keywords` | 关键字的 ECMA-402 名单与 `Intl.Locale` 的 `get*` 方法 |
| `Intl.DisplayNames` | `icu_experimental::displaynames` ⇣ | 0.6 | 语 / 区域 / 文字 / 变体 | `fallback` / `type` 映射 |
| `Intl.RelativeTimeFormat` | `icu_experimental::relativetime` ⇣ | 0.6 | `RelativeTimeFormatter` | `numeric:"auto"` 的拼写 |
| `Intl.DurationFormat` | `icu_experimental::duration` ⇣ | 0.6 | `DurationFormatter` | `style` / `unitDisplay` 映射 |
| `Intl.NumberFormat` decimal / compact | `icu_decimal` | 2.3.0（已在树） | `DecimalFormatter` / `CompactDecimalFormatter` | 全部数值选项（见下） |
| `Intl.NumberFormat` currency / percent / unit | `icu_experimental::dimension` ⇣ | 0.6 | 三个 formatter | `currencyDisplay` 四值 → 构造器映射 |
| ECMA-402 数值选项 | `fixed_decimal` | 0.7.2（已在树） | `round_with_mode_and_increment` / `pad_end` / `set_max_position` | 选项**校验顺序**（ECMA-402 规定的读序） |
| `URLPattern` | `urlpattern` ⇣ | 0.6 | WHATWG URLPattern 的 Rust 实现 | 全局安装 |
| `WebSocket` | `tungstenite` ⇣ | 0.30 | RFC 6455 | `node:net` 形状的 `ws` 适配 |
| `CompressionStream` | `flate2` / `zstd`（已在树） | — | gzip / deflate / zstd | `Content-Encoding` 协商 |

**`icu_decimal` 只做一件事这件事，必须写进代码注释。**
`DecimalFormatterOptions` 是 `#[non_exhaustive]` 且**只有 `grouping_strategy`**。
所以 `Intl.NumberFormat` 的正确实现顺序是：先在 `fixed_decimal` 上把
`minimumFractionDigits` / `maximumFractionDigits` /
`minimumSignificantDigits` / `maximumSignificantDigits` / `roundingMode` /
`roundingIncrement` 全部做完，再交给 formatter 做 locale 渲染。反过来做
（把选项塞进 formatter）是不可能的，而"给 formatter 传一个已经舍好的
`Decimal`"恰好就是第十一轮 `select()` 已经在用的那一步。

**B 表清零确认。** 本轮新增 13 个候选，其中 11 个的依赖已在离线缓存，
缺的 7 个包（`icu_experimental` / `icu_experimental_data` / `icu_casemap` /
`icu_list` / `icu_locale` / `icu_locale_data` / `databake`）一次 `cargo fetch`
即可。"上游有、本机没有"这一档仍然清零。

**D 表（逐族选型）补 Web 全局面。** 61 个名字实测，27 在 / 34 缺：

| 缺口 | 库 | 判定 |
|---|---|---|
| `URLPattern` | `urlpattern 0.6` | 有库，接 |
| `WebSocket` | `tungstenite 0.30` | 有库，接 |
| `CompressionStream` / `DecompressionStream` | `flate2` + `zstd`（已在树） | 有库，接 |
| `BroadcastChannel` | `crossbeam-queue`（已在树） | 有库，接 |
| `performance` 细分 | `web-time` | 有库，接 |
| `navigator` / `setImmediate` / `structuredClone` | 无 | 自建（薄，Node 语义即规范） |
| `Event` / `EventTarget` / `CustomEvent` / `MessageEvent` | 无 | 自建（`AbortController` 已在，缺它是半拉子） |
| `Blob` / `FormData` | 无 | 自建 + `mime` 已在树 |
| `ReadableStream` / `WritableStream` / `TransformStream` / `MessageChannel` / `MessagePort` / `EventSource` | 无 | **引擎级**：要么自建状态机，要么换引擎。记为边界，不在本轮 |


### 2.14 第十三轮：`-u-nu-` 修复的库复核（三个"问库而不是猜库"的点，2026-10-02）

本轮不改依赖，只改**问库的方式**。三处根因各自对应一条已有的库能力，
原来的实现都绕过了它。

#### 2.14.1 判据④的一次实战：能问就别猜

| # | 原来的做法 | 库已经给出的答案 | 后果 |
|---|---|---|---|
| 1 | 手工拼 `DataRequest` + `for_marker_attributes_and_locale(nu, locale)` 去问 `DecimalSymbolsV1` | `DecimalFormatter::try_new_unstable` 内部用 `prefs.nu_id(&locale)` + `load_with_fallback` 两段查 | 手工版**静默命中** locale 自己的 payload（symbols trie 里根本没有 `-u-nu-` 键），不报错，所以错误一路走到差分门才暴露 |
| 2 | 用 `load` 成功与否判断"宿主认不认得这个语言" | `DataResponse.metadata.locale` 是 fallback **落点**（`None` = 精确命中） | baked provider 自己走 fallback 链，`en-US` load 成功；再加上 `en` 的 symbols 与 root 逐字节相同被 datagen 去重，英语被判成"不认识" |
| 3 | `-u-nu-` 在 shim 的 canonicalizer 里被整个丢弃 | `Intl.getCanonicalLocales` 是 ECMA-402 `CanonicalizeLocaleList`，扩展 run 是规范形的一部分 | `wireLocale` 永远是 `en-US`，Rust 侧从没见过 `-u-nu-` |

判据④的原意是"CLDR / ECMA-402 的**数据**用库，**选项校验与分段**自建"。
第 1、2 条说明它还要再宽一格：**库内部已经做过的解析，不要在库外面重做一遍**。
`metadata.locale` 这类"库顺手告诉你的落点"尤其容易漏——它不报错，只是安静地
给了一个能编过的答案。

#### 2.14.2 ICU4X 2.3 的两个 payload，两种索引（读 baked 数据得出）

`icu_decimal_data-2.3.0/data/` 下两个 `.rs.data` 的 trie store 直接给出答案：

| marker | trie 键 | 键数 | 结论 |
|---|---|---|---|
| `DecimalSymbolsV1` | **只有 locale**（`en` / `ar` / `fr` / `und` …），全文无 `u-nu` | 273 个 identifier | `-u-nu-` **到不了** symbols；`en` 因与 root 同字节而无条目 |
| `DecimalDigitsV1` | **只有 numbering system 名**（`arab` / `thai` / `latn` …），locale 恒 `und` | 27 个 identifier | "这个 tag 解析成哪个数字系统"只能问它 |

判据：datagen 的 `attributes_domain` 写在 marker 定义上
（`DecimalDigitsV1` 有 `attributes_domain = "numbering_system"`，
`DecimalSymbolsV1` 没有），这直接决定 marker 能不能被 attributes 查。
**读 marker 定义比读文档快**，`data_marker!` 的 `#[cfg_attr]` 就是索引方式的
声明。

#### 2.14.3 语言存在性：用 `PluralsCardinalV1` 判，不用 `DecimalSymbolsV1`

"宿主认不认得这个语言"需要一个与具体 formatter 无关的判据。
`PluralsCardinalV1` 满足：CLDR 有复数规则的语言就是宿主会格式化的语言，
`icu_plurals 2.3.0` 已在依赖里，且**没有**被去重（`en` 有 one/other）。

```rust
fn has_own_data(data_locale: &DataLocale) -> bool {
    // load 成功 + 落点语言 == 请求语言
}
```

| tag | symbols 落点 | plurals 落点 | 判定 |
|---|---|---|---|
| `en-US` | `und`（被去重） | `en` | ✔ 认识 |
| `ar-EG` | `None`（精确） | `ar` | ✔ 认识 |
| `th` | `und` | `th` | ✔ 认识 |
| `xx-YY` | `und` | `und` | ✘ 不认识 → 摘掉 extension |

这条经验值得写进判据表：**判断"数据有没有"时，要挑一个没有被去重、
索引维度与被测对象正交的 marker**。挑同一个 marker 的两次查询去互证，
会一起错。

#### 2.14.4 库做不到的那一条，以及为什么不去补

`en-US-u-nu-arab` 的分隔符（Node `١٬٢٣٤٫٥` / 宿主 `١,٢٣٤.٥`）是唯一的
剩余分歧。它需要 CLDR 的 `numberSymbols` 按 **numbering system** 索引，
ICU4X 按 **locale** 索引。能补的唯一办法是维护一张
"numbering system → 默认 locale" 的表（`arab`→`ar`、`thai`→`th`、…），
那就是把 CLDR 抄一遍，且新语言上线时要手工跟。

**判为不补**，登记为第 12 条已知分歧，理由写进 `INTL_ACCEPTED_DIVERGENCES`。
数字本身与 `numberingSystem` 报告值都与 Node 一致，只差两个分隔符码位。

#### 2.14.5 shim 侧：`__pi_canonical_locale` 补成 ECMA-402 完整形态

这一处不是库问题（`icu_locale 2.3.1` 的 `LocaleCanonicalizer` 存在，
但它 canonicalize 的是 ICU 的形式，不产出 JS 要的字符串形态，且会拉进
`icu_locale_fallback` 依赖族），所以留在 shim，但**按 ECMA-402 写**，
38 条语料对照 Node 逐条相同：

- 三重排序：attribute 在 keyword 前 · keyword 按 key 排 · keyword 的 type
  子标签自排
- legacy `posix` → `u-va-posix`（`en-US-posix` 与 `en-US-u-va-posix` 同义）
- 重复 key 取首个（`u-nu-arab-ca-buddhist-nu-thai` → `u-ca-buddhist-nu-arab`）
- `x` 吸收单字符子标签（`x-a-b`），`t` / `u` 的 run 遇 singleton 即止
  （`u-a-nu-arab` 是 `RangeError`）
- 两种错误消息按"extension run 起点"分界

`Intl.Segmenter` 另配 `__pi_locale_base`（UAX #29 与语言无关，Node 报 `en-US`），
`Intl.NumberFormat` 配 `__pi_locale_with_numbering_system`（只留 `nu`）。
**三个构造器各报各的**，这与 Node 一致，也是 §5.15.1 那句"外壳自建"的具体含义。

### 2.15 第十五轮：`pi-tui` 文本面的库复核（`unicode-width` 不是等价物，2026-10-02）

#### 2.15.1 判据④的第二次实战：先量，再问"能不能用库"

第十四轮把 `visibleWidth` 从手写范围表换成 `unicode-width 0.2.2`，理由是
"它实现 UAX #11 / UTS #51"。第十五轮用真实 Node oracle（`packages/tui/dist/utils.js`
+ 官方 `get-east-asian-width`）把 `0x20..0xFFFF` 逐码点对拍，结论是
**这个理由不成立**——`unicode-width` 实现的不是上游实现的那张表。

上游 `graphemeWidth`（`packages/tui/src/utils.ts:174`）的注释自己写着
"Based on code from the string-width library"。`string-width` 跟的是
**legacy `wcwidth`**（终端厂商 decades 前的实测表），`unicode-width` 跟的是
**UAX #11**（Unicode 自己的现代规则）。两者的分歧不是 bug，是两套规范。

#### 2.15.2 差分结果

| | 数量 | 占比 |
| --- | --- | --- |
| 一致 | 63,139 | 99.50% |
| 分歧 | **317** | **0.50%** |

| 分歧类 | n | 上游 | `unicode-width` | 谁能修 |
| --- | --- | --- | --- | --- |
| Hangul Jamo 中/末位 `U+1160–U+11FF` / `U+D7B0–U+D7FF` | 231 | 1 | 0 | `icu_properties`（已在图） |
| ASCII 以外 `Cc` 控制符 | 33 | 0 | 1 | `icu_properties` |
| `General_Category=Mc` 间距标记 | 28 | 1 | 0 | `icu_properties` |
| `Cf` / `Default_Ignorable_Code_Point` | 9 | 0 | 1 | `icu_properties` |
| legacy `wcwidth` 间距标记（`U+065F` / `U+1033–U+103E` / `U+FF9E/FF9F`） | 8 | 1 | 0 | 硬编码 11 个码位 |
| 其余 | 8 | — | — | 逐个看 |

前四类**一张 `icu_properties` 的 `GeneralCategory` 表就够**——而
`icu_properties 2.2/2.3` 已经在 `Cargo.lock` 里（`icu_plurals` / `icu_segmenter`
带进来的），加一条 direct 依赖是零新增包。第五类是 11 个码位的显式清单。

唯一没有库支撑的是 `\p{RGI_Emoji}`（emoji ZWJ 序列族）。搜过 `emoji` /
`RGI` / `unicode-emoji` / `unicode sequence` 四轮，**不存在提供该属性表的
crate**。但这一条**不需要库**：`unicode-width 0.2.2` 自带一套 emoji 序列
状态机（源码 `tables.rs` 里的 `ZWJ_EMOJI_PRESENTATION` / `EVEN_REGIONAL_INDICATOR` /
`TAG_D1_END` 等 state），实测 ZWJ 家族、肤色、旗帜、keycap、tag 序列全部
与上游一致。**缺的只是它比上游宽的那一点**（孤立区域指示符、`0️` 这类
非 RGI 的 VS16 组合）和比上游窄的那一点（Jamo / `Mc`）。

#### 2.15.3 决定：不换库，加一层纠正

三个选项，按判据表打分：

| 选项 | 代价 | 判据① 能用库 | 判据③ 行为可预测 | 结论 |
| --- | --- | --- | --- | --- |
| A. 保持 `unicode-width`，登记 0.50% 为已知分歧 | 0 行代码 | ✅ | ✅ 显式 | 可接受，但把一个**隐形**误差变成显式登记，值 |
| B. 自己实现 `graphemeWidth` | ~200 行 + 5 张表 + 无处可寻的 `RGI_Emoji` | ❌ | ❌ 自己维护 Unicode 版本 | **否决** |
| C. `unicode-width` + 纠正层 | ~40 行，表全部来自 `icu_properties` | ✅ | ✅ | **采纳** |

C 的具体形状：保留 `UnicodeWidthStr::width` 作主引擎，在它外面加
`if base_is_control_or_format { 0 }` / `if base_is_mc { 1 }` /
`if cluster_is_decomposed_hangul_jamo_vt { 1 }` 三条修正，孤立区域指示符
按上游的保守规则补 1。排 **P3-续-1**。

#### 2.15.4 顺带查清的两件事

* **`icu_collator 2.3.1` 不在本地缓存**（`icu_datetime` / `icu_list` /
  `icu_locale 2.3.1` 都在）。P4c 八个 `Intl` 构造器里只剩 collator 与
  `icu_experimental 0.6` 的三个子模块需要一次 `cargo fetch`。
* **`RGI_Emoji` 之外，emoji 宽度这条线上没有第二个值得引入的 crate。**
  `emoji` 关键词下下载量前列的是 `icu_properties`（已在图）、
  `unicode-segmentation`（已在图）、`textwrap`、`deunicode`、`swash`——
  没有一个提供终端列宽。`ansi-width 0.1` 只有 4.7M 下载且只做 SGR 剥离，
  与 §2.15.2 需要的 OSC 覆盖不符（同 §5.17.3 的理由）。

### 2.16 第十六轮：全网库检索（165 crate）+ 生态语料实测（2026-10-02）

方法：165 个候选走 crates.io API 核对最新稳定版与 MSRV；再扫
`~/.cargo/registry/cache/mirrors.ustc.edu.cn-*/` 的 `.crate` 文件核对
**离线可得版本**，解包读其 `Cargo.toml` 的 `rust-version`；最后用 docs.rs
逐个核实 API 形状（不看 README 宣传）。**"离线可得"这一列是实扫出来的，
不是查表** —— `--offline` 纪律下这一列才是能不能开工的唯一答案。

#### A. 结论变更（一条推翻 / 一条修正 / 一条加强 / 一条确认）

| # | 结论 | 变化 | 证据 |
|---|---|---|---|
| C1 | `DOMException` 被 P0''（rquickjs vendored 升级）挡住 | **推翻（第十七轮把来源再修正一次）** | 扩展内 `Object.getOwnPropertyNames(globalThis)` 返回 274 个名字，`DOMException` 在列。**来源既不是 P0'' 也不是 prelude**：`runtime/prelude.mjs` 全文没有 `DOMException` 定义（`rg` 0 命中，`:89` 只是一句注释），它是 **引擎自带的类** —— `rquickjs-sys 0.12.2` vendor 的 quickjs-ng 0.15.1 在 `JS_AddIntrinsicAToB`（`quickjs.c:62138-62360` / `:63338-63345`）里安装，而 `JS_NewContext` 一定会调它（`quickjs.c:2536-2552`），宿主走的正是 `AsyncContext::full`（`src/host.rs:3187` → `rquickjs-core 0.12.2/src/context/async.rs:157-166`）。实测 `typeof DOMException === "function"`、`new DOMException("x","AbortError").code === 20`。P0'' 的收益只剩 `execute_pending_job` 吞异常、`instance_of` 留挂起异常、`Exception::throw_dom` 三项 |
| C2 | `tungstenite` 0.30.0 可用（§2.2 B 表） | **修正** | 实扫缓存：只有 **0.28.0**（MSRV 1.63），0.30.0 需一次 `cargo fetch`。0.28 的 `Frame::{text,binary,Ping,Pong,Close}` 已完整，0.30 的增量是 HTTP/2 over WebSocket，不在本仓面内 → 选 0.28.0 |
| C3 | `RGI_Emoji` 无 crate | **加强** | `unic-emoji 0.9.0` / `unic-emoji-char 0.9.0` 确实存在（`unic-emoji-sequence` 不存在），但 docs.rs 横幅是 **Unmaintained**，且 `unic-emoji 0.9.0` 只有 `pub use unic_emoji_char`（单码位属性），**无序列 API**。`icu_properties 2.3.0` 的 `props` 模块公开列表 grep `Rgi` 命中 0（只有 `BasicEmoji` 与 `EmojiSetData`）。理由从"搜不到"升级为"存在但不可用" |
| C4 | `notify` 8.2.0 | **确认 + 一条死声明** | crates.io 最新 tag 确为 `9.0.0-rc.5`（MSRV 1.88），最新稳定确为 `8.2.0`（MSRV 1.77），两者都在缓存。**但根 `Cargo.toml:236` 仍写 `notify = "6.1"`**（第十八轮复核行号），与实际选用的 8.2.0 不一致 —— P6a `fs.watch` 落地时必须改成 `=8.2.0` |

#### B. 采纳（全部离线可得，`--offline` 纪律不破）

| crate | 最新 | 离线可得 | MSRV | 用途 |
|---|---|---|---|---|
| `similar` | 3.2.0 | **2.7.0** | 1.60 | P5 `extension_diff.py` 的 unified diff |
| `proptest` | 1.11.0 | **1.11.0** | **1.85** | `pi-tui` 文本面属性测试（随机 ANSI 序列 + 随机字素簇 + 随机宽度） |
| `tungstenite` | 0.30.0 | **0.28.0** | 1.63 | `WebSocket` 全局（语料 54 次引用） |
| `mime_guess` | 2.0.5 | **2.0.5** | 未声明 | `Blob` / `File` 的 MIME 推断（`File` 语料 211 次，缺口第一） |
| `notify` | 8.2.0 | **8.2.0** | 1.77 | `fs.watch`（P6a） |

`proptest 1.11.0` 的 MSRV 正好等于 workspace 声明的 `rust-version = "1.85"`，
这是本轮唯一一个"版本与 MSRV 双满分"的采纳项。

#### C. 排除

| crate | 版本 | 排除理由 |
|---|---|---|
| `criterion` | 0.8.2 | MSRV **1.86** > workspace 声明 1.85 |
| `oxc_parser` / `oxc_ast` / `oxc_codegen` / `oxc_transformer` / `oxc_resolver` | 0.152.0 | MSRV **1.96** > 本机 1.95；且与现有 SWC 重复 |
| `wasmtime` | 49.0.1 | MSRV **1.96** > 本机 1.95（维持 pin 22.0） |
| `deno_web` | 0.290.0 | 硬依赖 `deno_core ^0.412.0`（V8）—— 见 D 表 |
| `web-streams` | 0.1.3 | `wasm-bindgen` 绑定，QuickJS 无 `js-sys` externs |
| `web-streams-core` / `-ext` / `-polyfill` / `web-streams-rs` / `unic-emoji-sequence` / `icu_number` | — | crates.io **不存在** |
| `event-emitter-rs` / `async-event-emitter` | 0.1.4 / 0.1.5 | **形状不对**：Rust 侧回调发射器 ≠ JS `EventTarget`（原型链 + 描述符 + `capture` + `AbortSignal` 选项） |
| `multer` | 3.1.0 | axum 绑定（要 `Stream<Item=Bytes>` + axum `Request`）。`pi-extensions` 已有 `tiny_http` 的 `Request`，multipart 需自建 ~120 行 |
| `fixed_decimal` | 0.7.2 | 不换：`intl/number.rs` 2,531 行已在跑，换库是纯风险 |

#### D. 「能库就别自己实现」在 Web 平台面上的边界（本轮最重要的负面结论）

`deno_web 0.290.0`（167 万下载）是 crates.io 上唯一一套完整的 Web API
Rust 实现 —— `Event` / `EventTarget` / `Blob` / `File` / `FormData` /
`ReadableStream` / `WebSocket` / `CompressionStream` 全有。依赖图实测：

```
deno_web 0.290.0 → deno_core ^0.412.0   ← 硬依赖，绑 V8
                → brotli ^6 · flate2 ^1.0.30 · urlpattern =0.4.2
                → tokio ^1.47.1 · encoding_rs =0.8.35 · cssparser
```

用它 = 换掉 QuickJS = 连带作废现有 1,038 个测试与全部 prelude。
**这不是"没搜到"，是"搜到了且被引擎绑定排除"** —— 两者在计划里的可信度
完全不同，必须分开写，否则下一轮会有人重新搜一遍得出同样的结论。

因此 Web 平台面按三条判据分工：

1. 算法/编解码有 crate 且不绑引擎 → **用 crate**（`tungstenite` / `brotli` / `flate2` / `mime_guess` / `form_urlencoded`）
2. 有 crate 但绑别的引擎 → **不用，登记理由**
3. 形状是 JS 对象语义（原型链 / 描述符 / 事件派发） → **自建**

#### E. 生态语料实测（299 包 / 17,671 文件 / 119.6 MB）

**E1 · `node:*` 覆盖 96.3%**

41 个 specifier / 3,067 个导入点，已覆盖 2,954，缺 113。缺的全部：

```
 21  node:worker_threads      7  node:vm            4  node:stream/promises
 13  node:perf_hooks          7  node:v8            4  node:stream/web
 12  node:test                6  node:http2         3  node:querystring
  7  node:https               5  node:dns/promises  3  node:diagnostics_channel
  7  node:tls                 5  node:util/types    2  node:console / node:sqlite
                                                           1  node:tty
```

`node:test` / `node:perf_hooks` / `node:vm` / `node:v8` / `node:sqlite` 大多是
库自身的测试与调试代码，不是扩展面（与第九轮 Q4-B 的结论一致，本轮用
更大的语料复核了它）。

**E2 · Web 全局量覆盖 78.7%**

4,839 次引用，已覆盖 3,810，缺 1,029（21.3%）。方法变了：不再"对照 Node 列
一份名字清单"，而是让扩展自己跑
`Object.getOwnPropertyNames(globalThis)`（274 个）再与语料交叉。
缺 23 个，按引用排序：

```
211  File            35  FormData          16  WritableStream     5  CompressionStream
187  Event           32  CustomEvent       15  TransformStream    3  DecompressionStream
 70  EventTarget     29  gc                13  MessageChannel    11  MessagePort
 66  ReadableStream  21  reportError
 64  Blob            49  structuredClone / Worker
 57  navigator       42  setImmediate
 54  WebSocket
```

**E3 · `Intl` 剩下七个构造器语料 0 次**

```
 88  Intl.Segmenter      ← 已落地
  2  Intl.NumberFormat  ← 已落地
  1  Intl.PluralRules   ← 已落地
  0  DateTimeFormat / Collator / ListFormat / RelativeTimeFormat /
     DisplayNames / Locale / DurationFormat
```

库是齐的（`icu_collator 2.3.1` / `icu_datetime 2.3.0` / `icu_list 2.3.0` /
`icu_locale_core 2.0.0` 在图；`icu_experimental 0.6.0` 实测有 `dimension` /
`displaynames` / `relativetime` / `duration` / `units` / `measure` /
`personnames` / `transliterate`），但**扩展面用不到**。
**P4c 降级为 P6，P4d（Web 平台面）前置到 P2-G 之前。**
判据：能库就库在两处的收益差一个量级 —— `WebSocket` 一行依赖换 54 次引用，
`Collator` 要新拉一个依赖族换 0 次引用。

#### F. 两条被细化的旧结论

**F1 · `structuredClone` 不是被"无反射"挡住，是被"无描述符"挡住。**
逐个核对 `rquickjs-core 0.12.2` 源码：

| 能力 | 有吗 | 备注 |
|---|---|---|
| `Object::own_keys(Filter)` | **有** | `Filter::new().string().symbol()` 拿全部 own key（含不可枚举、含 symbol） |
| `Object::get` / `get_prototype` / `set_prototype` | **有** | 读值、读原型、设原型都够 |
| `Object::get_own_property_descriptor` | **无** | 分不出 accessor vs data，读不到 `get`/`set`/`writable` |
| `as_date` / `as_map` / `as_set` | **无** | `Date` 内部值取不出；`Map`/`Set` 只能当普通对象遍历 |

所以 `structuredClone` **可以**做（`own_keys` + `get` + `set_prototype`
覆盖 plain object / array / typed array / symbol 键），代价是 accessor
退化成值、`Map`/`Set`/`Date` 三类自建编码。而 `assert` 的比较器
**仍然必须留 JS** —— 它要的正是描述符。第十五轮把这两件事混成一条了。

**F2 · `worker_threads` 的引擎底座 0.12.2 就有。**
docs.rs `rquickjs 0.14.0` 实测：`AsyncRuntime` 是 `Send + Sync`，带 `drive` /
`idle` / `execute_pending_job` / `is_job_pending` / `set_loader` /
`set_interrupt_handler` / `set_memory_limit` / `set_max_stack_size` /
`set_gc_threshold` / `set_promise_hook` / `set_host_promise_rejection_tracker`；
`Ctx` 带 `spawn` 与 `execute_pending_job`。
`AsyncRuntime::new()` + 独立 OS 线程在 **0.12.2 同样存在**，
缺的只是 0.14 的 `set_host_promise_rejection_tracker`。
**这把 P2-G 从"等 P0''"里解耦出来了。**

#### G. 本轮账

| 项 | 第十五轮 | 第十六轮 | 第十七轮 |
|---|---|---|---|
| 全量测试 | 1026 / 0 失败 / 52 suite | 1038 / 0 失败 / 53 suite | **1038 / 0 失败 / 53 suite（复测）** |
| 覆盖门禁 | 31 wired | 31 wired | **31 wired（`--check` exit 0）** |
| `pi-tui` 差分门 | 6 测试 / **3 失败** | 7 测试 / 全绿 | 7 测试 / 全绿 |
| `src/tui/` clippy | — | **0 告警** | 0 告警 |
| 已关闭的具名分歧 | — | — | **1 条：`node:crypto` 的 `getRandomValues` 现在抛真 `DOMException`（`/grv/*/isDomException` 由分歧变相等）** |
| 库结论 | 15 轮 | 16 轮：推翻 1 / 修正 1 / 加强 1 / 确认 1 | **17 轮：采纳 1（`swc_ts_fast_strip`，只加 1 个 crate）/ 排除 6 类（另 2 类复核不变） / 参照 3 / 修正 2（`DOMException` 来源、`oxc_resolver` 的 MSRV）** |
| 生态覆盖基线 | 未测 | **`node:*` 96.3% / Web 全局 78.7% / 合计 85.6%** | 不变（本轮未动实现面） |

### 2.17 第十七轮：全网库检索（rquickjs 生态 × 引擎自带能力 × 可替换的自建实现，2026-10-02）

方法与前十六轮相同（crates.io API 核对存在性 / `max_version` / `rust_version`，
实扫 `~/.cargo/registry/cache/` 的 `.crate`，解包读依赖与 API），本轮多了一步
**读 vendored 引擎源码**：Web 平台面没有可依赖的 crate，但"引擎自己有没有这个
类"过去三轮都只凭 prelude 里的注释判断，注释是错的（见 D1）。

#### A. 采纳：`swc_ts_fast_strip 58.0.0` —— 只加 1 个 crate，替掉 686 行的自建驱动

| 项 | 值 |
|---|---|
| crate | `swc_ts_fast_strip 58.0.0`（Apache-2.0，swc 官方仓的 `swc_fast_type_strip`） |
| 做什么 | `operate(&SourceMap, &Handler, String, Options) -> Result<TransformOutput, TsError>`，`Mode::{StripOnly, Transform}`；`StripOnly` 就是 TS/TSX → JS 的类型擦除，`Transform` 再加 JSX 等转换 |
| 替谁 | `crates/pi-extensions/src/ts_transpiler.rs`（686 行）里的 `run_swc` / `transpile_inner` 那一段：自建的 `Globals`/`SourceMap`/`Mark` 装配、`resolver` 先跑、`typescript::strip`、`Emitter` 回写、`EsVersion` 设置 |
| 离线可得 | **不在缓存**：需要一次 `cargo fetch`（网络已实测可达 `ustc` 镜像）。它只带回自己一个 crate，SWC 那棵树全部命中缓存 |
| 为什么只加 1 个 crate | 它的依赖与本仓 workspace pin **逐条重合**：`swc_common ^26` / `swc_ecma_ast ^29` / `swc_ecma_codegen ^32` / `swc_ecma_parser ^45` / `swc_ecma_transforms_base ^49` / `swc_ecma_transforms_typescript ^55` / `swc_atoms ^10`，而 `bytes-str 0.2.9` / `swc_ecma_transforms_react 55.0.1` / `swc_atoms 10.0.0` 已在 `Cargo.lock` |
| 额外收益 | 返回 `TsError{ code, message }`（带诊断码），比现在 `Result<String,String>` 精确；TSX 走 `swc_ecma_transforms_react`，不必自己选 `TsSyntax` 开关 |
| 保留 | `prepare.rs`（hashbang / import attributes）、`json_to_esm`、`SourceKind` 的扩展名判定、`transpile_as_es` 的 `EsVersion` 收尾——这些是本仓的语义，不是 SWC 的 |

落地顺序：接 `swc_ts_fast_strip` 的 `StripOnly` 路径 → 跑
`tests/module_forms.rs` + `tests/real_ts_extension_loads_unmodified.rs` +
79 个上游示例 → 再删旧驱动。

#### B. 排除（连同理由登记，避免第十八轮重搜）

| crate | 版本 | 排除理由 |
|---|---|---|
| `deno_ast` | 0.53.3 | `edition = "2024"`，且 swc 全部 **exact pin 在旧树**（`swc_common =17.0.1` / `swc_ecma_ast =18.0.0` / `swc_ecma_parser =27.0.7`；本仓 26 / 29 / 45）→ 引入会拉**第二棵 SWC 树**（数百 crate）。我们要的只是它内部那层 `swc_ts_fast_strip`，直接引后者即可 |
| `llrt_*` | 0.8.1-beta | 见 C：**已发布但 rquickjs 版本对不上** |
| `deno_web` / `deno_node` / `deno_node_crypto` / `deno_node_sqlite` | 0.290 / 0.197 | 硬依赖 `deno_core ^0.412`（V8）。用 = 换引擎 = 作废现有 1,038 个测试（第十六轮 D 表的结论，本轮用依赖 API 复核） |
| `rquickjs-extra`（`-timers` / `-console` / `-url` / `-os` / `-sqlite`） | 0.2.1 | `rquickjs >=0.10, <0.12`，与 0.12.2 不兼容；timers / console / url 本仓已有所有权 |
| `tinywasm` | 0.11.0 | MSRV **1.98** 越线 |
| `wasmtime` | 49.0.1 | MSRV **1.96** 越线（维持 pin 22.0，见 D2）；`oxc_parser` / `oxc_ast` 0.152 的 1.96 同样越线 |
| `querystring` | 1.1.0 | 2019 年后未更新，转义表不是 Node `node:querystring` 的那张 → 自建（语料 3 次引用） |
| `web-streams`（wasm-bindgen 绑定）/ `multer`（axum 绑定） | — | 第十六轮已排除，本轮无变化 |

#### C. LLRT 已发布到 crates.io，但只能当参照 —— 行数就是工作量

`llrt_* 0.8.1-beta`（Apache-2.0，43 个 module crate）**在 crates.io 上**，
覆盖的正是我们 P4d 的 W1/W4/W5/W7 四批。逐条实测：

```
llrt_modules → rquickjs ^0.11      ← 本仓 0.12.2；^0.11 == >=0.11,<0.12，patch 改不了
llrt_abort   → rquickjs ^0.11 + llrt_async_hooks + llrt_events + llrt_exceptions
             + llrt_utils_watts +（可选）llrt_timers
llrt_events  → rquickjs ^0.11 + llrt_utils_watts + tracing
llrt_buffer  → rquickjs ^0.11 + llrt_encoding + llrt_utils_watts
```

| LLRT 模块 | 文件与行数 | 对应我们的面 |
|---|---|---|
| `llrt_events` | `lib.rs` **505**（`Emitter` trait：`addEventListener`/`removeEventListener`/`dispatchEvent`/`once`/`passive`/`signal` 选项、`EventList`、原型链）+ `event_target.rs` 43 + `event.rs` 61 + `custom_event.rs` 39 | **W1** `Event` / `EventTarget` / `CustomEvent` |
| `llrt_abort` | `abort_signal.rs` **280**（`AbortSignal.any` / `timeout` / `throwIfAborted` / DOMException reason）+ `abort_controller.rs` 61 + `lib.rs` 25 | **W1** 的 signal 半边 |
| `llrt_buffer` | `blob.rs` 278 + `file.rs` 124 + `array_buffer_view.rs` 158 | **W5** `Blob` / `File` |
| `llrt_stream_web` | —（WHATWG streams） | **W7** `ReadableStream` / `WritableStream` / `TransformStream` |
| `llrt_compression` / `llrt_encoding` | 96 / 234 | **W4** / 已自有 |

为什么不能直接依赖：① `rquickjs ^0.11` 与本仓 0.12.2 的 `Runtime`/`Ctx`/`Class`
类型不互通，强行并存会在链接期撞同名 quickjs-ng 符号；② `llrt_events` 用
`unsafe impl JsLifetime`，且拖着 `llrt_hooking`/`llrt_utils_watts` 的 hook 体系；
③ 本仓的模块装配是"Rust 行为 + `install_script` 模块对象 + Rust 导出表"三层，
LLRT 是"Rust 类直接挂全局"，形状不同。

结论：**读语义，不拷代码**（Apache-2.0 的 NOTICE/attribution 成本要单独评估；
本仓 `vendor/` 的既有先例是"修 bug 的最小 vendored patch"，不是"整族 fork"）。
W1 的验收因此从"猜 DOM 事件派发"改成"对 LLRT 的 `Emitter` 语义 + Node 实测"。

#### D. 引擎自带能力：两条"不要自己写"（本轮最重要的结论）

**D1 · `DOMException` 是引擎给的，而且规范级正确。**

```
rquickjs-sys 0.12.2/quickjs/quickjs.h:1410-1413   QJS_VERSION 0.15.1（quickjs-ng）
rquickjs-sys 0.12.2/quickjs/quickjs.c:62138-62295  JS_CLASS_DOM_EXCEPTION + 25 项 name/code 表
rquickjs-sys 0.12.2/quickjs/quickjs.c:63338-63345  JS_AddIntrinsicAToB 里安装 DOMException
rquickjs-sys 0.12.2/quickjs/quickjs.c:2536-2552    JS_NewContext 一定会调 JS_AddIntrinsicAToB
rquickjs-core 0.12.2/src/context/async.rs:157-166  AsyncContext::full → JS_NewContext
crates/pi-extensions/src/host.rs:3187             宿主用的就是 AsyncContext::full
```

独立复现（`rquickjs-core 0.12.2` + `Context::full`）：
`typeof DOMException === "function"`、`new DOMException("x","AbortError").code === 20`、
`new DOMException("x","TimeoutError").name === "TimeoutError"`。name→code 表与规范
一致：AbortError **20** / TimeoutError **23** / TypeMismatchError **17** /
QuotaExceededError **22**。

这推翻了三条旧表述（第十六轮 C1 与 §3.5 ⑥、以及 `tests/node_crypto.rs` 的规则
文本）：`DOMException` 不是 prelude 片段（`prelude.mjs` 全文 0 个定义，`:89` 只是
注释），也不是 P0'' 的收益。随之落地两处（本轮已改完、1038 测试复测全绿）：

1. `runtime/prelude.mjs` 的 `makeAbortError` 与 `AbortSignal.timeout` 改用
   `new DOMException(...)`（`makeDomError` 保留无引擎时的 `Error` 回退，`code`
   仍写数字）。`AbortSignal.abort().reason` 现在是 `code: 20` 的 `DOMException`，
   与 Node 逐字相同；`tests/pi_exec.rs` 加了三条断言钉住。
2. `src/runtime/builtins/crypto.rs` 的 `getRandomValues` 改抛真 `DOMException`，
   **`/grv/*/isDomException` 这条已登记分歧因此关闭**（`tests/node_crypto.rs` 的
   规则与文档同步删除）。`runtime/timers-module.js` 的 `abortError()` 同样优先用
   `globalThis.DOMException`。

**D2 · `WebAssembly` 全局 0 新依赖：用已在树里的 `wasmtime 22`。**

根 `[workspace.dependencies]` 里 `wasmtime = { version = "22.0", features = ["component-model"] }`
（`pi-server` 与 `pi-extensions` 共用，`.wasm` 扩展已能跑）。把 `Module` /
`Instance` / `Memory` / `Table` / `instantiate` / `compile` 接到 JS 全局，只需要
一层 op + JS 形状，不需要新 crate。候选 `wasmi 2.0.0`（纯 Rust、MSRV 1.86）在
"声明 1.85"这条线以上，**要引入必须先做 MSRV 决策**；`tinywasm` 1.98 直接出局。
`node:vm` 的 `runInNewContext` 也走同一底座（rquickjs 的第二 Context + wasm 无关）。

#### E. 其他候选（记录，不改排序）

| crate | 版本 / 离线 | 结论 |
|---|---|---|
| `whatwg_streams` | 0.1.0-alpha.11 / 不在缓存 | MIT，纯 Rust（`bytes` + `futures` + `parking_lot` + `pin-project`，无引擎绑定）→ **W7 的 Rust 侧算法候选**；仍是 alpha，且不含 JS 类形状与背压语义，先读不接 |
| `deno_media_type` | 0.4.0 / 不在缓存 | MIT，`edition 2021`，依赖只有 `serde`（可选 `url`/`data-url`/`encoding_rs`）→ **W5 `Blob`/`File` 的 `type` 解析与规范化**（`mime_guess` 管扩展名→MIME，它管已声明 type 的合法性），可选其一或并用 |
| `num_cpus` | 1.17.0 / **在缓存** | W2 `navigator.hardwareConcurrency`；`sysinfo` 已在树，不再加 `os_info` |
| `nodejs-built-in-modules` | 1.0.0 / **在缓存** | `module.builtinModules` / `isBuiltin` 的名单来源（`oxc_resolver` 也依赖它） |
| `urlpattern` | 0.6.0 / 需一次 fetch | 与 `deno_web` 的 `urlpattern =0.4.2` 同族，选 0.6.0（§2.2 B 表确认） |
| `tungstenite` / `notify` / `brotli` / `mime_guess` / `hickory-resolver 0.25.2` / `rustls 0.23` / `tokio-rustls 0.26` | 全部在缓存 | W3 / P6a / W4 / W5 / `node:dns` / `node:tls` 的既有选型，本轮用缓存实扫复核（`tungstenite` 缓存里是 **0.28.0**，与第十六轮 C2 一致） |

#### F. 修正与待决策

- **修正**：`oxc_resolver 11.24.3` 的 MSRV 是 **1.95**，而 workspace 声明的
  `rust-version = "1.85"`（根 `Cargo.toml:32`，`rust-toolchain.toml` 只是把本机
  工具链钉到 1.95）。第十六轮把它写成"可用"（§3.5 ② 与 §6），但按同一把尺子
  （criterion 因 1.86 > 1.85 被排除）它应该越线。**要么明确把 MSRV 提到 1.95，
  要么排除它**——这是决策，不是事实，登记在此。
- **加强（负面）**：`domexception` crate 在 crates.io **不存在**（404）。以前只能
  自建，现在有引擎版本（D1），这条负面结论作废。
- **待接**：`rquickjs 0.14.0`（2026-09-17，MSRV 1.87）的 changelog 新增
  `Exception::throw_dom` + `PredefinedAtom::DOMException` + `intrinsic::DOMException`，
  以及 `execute_pending_job` 不再吞异常、`Object::instance_of` 不再留挂起异常、
  `Params::is_constructor` 修复。唯一挡路石仍是 0.13 起的
  `ArrayBuffer::as_bytes` / `as_slice` **unsafe 化 + 删除安全 `AsRef<[u8]>`**
  （本仓 `#![forbid(unsafe_code)]`），解法仍是 vendored patch（`vendor/` 先例）。
  P0'' 的收益表要加一条"Rust op 直接抛 DOMException"。

### 2.18 第十八轮：`swc_ts_fast_strip` 落地——TS 管线退掉自建驱动（2026-10-02）

第十七轮只做了采纳结论，本轮把代码换完。检索手段与前十七轮相同（crates.io API 核
`max_version` / `rust_version`、实扫 `~/.cargo/registry`、解包读源码），本轮多做的
一步是**读完 `swc_ts_fast_strip` 的 `lib.rs`（1,686 行）与 `strip.rs`（271 行）**：
接这个库的难点不在 API，在"它拒绝哪些构造、拒绝之后输出是什么"。

#### A. 换掉了什么

| 位置 | 换前 | 换后 |
|---|---|---|
| `src/ts_transpiler.rs` 的 `run_swc` / `transpile_inner`（76 行） | 自建装配：`Globals` + `SourceMap` + `Mark`×2 + `resolver` + `typescript::strip` + `Emitter` + `EsVersion::Es2022` | 一次 `swc_ts_fast_strip::operate(&cm, &handler, source, Options{ mode })` |
| 输出形状 | codegen 重排：擦完类型后整篇重新打印 | 编辑计划原地擦除：非类型字节一字不动，**行号保真** |
| `swc_ecma_transforms_base` / `swc_ecma_transforms_typescript` / `swc_ecma_visit` | `pi-extensions` 的三个 direct 依赖 | 退出 `[dependencies]`（由新库传递引入）；`swc_common` / `ast` / `codegen` / `parser` 保留（`transpile_as_es` 与 `json_to_esm` 仍要直接用） |
| `CACHE_VERSION` | `1`（`src/module_cache.rs:37`） | `2`——管线变了，旧缓存必须失效 |
| 新增 crate | — | `swc_ts_fast_strip =58.0.0`（精确 pin）+ 11 个传递包（见 B） |

#### B. 代价：12 个新包，来源单一

`git diff Cargo.lock` 实测：`swc_ts_fast_strip`（本体）、`swc_sourcemap`、
`base64-simd`、`vsimd`、`data-encoding`、`bitvec`、`radium`、`tap`、`wyz`、`funty`、
`if_chain`、`outref`。

后 11 个全部来自新库对 `swc_common` 的无条件 `features = ["sourcemap"]`
（`Cargo.toml`）——即**为了一个本仓并不使用的 source-map 生成能力**，feature 统一
把 `swc_sourcemap` 及其树拉进图。SWC 主体（`swc_common ^26` / `swc_ecma_ast ^29` /
`swc_ecma_codegen ^32` / `swc_ecma_parser ^45` / `swc_ecma_transforms_*`）与本仓 pin
**逐条重合，0 新增**。

结论：代价可接受但不为零（+12 包；`swc_sourcemap` 是唯一有编译量的）。要回收这
11 个包只能自己 vendor 一个去掉 `sourcemap` 的 `swc_common`（`vendor/` 有先例），
收益不成比例，不做。

#### C. 三件必须自己做，其余全交给库

1. **`HANDLER` 必须显式设 scoped TLS。**
   `visit_ts_enum_decl` / `visit_ts_module_decl` / `visit_ts_param_prop_param` /
   `visit_ts_export_assignment` / `visit_ts_import_equals_decl` 全部写成
   `if HANDLER.is_set() { HANDLER.with(|h| h.struct_span_err(..).emit()) }`
   （`lib.rs:1355 / 1369 / 1399 / 1413 / 1433`），而 `operate` 只在返回前查
   `handler.has_errors()`（`lib.rs:350`）。**不设 scoped TLS 的后果不是"报错"，是
   "既不报错也不擦除"**：`TsStrip` 不会给 `enum` 加任何编辑，`enum E {}` 原样留在
   输出里，再由 QuickJS 炸。所以调用形状必须是
   `HANDLER.set(&handler, || operate(&cm, &handler, ..))`。
2. **诊断不能打到 stderr。**
   自建 `DiagnosticSink(Arc<Mutex<Vec<String>>>)` 实现 `swc_common::errors::Emitter`
   （该 trait 只有一个必需方法 `emit`）。两层收益：交互式 TUI 不被 SWC 的彩色诊断
   弄脏；"拒绝理由"（`TypeScript enum is not supported in strip-only mode`）能进
   `tracing::debug!`，失败时说得清是哪一条构造。
3. **panic 必须变成 `Err`。**
   库内部用 `assert!` / `expect` 维护编辑计划的不变量（`strip.rs:72 / 79 / 108 / 203`），
   对 `#![forbid(unsafe_code)]` 的调用方仍是安全 API：`catch_unwind` 包一层，
   panic → `TsError{ code: Unknown }`，一个扩展文件带不走整个宿主（仓库既有先例
   6 处：`pi-client` / `pi-tui` / `pi-chord` / `pi-coding-agent`）。

#### D. 行为变化：一处变好，一处是纠错

| 构造 | 换前 | 换后 |
|---|---|---|
| `interface` / `type` / 注解 / 泛型 / `import type` / `declare` | 擦除 | 擦除，**且行号不动** |
| `enum E { A, B }` | `typescript::strip` **静默擦除声明** → 模块能解析，运行时 `E is not defined` | 同库 `Mode::Transform` → `var E;(function(E){…})(E||(E={}))`，值真的存在 |
| `constructor(private x: number)` | 静默擦除 → 字段**永远不赋值** | `this.x = x` |
| `namespace N { … }` / `export =` / 非类型 `import x = require()` | 依 `strip` 版本而定（未定义行为） | 同库 `Mode::Transform` |

这不是回归，是纠错：旧行为产出"能解析但语义错"的代码。上游 79 个示例与
`packages/**` 实测 **0 处 `enum`**，所以回退路径在真实生态里几乎不触发，只在用户
自写扩展里出现——那里"语义对"比"能 parse"重要。

#### E. 本轮账

| 项 | 第十七轮 | 第十八轮 |
|---|---|---|
| 全量测试 | 1038 / 0 失败 / 53 suite | **1041 / 0 失败 / 53 suite**（+3：enum 值化 / 参数属性赋值 / 行号保真） |
| 覆盖门禁 | 31 wired | 31 wired（`--check` exit 0） |
| `ts_transpiler.rs` clippy | — | **0 新增告警**（文件内 10 条全是既有的 `missing_docs` ×9 + `thread_local` const 提示 ×1） |
| 库结论 | 采纳 1（仅调研） | **落地 1（`swc_ts_fast_strip`，+12 包）**，退役 76 行自建驱动 |
| 生态覆盖基线 | `node:*` 96.3% / Web 78.7% / 合计 85.6% | 不变（本轮不动兼容面） |

#### F. 本轮检索（crates.io 实况，可依赖性分档）

| crate | 版本 / MSRV | 判据 |
|---|---|---|
| `urlpattern` | 0.6.0 / 未声明 / MIT | **可用**：依赖 `icu_properties ^2` + `regex` + `serde` + `url`，四者**全部已在树**（`icu_properties 2.3.0` 在 lock、`url 2.5.8` 在 lock）→ 只加它本身一个包。`URLPattern` 全局的现成实现（32M 下载），比自建正则编译省事；语料里出现前不必接线 |
| `rquickjs` | 0.14.0 / MSRV 1.87；**0.12.2 自己就声明 1.87** | `rquickjs-0.12.2/Cargo.toml:14` 写的 `rust-version = "1.87"`，而 workspace 声明 `"1.85"` → **"声明 1.85"这条线当前已被自己违反**。这是 MSRV 政策问题，不是升级问题（§2.17 F 已登记同一个决策） |
| `tungstenite` / `tokio-tungstenite` | 0.30.0 / MSRV 1.85（缓存里是 0.28.0 / 0.24.0） | W3 `WebSocket` 结论不变：0.28.0 已在缓存，要 0.30 需一次 fetch |
| `notify` | 8.2.0 / MSRV 1.77（**缓存命中**）；9.0.0-rc.5 / MSRV 1.88 | P6a 继续钉 `8.2.0`；9 是 rc 且越线 |
| `aes-gcm` / `p256` / `rsa` | 0.10.3(1.56) / 0.13.2(1.65) / 0.9.10(1.65)，**三个都在缓存** | 将来 `crypto.subtle` 与 `node:crypto` 的 WebCrypto 面（`subtle.encrypt/decrypt/sign`）候选；MSRV 全部在 1.85 以内 |
| `jstime` / `jstime_core` | 0.69.0 | **排除**：`jstime_core` 依赖 `v8 ^152`（V8 绑定），不是 QuickJS 实现，只能当 Node 兼容的语义参照 |
| `fn0-ski` | 0.1.13 | **排除**：依赖 `deno_core =0.394`（V8），且许可证 **AGPL-3.0-only** |
| `ferrijs-std` | 0.5.0 / Apache-2.0 | **排除（依赖）/ 参照（清单）**：面向 ferrijs 宿主的 QuickJS 标准库，拖着 `aws-lc-rs` + `ml-kem` + `ml-dsa` + `crc32c` 一串，且 `ferrijs-core` 未上 crates.io；它的模块清单（WHATWG Streams / Encoding / Crypto…）可当 W4/W7 的对照表 |
| `quickjs-rusty` | 0.14.0 | **排除**：走 `libquickjs-ng-sys`，与本仓 `rquickjs-sys` 是两套 FFI，共存会在链接期撞 quickjs-ng 符号（与 LLRT 同一条理由） |
| `viperjs` | 0.3.0 / MSRV 1.88 | **排除**：纯 Rust 自研引擎，换引擎即作废现有全部测试 |

### 2.19 第十九轮：`Event` / `EventTarget` / `CustomEvent` / `MessageEvent` 落地（P4d-W1，2026-10-02）

第十八轮把 TS 管线退掉自建驱动之后，"自建可换库的存量"归零；本轮动的不是库，
是**兼容面**：把语料里引用最多的那一组 Web 全局装进 prelude。做法与前几轮同一
条纪律——先问库，再决定自建；决定的依据照旧落成可证伪的文字。

#### A. 先回答"有没有库"：这一族确实没有可依赖的实现

本轮把 rquickjs 生态与 WebIDL 生成器两大类重新搜了一遍（crates.io API 实况），
结论是**能依赖的一个都没有**，理由各不相同：

| 候选 | 版本 / MSRV | 判据 |
|---|---|---|
| `llrt_events` / `llrt_abort` | 0.8.1-beta / 未声明 / Apache-2.0 | **不能依赖**：`rquickjs ^0.11`。本仓 pin `0.12.2`，两个版本在 cargo 里是两条依赖线，会各自链一份 `rquickjs-sys` → **quickjs-ng 符号在链接期撞车**。只能当语义参照（`llrt_events/src/lib.rs` 505 行的 `Emitter`、`llrt_abort/src/abort_signal.rs` 280 行） |
| `rquickjs-extra` | 0.2.1 / MSRV 1.88 | 排除：越 MSRV（workspace 声明 1.85），且模块表里只有 console / os / sqlite / timers / url，**没有 events** |
| `ferrijs` | 0.5.0 / MIT OR Apache-2.0 | 排除：依赖 `rquickjs ^0.13`（同一条撞符号理由）+ `aws-lc-rs` 一串 |
| `rong_event` / `rong_abort` | 0.6.x / **MSRV 1.95** | 排除：越线 + 自带整套 `rong` 宿主 |
| `use-event-target` | 0.1.0 / **MSRV 1.95** | 排除：越线，且是 Rust 侧 `EventTarget` 原语，不是给 JS 引擎用的 |
| `wasm_evt_listener` / `gloo-events` / `web-sys` | — | 排除：wasm-bindgen 系，目标是把 Rust 编译到浏览器里，**方向相反** |
| `webbind` / `jsbind` | 0.1.44 | 排除：同样是 wasm-bindgen 生成器，"Rust 调浏览器 WebIDL"，不是"给 JS 引擎装 WebIDL 实现" |
| `whatwg_streams` | 0.1.0-alpha.11 / MIT | W7 的候选（Streams，不是 events）；依赖 `bytes` / `futures` / `parking_lot` / `pin-project` / `tokio` **全在树**，但 alpha 且不是本族，本轮不接 |

`rquickjs-serde`（0.6.1 → `rquickjs ^0.12`，**MSRV 未声明**）是唯一一个本版本线还
在的官能库，但它是 `serde` 桥（给 Rust 结构体做 `FromJs`/`IntoJs`），对 W6
`structuredClone` 有用，对 events 无用，本轮登记到 W6 备选。

**决定：自建**。参照物是 node v24.16.0 自己的 `internal/event_target`
（1198 行）与 `internal/abort_controller`（AbortSignal 段），不是 WHATWG 文本——
理由是生态读的是 node 的实现形状，不是规范文本（§2 纪律④）。

#### B. 语料实测（方法统一为 `rg --no-ignore --hidden -o -F <pat> ~/.pi/agent/npm/node_modules | wc -l`）

必须带 `--no-ignore --hidden`：`~/.pi/agent/npm/node_modules` 下有 `.gitignore`，
不带这两个开关 ripgrep 返回 0（这是本轮踩到并记录的坑）。语料 299 包 / 13,235 个
js|mjs|cjs：

| 模式 | 次数 | 模式 | 次数 |
|---|---|---|---|
| `addEventListener` | 1,644 | `new Event(` | 52 |
| `AbortSignal` | 1,252 | `extends EventTarget` | 24 |
| `removeEventListener` | 908 | `new CustomEvent(` | 8 |
| `onabort` | 624 | `new EventTarget` | 4 |
| `new AbortController` | 295 | `instanceof Event` | 2 |
| `EventTarget` | 229 | `CustomEvent` | 97 |
| `dispatchEvent` | 210 | | |

直接路径上的包（都在 `~/.pi/agent/npm/node_modules`）：
`eventsource/dist/index.js`（`class ErrorEvent extends Event`）、
`pi-mcp-adapter/node_modules/undici/lib/web/eventsource/eventsource.js`
（`class EventSource extends EventTarget`）、
`undici/lib/web/websocket/websocket.js`（`class WebSocket extends EventTarget`）、
`undici/lib/web/fileapi/filereader.js`（`class FileReader extends EventTarget`）、
`linkedom`、`@mixmark-io/domino`、`defuddle`。

引擎实测：QuickJS（quickjs-ng 0.15.1）**没有** `Event` / `EventTarget` /
`CustomEvent` / `MessageEvent`；本轮之前 prelude 装的是 `AbortSignalPolyfill`
（手写 `_listeners` Set + `_fire(reason)`，**没有 Event 对象、没有 dispatchEvent**）。

#### C. 差分门怎么建的：48 个观测点，逐叶子对拍

`tests/fixtures/web_events_probe.mjs`（639 行，导出 `probe()`）在**两个地方跑同一份
源码**：node v24.16.0 下落成 `fixtures/web_events_node.json`（48 个键 / 325 行），
宿主内由 `tests/web_events.rs` 重放，逐叶子 diff，分歧路径长这样：
`/abortDispatch/seen/0/targetIsSignal`。

探针是**记录观测值**而不是断言，所有抛错路径记成 `{threw, code}`；`shape()` 只保留
`Symbol.` 前缀的符号——node 的 `Symbol(kTarget)` / `nodejs.internal.kHybridDispatch`
是它自己的实现细节，不该进基线。录制时踩到一个坑：node 把监听器抛出的错误
rethrow 到 `process.nextTick`，默认会**杀掉录制进程**（第一次录出来是截断的
JSON），探针里加了 `process.on("uncaughtException")` 吞掉它才录全。

#### D. 落地时必须复刻的六个 node 细节（每一条都是"看起来是细节、实际可观测"）

1. **`Event.prototype.type` 的 brand check 是鸭子类型，`Event.prototype.type.call(new CustomEvent("y"))` 抛 `ERR_INVALID_THIS`。**
   node 的 `isEvent(v)` 是 `typeof v?.[kType] === "string"`，而 `kType` 是
   `Symbol("type")` 的**自有属性**。所以继承读 `customEvent.type` 正常（getter 拿到
   的 `this` 是 subclass 实例，槽在位），显式借用却失败。探针把它记成
   `typeOnOtherEvent: "TypeError"`。
2. **监听器列表是每类型一条链表，不是 `Set`。** 于是：`once` **先摘再调**（监听器里
   再 dispatch 不会二次进入）、监听器 `removeEventListener` 自己不影响本次遍历
   （先缓存 `next`）、dispatch 期间新增的监听器**不参与**本次。
3. **`capture` 是身份的一部分，但 `removeEventListener(type, fn, true)` 不是 capture 变体。**
   node 写的是 `options?.capture === true`，而 `true.capture` 是 `undefined`。
   实测：`add(true)` + `add(false)` + `add({capture:true})` → 2 个监听器；
   `remove(true)` 摘掉的是**非 capture** 那个。这条如果不复刻，`duplicateListener` /
   `captureVariantsAreDistinct` / `removeEventListenerCaptureMismatch` 三个观测点全错。
4. **监听器抛错被隔离，`dispatchEvent` 返回 `!defaultPrevented`。** node 的隔离方式是
   `process.nextTick(() => { throw err })`；本宿主没有进程级异常汇，所以错误被丢弃、
   派发继续，`seen` 仍然是 `["first","second"]`。
5. **`stopImmediatePropagation` 之后 `passive` 监听器仍然执行。**
   node 的 `iterationCondition` 是 `root.resistStopPropagation || handler.passive || event[kStop] !== true`。
6. **重入 dispatch 抛的 `ERR_EVENT_RECURSION` 是普通 `Error`，不是 `TypeError`。**
   `dispatchDuringDispatch` 记的是 `error.name`，node 给的是 `"Error"`——本轮先写成
   `TypeError` 被差分门抓住，这是差分门第一次在开发中生效。

另外三条也复刻了：`onabort` 是 accessor（`enumerable: true, configurable: true`，
且 **abort 之后 node 不清空 `signal.onabort`**，因为它是常驻包装函数而不是一次性
监听器）；`Event.prototype` 上 19 个成员除 `constructor` / `Symbol.toStringTag` 外
**全部 enumerable**（node 用 `kEnumerableProperty` 批量定义，顺序也被
`Object.getOwnPropertyNames` 烤进基线）；`isTrusted` 是**不可配置**的 accessor。

#### E. `AbortSignal` 改成 `extends EventTarget`，换掉了什么

换之前：`_listeners` 是 `Set`，`_fire` 手写遍历，事件对象是 `{type, target}` 字面量。
换之后：`AbortSignalPolyfill extends EventTarget`，`_fire` 先置 `aborted`/`reason`
（**因为监听器内部要能读到 `signal.aborted === true`**，这是 node `abortSignal()` 的
顺序）再 `this.dispatchEvent(new Event("abort"))`。

收益是四件以前做不到的事：`AbortSignal.abort() instanceof EventTarget` 为真；
`instanceof Event` 为真；`addEventListener(type, fn, {signal})` 这个选项有了真正的
实现（信号 abort 时自动摘监听器，注册前已 abort 则静默不注册）；`event.timeStamp`
是正数且来自 `performance.now()`（`__pi_now()`：有 `performance` 用它，没有退到
`Date.now()`——`performance` 属 W2，本轮先留了退路）。`AbortSignal.timeout(ms)` 的
`TimeoutError`（code 23）语义**一个字没动**。

#### F. 代价与不回退的确认

- 虚拟模块总数不变（25），本族不是 `node:*` 模块，是 prelude 里的全局量——与
  §2 判据一致：`Event` 的属性读取、`dispatchEvent` 的监听器函数、`event.target`
  的对象身份都是**活值**，过不了 JSON 桥（判据①），必须在 JS 侧。
- prelude 从 6,950 行涨到 **7,678 行**（+728）。这是本轮唯一变差的数：本轮加的是
  **原生全局**而不是搬模块，prelude 会先涨；等 W2..W8 装完后，SDK / pi API 的搬迁
  才把它压回去。登记在此，不作美化。
- 宿主全局面从 274 涨到 **294** 个名字。
- 已装全局的优先级集合从"56 个里在 33 / 缺 23"变成 **"56 个里在 37 / 缺 19"**。

#### G. 本轮账

| 项 | 第十八轮 | 第十九轮 |
|---|---|---|
| 全量测试 | 1041 / 0 失败 / 53 suite | **1043 / 0 失败 / 54 suite**（+1 文件 / +2 用例：差分门 + 录制完整性） |
| 覆盖门禁 | 31 wired | 31 wired（`--check` exit 0） |
| prelude 行数 | 6,950 | **7,678**（+728，见 F） |
| 宿主全局名 | 274 | **294** |
| 新装 Web 全局 | — | **4**（`Event` / `EventTarget` / `CustomEvent` / `MessageEvent`）+ `AbortSignal` 重写 |
| 库结论 | 落地 1 | **落地 0（本族无库可用，理由逐条登记）**；新登记 1 个备选（`rquickjs-serde 0.6.1` → W6） |
| 差分门新增 | — | `tests/web_events.rs`：48 观测点 / 已登记分歧 **0** |
| 生态覆盖基线 | `node:*` 96.3% / Web 78.7% / 合计 85.6% | **待重测**（本轮起 Web 面首次有实现，旧 78.7% 是"引用覆盖"口径，需按新全局重算） |

### 2.20 第二十轮：联网复核 rquickjs 官能库版本线（无代码改动，2026-10-02）

本轮不动实现面，只做一件事：**把 §2.19 里"没有可用库"这个结论放到 crates.io
的实时 API 上再验一遍**，并顺带复核 W2..W8 八个批次的候选 crate 版本有没有漂移。
结论是 A 表整体成立，但有 **两条要改字、一条要加决策分叉**。

#### A. 方法更正：crates.io 的关键词搜索不能用

先记一条踩坑，免得下一轮重复。`GET /api/v1/crates?q=...&sort=downloads` 是按
下载量排的，**语义不参与排序**，所以搜出来全是无关的高下载 crate：

| 查询 | 返回的头几条 | 是否有目标 |
|---|---|---|
| `structured clone` | `syn` / `bitflags` / `tokio-rustls` / `prost` / `phf` | 零命中，**全库确实没有 structuredClone 实现 crate** |
| `worker thread pool rust` | `brotli` / `threadpool` / `foyer*` | 只有通用线程池，无 QuickJS 语义 |
| `eventtarget rust` | `calcit_paint` / `use-event-target` / `wasm_evt_listener` | 命中的三个在 §2.19 A 表里已逐条排除 |

可用的检索路径只有两条，且必须成对使用：
1. `GET /api/v1/crates/{name}` —— 拿 `versions[].rust_version`（MSRV）与 `yanked`。
2. `GET /api/v1/crates/{name}/{version}/dependencies` —— 拿**依赖侧的 rquickjs 版本区间**。
   第 2 条才是判据 §1 的核心（能不能和本仓 `0.12.2` 共链一份 `rquickjs-sys`），
   只看 crates.io 页面上的 `rquickjs` 字样会漏掉它。

#### B. `rquickjs-serde` 版本线全谱 —— §2.19 的说法要精确化

| 版本 | rquickjs 区间 | MSRV | 判读 |
|---|---|---|---|
| 0.5.0 | `^0.11` | 未声明 | 撞符号（同 LLRT 那条理由） |
| **0.6.1** | **`^0.12`** | 未声明 | **本仓唯一可用的一档** |
| 0.7.0 | `^0.13` | 1.87 | 越本仓 0.12.2 线 |
| 0.8.0 | `^0.14` | 1.87 | 同上，且要等 P0'' |

§2.19 写的是"`rquickjs-serde` **0.6.1**（`rquickjs ^0.12`）：唯一本版本线还在的
官能库"——**结论成立，但要精确成**：0.6.1 是 `^0.12` 线的**末版**，不是"最新版"。
这给 W6 `structuredClone` 一条明确的决策分叉：

- 现在接 → 钉 `=0.6.1`，与 §2.17 的"钉精确版本"纪律一致；但它是 **serde 路线**
  （值过 JSON），accessor / `Map` / `Set` / `Date` 四类仍要自建编码，收益比原估小。
- 等 P0'' 升 0.14 → 可升 `=0.8.0`，MSRV 1.87 也过线（workspace 声明 1.85 是下限，
  不是上限）。

#### C. 两条版本漂移（要改字）

| # | 文档原写法 | 实况 | 处理 |
|---|---|---|---|
| C5 | §2.19 之后 P5 记 `similar 2.7` | crates.io 最新稳定已到 **`similar 3.2.0`**（MSRV 1.85），缓存里仍是 `2.7.0` | P5 差分门通用化落地前必须复核 3.x 的 API 破坏性变更；**现在不动**，离线纪律优先 |
| C6 | `rquickjs` 停在 0.12.2，"0.14 升级"排在 P0'' | `0.13.0` 与 **`0.14.0` 均已发布**（MSRV 1.87，0.14 月下载 34,687） | P0'' 目标版本不变；但补一条判断依据：`0.12.2` 月下载 437,635，**0.12 线仍在维护**，P0'' 没有安全压力，排期靠后是对的 |

#### D. W2..W8 候选 crate 版本复核（八条全部与文档一致，无漂移）

| 批次 | crate | crates.io 最新稳定 | 缓存 | 结论 |
|---|---|---|---|---|
| W2 | `num_cpus` | 1.17.0 | 1.17.0 | 不变 |
| W3 | `tungstenite` | 0.30.0 | **0.28.0** | 不变（§2.19 C2 的修正继续成立） |
| W4 | `brotli` | 9.0.0（MSRV 1.59） | 9.0.0 | 不变；`flate2 1.1` 已在树内 |
| W5 | `mime_guess` | 2.0.5 | 2.0.5 | 不变；可选 `deno_media_type 0.4.0` 仍不在缓存 |
| W6 | `rquickjs-serde` | 0.8.0 | — | 见 B |
| W7 | `whatwg_streams` | **仍是 `0.1.0-alpha.11`，无稳定版** | 不在缓存 | 不变：alpha + 不含 JS 类形状，"先读不接"继续 |
| W8 / P2-G | rquickjs `AsyncRuntime` | 树内 0.12.2 已有 | — | 不变，0 新 crate |
| P6a | `notify` | 稳定 8.2.0 / rc 9.0.0-rc.5 | 8.2.0 | 不变；根 `Cargo.toml:236` 的 `notify = "6.1"` 死声明仍在 |

#### E. 本轮账

| 项 | 值 |
|---|---|
| 代码改动 | **0 行**（不动实现面，进度百分比不变） |
| 联网请求 | crates.io API 34 次（`/crates` 9 组关键词 + 4 个具名 crate 的 versions/dependencies） |
| 结论变更 | 2 条改字（C5 `similar`、C6 rquickjs）、1 条精确化（`rquickjs-serde`）、1 条方法新增（A） |
| 验收 | `cargo test -p pi-extensions --offline --no-fail-fast` → **1043 通过 / 0 失败**（53 个测试二进制 + 1 个 doc-test 目标，与第十九轮一致） |

### 2.21 第二十四轮：生态语料口径固化（`node:*` 96.4% / Web 平台面 95.4%，2026-10-03）

§2.16 E 的两行数字（`node:*` 96.3%、Web 全局 78.7%）从此有了代码版。
工具是 `scripts/extension_ecosystem_coverage.py`，与 §2.20 的库检索同一条原则：
先问"这个数怎么来的"，再问"数是多少"。

#### A. 三个种群，四个轴

| 轴 | 分子 | 分母 | 结果 |
|---|---|---|---|
| `node:` specifier | 语料里的 `"node:x"` 字面量命中 Rust 登记表 | 全部 `node:` 字面量 | **2,836 / 2,942 = 96.4%** |
| `node:` bare alias | `require("fs")` 命中登记表的别名 | 全部裸名内建引用 | **24,093 / 24,093 = 100%** |
| Web 全局量 | 语料里的裸标识符命中宿主 `globalThis` | **平台面 68 个名字**的引用数 | **16,807 / 17,614 = 95.4%** |
| plan list (62) | 同上，只统计追踪表内的名字 | 追踪表内的引用数 | 20,730 / 21,653 = 95.7% |
| 合计 | `node:` specifier + Web 全局量 | | **19,643 / 20,556 = 95.6%** |

三个"已覆盖"集合都不是手写的：

* `node:` 登记表读 `src/runtime/builtins/*.rs` 的 `specifier:` / `aliases:`；
* 宿主全局量读 `cargo run --example host_globals` 的实测输出（308 个名字）；
* node 侧基线读 `scripts/ecosystem_globals_probe.cjs` 录下的两列（模块作用域 135 + 语言内建 67）。

#### B. 与 §2.16 E 不可相减

旧数是"某个人当时怎么数的"，新数是脚本记的。三条差异写在这里，免得下一轮
把它们当成一个时间序列：

1. **文件集**：旧 17,671（含 `.d.ts` 等），新 15,107（`js/mjs/cjs/ts/mts/cts`，
   排除 `*.d.ts` 与嵌套 `node_modules`）。
2. **匹配规则**：旧口径未记录；语句级规则给 96.2%，字面量级给 96.4%。
   差的 723 次是 `require.resolve("node:fs")`、`createRequire(...)("node:fs")`
   这类非语句位置。
3. **Web 分母**：旧口径是 node 的全部 274 个 `globalThis` 名字，新口径是
   **平台面 68 个**（135 − 语言内建 67）。把 `Array` / `JSON` / `parseInt`
   算进来会得到 99.3%，那是个不测任何东西的数。

#### C. 这一轮第一次看清的缺口

`node` 有、宿主没有的 **32 个名字**，按语料引用排序：

```
204  WebSocket        43  FormData        9  CompressionStream
172  WebAssembly      23  CloseEvent      6  Crypto
 88  structuredClone  20  CryptoKey       6  MessagePort
 72  ReadableStream   11  TransformStream 6  TextDecoderStream
 48  MessageChannel   10  WritableStream  5  DecompressionStream
```

四条新结论：

* **`CloseEvent`（23 次）不在 62 个追踪名字里**。它不是"排期未到"，是"从未
  被排期"——按追踪表打分永远看不见它。§8.5 的图里也没有它。
* **`Crypto` / `CryptoKey`**：宿主有 `crypto`（那个对象），没有 `Crypto`
  （那个构造器）。`crypto.constructor` 与 `instanceof Crypto` 现在都失败。
* **`WebAssembly`（172 次）**在计划里一直挂在 §5.17"`wasmtime 22` 已在树上"
  ——不是没库，是没做。它是缺口里第二大的。
* 62 个追踪名字里有 6 个（`gc` / `reportError` / `Worker` / …）**不在 node
  的模块作用域 `globalThis` 里**（只在 `--expose-gc` 或某模块被 `require`
  之后出现）。脚本取两份表的并集，所以两者都能被统计。

#### D. 库决策复核（`mime_guess` 从 W5 降级）

§2.20 把 `mime_guess 2.0.5` 列为 W5 的选型。第二十三轮实测六条 `Blob.type`
分歧后确认：**不用**。`Blob` 的 `type` 走 WHATWG 的"归一化后整串作废"规则
（`"a\tb"` → `""`），与 MIME 嗅探是两件事，套 `mime_guess` 会给出一个看起来
合理但与 node 不同的答案。W5 的字节模型（`base64 0.22`）不依赖它。

W5 剩下的 `FormData` 本体也不需要库（多张表留 JS，§5.26.3）；只有 multipart
序列化/解析才需要 `multipart 0.18`，而语料里 `.formData()` 仍是 **0 引用**。

#### E. 本轮账

| 项 | 值 |
|---|---|
| 代码改动 | 0 行 Rust（新增 1 个 example、1 个 Python 脚本、1 个 node 探针、4 个 JSON 产物） |
| 新依赖 | **0** |
| 测试 | `cargo test -p pi-extensions --offline --no-fail-fast` → **1,086 通过 / 0 失败 / 57 suite** |
| 门禁 | `--check` 双向断言（下降=回归；上升未更新基线=未记账的改进），已进 `scripts/ci.sh`（语料不在时自动跳过） |

### 2.22 第二十五轮：缺口逐个问库（32 个缺口 × 12 个候选 crate，2026-10-03）

§2.21 第一次把 32 个真实缺口列全。这一轮把每一个缺口拿去问 crates.io，并多读
一样东西：**依赖树**。因为"这个库能不能用"与"用它会带进什么"是两个问题，
前一个的答案不构成后一个的答案。

#### A. 结果表（判定列是这一轮真正的产物）

| 缺口 | 引用 | 候选库 | 版本 | MSRV | 本机 | 判定 |
| --- | ---: | --- | --- | --- | --- | --- |
| `WebSocket` + `CloseEvent` | 204 + 23 | `tungstenite` | 0.30.0 | 1.85 | 0.28 缓存 | **用**。0.28→0.30 的破坏面是依赖 `rand 0.9→0.10`、`sha1 0.10→0.11`（都在树）。`CloseEvent` 同一次握手做完。**第二十六轮补记**：本仓 `Cargo.lock` 里现在**没有任何 tungstenite**，0.24/0.28 只是 registry 缓存（§2.23 C）|
| `WebAssembly` | 172 | `wasmi` 2.0.0 / `wasmtime 22`（在树） | 2.0.0 | **1.86** / 1.85 | 需 fetch / 在树 | **先量再选（P7）**。`wasmi` 的 MSRV 高于 workspace 的 1.85 声明，且不缓存 |
| `structuredClone` | 88 | 无 | — | — | — | **无库**：语义是活值图遍历，serde 类均不碰 `Map`/`Set`/`Date`/循环 memo |
| `ReadableStream` / `WritableStream` / `TransformStream` | 72 / 10 / 11 | 无 | — | — | — | **无库**：`web-streams 0.1.3` 是 WASM 绑定、`deno_web 0.290` 是 V8 绑定，都跑不到 QuickJS 上 |
| `MessageChannel` / `MessagePort` | 48 / 6 | 无新依赖 | — | — | — | **不必**：宿主 `tokio::sync::mpsc` + 引擎 `AsyncRuntime`；`async-channel` / `crossbeam-channel` / `flume` 都只是换一条边 |
| `FormData` | 43 | ~~`multipart` 0.18.0~~ → `multer` 3.1.0 | 3.1.0 | 未声明 | **缓存** | **用，但只给 `.formData()` 解析**。序列化本体按 §5.26.3 留 JS；语料里 `.formData()` 仍是 **0 引用**，所以排在 `WebSocket` 之后。**第二十六轮改判**：`multipart 0.18` 带 `hyper 0.x`/`iron`/`nickel`/`rocket` 整代旧框架且不缓存，换成 `multer 3.1`（§2.23 B）|
| `EventSource` | **40** | `eventsource-client` | 0.18.0 | **1.95** | 需 fetch | **不用**：依赖树带 `launchdarkly-sdk-transport`（第二传输栈）+ MSRV 1.95。两个真调用都指向宿主端点，改用 `http_server` + `fetch` 自建 |
| `Crypto` / `CryptoKey` / `SubtleCrypto` | 6 / 20 / 0 | `ring 0.17.14` · `aes-gcm 0.11.1` · `hkdf 0.13` · `pbkdf2 0.13` · `p256 0.14` · `x25519-dalek 3.0` · `rsa 0.9.10` · `subtle 2.6.1` | — | — | 全缓存 | **构造器形状 0 新 crate 先做**；`SubtleCrypto` 方法族按引用分批接库 |
| `CompressionStream` / `DecompressionStream` | 9 / 5 | `brotli 9.0.0` + `flate2 1.1.10` | — | 1.59 | 缓存 / 在树 | **用**（原 P6b） |
| `TextDecoderStream` | 6 | 无 | — | — | — | 同一件事的另一面：编解码有库，流协议没有 |
| `URLPattern` | 0 | `urlpattern` | 0.6.0 | 未声明 | 需 fetch | **记候选，不做**：0 引用 |
| `PerformanceObserver` / `BroadcastChannel` / 两个 queuing strategy | 0 | 无 | — | — | — | **不做**：0 引用不是"没排期" |
| `CryptoKey` 的 `instanceof` | — | rquickjs `Class` | — | — | — | **已否决**（§5.3）：`JsClass` 要 `unsafe trait JsLifetime`，与 `forbid(unsafe_code)` 冲突 |

#### B. 三条更正

1. **`gc` 不该实现。** node v24.16.0 三种入口实测 `typeof gc === "undefined"`，
   只有 `--expose-gc` 才有。装上它 = 与 node 默认全局面**多**一条分歧。
   §2.17 把它写成"自建（`Runtime::run_gc`）"只回答了可行性。
2. **`reportError` 不该实现。** node v24.16.0 实测 `undefined`，nodejs.org
   globals 页搜不到；它是 WHATWG only。语料 34 处命中**全是本地函数名/属性**。
   §2.20 记的"node 独有"正好写反了。
3. **`EventSource` 的引用不是 0-1，是 40。** §2.21 C 的"0-1"来自旧口径；
   `--no-ignore` 重扫后 165 处命中里有 **2 处真构造调用**，其余是
   `eventsource` 包与 `undici` 自身的实现。两处调用都指向宿主自己的 SSE 端点。

#### C. 分母修正（`plan_list` 95.7% → 96.7%）

`tests/host_globals.rs` 新增 `NOT_IN_NODE`（`gc` / `reportError`），从 `PENDING`
移出：`LANDED 41 / PENDING 19 / 共 60`。覆盖率脚本现在读三张表，`plan_list`
分母 21,653 → 21,439。这是"分母里本来就不该有"，不是"做完了"。

#### D. 本轮账

| 项 | 值 |
| --- | --- |
| 代码改动 | 0 行 Rust 行为（1 个测试表 + 1 个脚本口径 + 3 份文档） |
| 新依赖 | **0** |
| 库检索 | 12 个候选取版本 + MSRV；6 个读依赖树；缓存实扫 3 次 |
| 口径变化 | `plan_list` 95.7% → **96.7%**（分母 21,653 → 21,439）· `web_globals` 95.4% → **96.6%** · `combined` 95.6% → **96.6%** |
| 更正 | 3 条（`gc` / `reportError` / `EventSource`） |


### 2.23 第二十六轮：W5 收口 + 十二个候选 crate（2026-10-03）

这一轮把 §2.22 A 的排期第 1 项做掉，并把新选题的 crate 重新问了一遍库。
结果有三条要写进本表：一条落地、一条候选替换、三条明确不用。

#### A. 落地：`FormData` 本体不需要库（0 新 crate）

`FormData` 没有字节要算，43 次语料引用里 `.formData()` 是 **0**。分工沿用
判据①（活值留 JS、字节进 Rust）：列表在模块级 `WeakMap`（node 的实例
own keys / own symbols 都是 `[]`），被 wrap 的 `Blob`/`File` 走
`webBinary.create`。`tests/form_data.rs` 是本轮新门，node v24.16.0 录制
17 个顶层键，唯一登记差异是 `/uncovered/formDataBodyOnFetch`。

#### B. 候选替换：W5 尾的 `.formData()` 用 `multer`，不用 `multipart`

| 项 | `multipart 0.18.0`（§2.22 记的候选）| `multer 3.1.0`（本轮改判）|
| --- | --- | --- |
| 发布 | 2021-05-29 | 活跃 |
| 依赖数 | 18 | 19 |
| 依赖形态 | 带 `hyper 0.x` / `iron` / `nickel` / `rocket` | `tokio` / `bytes` / `httparse` / `encoding_rs` / `memchr`（在树或在用）|
| 本机缓存 | 无 | **有** |
| 判定 | **不用** | **候选** |

这不是"嫌它老"：`multipart` 的依赖树里有一整代旧 web 框架适配层，与
`eventsource-client` 带进 `launchdarkly-sdk-transport` 是同一种失败模式——
用一条不可审计的链换一段可审计的代码。语料 0 引用，所以排期不动（仍
§2.22 A 的第 3 条），只是选型换了名字。

#### C. 本轮十二个候选（判定列）

| 场景 | 候选 | 版本 | MSRV | 本机 | 判定 |
| --- | --- | --- | --- | --- | --- |
| W3 `WebSocket` | `tungstenite` / `tokio-tungstenite` | 0.30.0（0.28 缓存） | 1.85 | 缓存 0.28 | **用**。本仓 lock **现在没有任何 tungstenite**；`CloseEvent` 同轮 |
| W5 尾 multipart | `multer` | 3.1.0 | 未声明 | **缓存** | **候选**（见 B）|
| P7 `WebAssembly` | `wasmi` | 2.0.0 | **1.86** | 否 | 先量再选（不变）|
| W-EventSource | `reqwest-eventsource` | 0.6.0 | 未声明 | 否 | **不用**：带 `eventsource-stream` + `nom`，且消费侧已有 `fetch` |
| P6a `fs.watch` | `notify` | 8.2.0 | 1.77 | **缓存** | **用**（注意 `[workspace.dependencies]` 的声明未进 lock）|
| P6b Brotli | `brotli` | 9.0.0 | 1.59 | **缓存** | **用**（不变）|
| P5 差分门 | `similar` | 3.2.0 | **1.85** | 否（2.7 在） | **用**，MSRV 恰好卡在 1.85，落地需一次 fetch |
| P4 `Intl` 剩余 | `icu_calendar` | 2.3.0 | **1.88** | 缓存 | **暂不接**：MSRV 越线 |
| W6 `structuredClone` | `simd-json` / `ruzstd` / `snap` | — | 1.88 / 1.87 / — | 混合 | **不用**：任何 serde 类都不碰活值图 |
| SDK 文本 / 高亮 / 查询 | `comrak`(1.85) · `pulldown-cmark`(1.71·缓存) · `syntect` · `tree-sitter`(1.90) · `nucleo`(缓存) | — | — | 混合 | **暂不接**：`ctx.ui.markdown` 与 autocomplete 仍由 pi-tui 片段承担，语料无新调用面 |

#### D. 「不用」清单新增三条（免得下一轮重搜）

`multipart`（旧依赖树）· `reqwest-eventsource`（第二传输栈）·
`icu_calendar`（MSRV 1.88）。加上 §2.22 的 `eventsource-client`（MSRV 1.95 +
第二传输栈）与 `wasmi` 的**条件性**（MSRV 1.86，P7 先量），构成当前五条。

#### E. 本轮账

| 项 | 值 |
| --- | --- |
| 代码改动 | prelude.mjs +330 行（0 Rust；字节路复用 `webBinary.*`）|
| 新依赖 | **0** |
| 覆盖率 | Web 96.6% → **96.8%**（16,850/17,400）· plan 96.7% → **96.9%**（20,773/21,439）· 合计 **96.8%** |
| 台账 | `LANDED 42 / PENDING 18` |
| 测试 | `1,090` 通过 / 0 失败（新增 `tests/form_data.rs` 3 用例）|
| 库检索 | 12 个候选取版本 + MSRV；5 个读依赖树；缓存实扫 |


### 2.24 第二十七轮：W3 落地 + socket 侧五个候选 crate（2026-10-03）

这一轮把排期第 2 项 `WebSocket` 做完，并把「一条真连接」需要的 crate 逐个
问了一遍库。结果是一条落地、一条补边、一条能力缺口、一条台账更正。

#### A. 落地：`tungstenite 0.30`，`url 2.5.8` 补边

| 候选 | 版本 | MSRV | 本机 | 判定 |
| --- | --- | --- | --- | --- |
| `tungstenite` | 0.30.0 | 1.85 | **缓存**（另存 0.24 / 0.28） | **用**：`handshake` = RFC 6455 含开场握手；`rustls-tls-webpki-roots` = 与 node 同一套 Mozilla 根证书；`url` feature 让调用方交 `ws:` 字符串。`default-features = false` 挡掉 `native-tls` 第二套 TLS 栈 |
| `tokio-tungstenite` | 0.24.0 | — | **缓存** | **不用**：缓存只有 0.24，与 `tungstenite 0.30` 不同代；异步形态还会把阻塞握手放进线程池。本仓选「一条 OS 线程一个 socket」，理由是它不与任何扩展的 promise 争同一个执行器 |
| `fastwebsockets` / `soketto` / `async-tungstenite` | — | — | **无** | **不用**：`--offline` 下取不到，且没有一个同时满足「全握手 + rustls + `ws:` URL 解析」 |
| `url` | 2.5.8 | 1.63 | **缓存**（`reqwest` 已在用） | **复用**：node 的 `ws.url` 是 WHATWG 解析后的 URL（scheme 小写、`http:`→`ws:`、path 补 `/`、fragment 拒绝），`url` 就是该标准的 Rust 实现；`[workspace.dependencies]` 新增一条边，`Cargo.lock` 不新增包 |

#### B. 能力缺口：`permessage-deflate` 在离线缓存里拿不到

node 的 `WebSocket` 无条件在开场握手请求里带
`Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits`
（node v24.16.0 实测请求头）。`tungstenite` 从 0.24 起就没有 `deflate`
feature——0.24 / 0.28 / 0.30 三份 `Cargo.toml` 的 `[features]` 全部核对过，
都没有；缓存里也没有 `permessage-deflate` 之类独立 crate。

按「能使用库就不要自己实现」，手写 RFC 7692 不做：它要接管 `RSV1` 位、
接管上下文和分片边界，是一个独立 DEFLATE 状态机。后果是 `ws.extensions`
在「服务端同意压缩」时为空串，帧不压缩；RFC 7692 是可选扩展，互通性不受
影响。差分门登记在案（`tests/web_socket.rs` 的 `ACCEPTED` 不覆盖它，因为
构造期探针看不到请求头，这条写在计划 §5.32.6）。

#### C. 台账更正：`EventSource` 不是 node 全局，移出 `PENDING`

undici 的 `installedExports` 列表里有 `EventSource`，但 node 的安装器没有把
它装到 `globalThis`：`typeof EventSource === "undefined"`（node v24.16.0）。
按 `tests/host_globals.rs` 自己的规则（名字必须在 node 上有才算缺口），它
从 `PENDING` 移到 `NOT_IN_NODE`。**这是双列表设计的一次实际生效**：一个写在
文档里的"缺口"被实测证伪了。

#### D. 「不用」清单新增两条

`tokio-tungstenite`（不同代 + 异步形态与本仓线程模型冲突）、
`fastwebsockets` / `soketto` / `async-tungstenite`（离线取不到）。
加上 §2.23 D 的五条，构成当前七条。

#### E. 本轮账

| 项 | 值 |
| --- | --- |
| 代码改动 | `src/web_socket.rs` +702 行（新）· `src/host.rs` 接线 · prelude.mjs +560 行 |
| 新依赖 | `tungstenite 0.30`（Cargo.lock 净增约 9 包）+ `url 2.5.8`（补边，不新增包）|
| 覆盖率 | Web 96.8% → **98.4%**（17,077/17,360）· plan 96.9% → **98.0%**（21,000/21,422）· 合计 **98.1%**（19,913/20,302）|
| 台账 | `LANDED 44 / PENDING 16 / NOT_IN_NODE 3` |
| 测试 | `1,098` 通过 / 0 失败 / 60 suite（新增 `tests/web_socket.rs` 5 用例）|
| 库检索 | 5 个候选取版本 + MSRV；缓存实扫 3 份 `tungstenite` |


### 2.25 第二十八轮：W6 落地——`structuredClone` 与它问过的库（2026-10-03）

这一轮做排期第 ⑪ 项 `structuredClone`（语料 88 次引用）。结论先给：
**没有可用的 crate，而且不需要**——但"不需要"是问完之后的结论，不是跳过问库。

#### A. 问库结果：`serde` 系全都不碰活值图

| 候选 | 版本（crates.io 实查） | 判定 |
| --- | --- | --- |
| `deepclone` | 0.3.1，MSRV 1.85，2026-08-28 | **不用，但最接近**：它自称 "Deep clone that copies shared data once: an `Rc`/`Arc` reached twice becomes one new `Rc`/`Arc`" —— 语义上正是「身份保持的深拷贝」，是本次检索里唯一真正对题的一个。不能用是因为它是 **derive 宏**：要克隆的类型必须是 Rust 的 `Rc`/`Arc` 图，而这里的图活在引擎里，只能通过 `rquickjs` 的 `Value`/`Object` 句柄摸到，没有任何 Rust 类型可以 `derive(DeepClone)` |
| `clone_dyn` | 0.66.1（另有 `clone_dyn_types` 0.50.0 / `clone_dyn_meta` 0.61.1） | **不用**：克隆 `dyn Trait` 装箱的 Rust 对象；与 JS 活值图无关 |
| `dyn-clone` | 1.0.20，MSRV 1.60 | **不用**：同上，`Clone` 的 dyn 兼容版本 |
| `serde` / `serde_json` | 1.0（在树） | **不用**：序列化会丢身份（同一对象出现两次变成两份）、丢共享 buffer（两个视图变成两份字节）、丢稀疏数组的洞，还会把 `Map` 变成数组——这四项恰好就是 `structuredClone` 的全部语义 |
| `bincode` / `rmp-serde` / `postcard` | 在树 / 离线可取 | **不用**：同上，而且更慢；换格式不改变模型 |
| `oxc` / `swc` 的 AST clone | 在树（`swc_ts_fast_strip` 已用） | **不用**：克隆的是编译器 AST，不是运行时值 |
| `wasm-bindgen` 系 | — | **不用**：只在 wasm 目标下工作，本仓是原生 QuickJS 宿主 |

另按 "quickjs clone" / "structured clone" / "deep clone" 三个词在 crates.io 各查一轮，
前两词没有返回任何做 JS 活值图克隆的 crate（返回的是 JS 运行时包装器本身）。

关键点：`structuredClone` 的语义是**图**（身份、环、共享引用）加**字节**（buffer
与视图的关系），不是**树**。`serde` 的整个模型是树，天然表达不了这两件事——
用它可以编译，但会静默改变可观察行为。这比"没找到库"更重要：**找到了也不能
用**，因为它会把身份丢掉。唯一的例外是 `deepclone`，它选对了模型（图），却
选错了边界（Rust 类型而不是引擎值）——所以结论不变：自建。

#### B. 复用已有的库（不引新依赖）

| 用途 | 复用什么 | 说明 |
| --- | --- | --- |
| buffer / typed array 的字节 | `pi-extensions-ffi::{array_buffer_bytes, typed_array_bytes}` | 上一轮已建好的 `unsafe` 孤岛，带生命周期契约；本轮直接调用，不再新增 unsafe |
| Blob / File 的字节 | `webBinary.{create,readBase64,slice,readText,release}`（W5 已落地） | 克隆 Blob 不是拷 JS 对象，而是把字节从宿主 store 读出来、写进一个新 store 条目；prelude 的 `__pi_binary_support` 就是这两个闭包 |
| 引擎内建构造 | prelude 的 `__pi_clone_support` 表 | 不是库，但是"复用引擎自己的构造器"而不是在 Rust 里重实现 `Map` 的语义 |
| 差分门 | 无库，沿用既有驱动 | `similar` 只比 Rust 字符串；要比的是"JS 值经 rquickjs 往返后的行为"，所以仍是自己的探针 + node 录制 |

**新依赖 0**，`Cargo.lock` 净增 0 包。

#### C. 引擎侧复用（rquickjs 0.14 已够用的部分）

`Value::type_of` / `is_proxy` / `is_error`、`Object::{get,set,props,own_keys}`、
`Array`、`TypedArray`、`ArrayBuffer::{detach,as_array_buffer}`、
`Args::{this,push_arg,apply}`、`Function::{new,with_name,with_length}`、`Ctx::throw`
全部复用，没有一处自己重写。缺的只有 `new_instance`（造引擎内建）与
`Object::define_property`——前者由构造表补，后者由 prelude 的 helper 补。

#### D. 「不用」清单新增五条

`deepclone`（模型对、边界错）、`clone_dyn`、`dyn-clone`、`serde`/`serde_json`、
`bincode`/`rmp-serde`/`postcard`、`oxc`/`swc` 的 AST clone、`wasm-bindgen` 系。
前六个的理由是同一个：它们克隆的是**树**（或 Rust 类型图），而
`structuredClone` 克隆的是**引擎里的活值图 + 字节**。

#### E. 本轮账

| 项 | 值 |
| --- | --- |
| 代码改动 | `src/structured_clone.rs` +857 行（新）· `src/host.rs` 接线 1 处 · prelude.mjs +336 行 |
| 新依赖 | **0** |
| 覆盖率 | Web 98.4% → **98.9%**（17,165/17,360）· plan 98.0% → **98.4%**（21,088/21,422）· 合计 **98.1% → 98.5%**（20,001/20,302）|
| 台账 | `LANDED 45 / PENDING 15 / NOT_IN_NODE 3` |
| 测试 | `1,102` 通过 / 0 失败 / 61 suite（新增 `tests/structured_clone.rs` 2 用例）|
| 库检索 | 7 类候选（含最接近的 `deepclone 0.3.1`）逐个取版本；结论是"找到也不能用"，理由见 A |


### 2.26 第二十九轮：P6a `fs.watch` 的选型落定（2026-10-03）

`§2.21` 的缺口表把 `fs.watch` 记作「`notify` 索引里根本没有，kqueue / FSEvents 都要
unsafe → 记为边界」，`§2.23` 又把它改回「上游是活的，`notify 8.2.0` 已发布，1.63 亿
下载」。两句话都对，指的是两件事：**库能不能拿到**（能，本地缓存有）与**索引条目
在不在**（在，本轮 `cargo check --offline` 成功就是证据）。本轮把它从「边界」改成
「已落地」。

| 项 | 值 |
| --- | --- |
| crate | `notify` **8.2.0**（2026-08-30 发布，1.63 亿下载，MSRV **1.77**） |
| 为什么是它 | inotify / FSEvents / `ReadDirectoryChangesW` 三套内核 FFI 全在它后面；`pi-extensions` 是 `#![forbid(unsafe_code)]`，自己写恰好是这条禁令要挡的事；Linux 的递归还要动态补 watch，`notify` 已经在做 |
| 依赖 | `libc` / `log` / `notify-types 2.1.0` / `walkdir` + 平台后端 `fsevent-sys 4.1.0`、`kqueue`+`mio`、`inotify 0.11.5`——全部离线可取 |
| 版本 | 根 `Cargo.toml` 从 `notify = "8.2"`（范围）改成 `=8.2.0`，与本仓「直接依赖钉死版本」的规矩一致；`9.0.0-rc.5` 不取（预发布 + MSRV 1.88） |
| Rust 拥有 | `src/fs_watch.rs`：事件源、事件队列、`EventKind` → `"rename"` / `"change"`、`filename` 的基名 / 相对路径规则、errno 失败 |
| JS 保留 | `runtime/fs-module.js`：`FSWatcher` 原型形状（四个方法**可枚举、匿名、零参**，`class` 造不出来）、`encoding` 决定字符串还是 `Buffer`、`AbortSignal` 接线、`await host_fs_watch_next` 泵 |
| 门 | `tests/fs_watch.rs`（3 用例）：node v24.16.0 录制的静态面（6 个顶层键，`ACCEPTED` 2 条）+ 实时投递（不录，理由是平台合并） |
| 语料依据 | `pi-subagents` 的 `result-watcher.js:706` 与 `control-channel.js:487`、以及依赖树里的 `chokidar 4`——三处都真调 `fs.watch`，且**只看文件名不看 `eventType`**，这决定了门断言什么 |

**本轮顺带把「还没问过 crates.io 的生态候选」扫了一遍**（留档，下一轮不用重搜）：
`tar 0.4.46` · `zip 8.6.0` · `rusqlite 0.40.2` · `quick-xml 0.42.0` ·
`pulldown-cmark 0.13.4` · `comrak 0.55.0` · `gix 0.88.0` · `image 0.25.10` ·
`portable-pty 0.9.0` · `encoding_rs 0.8.42` · `futures-util 0.3.34` ·
`tokio-util 0.7.19` · `base64 0.23.1` · `data-encoding 2.11.1` ·
`urlencoding 2.1.3` · `percent-encoding 2.3.2` · `serde_yml 0.0.13`。
**判定一条都不接**：这些面语料 0 引用或已被树内 crate 覆盖，而「能用库就别自己写」
的前提是那个面**已经被排期**。另外 `p256 0.14` / `rsa 0.9.10` / `aes-gcm 0.11.1` /
`hmac 0.13` / `sha2 0.11` 是新一代大版本（树里是 0.10 代），接 WebCrypto
（`CryptoKey` 20 次引用）之前必须先读 changelog。

**本轮把 `multer 3.1.0` 的时效性问题补记进表**：它是 2024-05-04 发布的，两年未动，
且 `.formData()` 在语料里仍是 0 引用。`§5.31.5` 当初选它是因为它比 `multipart 0.18`
的依赖树干净（tokio 生态 vs 一整代旧 web 框架），这个结论不变；但「它还活着」这件事
本轮要按事实记：**不是活跃维护**。真做 W5 尾时要重新评估是先 fetch 新的
（`multer` 的后继形态）还是自建。

**本轮暴露的一处测量盲区**（`§5.34.7`）：`scripts/extension_ecosystem_coverage.py`
的已覆盖集合只读 `globalThis` 名字与 `node:` **specifier 字符串**，读不到
`node:*` 的**成员表**。所以 `fs.watch` 落地让三条轴一个都没动（`node:fs` 这个
specifier 早就是 100%）。这不是「数字没涨」，是工具看不见 `node:*` 的产出——
已排为下一步的第四个轴（成员级，已覆盖集合改从 `src/runtime/builtins/*.rs` 的
`EXPORTS` 常量读）。

**第三十轮已补上，盲区关闭。** 那一轴叫 `node: member`，第一次跑出来就把
`fs.openSync`(76) / `fs.closeSync`(73) / `fs.readSync`(44) 顶到缺口表头部并
改写了 P6 排期（PLAN §5.36.1）；P6c 描述符族落地后该轴 96.1% → 97.6%，
headline 97.6% → 98.2%。详见 `scripts/extension_ecosystem_coverage.py` 的模块
注释与 PLAN §5.35。


### 2.27 第三十轮：全量库检索复跑——MSRV 是本仓真正的筛选器（2026-10-03）

前 29 轮的库检索都是「按缺口逐个问」。这一轮反过来做：把剩余缺口一次性
全部问 crates.io（每条都取 `max_stable_version` + `rust_version` + 下载数 +
最后更新日），再用本仓的两条硬约束筛一遍。**结论是 MSRV 1.85 才是筛子，
不是「有没有库」**——这一轮有 5 个「完美匹配」的库死在 MSRV 上，而它们
看上去都比自己写要划算。

| 缺口 | 语料引用 | 最佳候选（版本 / MSRV / 下载） | 判定 |
| --- | ---: | --- | --- |
| Brotli + CompressionStream | 9 + 5 | `brotli` 9.0.0 / **1.59** / 2.77 亿 | **用**。MSRV 富余 26 年，`brotli` 自己的描述就是「不 alloc 的接口」，正对 `forbid(unsafe_code)`。`flate2` 1.1.10（1.67）**已在树里** |
| 差分门通用化 | — | `similar` 3.2.0 / **1.85** / 2.09 亿 | **用**。MSRV 正好卡在 workspace 的 1.85 上（不是低于），且 0 依赖 |
| streams（ReadableStream 等） | 72 + 11 + 10 | 无 | **自建**。搜了 `whatwg streams` / `web-streams` / `streams`：只有 `web-streams 0.1.3`（WASM bindings，5 万下载，方向相反）。`async-compression 0.4.50` 只做压缩适配器，不做流协议 |
| MessageChannel / MessagePort | 48 + 6 | 无 | **自建**。crates.io 上 `messagechannel` 只有 `irondash_message_channel`（irondash 私有协议）与 `turbulence`（2022，MQTT）。WHATWG 消息端口语义无人实现 |
| WebCrypto / CryptoKey | 6 + 20 | `p256` 0.14.0 / `rsa` 0.9.10 / `aes-gcm` 0.11.1 / `sha2` 0.11.0 / `hmac` 0.13.0 | **暂不接**。树里是 0.10 代，新一代都是大版本跃迁，接之前必须读 changelog（`sha2` 0.11 改了 core API 形状） |
| WebAssembly | 172（最大缺口） | `wasmi` 2.0.0 / **1.86** ✗ · `wasmtime` 49.0.2 / **1.96** ✗ | **阻塞**。两者 MSRV 都高于 workspace 的 1.85；树里已有的 `wasmtime 22.0`（2023）没有 `WebAssembly.compile` 需要的稳定 API 集。要接只能先抬 `rust-version`，那是全仓决策，不是插件 crate 的事 |
| TextDecoderStream | 6 | `encoding_rs` 0.8.42 / **1.88** ✗（树里钉的 `=0.8.35` / 1.36 ✓） | **不升级**。0.8.35 已在树里且 MSRV 富余，语料只有 6 次引用，不值得为它抬 MSRV |

`serde_yml 0.0.13` 的 crates.io 描述首行就是 **DEPRECATED — unmaintained**，
补记进留档名单（`§2.26` 扫过但没记这一条）。

**两条方法论，本轮新增**

1. **MSRV 要逐条查，不能靠「树里已有就没事」**。`encoding_rs` 就是反例：
   最新版 0.8.42 要 1.88，而树里钉的 0.8.35 只要 1.36——同一个 crate 的
   相邻两个版本跨了 52 个 MSRV。凭印象选「最新版」会直接撞线。
2. **「有相近的库」和「有可用的库」是两件事**。`web-streams` 名字完美、
   下载 5 万、2026-02 还在更新，但它是给 Rust→WASM 生成的 JS 侧用的
   bindings，方向与我们（Rust 侧实现）相反。这类要按**方向**筛，不能按名字筛。

**这一轮没有新依赖**。候选全部进了上面的表，进不进树由后续轮次按缺口排期决定。

### 2.28 第三十轮第三步：`path.win32` 的库检索——四个"完美名字"，零个可用（2026-10-03）

§2.27 的结论是"MSRV 是本仓真正的筛子"。`path.win32` 这一轮**一条 MSRV 都没撞上**，
却仍然是零可用——说明 MSRV 只是筛子之一，而且不是最常生效的那一个。这个面很适合
把完整的判据固化下来，因为它是纯字符串运算，检索门槛最低、最没有现成借口。

| 候选 | 版本 / 下载 / 最后更新 | 拒它的判据 | 实测依据 |
| --- | --- | --- | --- |
| `nodejs_path` | 0.0.8 / 11,824 / 2022-02-07（0.0.9 已 yank） | **内容残缺** | crates.io 描述逐字是 "Port path module (and tests) of nodejs to rust using the same algorithms"——名字和描述都对。下载源码逐行看：`src/path/posix.rs` **658 行**，`src/path/win32.rs` **49 行**，`win32` 只有 `sep` / `delimiter` / `is_absolute`。缺的正好是语料要用的九个（`normalize` / `join` / `resolve` / `dirname` / `basename` / `extname` / `relative` / `parse` / `format`） |
| `normalizefs-win` | 0.0.1 / 647 / 2025-04-25 | **平台限定** | 依赖 `windows ^0.52`，依赖树只在 Windows 上成立；本仓要在 macOS / Linux 上编 |
| `sugar_path` | 3.0.0 / 125 万 / 2026-07-12 | **语义正交** | crates.io 描述逐字是 "**Host-native** lexical path manipulation"。host-native 意味着走 `std::path::Path`，而它在 posix 上不认反斜杠——`C:\foo\bar` 会被当成单个文件名。要的恰好是它明确不提供的那个维度 |
| `path-slash` | 0.2.1 / 3,839 万 / 2022-08-06 | **范围不对** | 只做正斜杠形式的互转，不含任何路径算法 |

crates.io 上 `win32 path` 检索的 15 条结果里，其余全部无关（`ntfs-reader`、
`win-open`、`wholock`、`rubash` 等）。

**这四个各命中一条判据，凑齐了完整的四条**

1. 平台限定——依赖树只在某个 OS 上成立。
2. MSRV > 1.85（workspace 声明）——本轮零命中，但 §2.27 那一轮 5 条死在这里。
3. 语义与本机平台正交或不可移植——`sugar_path` 是"方向相反"的那种，
   `normalizefs-win` 是"平台绑定"的那种，两者都过不了。
4. **内容残缺**——名字、描述、下载数、更新日期全部对得上，缺的却是全部工作量。
   这是最难在检索阶段发现的一条，也是唯一一条必须**下载源码逐行看**才能确认的。

第 4 条是这一轮真正的方法论收获。`nodejs_path` 的 `is_absolute` 与本移植
逐字一致，这恰恰说明它的代码可信——而**可信不等于够用**。按名字筛、按描述筛、
按下载数筛都会把它放进候选；只有打开 `win32.rs` 数行数才知道它是 49 行。

**自建部分的边界，以及它到底自建了什么**

自建的只有一件事：把 node v24 `lib/path.js` 184–1222 行的 `win32` 对象字面量
转写成 Rust，1,383 行，**零新增依赖**。工具就是 `Vec<char>` 索引加 `String`
拼接——`unicode-segmentation` 在这里没有用武之地，因为 node 自己也是按 UTF-16
码元索引而不是按 grapheme，引入它反而会引入一层 node 没有的语义。

"自建 1,383 行"看着多，但它的成本不在行数：node 的 `win32` 和 `posix` 是
**两个不共享函数体的对象字面量**，四个 root matcher 互不相同（PLAN §5.37.2 的表）。
把它们合成一个共享 matcher 就是上一版做坏的方式。真正的成本是**逐条抄 + 逐条
对 node 实测**，而那正是差分门（`tests/path_win32.rs`，92 路径 × 6 函数
逐字节 0 差异）在做的事。

**顺带补进判据的一条负向结论**：`path.win32.matchesGlob` 与
`path.posix.matchesGlob` 也**没有**库，且本轮**不做**——node 的 `matchesGlob` 是
`lazyMatchGlobPattern()` 即 `require('internal/fs/glob')` 的懒加载，语义在
`internal/fs/glob.js` 里，是一个独立 glob 匹配器，与 `minimatch` / `picomatch`
的方言都要对齐。记在这里是为了下次有人搜 `path` 相关 crate 时不必重查。



### 2.29 第三十一轮：把自建的 base64 / hex 退给 crate（2026-10-03）

前面三十轮的问法都是"这个面**缺**什么 crate"，这一轮换了个问法：**已经
建好的部分里，哪些是本可以不用自己写的**。指令是"能用库就不要自己实现，
删除自建实现替换掉"。

#### A. 审计的三个轴，以及为什么 `path` 的答案不适用

| 轴 | 问什么 | 本轮结论 |
| --- | --- | --- |
| ① 引擎内建 | QuickJS 有没有这个 intrinsic？ | §2.17-D 已固化为两条纪律。`buffer` 的 `TextEncoder`/`TextDecoder`/`DataView` 早就是引擎的，本轮复核无回退 |
| ② rquickjs 能力 | `rquickjs-core 0.14` 有没有现成 API？ | 本轮新增的可写访问器（`typed_array_bytes_mut` 等）用的就是 rquickjs 自己的 safe `TypedArray::as_raw`——**不是新写引擎绑定** |
| ③ 已在依赖树里的 crate | 不用新增依赖就能替换？ | **本轮的两个命中都在这里** |

第三个轴是前三十轮从未系统跑过的一个。§2.28 证明"按名字筛会放进候选"，
这一轮证明它的反面：**已经写好的代码里，可能躺着一个当时还不存在的依赖的
手写替身**。

#### B. 命中一：`host.rs` 的 62 行手写 base64

`src/host.rs` 里有一对 `base64_encode` / `base64_decode`，**生产代码 15 处
调用**（`fetch` body、`child_process` 的 stdin/stdout/stderr、zlib 全部编解码
结果、`crypto` 的 digest / hmac）。它原来带着这样的注释：

> Hand-rolled to keep `pi-extensions` dependency-free: the workspace has no
> base64 direct dependency.

**这句话现在是假的，而且是被本仓自己的改动推翻的。** workspace `Cargo.toml`
早已 pin `base64 = "0.22"`，`pi-extensions` 的 `Cargo.toml` 也早已
`base64.workspace = true`——而且同一个 crate 里的 `web_socket.rs` /
`fs_watch.rs` / `web_binary.rs` 三个文件**正在用它解码**。手写的那份和
crate 的那份在同一个二进制里并存，没有任何理由。

删掉的 57 行是：64 字母表常量、`base64_encode` 的 3 字节分组循环、
`base64_decode` 的位累加器。替换成 `BASE64.encode` / `BASE64_LENIENT.decode`。

**`decode` 不能直接换成 `STANDARD.decode`——旧循环比 crate 宽容，差两处**，
这也是本轮唯一需要自己写的一小段：

1. 旧循环 `continue` 掉 `
` / `
` / ` ` / `	`。`base64` 0.22 的引擎没有
   "跳过空白"这个概念，遇到即报错。证书参数是 MIME 换行的真实形状，所以
   保留一个 3 行空白过滤（`Cow` 借用，无空白时零拷贝、零分配）。
2. 旧循环 `padding <= 2` 才算合法，即容忍无填充。crate 默认
   `RequireCanonical`，所以显式配 `DecodePaddingMode::Indifferent` +
   `allow_trailing_bits(true)`。

**这是"用库"和"用对的库"的区别**：换成 crate 但沿用默认配置，是一个比手写
循环**更严格**的行为变化，会把今天能跑的调用变成 `EINVAL`。

#### C. 命中二：`buffer.rs` 的 43 行手写 hex + base64 编码

`node:buffer` 的 `toString("hex" | "base64" | "base64url")` 走的是
`hex_encode` / `base64_encode(bytes, url)`，后者自带一张 64 字母表和一个
"url 就去填充"的分支。同样换成 `hex::encode` / `BASE64` / `URL_SAFE_NO_PAD`
——`Buffer.toString("base64url")` 实测无填充（`[0,1,250,255,253]` →
`AAH6__0`），对应 `URL_SAFE_NO_PAD` 而非 `URL_SAFE`。**43 删 5 增**，
新增的 5 行是 2 行 import + 3 个调用点。

#### D. 明确保留的：Node 的 base64 容错方言

`buffer.rs` 的 `base64_decode` / `base64_digit` / `hex_digit` **没有删**，
因为它们实现的是 crate 没有、且与 `Buffer` 语义强绑的方言：

| 行为 | node 实测 | crate 能否表达 |
| --- | --- | --- |
| 非字母表字符**跳过**而非报错（`"héllo wörld"` → `865968c2b95d`，11 字符取 8） | 是 | **否**，引擎见非字母表即失败 |
| `=` **终止**流（`"aG=xx"` → `68`，不是 5 字节） | 是 | **否** |
| 两种字母表互认（`Buffer.from("a+b/", "base64url")` → `6be6ff`） | 是 | 否，需另配引擎 |

前两条决定了这个函数**不能**是 `base64` crate 的一次调用。留着的 40 行不是
"没来得及用库"，是"库不回答这个问题"。

#### E. 这一轮的方法论：注释里的"依赖不存在"会过期

`nodejs_path` 那一轮（§2.28）的收获是"必须下载源码数行"。这一轮是它的
镜像：**代码里以注释形式记录的理由，同样需要复核**。

`host.rs` 那句注释在写下时是真的（那时 workspace 确实没有 `base64`），
后来 workspace 加了 pin、`pi-extensions` 加了依赖边、甚至**同 crate 的另外
三个文件已经开始用这个 crate**——只有这 57 行没跟着改，因为没有任何机制
会在依赖树变化时提醒它。这不是疏忽，是"注释不参与编译"的必然结果。

所以 §2.28 的四条判据要补第五条，且它和前四条不同类：

5. **自建实现的理由要写成可复核的形式。** "这里没有依赖"这种理由会随
   依赖树变化而失效，且失效时无声。审计自建代码时，先查理由，再查代码。

#### F. 复核：`path.win32` 仍然是零可用

`nodejs_path 0.0.8` 本轮重新下载核对（`index.crates.io` 可达，0.0.9 仍
yank）：`src/path/posix.rs` 658 行 / `src/path/win32.rs` **49 行**——与
§2.28 逐字一致。§2.28 的结论不变，`path` 的自建（`path.rs` 29,721 字节 +
`path_win32.rs` 47,991 字节）本轮不动。

### 2.30 第三十二轮：两条「能用库 / 能用引擎就别自建」的实测否决（2026-10-03）

第三十一轮（§2.29）把两个自建实现退给了 crate。这一轮继续同一个指令，
但两个候选都**没退成**——而否掉它们花掉的力气比换成它们更多。两条否决
各自修正了一个已经写进文档的错误前提，所以这一轮的产出是负数。

#### A. 候选一：`assert::diff` 的 Myers diff → `similar`

**它为什么在名单上。** `assert.rs` 里的 `myers_diff` 是 `builtins/` 目录里
最后一个"看起来该退给 crate"的候选：算法是 Myers 的 O(ND) 最短编辑脚本搜索，
教科书级的可复用对象，而 Myers 有 crate。

**上一轮记的否决理由是错的。** §2.29 及更早的笔记写的是"`similar` 3.2 的
MSRV 是 1.85，与 workspace 卡线需 fetch"。本轮逐条查证：

| 事实 | 值 |
| --- | --- |
| 离线缓存 | `~/.cargo/registry/cache/*/similar-2.7.0.crate` **已存在** |
| `rust-version` | **1.60**（workspace 是 1.85，低 25 个版本） |
| 默认 feature | 只有 `text`，`required dependencies` 为 0 |
| `--offline` 构建 | 通过 |

也就是说上一轮是拿一个**不存在的版本号**否掉的。规则要求再查一次，于是装了，
写了差分实验，得到的才是真正的理由。

**实验。** 固定 LCG，7 个字符串的字母表（含 `"  a: 1"` / `"  a: 1,"` 这对
逗号反例），长度 0–6，`check_comma_disparity` 开与关各跑一遍，共 80,000 组
比较，把 `similar` 的 `DiffOp` 流按 node 的操作语义转写后逐条对比。

结果：**13,382 / 80,000 组不一致，16.7%**。两条流都是最小的（同 edit
distance、同操作数），分歧在于**多个最小脚本之间挑哪一个**。

最小反例是 2 行对 4 行，只有一个字符出现两次：

```js
actual   = ["c", "a"]
expected = ["b", "c", "b", "c"]
```

`node v24.16.0` 本机实跑（非推断）：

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
1 插 3 删。扫描里的第一个不匹配就是这四行。

**为什么这不是"再调调参数"能解决的。** `similar` 的 Myers 没有暴露对角线
偏好之类的旋钮，`Algorithm::Myers` 之外只有 `patience` 与 `lcs` 两个值，
语义都不同。约束不是"这条算法难"，是"这条算法的这个变体是一份输出契约"——
`AssertionError` 的文本是扩展会打印、会被快照测试比对的东西。

**处置。** 依赖连同 `Cargo.lock` 完全回退（`grep -c similar Cargo.lock` = 0），
理由写进 `assert::diff` 的模块文档（避免下一个人再花一个下午），并把上面这个
四行反例钉成回归测试 `the_minimal_script_is_nodes_choice_and_not_just_any_minimal_script`。

**与 §2.29-D 是同一类。** `buffer` 的 base64 容错方言留了 40 行，理由是
"库不回答这个问题"；这里是"库回答了另一个问题"。判据可以合并成一句：
**crate 给得出算法，不等于给得出方言。**

#### B. 候选二：`JsClass` 能不能给 Rust 值挂 Node 原型链 → 能，而且文档说反了

`runtime/builtins/` 里有四个模块——`stream.rs` / `child_process.rs` /
`http.rs` / `fs.rs`——的模块文档都写着同一条理由，依据是 **rquickjs 0.12.2**：

> `rquickjs-core` 0.12.2 has no `Class`-free way to give a Rust value a
> Node-shaped prototype chain over `node:events` — so the classes stay where
> the values live.

`ReadStream` / `WriteStream` / `ChildProcess` / `IncomingMessage` /
`ServerResponse` 这几十个成员留在 JS 侧，有一半是因为这句话。

**本轮实测（`pi-extensions-ffi` 的一个永久测试，`rust_value_over_a_javascript_prototype`）：**

| 断言 | 结果 |
| --- | --- |
| `__stream instanceof ReadStream` | `true` |
| `__stream instanceof EventEmitter` | `true` — 继承链是 JS 自己的 |
| `__stream.extra`（原型上的数据属性） | `"from-js"` |
| `typeof __stream.on`（原型上的活方法） | `"function"` |
| `Class::instance(...).borrow().fd` | `7` — 数据仍归 Rust |

用的是 `Class::instance_proto(value, proto)`，`proto` 是**任意 live JS 对象**。
而且 `ClassKind::Plain` 共用 runtime 的 plain class id，**不需要注册、不需要
`Constructor::new_class`**。

推论很直接：`node:events` 的监听器记账**不需要重写**，是被继承下来的。

**真正的拦路虎是本仓自己的两行：**

```text
JsClass 的 supertrait 是 JsLifetime，而 JsLifetime 只能 unsafe impl
  —— 这个 trait 存在的意义就是让一个类型声称"我的生命周期派生自某个 JS 值"，
     这个声称编译器无法检查
pi-extensions 是 #![forbid(unsafe_code)]
```

也就是说这不是引擎缺口，是**一条 lint**。答案和 `TypedArray::as_raw` 当初
一样：把 `unsafe` 放进 `pi-extensions-ffi`，`pi-extensions` 拿回一个安全
构造器。代价是每个类一个 `unsafe impl` + 一个 `new_instance(proto, data)`，
比它要删掉的 JavaScript 小得多。

**这条改写了下一档的排序。** 原来按"缺口表引用数"排的下一档是
`fs/promises.open` 21 / `net.Socket` 15 / `url.URL` 13 …… 现在这些里面
**凡是 Node 形状的类**（`fs.Stats` 7 / `net.Socket` / `FileHandle` /
`ChildProcess`）都有同一条落地路径，而且是一次性的：`ffi` 里加一个
`new_instance`，之后每个类只差 `unsafe impl`。纯 `std::fs` 单函数的小簇
（`linkSync` 7 + `symlinkSync` 2 + `promises.link` 1 + `promises.symlink` 4 …）
与这条路径无关，仍然按 `std::fs` 走。

**五处文档已按实测改写**（`stream.rs` / `child_process.rs` / `http.rs` /
`fs.rs` ×2 / `assert.rs`），并把 `0.12.2` 全部更正为 `0.14`。其中
`fs.rs` 的 `as_date` 那条**结论不变但理由要写准**：0.14 确实仍然没有
`as_date`，而原型救不了它——`Date` 要被**构造**，从 Rust 构造引擎内建仍是
0.14 没有移动的那条线。

#### C. 本轮门

| 门 | 结果 |
| --- | --- |
| `cargo clippy -p pi-extensions -p pi-extensions-ffi --all-targets --offline` | **0** |
| `cargo test -p pi-extensions -p pi-extensions-ffi --offline` | **1,157 通过 / 0 失败 / 67 suite**（+2：本轮两个新测试） |
| `extension_ecosystem_coverage.py --check` | ok — **98.6% combined**，成员轴 **98.7%**（12,566 / 12,731，缺 53 个成员） |
| 新增依赖 | **0**（`similar` 为做实验临时加入，实验结束连同 `Cargo.lock` 一起回退） |

覆盖率与上一轮持平，因为这一轮没有新增成员——产出是两条否定结论和一条被
推翻的前提。按 §2.29 的判据，一轮里否掉两个候选和接上两个依赖是同一个动作
的两面：否掉的那两个如果不测，就会一直留在"看起来该退给 crate"的名单上，
而下一个读到那条注释时，它会是错的。

### 2.31 第三十三轮：P6f `fs.Stats` 类 + symlink 族（2026-10-03）

这一轮没有问库，因为**这一族没有可问的库**：`fs.Stats` 是 node 自己用 JS 写的
一个类，`std::fs::Metadata` 是标准库的只读句柄，两者之间那层"14 个字段 + 两级
原型 + 记忆化访问器"没有第三方实现，也不可能有——它是 node 的**输出契约**，
不是通用功能。`symlink` / `readlink` 更直接：`std::os::unix::fs::symlink` 与
`std::fs::read_link` 就是那两行，crate 能做的只是包一层更长的路径。

所以本轮遵守"能用就别自建"的方式是：**能不写的形状代码一行都不写，把已有的
`std` 调用接上，把形状交给 fragment，让差分门去对**。

#### A. 为什么先做 `Stats`（7 次引用）而不是缺口表第一的 `FileHandle`（21 次）

排期上看是挑了小的，理由上不是。`Stats` 是「node 形状的类」这个模式**最小且完整**
的实例：14 个数据字段 + 两级原型 + 4 个记忆化访问器 + 7 个谓词，形状全部落在
fragment 一处，数据全部落在 Rust 一处，没有第三样东西。

它也是唯一能验这个决策**对不对**的类。`FileHandle` 的行为一半在 promise 生命周期
里，差分门很难把两次运行放在同一个观测点上；`Stats` 的全部行为都能通过反射看见：

```text
  fs.statSync(p)
        │
        ├─ Rust   src/fs_stats.rs        stat(2) 的结果 → 14 个数字
        │          333 行 · 纯数据 · 不知道 Stats 类存在
        │
        └─ JSON   {"dev":…,"mode":…}     ⚠ serde_json 没开 preserve_order
                    ↕                    键到这里已经是字母序
           JS    runtime/fs-module.js
                  Object.create(Stats.prototype) + 按 STAT_FIELDS 赋值
                        │
                        ▼
                  Stats { 14 个自有字段，两级原型，util.inspect 打印 16 行 }
```

落地它之后，`FileHandle` / `net.Socket` / `ChildProcess` 是**同一个决策的三次
应用**，而不是三份平行论证——这是本轮选它的唯一理由。

#### B. 旧实现的三处错误，和为什么差分门是唯一能抓住它们的手段

| # | 旧实现 | 后果 | 只有反射能抓到？ |
| --- | --- | --- | --- |
| 1 | 6 个字段（`dev` / `nlink` / `uid` / `gid` / `rdev` / `blksize` / `ino` / `blocks` 全缺） | `stat.size` 照样读得到 | 是 |
| 2 | 谓词是**实例上的箭头函数**，且只有 3 个 | 进 `Object.keys` / `JSON.stringify` / `util.inspect` | 是 |
| 3 | `ctimeMs` 填 `meta.created()` | `ctimeMs === birthtimeMs`，**`chmod` 完全不可见** | 否，但需要探针专门盯 |

第 3 条值得单说。`chmod` 只动 inode 变更时间，不动 mtime、不动 birthtime，所以
"chmod 之后 `ctimeMs` 变了而 `birthtimeMs` 没变"这一对数字**造不出来**——任何
"看起来合理"的时间戳都过不了。旧代码把这一条注释成"最接近的可移植替身"，注释
让 bug 看起来像一个有意为之的近似，这是差分门存在的理由：注释不会自己失效，
门会。

第 2 条的根因不是"少写了四个函数"，是**谓词被做成了数据**。node 里 7 个谓词是
`StatsBase.prototype` 上的方法，读 `mode`；本仓把它们挂在实例上，于是它们成了
`Stats` 的字段。`mode` 必须带文件类型位（`0o170000`）也是同一个连带结论——
谓词只从 `mode` 读类型位，权限位单独的 `mode` 会让所有 `is*()` 对普通文件答 false。

#### C. 三个不是"实现有 bug"、而是"门不可信"的修正

这一轮改的门比实现的行数还多，值得单独记账：

1. **探针里有一条会摇的断言。** 原版写 `Math.abs(mtimeMs - date) <= 0.5`，
   注释说 `new Date(float)` 四舍五入。实测 `TimeClip` 走 `ToIntegerOrInfinity`，
   是**截断**：`new Date(1790989163273.646).getTime() === 1790989163273`，差 0.646。
   于是那条断言成不成立取决于这次写入的亚毫秒尾数落在毫秒前半还是后半——**抛硬币**，
   和宿主无关。录制那一次恰好成立，下一次就会失败。改成断言真正恒成立的两件事
   （截断；尾数落在 `[0, 1)`），基线重录两次逐字节相同才采信。
2. **反向检查极性写反。** `ACCEPTED` 表的反向断言写的是"这一行必须**不**出现在
   差异里"，失败信息却写"这一行不再需要"——两句话互相矛盾，于是每一行一旦如实
   描述它覆盖的东西，测试就失败。正确极性是"必须出现"：豁免不再适用就该删。
3. **一次跑 3.4 个方向而不是 1 个。** 原来撞到第一条就 panic，改成先收集完再一起报。
   一条差分要修一个循环，一次只报一条等于一次只付一个 rebuild 的钱。

顺带说明第三轮重录的两条纪律：基线**必须重录两次并 diff**，否则录进去的是一次
快照而不是契约；`VOLATILE` 集合（`dev` / `ino` / `uid` / `gid` / `rdev` / `nlink` /
`blksize` / `blocks` 与四个 `*Ms`）是机器态，归一化成类型标签，而 `mode` 和 `size`
**不归一化**——探针 `chmod 0640` + 写 2 字节，两者都可复现，且都是错实现会错错的字段。

#### D. `String(path)` → `pathArgument`：一句话里的两个错

`statSync` / `lstatSync` 原来写 `String(path)`。描述符数字 `3` 被变成路径 `"3"`，
回来一个看起来很正常的 `ENOENT`，而 node 抛 `ERR_INVALID_ARG_TYPE`；`Buffer` 路径
被当成它的 UTF-8 文本，只在 ASCII 路径上恰好是对的。node 全部走同一个
`getValidatedPath`，fragment 里的 `pathArgument` 就是它的等价物（symlink 族已经在用）。
改完之后 `statSync` / `lstatSync` 及其 callback 形式、promise 形式**六条一起**对上，
因为后面四条是前两条的 `callbackify` / `promisify`。

#### E. 顺带查出来的族级缺口：相对路径永远到不了文件系统（记为 P6h）

本轮三个单测最初全挂在同一个错误上，而它和 `Stats` 无关。`fs.statSync("x.txt")`
送出去的是相对路径，连接器为做作用域检查会先 canonicalize 父目录——裸文件名的
父目录是 `""`，`""` 没有 canonical 形式，于是固定 `ENOENT`。

后果是族级的：`path.resolve("src/x.ts")` 指向 A，`fs.readFileSync("src/x.ts")`
打开的是 B（宿主进程的真实 cwd），而 `process.cwd()` 报的是 A。node 是在 syscall
里相对 `process.cwd()` 解析的，本仓没有那个 syscall 可依赖，而 `_pi_cwd` 明明在
`ToolContext` 里、`node_arg_path` 却是个不带 cwd 的自由函数。

本轮**只取证未改**：它动的是每一个 `fs.*` op 的路径解析，混进一个 `Stats` 轮次
会让这次差分门的结论不可归因。落点已经清楚（`NodeCallDeps` 加 `cwd`，进连接器
之前把相对路径锚到 `_pi_cwd`），记为 P6h。

#### F. 本轮门

| 门 | 结果 |
| --- | --- |
| `cargo clippy -p pi-extensions -p pi-extensions-ffi --all-targets --offline` | **0** |
| `cargo test -p pi-extensions -p pi-extensions-ffi --offline` | **1,166 通过 / 0 失败 / 68 suite**（+1 suite / +9 用例：`tests/fs_stats.rs` 5 + `fs_stats` 单测 4） |
| `extension_ecosystem_coverage.py --check` | ok — **98.6% combined**，成员轴 **98.7% → 98.8%**（12,566 → **12,582** / 12,731，缺 53 → **48** 个成员） |
| 新增依赖 | **0** |

缺口表里消失的五个成员：`fs.Stats` 7 · `promises.symlink` 4 · `symlinkSync` 2 ·
`readlinkSync` 2 · `promises.readlink` 1。**连带退掉三行豁免**——
`tests/fs_descriptors.rs` 的 `/fstat/ownKeys/length`（六字段）、
`/fstat/protoKeys/length`（冻结字面量）、`/arity/Stats`（未导出）在 P6f 之后同时
不再成立，因为 `fstatSync` 和 `statSync` 返回的是同一个对象：**在源头修形状，
三个入口一起好，它们不可能漂移**。这三行不是本轮删的，是本轮让它们失效之后
反向检查自己要求删的。

新增缺口一个：`bigint: true`（P6g）。`fs.Stats` 是 14 个 `number`，而 node 的
`BigIntStats` 是 18 个 `BigInt`（多四个 `*Ns`），且 `instanceof fs.Stats` 为 `false`
——它是另一个类。当前行为是**接受并忽略**这个选项，返回一个比 `Stats` 窄的
`Stats`。它差的不只是类型宽度：`*Ns` 是精确纳秒数，而 `*Ms` 推导已经把秒和纳秒
折进一个 `f64`，折不回来，所以这是 op 通道上要开第二个信封，不是把两个字段加宽。

### 2.32 第三十四轮：P6h `fs` 族相对路径解析（族级缺口，零个成员在缺口表上）（2026-10-03）

这一轮同样没有问库，因为**没有库可问**：`path.resolve` 的逻辑本仓已经用 Rust
写好了（`runtime/builtins/path.rs` 与 `path_win32.rs`，都过了差分门）。但结论
是**不能用它**——理由是安全性质的边界，见 C。

#### A. 它在缺口表上不占一格，因为它占了每一格

上一轮写 P6f 文档时，三个单测挂在同一个与 `Stats` 无关的错误上。查完之后：

| 现象 | 原因 |
|---|---|
| `fs.statSync("x.txt")` → `ENOENT`，文件就在工作目录里 | 连接器为做作用域检查先 canonicalize **父目录**；裸文件名的父目录是 `""`，`""` 没有 canonical 形式 |
| `path.resolve("x.txt")` 和 `process.cwd()` 报 A，`fs.readFileSync("x.txt")` 打开 B | 前两者用会话目录，后者用**宿主进程**的目录 |
| 沙箱没有发现 | 作用域检查看的是同一个错路径 |

第二条比第一条危险：扩展可以 stat 一个文件、再读另一个，而检查跟着一起错。
上一轮只取证未改，理由是"混进一个 `Stats` 轮次会让差分门的结论不可归因"——
这一轮把它做完。

#### B. 一个模块、一个类型、两种形态

路径参数要经过三步（shim 字符串化 → `file:` URL 解码 → 相对工作目录解析），
第三步以前不存在。放在调用点做，就是 23 处各自记得锚定，而且**必须一起锚定的
两处不在同一个函数里**：连接器调用，和按扩展的归属预检查。

```text
  fs.statSync("src/x.ts")
        │
        │   src/fs_paths.rs —— 高内聚：整个族只有这一处知道路径怎么解析
        ▼
   NodePath ┌─────────────────────────────────────────────────┐
            │ spelled   "src/x.ts"        ← err.path 回显这个    │
            │ resolved  "<cwd>/src/x.ts"  ← 连接器/作用域/归属用这个│
            └─────────────────────────────────────────────────┘
        │  Deref → resolved，于是二十多处 fs.something(&path) 一行没改
        ▼
   FsConnector::resolve  →  stat(2)
```

两种形态必须都在，因为 **node 的 `err.path` 报的是调用方写的拼写**（在 URL
解码之后、cwd 解析之前）。扩展拿 `err.path` 和自己传进去的比对，在 node 上
对得上；这里如果先解析就对不上。`check_extension_fs_ownership` 也是同一个道理：
它比对的是一组**绝对**根前缀，所以归属检查必须用 resolved 形态、而拒绝消息
必须用 spelled 形态。

#### C. 为什么不能用 `path::resolve`（这一轮最要紧的一条）

`crate::runtime::builtins::path::resolve` 就在旁边、已经过差分门、签名正好
`resolve(parts, cwd)`——这是最顺的复用对象。它是**错的函数**：

```text
  path::resolve(cwd, "allowed/../etc/passwd")   →  "<cwd>/etc/passwd"
  交给 FsConnector::resolve 时已经没有 `..` 了
  → contains_parent_dir 查不到 → 放行
```

`FsConnector::resolve` 拒绝 `..` 是**有意的**作用域防线：它在解析**之前**拒绝
原始路径，而不是把 `..` 剥掉，因为剥掉会让 `allowed/../etc/passwd` 悄悄变成
`allowed/etc/passwd`——一个调用方没写过、作用域检查没授权过的路径。先 normalize
就等于把证据销毁了。

所以锚定是**一次普通 join**。没有 `..` 的相对路径能到达文件系统（全部修复），
带 `..` 的仍然被拒，一字未改。`..` 依然是与 node 的有意的分歧。
由 `a_parent_component_is_still_refused_after_anchoring` 钉住。

#### D. 门抓到的三件事，两件是这一轮自己造出来的

| # | 现象 | 性质 |
|---|---|---|
| 1 | `symlink` 的 `target` 被无差别锚定，`"target.txt"` 变成绝对路径 | **本轮引入**。链接在创建它的目录里照样能用——本地测试全绿——但在别处指的是另一个文件 |
| 2 | `glob` 的字面量模式永远匹配不到自己：`Path::join("")` 会补一个分隔符，`"notes.txt".join("")` = `"notes.txt/"` | 既有洞。相对模式以前走不到这里（正是本轮修的），所以一直藏着；绝对字面量模式也中招 |
| 3 | `rm` 少一个 syscall：node 先 `lstat` 再决定 unlink/rmdir，所以缺失路径报 `lstat` | 既有分歧 |

第 1、2 条的共同点是**"能跑、但意思变了"**。任何"读通了就算过"的测试都会放
它们过去；只有断言**性质**而不是断言**结果**的测试才拦得住——`stillRelative`
（target 还是不是相对路径）而不是"能不能读到内容"。

#### E. 两处 fallback 与一处必须一起锚定的预检查

- **`globSync` 不带 `cwd`、`mkdtempSync` 带裸前缀**：两处都把 `.` 解析到宿主
  进程目录。它们**不经过路径参数**，锚定那一遍根本看不到，必须单独修。
  只测 `statSync` 的门看不见这两处。
- **`check_extension_fs_ownership`**：它在连接器**之前**跑。锚定了连接器却忘了
  它，失败模式**不是安全漏洞，是每一个带 scope manifest 的扩展里每一条相对
  `fs.*` 调用都被拒**（拼写形态匹配不到任何绝对根 → `EACCES`）。响亮的失败，
  但前提是有人手上有带 scope 的 manifest 去试。

#### F. 本轮门

| 门 | 结果 |
| --- | --- |
| `cargo clippy -p pi-extensions -p pi-extensions-ffi --all-targets --offline` | **0** |
| `cargo test -p pi-extensions -p pi-extensions-ffi --offline` | **1,180 通过 / 0 失败 / 69 suite**（+1 suite / +14 用例：`tests/fs_paths.rs` 6 + `fs_paths` 单测 8），**连续两次全量跑全绿** |
| `extension_ecosystem_coverage.py --check` | ok — **98.6% combined**，成员轴 **98.8%**（12,582 / 12,731，缺 48）——**与上一轮一字未变** |
| 新增依赖 | **0** |

⚠ **覆盖率一个数都没动，这是对的而不是遗漏。** 成员轴数的是"宿主 publishes 了多少
个成员名"，而本轮修的是**一族成员全都指向错的地方**。第三十二轮遇到过同一件事
（产出是两条否决结论，数字持平），当时的记账是"否掉的不测就会一直留在看起来该
退给 crate 的名单上"。这一轮的对应记账是：**族级缺口不进任何一条轴，所以它只能
靠人读代码发现**——而它正是在写上一轮文档时发现的。工具看不见的洞，工具的绿色
也证明不了它不在。

顺带修掉一个 flaky：`tests/fs_watch.rs` 的实时投递测试用宿主默认 5 秒 deadline，
而它等的是操作系统 watcher 的合并延迟。两次全量跑各挂一次、隔离跑 3/3 通过，
是负载相关的 deadline。改成 30 秒——真正坏掉的 pump 根本不会投递事件，30 秒照样
响亮地失败。**会随机变红的门比没有门更糟**：它让每一个报出来的数字都不可信。

### 2.33 第三十五轮：把 690 行手写 WHATWG URL 退给 `url` crate（2026-10-03）

**这一轮是三十五轮里第一轮「库已经在树里、缺口却开着」的情形**，所以它同时是
「能用库就别自建」和覆盖率第一缺口的答案。

**A · 找到的东西。** 写上一轮文档时读 `runtime/util-module.js`，发现第
2882–3570 行是**一整套手写的 WHATWG URL 实现**：`parseUrlRecord` /
`resolveRelative` / `parseAuthority` / `normalizePath` / `urlEncode` /
`canonicalPort` / `isSpecialScheme` / `URLPolyfill` / `URLSearchParamsPolyfill`
/ 自写的 `percentEncode` / `percentDecode`，共 **689 行**。而 `url = "=2.5.8"`
就在 `Cargo.toml` 里，全仓只用了**一处**：`web_socket.rs:290` 的
`Url::parse`。

这不是「没有找到库」，是**同一个标准在本仓有两份实现，而规范那份是编译进二进
制的**。手写那份能对上 node 的，只有它作者恰好测过的用例——这是本仓依赖策略要
消灭的失败模式，也是 §2.29（自建 base64/hex → crate）之后剩下的最大一处。

**B · 为什么之前 24 轮没抓��。** 三条判据都漏了它：

| 判据 | 为什么没拦住 |
|---|---|
| 缺口表 | `node:url` 成员轴 95/111 = 85.6%，看着像「差 16 个成员」，实际是**一个都没实现**——`URL` / `URLSearchParams` 从来不在 `node:url` 的导出表里，缺口表记的是 `node:url.URL` 这个**成员名**（13 次引用） |
| 「哪些自建能换库」清单 | 清单扫的是 `src/**.rs`。这 689 行在 `runtime/*.js` 里，而该目录的定位是「prelude 的残留」，扫自建实现时被当成 prelude 的一部分跳过了 |
| 离线 registry 检索 | 检索问的是「有没有 crate 能做 X」，没人反问「X 是不是已经在 `Cargo.toml` 里了」 |

⚠ **可复用的一般教训**：判据「有没有库」要补一个反向问句——**「已经在树里的库，
它的 API 面被用到了几成」**。`url` 被接进来是为了一行 `Url::parse`，它的
`set_scheme` / `set_host` / `set_port` / `origin` / `form_urlencoded` 全在本机
却没人用过。**依赖表里的一行 `url = "=2.5.8"` 应当被读成一份可用能力清单，而不
只是一次 `cargo` 下载。**

**C · 落地。** 算法退给 crate，类留 JavaScript：

```
删除  runtime/util-module.js            −689 行（整段自建实现）
新增  src/runtime/builtins/url_whatwg.rs  op 四则：parse / set / paramsParse / paramsSerialize
新增  runtime/url-class.js               267 行（类身份 + 10 getter + 9 setter + searchParams 活视图）
改写  src/runtime/builtins/url.rs        EXPORTS 加 URL / URLSearchParams；pathToFileURL 返回真 URL
```

**类为什么留 JS**：rquickjs 0.14 注册 Rust 类需要 `unsafe`，本 crate 是
`#![forbid(unsafe_code)]`——与 `buffer.rs` / `events.rs` / `stream.rs` 同一条
边界。`A URL` 持有的是**十字段 record** 而不是 `url::Url`：href 就是全部真相，
所以一次 setter 是「送 href 与字段、拿回 record」，而 record 让 10 个 getter
不必各走一次桥。

**D · crate 不覆盖、要自己补的六条（`url` 2.5.8 实测，全部对着 fixture 写）。**

| # | 规则 | `url` 的行为 | node 的行为 | 补法 |
|---|---|---|---|---|
| 1 | `port` setter | `set_port(Option<u16>)`，调用方须先决定字符串含义 | 端口状态**取前导数字后即停**：`"8080abc"` → `:8080` | `parse_port` 取 `take_while(is_ascii_digit)` |
| 2 | `protocol = "file"` | 任何带 authority 的 URL 都拒（`has_authority()` 读作「含 `://`」） | 只在有凭据或非空端口时拒 | `set_scheme_to_file`：先复述规范的三条否决，再用「换 scheme 重解析」补齐 |
| 3 | `hostname` setter | 接受 `other.example:8080` 并静默丢端口 | 端口分隔符是 host 解析失败 → no-op | `split_host_port` 先拆，出端口即 no-op |
| 4 | 空 query / fragment 的 getter | 报 `"?"` / `"#"` | 报 `""`（href 留分隔符，getter 不重复） | `record()` 加 `filter(|q| !q.is_empty())` |
| 5 | `pathname` 打在 cannot-be-a-base URL 上 | 往 path 里百分号编码 | no-op（没有 path state 可写） | `url.cannot_be_a_base()` 早退 |
| 6 | `pathname = ""` 打在无 host 的非特殊 URL 上 | 空 path，序列化成 `non-spec:` | 一个空 segment，序列化成 `non-spec:/` | 无 host 时把 `""` 写成 `"/"` |

第 1 条是**`url` 结构上带不了的**（它的 setter 收 `u16`），第 2、3 条是
**`url` 比规范严格**——三处都是规范与 node 一致、crate 不一致，所以补在 crate
之上而不是改 crate。

**E · 差分门抓到的第四类（我读错规范的地方）。** 门跑了 172 条路径的分歧，逐条
收敛到 0。其中一条是**我自己的实现错**：2023 年新增的 `delete(name, value)`
双参数形式，我按「删第一个匹配」写，fixture 记录的是**删掉所有 name 与 value
**都**匹配的项**（`b=1&b=2&b=1` → `a=1&b=2`）。探针里那份 list 特意放了重复项，
就是为了让这个区别可见——没有重复项时两种读法结果一样。**这就是不接受
divergence 清单的理由**：清单会把这个错误合法化。

**F · 顺带关闭的一条已登记分歧。** `pathToFileURL` 过去返回
`{href, toString, toJSON}`，就因为「本仓还没有 URL 类」。现在返回真 `URL`，
`tests/node_url.rs` 改成断言 `instanceof` / `pathname` / `origin`——旧字面量
答不出这三个。`node:url` 的分歧从 2 条降到 1 条（只剩 `url.default === url`）。

**G · 数字。** 成员轴 **12,582 → 12,595（+13，缺口 48 → 47）**，合计
**98.6% → 98.7%**，基线已 `--write-baseline`。这 13 个就是 `node:url.URL` 的
成员名，一次补齐 13/13——**`node:url` 因此从最差覆盖榜消失（85.6% → 不在榜）**。
`node: specifier`（96.4%）与 Web 平台面（98.9%）两轴一字未动，因为 specifier
早就 100%、Web 全局一个没加。

⚠ 记账上要说清：这一轮**同时**是「退给库」和「补缺口」，而两者的计数单位不同。
库那一侧的数字是 **−689 行自建 / +0 个新依赖**（`url` 早就在树里），缺口那一侧
是 **+13 成员**。只报后者会让人以为这轮的工作是「写了个 URL 类」，那正好是
本轮**删掉**的东西。

**H · 新增依赖 0。** `url = "=2.5.8"` 是既有 workspace pin；`form_urlencoded`
由 `url` 自带（`pub use form_urlencoded`），`Cargo.lock` 一个字节未动。

### 2.34 第三十六轮：P6e `fs.FileHandle` / `fs.Dir`（缺口表第一位，与一条库级别的边界）

**A · 缺口。** `fs/promises.open` 在成员轴上被一个扩展引用 **21 次**
（`pi-web-access`：读文件走 `open` / `stat` / `readFile` / `close`，走目录走
`opendir` + `for await`），连续二十五轮排在缺口表第一位。P6c 关了
`fs.openSync` / `fstatSync` 一族，`fs/promises.open` 仍然开着——这是**有意**
留下的：`promisify(openSync)` 只会得到一个「每个 `FileHandle` 调用者都用不了的
promise」。

**B · 库检索的结论：没有库可换，但树里已有一个 feature 没接线。** 本轮的三个新
op 里只有 `fchown` 需要 syscall 之外的判断，其余两个（`fchmod` /
`futimes`）`std` 就能做：`Permissions::from_mode` 和 `filetime::
set_file_handle_times`（`filetime` 是 P2 就为 `fs.utimesSync` 接进来的）。

| 需求 | 树里已有 | 实测结论 |
|---|---|---|
| `fchown(2)` | `nix 0.29`，**但没开 `fs` feature** | ✅ 开 `fs` feature 即可，**新增依赖 0**：`nix` 早已在 `Cargo.lock` 里作为传递依赖（0.29.0），加的只是一个 feature edge，不是一个包。`nix::unistd::fchown` 收 `BorrowedFd`，`AsRawFd` 是安全 trait——这正是本 crate 选 `nix` 而不是 `libc` 的理由，`libc::fchown` 要 `unsafe` |
| `fchmod(2)` | `std::fs::Permissions::from_mode` | ✅ 够了。`mode` 掩 `0o7777`（setuid / setgid / sticky 是 `chmod` 的合法位） |
| `futimes(2)` | `filetime`（P2 引入） | ✅ `set_file_handle_times` 就是它的正路；秒值复用 `host::unix_seconds`（nix `clock_gettime` 那条） |
| `ReadDir` | `std::fs::ReadDir` | ✅ 就是 `read_dir` 的返回值，没有 crate 更快 |
| `FileHandle` / `Dir` 的**类身份** | — | ❌ **结构上不可换**，见 C |

`Cargo.lock` 一个字节未动。这一轮符合「能用库就别自建」的部分是这三条；
不符合的部分恰恰是最大的那部分，所以必须分开说。

**C · 类为什么必须留 JavaScript（这一条是本轮唯一真正的边界）。**
rquickjs 0.14 注册一个 Rust 类要走 `JsClass`，而 `JsClass` 要求
`unsafe impl JsLifetime`——本 crate 是 `#![forbid(unsafe_code)]`。所以：

```
形状（18 个 FileHandle 成员 / 7 个 Dir 成员）  →  runtime/fs-module.js
资源（File / ReadDir 内核对象）                  →  src/fs_descriptors.rs
                                                    src/fs_dir.rs（新增 423 行）
```

这和 `ReadStream` / `WriteStream` / `Stats` / `Dirent` / `URL` 走的是**同一条**
边界，三十五轮里第五次撞到它。`pi-extensions-ffi` 是唯一能持那一步 `unsafe` 的
crate，而 P6d 已经证明这条路对**字节**可行（`TypedArray::as_raw`）——所以这是
「已知的、有大小的下一步」，不是「引擎做不到」。

⚠ **类留 JS 不等于资源留 JS。** 这一轮新写的 `src/fs_dir.rs` 就是这条边界的
另一半：`DirStore` 用 `AtomicU64` 计数器（从 1 起，0/1/2 在任何真实进程里都被占
着，而本宿主没发过的号应当长得像 `EBADF` 而不是像打错的真实目标）→ 打开的
`ReadDir` + 调用方拼写形态的路径；`for await (const e of dir)` 会跨挂起点持有它，
所以「给扩展一个号、把流存在表里」是 `close()` 能有意义的前提。这与
`DescriptorStore` / `WatchStore` 同构，三张表都由宿主的 `Drop` 显式清空。

**D · `Dirent` 只建一次。** `readdirSync(path, {withFileTypes: true})` 与
`opendir(path).read()` 在 node 上返回同一个类，而扩展比较两者就是在检查它们一致。
两个手写 JSON 字面量会一直一致到有人给其中一个加第八个谓词——所以抽成
`fs_dir::Dirent` + 一个 `to_json`，`parentPath` 也就只有一处（macOS 上
`opendir("./sub")` 必须报 `./sub` 而不是内核走过的 `/private/var/...`）。

**E · 差分门抓到的三个真 bug（这次抓到的是索引基准与 `undefined`/`null`）。**
门把探针的每条路径跑下来，收敛到 2 条已登记分歧；收敛过程中抓到的是实现错，
不是分歧——**这正是 §2.33 E 的反面**：那一轮的分歧清单会把我自己的实现错合法化，
所以这一轮宁可把「缺席的成员」写进 fixture，也不用「清单」这个工具：

| # | 抓到什么 | 根因 | 修法 |
|---|---|---|---|
| 1 | `(buf, 0, 6, 0)` 读出 0 字节 | `__pi_read_window` 按 `fs.readSync(fd, buffer, …)` 索引（buffer 在 `args[1]`），而 `FileHandle.read` 的 buffer 在 `args[0]`——整个下标基准差一 | `__pi_read_window([undefined, ...arguments], buffer)` |
| 2 | void op 的 fixture 与 node 不同 | 通道对无返回值 op 答 `null`，node 解析成 `undefined`；`JSON.stringify` **丢** `undefined` 键、**留** `null` 键，于是两个 fixture | `voidOp()` |
| 3 | `FileHandle.prototype` 有 19 个成员而不是 18 | `__write` / `__close` 写成了原型方法 | 提为模块级 `writeAt` / `closeHandle`（node 的 `close` 本来就是**自有**属性——一个绑定的 `FileHandleRef` 闭包） |

第 3 条是**门在抓形状而不是抓行为**：18 这个数来自 fixture 里
`Object.getOwnPropertyNames(Object.getPrototypeOf(handle))`，而描述符存在
`WeakMap` 里（node 的自有名恰好是 `["_events", "_eventsCount",
"_maxListeners", "close"]` 四个；`this.fd` 会变成五个）。

**F · 两条已登记分歧，以及为什么这轮接受「有分歧清单」。** 与
`node_string_decoder.rs` 同一条纪律：分歧写成 `is_accepted_divergence` 谓词
（点名两条精确路径），并且测试**断言它们仍然发生**——所以一个「修好」的补丁会
先失败，直到有人删谓词并重新判断当初的理由还成不成立。

1. `fileHandle/argumentErrors/badFlagsNumber`：node 把 `1 << 30` 直接交给
   `uv_fs_open` → `open(2)`，内核以 `EACCES` 拒；本宿主
   `ERR_INVALID_ARG_VALUE`（`OpenOptions` 表达不了任意 `O_*` 位，转发要
   `libc::open` 的 `unsafe`）。**故意姿态**：flag 表自己的规则是「不被兑现的位
   拒绝而不是丢弃」。
2. `fileHandle/fsync/message`：node 是 `handle.fsync is not a function`（V8 报出
   接收者与属性名），QuickJS 是 `not a function`。**加 `fsync` 才是错的**——
   那会让 `typeof fh.fsync === "function"` 变 true，而 node 的 `FileHandle` 只有
   `datasync` 没有 `fsync`（一个常见记错，探针里这一条就是为它写的）。

⚠ 另有 **5 个声明缺口**（`FileHandle` 的 `getAsyncId` / `readableWebStream` /
`sync`，`Dir` 的 `processReadResult` / `readSyncRecursive`）：**原型成员缺席**
而不是打桩，并且 fixture 把它们记下来了，所以补任何一个都会让
`the_declared_prototype_gaps_are_still_absent` 失败。

**G · 顺带修的一个跨族 bug。** `runtime/events-module.js` 此前把监听器表叫
`_listeners`，而 node 的 `EventEmitter` 内部字段是 `_events`——所以
`emitter._events` 一直是 `undefined`。P6e 的类需要真实 `EventEmitter` 记账
（`FileHandle extends Emitter`），这个 bug 就在差分门的路径上被踩到。改法是
`_listeners` → `_events` + 新增 `_eventsCount`（模块函数 `__pi_events_count`
维护），`_warned` 移进 `WeakMap`；`process.rs` 里手搓的 `ProcessPrototype` 同步
改名。

**H · 数字。** 成员轴 **12,595 → 12,619（+24，缺口 47 → 44）**，合计
**98.7% 持平**（`node: specifier` 与 Web 两轴一字未动）。`node:fs` 整族因此
**离开最差覆盖榜**（它此前在榜上）。缺口表新顶是 `node:net.Socket` 15、
`node:net.createServer` 8、`node:fs.linkSync` 7、`node:zlib.createGunzip` 5。
基线已 `--write-baseline`。

⚠ 24 个成员 ≠ 24 次引用。`fs.promises.open` 这个**成员名**在语料里被引 21 次，
但成员轴按「宿主 publishes 了多少个成员名」计，语料写 `promises.open` /
`opendir` / `fs.Dir` 这类**导出名**时记的是导出名本身——所以 +24 是导出名口径，
而 21 是引用口径。**这两个数不是同一件事的两种说法**（§4 D 行末的记账特性）。

**I · 新增依赖 0。** `nix` 的 `fs` feature（`nix 0.29` 早已在 `Cargo.lock` 里作为
传递依赖）——加的是一条 edge，不是一个包；`Cargo.lock` 一个字节未动。

### 2.35 第三十七轮：P6i `link` / `truncate` / `fchmod` + 一个跨全族的错误消息 bug（2026-10-03）

**A · 三个 op 的库检索：0 新依赖，且有一个「树里有 crate 但不能用」的第三类**

| 成员 | 落点 | 新依赖 | 检索结论 |
|---|---|---|---|
| `linkSync` / `link` / `promises.link` | `std::fs::hard_link` | 0 | 无需 crate。`hard_link` 就是 `link(2)` 的标准库封装，本仓 `nix` 也提供 `nix::unistd::link`，但它被 `#![forbid(unsafe_code)]` 之外的 `Errno` 映射拖累，而 `hard_link` 的错误已经是 `io::Error`（`errno_code` 直接读 `raw_os_error()`），换库只会多一层转换 |
| `truncateSync` / `truncate` / `promises.truncate` | `OpenOptions::read+write` → `File::set_len` | 0 | 同上。⚠ **不查 `max_write_bytes`**：truncate 永不增加字节，把「截断到 0」算成「写了 0 字节以外的量」是错的方向 |
| `fchmodSync` / `fchmod` | `nix::unistd::fchmod`（P6e 已接线） | 0 | **op 早在 P6e 就存在**（`FileHandle.chmod` 在用），本轮补的是入口而不是 syscall |

**B · 第三类否决：树里有 crate，但不能用 —— `fs_extra 1.3.0`**

`fs_extra` 在本地 cargo 缓存里，`copy` / `copy_with_progress` 看起来正好是 `fs.cp`
的形状。三条理由把它否掉，**第一条是安全问题，不是缺功能**：

1. **它收裸路径。** `fs_extra` 的 `copy` 直接对传入的路径做 `fs::copy` / 递归 walk，
   而本仓每一条 fs op 的第一件事是 `FsConnector::resolve` 做作用域检查。递归复制
   会**走出 scope**——`fs.cp("/scope/dir", "/scope/out")` 会把 `dir` 里的每一个条目
   直接复制过去，中间没有任何一次检查能拦住它。这是「少一个功能」和「少一道边界」
   的区别。
2. **没有逐路径谓词钩子。** `fs_extra` 的 `filter` 是它自己 walk 里的回调，而
   `fs.cp` 的 `filter(source, destination)` 是**用户的活 JS 谓词**；`copy_with_progress`
   的钩子是按字节的进度回调，签名不匹配。
3. **四个选项都不在 `CopyOptions` 里。** `preserveTimestamps` / `dereference` /
   `verbatimSymlinks` / `errorOnExist` 全部缺失。

所以 `fs.cp` 放 Rust：遍历用**已在树里**的 `walkdir`（与 `globSync` 同一先例），
`preserveTimestamps` 用**已在树里**的 `filetime`（与 `utimesSync` 同一先例），
每个条目都过连接器的作用域检查。`filter` 是活值不能过 JSON 桥，做法与
`host_fs_watch_next` 同构——JS 侧按 id 存用户的 filter，Rust 侧遍历时通过一个
`host_fs_cp_filter(id, src, dst) -> Promise<bool>` 的 host import 反问 JS。
**本轮不做**（留给下一轮），理由写在这里是因为它是 §1 判据的第三类：
> 判据①问「有没有库」，判据②问「够不够得着」，**本轮补的第三类问「这个库的边界和
> 本仓的边界是不是同一条」**。前两类的否决各出现过一次（§2.30 的 `assert::diff`、
> `structured_clone`），这一类是第一次，而且它是唯一一个「用了库反而更不安全」的。

**C · `fs.link` 的 `err.path` 指向源，不是目标**

实测 v24.16.0：`fs.linkSync(src, dst)` 在 `dst` 已存在时报
`EEXIST: file already exists, link '<src>' -> '<dst>'`，而 `err.path` 是 **`<src>`**。
所以 host 的 op 按 `existingPath` / `newPath` **两个名字**解码参数，不按位置——
按位置读会把「源不存在」说成「目标不存在」，而目标那条路径调用方根本没写错。

**D · 跨全族的错误消息 bug（本轮真正的产出）**

`fs_error` 用 `io::Error::new(source.kind(), err.to_string())` **重建**错误再交给
`NodeError::io`，这有两处后果，都是全族的：

1. `Error::new` 造的是一个 custom error，带 `kind` 和字符串、**没有 OS 码**，
   `raw_os_error()` 因此永远是 `None`。于是任何没有粗粒度 `ErrorKind` 的 errno 都
   掉进兜底的 `EIO`。开目录是 errno 21，没有 `ErrorKind` →
   `fs.truncateSync(dir)` 报 `EIO`，node 报 `EISDIR`。
2. `err.to_string()` 是**连接器自己的诊断文本**，于是全族每个 fs 失败都长这样：
   `ENOENT: host_fs_read: open \`/private/var/folders/.../x\`: No such file or directory (os error 2), open '<path>'`
   —— 一句关于本宿主内部结构的话，带着调用方从没写过的 canonicalize 路径，出现在
   扩展作者唯一会去看自己路径的那个位置。

改法：`errno_code` 旁边加一张 `errno_message` 表（libuv 的 `uv_strerror` 小写散文，
和 `errno_code` 同一套跨平台一致的 errno 号），原始 `io::Error` 直接传下去不再重建，
`link` 是唯一渲染**两个**路径的 syscall（`link '<a>' -> '<b>'`）。

⚠ **为什么这一条活了二十九轮**：此前没有任何一个 fs 差分门比较过错误的 `message`
字段——它们比的是 `code` / `syscall` / `path`，而这三个恰好都是对的。是「对整族跑
一次比较」而不是「对新成员跑比较」把它挖出来的。这条本身也是本轮方法论的一句话：
**一个只覆盖新代码的差分门，会把旧代码的错误一起判成通过。**

**E · 全族 `cb` 规则（本轮修的第二个真 bug）**

node v24.16.0 实测：**27 个** callback 入口全部要求 callback，只有 `close` / `rm`
例外（且是在后续 tick 报，不是同步抛）。而本仓的 `callbackify` 原来在**没有
callback 时回落到同步形式**——`fs.stat(path)` 会静默跑同步版并返回一个 `Stats`。
扩展忘了 callback 时在这里拿到一个合理答案、在 node 上拿到 `TypeError`，
于是 bug 留在扩展里，而排查方向是错的。

修的过程中量出一条更细的规则：node 报错时描述的是**声明形参槽**里的值，不是最后
一个实参。`fs.read(fd, buf, 0, 1, 0)` 是 `Received undefined`（声明 6 个形参，
只给了 5 个，槽是空的），不是 `Received type number (0)`。**唯一例外是 `fs.open`**，
因为 node 自己的函数体里有 `if (arguments.length < 3) { callback = flags; … }` ——
它把 callback 槽从 `flags` 重新赋值了，所以 `fs.open(path, "r")` 报
`Received type string ('r')` 而 `fs.open(path, "r", 0o600)` 报 `Received undefined`。
这条规则不能从 arity 推出来（`fs.stat.length` 是 2 而它声明 3 个形参），所以
`callbackify` 多了一个 `declared` 参数，26 个调用点逐个写明。

**F · 两条已登记分歧**

| 分歧 | 为什么关不掉 |
|---|---|
| 宿主发布 74 个名字，node 发布 105 个 | 移植进行中的**子集**是目的本身，不是缺陷。缺口表上还剩 `fs.cp` 1 次引用与 P6g `BigIntStats` 0 次引用 |
| `writeFileSync` 换 inode，因此切断硬链接 | 连接器是 temp+rename 写，代价是「写失败时原内容完好」。原子性是扩展**观察不到丢失**的崩溃安全属性，链接数是它**能观察到**的。登记而不追——见 `tests/fs_pathops.rs` 的 `DIVERGENCES` |

**G · 门**

```
clippy  -p pi-extensions -p pi-extensions-ffi --all-targets  →  0
cargo test  1,225 通过 / 72 suite / 0 失败
extension_ecosystem_coverage.py --check  →  exit 0
成员轴  99.1% → 99.2%（缺 44 → 40，+24 成员）
合计    98.7% → 98.8%
```

⚠ **成员 +24 而本轮只加了 6 个导出名**：成员轴按「宿主 publishes 了多少个成员名」
计，`promises.link` / `promises.truncate` 这类名字在语料里是写成
`fsp.link(...)` 的独立成员名，一个导出名对多个成员名。**这两个数不是同一件事的
两种说法**（与 §4 D 行末尾 P6e 那条同源）。

---

## 3. pi 插件生态的兼容面

### 3.1 生态入口：能跑起来的源码形态

`TS` / `TSX` / `JS` / `MJS` / `CJS` / `.wasm`，两种来源（`.pi/extensions` 与
`node_modules`）。上游示例 79 个、npm 生态 299 包。加载路径全部由 Rust 承载：

- `scan.rs` 单遍 tokenizer 识别顶层绑定 / `import` / `require` / `import type`；
- `compile.rs` 用 SWC 擦除类型语法并注入 `import.meta`；
- `loader.rs` 用 `Module::declare` 落地真实 ESM，含静态、动态与传递 `import`；
- `cjs.rs` 做 CJS→ESM，循环依赖返回实时视图代理（Node 语义）。

### 3.2 虚拟模块清单

清单有两个权威来源，**互为对照**：`src/runtime/builtins/` 的 registry
（Rust 侧安装顺序、别名、导出表）与 `runtime/prelude.mjs` 自己的
`__pi_virtual_modules` map。两侧任一变动而另一侧没跟上，就是一处静默漂移，
所以 P5 加了一道指纹门禁把两者钉在一起：

| 门禁 | 位置 | 断言 |
|---|---|---|
| 模块清单指纹 | `tests/module_fingerprint.rs` + `docs/VIRTUAL_MODULE_MANIFEST.txt` | 整个 Rust registry（每个 specifier、别名、导出名）渲染成一份确定性清单，与签入的快照逐字节比对。增删模块或增删导出都会让 `cargo test` 失败，直到快照被**有意**更新 —— 于是这个变更必然出现在 reviewer 的 diff 里。改动用 `PI_UPDATE_FINGERPRINT=1 cargo test -p pi-extensions --test module_fingerprint` 重新生成。 |
| 文档跟随 | 同上，第二个用例 | 清单里的每个模块都必须在 `docs/NODE_BUILTINS.md` 有对应章节，代码面与参考文档不能分头走。 |

差分门（同一扩展分别跑两侧、逐项对比）见 `scripts/extension_diff.py`，
驱动用的 dump 入口是 `examples/extension_dump.rs`：

| 工具 | 位置 | 作用 |
|---|---|---|
| `extension_dump` | `examples/extension_dump.rs` | 加载**一个**扩展，把可观测表面（注册的 tools、commands，加载成败）打成 JSON 打到 stdout。走的是真实 loader 路径（`ExtensionEntry` → `load`），不是内部读状态；退出码 0 = 加载成功，1 = 加载失败，驱动脚本不用解析文本来区分「加载成功但表面为空」和「加载失败」。 |
| `extension_diff.py` | `scripts/extension_diff.py` | 两侧各跑一遍同一扩展，逐项对比。两侧都是**命令模板**而不是写死的二进制 —— 两个宿主在两个仓库、两套构建系统里。没有解释的 mismatch 退出 1；写进白名单且**带理由**的差异报 ACCEPTED 不算失败；**理由为空的白名单条目是硬错误**（那正是这个工具要防的「没人能解释的差异」）；白名单里列了但实际没差异的条目同样算 finding（陈旧的白名单正是让真差异隐身的方式）。 |

现状：pi-rust 侧 dump 入口已就位并对真实 npm 包（`pi-lens` 那个 esbuild 打的
MB 级 bundle）实测通过；参考实现侧入口属于另一个仓库，未配置时脚本会明说
比较没有发生，而不是假装跑过了。

| 类别 | 数量 | 归属 |
|---|---|---|
| `node:*`（含裸名双拼写） | 28 族 / 约 58 个 specifier | **28 族全部在 Rust**（`http` 为服务端半边），prelude 里已无 `node:*` 的 JS 实现；实现体在 `runtime/*-module.js` 片段（`include_str!`） |
| `@earendil-works/*` | 6 | 全部在 prelude（`pi-tui` / `pi-coding-agent` / `pi-ai` / `pi-ai/compat` / `pi-agent-core` / `gondolin`），其中四个家族跨进 Rust（工具工厂、模型目录、provider 流） |
| `@sinclair/typebox` | 1 | **Rust 拥有的虚拟模块**（第九轮；`builtins/typebox.rs` + `runtime/typebox-module.js`），经 `globalThis.__pi_virtual_modules["typebox"]` 由 `pi-ai` 惰性重导出 |
| 别名 | `@mariozechner/*` 与裸 `pi-tui` 等等价三重拼写 | 同一个模块对象 |

### 3.2.1 拒绝与惰性（不是所有缺口都是 stub）

宿主的能力边界有三种形态，**各自的判据不同**，混用就会变成撒谎：

| 形态 | 例子 | 判据 |
|---|---|---|
| **发布名字 + 使用即抛** | `node:http` 客户端半边、`node:https.createServer`、`node:vm` 全部 runner、`node:perf_hooks.monitorEventLoopDelay`、`node:v8.writeHeapSnapshot` | 这个操作需要宿主没有的能力（TLS 监听、嵌套 script 上下文、引擎堆格式、事件循环采样）。发布名字是为了让 **import 链能接上** —— 一个 bundle 里缺失的 specifier 会让整个包加载失败，哪怕它运行时不碰这个依赖 —— 然后把失败变成一个具名错误，扩展可以 catch。**不能**返回一个假的成功值：假的 histogram 会在指标路径里变成静默的谎言。 |
| **惰性 no-op** | `node:perf_hooks.PerformanceObserver`、`node:stream.ref` / `unref` | 这个操作无害，且「什么都不发生」与 Node 上的观察结果不可区分。`PerformanceObserver` 永远不回调，和「过滤器没匹配上任何东西」在调用方眼里是同一件事。判据是：**观察不到差异**。 |
| **真实实现** | `node:fs` 全族、`node:zlib` 同步九入口、`node:http` 服务端半边、`node:v8.serialize` / `deserialize` / `getHeapStatistics` | 能力本就有，或能由已有 op 无损推出（`getHeapStatistics` 就是 `process.memoryUsage()` 换上 V8 的字段名）。 |

`node:v8` 是三种形态同时出现在一个模块里的例子，也是判据 clearest 的例子：
序列化是真的，堆统计是从宿主真实数字映射的，只有 `writeHeapSnapshot` 抛 ——
因为写引擎堆快照需要读引擎自己的堆格式，而返回一条从没写过的路径就是撒谎。
`pi-lens` 把这个调用包在 `try`/`catch` 里（捕获后走「不写快照」），所以拒绝正好
落在它已有的降级路径上，而不是弄坏这个扩展。

### 3.3 宿主通道

- 同步：`host_node_call(op, argsJson, payloadU8)` —— **唯一**的同步 op 通道，走 JSON；
- 异步：`host_exec` / `host_fetch` / `host_ui_*` / `host_child_read` / `host_child_wait`；
- 门禁：capability 清单（`op_capability`）+ kill switch + `runtime_risk` 限流 + `hostcall_reactor`。

**这条"只有一条同步桥、且走 JSON"的约束就是所有选型的前提**：值能过桥才允许
进 Rust（判据④）。`util.inspect` 的文本可以过桥，`util.diff` 返回的 UTF-16
码元数组（可能带孤立代理）不可以；`assert` 的比较器要读活值（`Symbol` 身份、
`-0`、稀疏 hole、`Error.cause` 环），所以留在 JS 片段，而 Myers diff 是纯
字符串进、纯字符串出，所以进 Rust —— 这就是 §5.4 那套"一半进 Rust"的分工。

### 3.4 边界清单（要写进文档、不能悄悄错）

| 边界 | 原因 |
|---|---|
| `fs.watch` 事件折叠 | 事件源本轮已进本地缓存（`notify 8.2.0`）；剩下的是 `EventKind` → `"rename" \| "change"` 的映射、`filename` 语义与 FSEvents 延迟，必须自建并录制（详见 §2.3） |
| `Intl.NumberFormat` 的非英语语言 | **仍在 shim，且刻意限定英文**。分隔符与货币符号属于 CLDR 的 *pattern* 数据，`icu_decimal` 只给舍入不给分隔符；要迁需要 `icu` 元 crate 的 `NumberFormatter`（§2.12「明确没做」）。这是 21 条分歧里的 11 条 |
| `Intl` 的其余构造器 | **引擎侧零支持**（第九轮实测：rquickjs vendor 的 quickjs-ng 0.16.2 与 master 0.17.0 的 `Intl` 命中都是 0，见 §2.10 Q1）。`Segmenter` 第十轮接 `icu_segmenter`、`PluralRules` 第十一轮接 `icu_plurals`，两者都与 Node 对齐（§2.11 / §2.12）；仍缺 `Collator` / `RelativeTimeFormat` / `ListFormat` / `DisplayNames` / `Locale` / `DateTimeFormat` / `DurationFormat` / `supportedValuesOf`，`getCanonicalLocales` 只有子集 |
| `util.types.isProxy` | 问的是"值本身"，活值不能过 JSON 桥 |
| `util.inspect` 已 settle 的 Promise | 需要 V8 的 promise hook，QuickJS 没有同步的 promise 状态 |
| `util.inherits(1, Object)` 的句子 | 那是 V8 的错误文本，Node 自己没有模板 |
| `assert.ok(false)` 无消息时的消息 | 需要调用点源码；QuickJS 不暴露，回落 Node 自己的 `false == true` |
| `Error` 的 `stack` 帧 | V8 的帧文本与内部帧不可复制 |
| `DOMException` | QuickJS 没有这个内置 |
| WebSocket | `tungstenite 0.30` 本轮可 fetch，从"缺口"改为"待接入"（生态里 `ws` 包确实存在） |
| `node:http` / `node:https` / `node:tls` | 未接；但 `http` 是生态第 10 位（80 次），且 `pi-mcp-adapter` 的 OAuth 回调 server 只用到 8 个名字 → 从"边界"升级为 **P4 的第一优先**，用 `tiny_http 0.12`（见 §2.6 E2） |
| `node:worker_threads` / `node:vm` / `node:v8` | `worker_threads` = rquickjs `AsyncRuntime` + 独立 runtime（非库）；`vm` 可用 `Module::declare`/`eval` 的隔离上下文近似，`v8` 明确不支持 |

其中 `assert` 的两条现在由 `ACCEPTED_DIVERGENCES` 以**规则**形式登记：
`assert_divergence_is_documented` 逐条断言"差异还是文档描述的那一处"，集合
还按等号比对 —— 规则失效或新增分歧都会让门变红。

### 3.5 完整生态兼容的八个维度（逐维度的已覆盖 / 缺口 / 下一步）

"完全兼容 pi 生态"不是一条判据，是八条。前四条决定"能不能跑"，后四条决定
"跑起来像不像 Node"。每一条都给出当前状态与下一个具体动作。

| 维度 | 已覆盖 | 缺口 | 下一步 |
|---|---|---|---|
| ① 源码形态 | TS / TSX / JS / MJS / CJS / wasm，SWC 转译 + 自包含 CJS→ESM，`import.meta` 注入 | `import attributes`、`with { type: "json" }` 的完整语义 | P5 差分：把 79 个上游示例逐形态跑一遍 |
| ② 模块解析 | 真 ESM `Module::declare`，静态 / 动态 / 传递 import；`node_modules` 与 `.pi/extensions` 两种来源 | `exports` 条件映射的边界（`import`/`require`/`node` 条件）、符号链接 canonicalize | `oxc_resolver 11.24.3`（MSRV = 1.95，§2.8 P2）作为第二来源对照；**P5 的真验收线是 4 个第三方 npm 包**（`@anthropic-ai/sdk` / `@anthropic-ai/sandbox-runtime` / `@earendil-works/gondolin` / `ms`，§2.10 Q4-A），它们要真 `node_modules` 解析 + `node:https` + `node:zlib` + `node:stream` 全套 |
| ③ 值语义 | JSON op 桥 + 活值片段；`Buffer` / `TypedArray` / `Proxy` / `Promise` / `BigInt` 已在用 | 活值不能过 JSON 桥（`Symbol`、`-0`、稀疏 hole、`Error.cause` 环） | 已定：这类比较器留 JS 片段（§2.8 P5 最后一行） |
| ④ 事件循环与定时 | `host_timer_after` / `host_timer_clear` + TimerRegistry，`timers` / `timers/promises` / `async_hooks` 已 Rust 化 | `setImmediate` 的 phase 语义、microtask 与 timer 的精确交错、`worker_threads` | P2-G（rquickjs `AsyncRuntime`）；顺序差分靠录制 |
| ⑤ 权限与能力 | `op_capability` 全量 match（漏登记编译失败）+ kill switch + `runtime_risk` 限流 + `hostcall_reactor` | 新 op 的 capability 粒度（`http.listen` 应是独立能力） | 每加一个 op 必须同时加 capability 行（P4a 起手就做） |
| ⑥ 错误与栈 | `Error` / `TypeError` / `RangeError` / `MODULE_NOT_FOUND` / `ERR_*` 具名抛错；`node-errors.js` 片段；**`DOMException` 是引擎自带的类**（quickjs-ng 0.15.1 随 `atob` 一起安装，规范级 `code`；语料 93 次引用），abort 理由与 `createHash`/`getRandomValues` 已改抛真 `DOMException`（§2.17 D1，第十七轮关闭 1 条具名分歧） | V8 的帧文本与内部帧（QuickJS 不暴露）；`AssertionError` 无消息时的调用点 | 已登记为边界。**第十七轮改判**：`DOMException` 既不依赖 P0'' 也不是 prelude 片段（`prelude.mjs` 全文 0 个定义）；P0'' 只剩 pending-job / `instance_of` / `Exception::throw_dom` 三项收益 |
| ⑦ 全局量 | 已装 **294** 个名字；优先级集合 56 个里在 37 个。含 `process` / `Buffer` / `TextEncoder` / `TextDecoder` / `fetch` / `Headers` / `Request` / `Response` / `atob` / `btoa` / `crypto` / `URL` / `URLSearchParams` / `AbortController` / `AbortSignal` / `DOMException` / `queueMicrotask` / `performance` / `console` / **`Event` / `EventTarget` / `CustomEvent` / `MessageEvent`（第十九轮）** | 缺 19 个。**按本轮 `rg -o -F | wc -l` 实测重排**（必须 `--no-ignore --hidden`，否则 0 命中）：`File` · `navigator` · `ReadableStream` · `Blob` · `structuredClone` · `Worker` · `WebSocket` · `setImmediate` · `FormData` · `gc` · `reportError` · `WritableStream` · `TransformStream` · `MessageChannel` / `MessagePort` · `Compression/DecompressionStream` | **P4d**，八批 W1..W8，库分工见 §2.16 D 表、§2.17 A–E 与 `PLAN_PI_EXT_RUST_NATIVE.md` §5.19.7 / §5.20。`WebSocket` → `tungstenite 0.28`（离线可得）；`Compression/DecompressionStream` → `brotli 9.0` + `flate2 1.1`（都在图）；`File`/`Blob` → `mime_guess 2.0.5` + 可选 `deno_media_type 0.4.0`；~~`Event`/`EventTarget`/`AbortSignal` 无库~~ → **✔ 第十九轮已落地**（自建，参照 node 的 `internal/event_target`；`llrt_events`/`llrt_abort` 因 `rquickjs ^0.11` 撞符号只作语义参照，§2.19 A/D）；`WebAssembly` → 复用树内 `wasmtime 22`（0 新 crate，§2.17 D2）；`ReadableStream` 家族 → `whatwg_streams` 候选（alpha，先读不接） |
| ⑧ 生命周期 | 扩展加载 / 卸载 / 超时 / 隔离（`extension_isolation`）/ 模块缓存 / 修复 | 卸载时未完成的 hostcall 与 timer 的取消证明 | P5：加一条"卸载后无残留回调"的门 |

前四条是"能跑"的必要条件，本轮已全部有实现与门禁；后四条是"像 Node"的
充分条件，缺口集中在 ④ / ⑥ / ⑦，且都已有明确选型（§2.8 P5）。

---

## 4. 进度百分比（三个主口径 + 第十七轮新增口径 E 与三条覆盖面，不用最顺的那个刷高）

| 口径 | 结果 | 依据 |
|---|---|---|
| **D · 生态语料覆盖率** | **`node: specifier` 96.4%（2,836/2,942） · `node: 成员` 99.1%（12,619/12,731） · Web 平台面 98.9%（17,165/17,360） · 计划表 98.4%（21,088/21,422） · 合计 98.7%（32,620/33,033）** | **第二十四轮起由 `scripts/extension_ecosystem_coverage.py` 复跑**（`--check` 已进 `scripts/ci.sh`）。口径第一次被写下：15,107 源文件（299 包，排除 `*.d.ts` 与嵌套 `node_modules`）；已覆盖集合从 `src/runtime/builtins/*.rs` 与 `cargo run --example host_globals` 读，不手写。**与旧数（`node:*` 96.3% / Web 78.7% / 合计 85.6%）不可相减**——旧 Web 分母是 node 全部 274 个 `globalThis` 名字，新分母是平台面 68 个（135 − 语言内建 67）。三处差异与 32 个真实缺口的排序见 §2.21。**第二十五轮把 `gc` / `reportError` 移出 `PENDING`**（node 没有这两个名字，装上去是制造分歧不是关闭缺口，§2.22 B），分母随之从 20,556 降到 20,342；这一格与 §2.21 的 95.6% 之间是分母变化，不是进度。**第二十七轮 W3 落地后 Web 面再涨 1.6 个点**（`WebSocket` 204 次引用 + `CloseEvent` 23 次）。**第三十轮新增 `node: 成员` 轴**（§2.27 之前一直只数 specifier 字符串，看不见成员），该轴第一次运行就把 fs 描述符族顶到缺口表头部并改写了 P6 排期；P6c + `path.win32` 落地后 96.1% → 98.3%，合计 98.1% → 98.4%；**第三十一轮 P6d（`readSync`/`writeSync`/`read`/`write`，55 次引用）与第三十二轮之后成员轴 98.3% → 98.7%、合计 98.4% → 98.6%**（第三十二轮本身不新增成员，它改的是下一档的落地路径，见 §2.30 B）。**第三十三轮 P6f 之后成员轴 98.7% → 98.8%（缺 53 → 48），合计仍是 98.6%**——五个成员（`fs.Stats` 7 + `promises.symlink` 4 + `symlinkSync` 2 + `readlinkSync` 2 + `promises.readlink` 1）从成员轴掉下去，但 `node: specifier` 与 Web 两轴一动不动，所以合计只动了 16 / 33,033。**第三十五轮把 `node:url.URL` 的 13 个成员一次补齐，成员轴 98.8% → 98.9%（缺 48 → 47），合计 98.6% → 98.7%**（§2.33 G）——但这一轮的主产出不在这一格上：它是**唯一一个「库已经在树里、缺口却开着」**的case，−689 行自建换来 +13 成员，两个计数单位不同（§2.33 G 末）。**第三十六轮 P6e（`FileHandle` + `Dir`）把成员轴 98.9% → 99.1%（缺 47 → 44，+24 成员），合计仍是 98.7%**（§2.34 H）——`node: specifier` 与 Web 两轴一字未动，因为 specifier 早就 100%、Web 全局一个没加。⚠ 24 个成员是 `promisesOpen` 2 + `fsOpendir` 2 + `fsOpendirSync` 1 + `fsDir` 2 + `promisesOpendir` 1 + `promisesOpendirSync` 1 之类的一次性补齐，**缺口表的新顶已经换成 `node:net.Socket` 15 与 `node:net.createServer` 8**。**第三十七轮 P6i（`link` / `truncate` / `fchmod`）把成员轴 99.1% → 99.2%（缺 44 → 40，+24 成员），合计 98.7% → 98.8%**（§2.35 G）。⚠ 三个计数单位不同，别混：宿主只加了 **6 个导出名**（`node:fs` 68 → 74），成员轴却动了 24 —— 成员名与导出名不是一一对应，`fsp.link(...)` / `fsp.truncate(...)` 在语料里各记成一个独立成员名。⚠ 本轮**改的代码远多于加的成员**：`fs_error` 的错误消息是全族修复（§2.35 D），而这**一个计数单位都不动**。这正是 D 口径的盲区——**覆盖率不度量「对不对」，只度量「有没有」**，所以它的提升与本轮真正的产出不成比例。⚠ `node:fs` 族剩下的缺口只有 `fs.cp`（1 次引用）与 P6g（`BigIntStats`，0 次引用）——**`fs` 族即将离开最差覆盖榜**，缺口表的新顶是 `node:net.Socket` 15 与 `node:net.createServer` 8。⚠ 成员轴每关掉一个成员，**连带可能在别的 suite 里退掉一行豁免**：P6f 让 `tests/fs_descriptors.rs` 的三行同时失效（同一个 `Stats` 对象服务 `statSync` 与 `fstatSync`），是反向检查自己要求删的，不是本轮顺手清的（§2.31 F）。⚠ 有一条记账特性：`path.win32` 一次关掉的是 **87 次引用、1 个成员名**（语料写 `path.win32.normalize` 这一整串，轴按 specifier 后的第一段记成员），所以"成员缺口 58 → 57"看着只动一格、覆盖数却跳了 87。**不要用成员数估工作量，也不要用引用数估行数**（§2.28 · PLAN §5.37）|
| 阶段等权 | **79%** | ⚠ **本行的算式已陈旧，不要照它重算**：写在这里的 `(100 + 100 + 100 + 35 + 79 + 45) / 6` 与它自己报的 79% 对不上，是更早一轮的遗留。阶段等权与工作量加权两个口径的**当前值以 [`ARCHITECTURE_PI_EXT_RUST.ansi.txt`](ARCHITECTURE_PI_EXT_RUST.ansi.txt) §4 为准**（本轮 P6 由 12% 升到 14%）。P3 由 8 升到 35：`typebox` + `pi-tui` 文本面 + `Intl.NumberFormat` 三个面落地；P4 由 0 升到 87——第十九轮 W1 落地后按 W1..W8 八批的完成度重算 |
| 工作量加权 | **68%** | 33.3 天里完成 22.8：P0 2 + P1 7.5 + P2 16×0.545 + fs 1.09 + fs 原生面 1.0 + child_process 0.5 + typebox 0.3 + P5 4×0.30（沿用第三轮单价） |
| §0 三条判定标准 | **67%（2/3）** | ② 无运行期源码改写 ✅；③ 逐族所有权 + 导出表门禁 ✅（24 个虚拟模块）；① "最小 prelude" ⏳（还剩 SDK / pi API / Web / Intl） |
| `node:*` 族数 | **100%** | 24 / 24 specifier（`node:http` 为服务端半边） |
| `node:*` 行数 | **100%** | 6,903 / 6,903（node:* 已无 prelude 实现） |
| 虚拟模块总数 | **25** | 24 个 `node:*` specifier + `typebox`（第九轮新增）；**Web 全局不进这张表**（它们不是模块） |
| prelude 瘦身 | **−56%** | 17,631 → **7,678** 行（第十九轮 W1 装 Web 事件族 +728；这是唯一变差的数，见 §2.19 F） |
| 测试 | **1,221 通过 / 0 失败**（71 suite），`node:*` 差分门全绿 + **Web 事件差分门 48 观测点 0 分歧** + **`path.win32` 差分门 92 路径 × 6 函数逐字节 0 差异**，覆盖率门 `--check` 双向断言 ok，`src/tui/` clippy 告警 0 | 2026-10-03 第三十三轮复测（第三十一轮 +3 suite / +17 用例：`tests/fs_buffer_io.rs` + `tests/fs_descriptors.rs` 3 + `fs_descriptors` 3 个单测；第三十二轮 +2：`assert::diff` 的最小脚本反例 + `pi-extensions-ffi` 的 `JsClass` 原型链探针；第三十三轮 +1 suite / +9 用例：`tests/fs_stats.rs` 5 + `fs_stats` 单测 4，其中一个是"字段顺序只写一遍"的跨语言检查；**第三十四轮 +1 suite / +14 用例**：`tests/fs_paths.rs` 6 + `fs_paths` 单测 8，**连续两次全量跑全绿**——第三次跑修掉了一个负载相关的 flaky（`tests/fs_watch.rs` 的 5 秒 deadline 等的是 OS watcher 的合并延迟，隔离跑 3/3 通过，全量跑偶发不够）**第三十五轮 +1 suite / +13 用例**：`tests/node_url.rs` 172 路径的 WHATWG URL 差分门（其中 12 个定点单测对应 `url` 2.5.8 不覆盖的六条规则）；**第三十六轮 P6e +1 suite / +11 用例**：`tests/fs_handles.rs` 4（差分 / 基线非桩 / 失败分支 / 游标语义与迭代关闭）+ `fs_dir` 单测 7 + `fs.rs` 导出门 2）|
| **E · 剩余缺口的库决策覆盖**（第十七轮新增，只算"有没有决定"，不算"做没做完"） | **100%**：Web 全局 23 个缺口 + `node:*` 6 个缺口，逐条有"用哪个库 / 为什么不能用库"的书面结论 | §2.17 A–E |
| 已关闭的具名分歧（第十七轮） | **1 条**：`node:crypto` `getRandomValues` 现在抛真 `DOMException`，`/grv/*/isDomException` 从分歧变相等（`tests/node_crypto.rs` 的规则同步删除） | §2.17 D1 |
| 自建可换库的存量 | **1 处已落地**（第三十一轮再加 2 处：`host.rs` 的 57 行手写 base64 → `base64` crate，`buffer.rs` 的 43 行 hex/base64 编码 → `hex` / `base64`；**第三十五轮再加 1 处，也是最大一处：`runtime/util-module.js` 的 689 行手写 WHATWG URL → `url` crate**，`node:url` 顺带从最差覆盖榜消失）；**第三十六轮 P6e 有一个同类的「树里已有、没接线」**：`nix 0.29` 早就在 `Cargo.lock` 里（传递依赖），但 `fs` feature 没开，所以 `fchown(2)` 只能写成 `libc::fchown` + `unsafe`——开一个 feature 就拿到安全签名，**新增依赖 0**（§2.34 B/I）。⚠ 同一轮里**更大的**一半是自建的，但它自建得对：类身份在 `#![forbid(unsafe_code)]` 下只能留 JavaScript（§2.34 C），这是边界不是欠账。**2 处经实测否决**：`assert::diff` 的 Myers diff（`similar` 2.7.0 可达、零依赖、MSRV 1.60，但 tie-break 与 node 不同，80,000 组差分里 16.7% 分歧）与 `structured_clone` 的构造器表（rquickjs 0.14 仍无 `new_instance`，见 §2.30 A）：`src/ts_transpiler.rs` 的 SWC 驱动已换成 `swc_ts_fast_strip =58.0.0`（`Cargo.lock` 净增 12 包）；同文件保留的 `transpile_as_es` / `json_to_esm` / `strip_type_only_syntax` 是本仓语义，不是可换实现 | §2.17 A · §2.18 A |
| TS 转译管线 | **自建驱动退役**：76 行 `Globals`/`resolver`/`strip`/`Emitter` 装配 → 一次 `operate`；`StripOnly` 原地擦除（**行号保真**），`enum` / `namespace` / 参数属性 / `export =` 走同库 `Mode::Transform`（值真的存在，旧实现是静默擦除后 `E is not defined`） | §2.18 C–D |
| `Intl` 差分门 | **26 条已登记分歧**（原 33），**未登记分歧 0**；`Intl.Segmenter` 三粒度 60/60 对齐 Node，`PluralRules` 68/68 对齐 Node，`NumberFormat` 未登记分歧 **4 → 1** | §2.11 / §2.12 / §2.14 |
| 库可用性 | 150 个候选 crate 全部 crates.io 200（P1）；105 个版本实测 MSRV（P2），只剩 `oxc_parser 0.152`(1.96) 与 `reedline 0.52`(边界) 越线 | 第七轮 API 实测（§2.8） |
| 缓存完整性 | P4a 的 `tiny_http 0.12` 已 `cargo fetch` 落缓存并接线；"上游有、本机没有"这一档清零 | 第七轮缓存实测（§2.8 P3）· 第八轮接线 |
| 剩余面选型 | P3 SDK / P4a http 客户端半边 / P4b Intl·ws·dns / P2-G worker_threads / `fs.watch` / zlib Brotli 全部有决定（crate 或"明确无 crate"） | §2.8 P5/P6 · §2.9 |
| 生态优先级 | 生态语料 import 频次已实测（§2.6 E2）；`node:http` 升为 P4 第一优先 | 299 包语料 |
| 宿主全局面 | **312 个名字已装**（第二十七轮刷新 `host_globals_snapshot.json`；`WebSocket` / `CloseEvent` 入列，`EventSource` 证伪移出）；优先级集合 60 个里**在 44 / 缺 16 / 非 node 3**（第十九轮重测：`Event` / `EventTarget` / `CustomEvent` / `MessageEvent` 装上；方法仍是"扩展内 `Object.getOwnPropertyNames(globalThis)`"） | 第十六轮方法 · §2.16 E2 · 第十九轮复测 |
| Intl 构造器覆盖 | **4 / 11 有实现**（Segmenter / PluralRules / NumberFormat / getCanonicalLocales），其余 7 个**全部有库**（`icu_collator` / `icu_datetime` / `icu_list` / `icu_locale_core` 在图，`icu_experimental 0.6` 有 `relativetime` / `displaynames` / `duration`），但**语料实测 0 次引用 → P4c 降级为 P6** | §5.15.2 逐类型实测 · §2.14 · §2.16 E3 |
| `pi-tui` 文本面 | **4 个导出已迁 Rust**（`visibleWidth` / `stripTerminalSequences` / `truncateToWidth` / `wrapTextWithAnsi`），**已知分歧 0 条**——BMP 63,456 + 平面 1-3 196,608 + 两码点簇 380,736 + 具名 emoji 34 逐条对拍 node v24.16.0，分歧全 0 | §5.17 · §2.15 · §2.16 C |

剩余 prelude 9,445 行（第二十七轮 W3 给 Web 片加 560 行），分布：SDK 2,410 / pi API + autocomplete 3,094 /
Web + fetch 323 / **Web 事件族 728（第十九轮新增，判据①：属性读取与监听器是活值，不能过 JSON 桥）/ WebSocket 族 560（第二十七轮：socket 是连接，线程与握手进 Rust，事件对象与 `readyState` 留 JS）/ Intl 1,190**（本轮 +235：BCP 47 canonicalization 补全 + 两种
locale 错误消息 + `__pi_locale_base` / `__pi_locale_with_numbering_system`）。P2 的 `node:*` 计数到此归零，进度口径里不再有 P2 的
行数项。

第九轮新增一条口径：**生态面收窄**。对 79 个上游示例 + `packages/**` 源码重测
import 频次后，需要补的 `node:*` 只剩 4 族（`worker_threads` / `https` /
`tls` / `stream/promises`），`node:test`(37) / `node:perf_hooks`(4) /
`node:inspector`(3) / `node:sqlite`(2) / `node:vm`(1) 全部是 pi 自己的测试与调试
用，不属扩展面（§2.10 Q4-B）。

进度口径的两次调整都写在明处：第三轮把 P2 的 12 族按 8 个"工作量单位"计入，
本轮沿用同一单价（0.545 天/族）只加 `fs` + `fs/promises` 两族的增量，没有回头
重算前 12 族；阶段等权的 P2 分项从 55% 改成 64% 是族数从 12/22 变 14/22 的直接
结果，不是标准变化。

---

## 5. ANSI 架构图（库视角）

```text
pi-extensions 库地图（2026-10-03 第二十七轮）· 25 个虚拟模块 · 24/24 node:* 族 Rust 化 · prelude 9,445 行（+W1/W2/W3/W5 片段；§5.32 记 W3 收口）
生态实测：node:* 96.4% · Web 全局引用 98.4% · 测试 1,098 全绿 / 60 suite · 已关闭具名分歧 1（crypto DOMException）

┌─ L0  生态入口 — 这里决定兼容性，不决定用什么库 ──────────────────────────────────────────────────────┐
│ TS / TSX / JS / MJS / CJS / wasm  ·  上游示例 79 个  ·  npm 生态 299 包                              │
│ import / import() / require  ·  .pi/extensions 与 node_modules 两种来源                              │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
   │  import / require
   ▼
┌─ L1  Rust ESM 装载层   src/runtime/   库：swc_*（转译） ─────────────────────────────────────────────┐
│ scan.rs   单遍 tokenizer：顶层绑定 / import / require / import-type                                  │
│ compile.rs  swc_ts_fast_strip 原地擦除 → 行号保真  ·  oxc_parser 0.152 要 MSRV 1.96                  │
│ loader.rs  Module::declare + import.meta.url/dirname/filename                                        │
│ cjs.rs     CJS→ESM：循环依赖返回实时视图代理（Node 语义）                                            │
│ 可换引擎原语：ModuleDef / BuiltinLoader / Bundle(字节码) —— 复用 rquickjs，不自建                    │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
   │
   ▼
┌─ L2  Rust 拥有的虚拟模块   src/runtime/builtins/   24 族（node:* 全部） ─────────────────────────────┐
│ path url os constants string_decoder net zlib buffer crypto util assert process fs fs/promises       │
│ child_process http events stream readline module timers timers/promises async_hooks                   │
│ 每族三层，缺一不可：行为 = Rust 函数（op_capability 登记）                                           │
│                    模块对象 = install_script 写入 __pi_virtual_modules                               │
│                    导出名清单 = Rust 常量，boot 时逐项比对，不一致启动失败                           │
├──────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ regex encoding_rs base64 hex flate2 crc32fast zstd sha1 sha2 hmac md-5 ipnet nix sysinfo             │
│ walkdir globset filetime tempfile reqwest tiny_http wasmtime swc_*   brotli 9.0（缓存，待 zlib 缺口） │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
   │
   ▼
┌─ L2b  仍在 prelude：SDK 2,625 / pi API+autocomplete+typebox 3,094 / Web+Intl 1,278 ──────────────────┐
│ node:* 23 族已全部迁出（http 为服务端半边）；剩下 P3（SDK 命名空间表 + autocomplete 链）            │
│ 与 P4（Web globals + fetch 323 / Intl 955）—— 下一步 P4b Intl·WebSocket·dns                          │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
   │
   ▼
┌─ L2c  复用 rquickjs 引擎能力（不引 crate，P2-G 与 P0'' 用） ─────────────────────────────────────────┐
│ ModuleDef + Module::evaluate_def        数据表族改原生模块，省 install script                        │
│ BuiltinResolver / BuiltinLoader         虚拟模块查表交给引擎                                         │
│ Bundle + WriteOptions + Module::load    片段改预编译字节码，启动不解析 16k 行                        │
│ AsyncRuntime + Ctx::spawn               worker_threads(39) 的独立 runtime 并发                       │
│ Class / Trace / JsLifetime               Rust struct → JS 类（尚未用到）                             │
│ 缺口：无 as_map/as_set/as_date/descriptor → assert 比较器留 JS 片段                                  │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
   │
   ▼
┌─ L3  Rust 拥有的 JS 片段   runtime/*.js   （include_str!，非运行期拼接） ────────────────────────────┐
│ util 3,476 · assert 2,460 · node-errors 87 · fs 834 · child_process 705 · stream 759                 │
│ events 451 · readline 298 · module 147 · timers 70 · async_hooks 69 · http 580（类壳与校验层）        │
│ prelude.mjs 6,812 行   pi API / ctx.ui / provider chain / SDK / fetch / Intl                         │
│ 硬规则：片段不得依赖 prelude 词法绑定，只能读 __pi_virtual_modules 与宿主全局                        │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
   │
   ▼
┌─ L4  宿主胶水   src/host.rs   库：tokio futures tokio-util reqwest ──────────────────────────────────┐
│ host_node_call(op, argsJson, payloadU8)  —— 唯一的同步 op 通道（JSON）                               │
│ capability 门禁 + kill switch + runtime_risk 限流 + hostcall_reactor                                 │
│ 异步：host_exec / host_fetch / host_ui_* / host_child_read / host_child_wait                         │
│ node:http server 选 tiny_http 0.12（缓存已就位）；解析用 httparse（已在 Cargo.lock）                 │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
   │
   ▼
┌─ L5  真实世界   库：reqwest（TLS/代理与 provider 共用）· nix · signal-hook ──────────────────────────┐
│ 文件系统（fs_connector，路径作用域检查）· 子进程 · 网络 · 熵 · 终端                                  │
│ 已进本地缓存：notify 8.2（fs.watch）· icu_* 2.3 数据 · brotli 9.0 · ropey / ignore / memmap2       │
│ 待接入（依赖已在缓存）：tiny_http 0.12（http）· brotli 9.0（zlib）· notify 8.2（fs.watch）           │
│ 待接入（需一次 fetch）：hickory-resolver 0.26（dns）· rustls 0.23（tls）· tungstenite 0.30（ws）     │
│         tungstenite 0.30（ws）· brotli 9.0（zlib）· wasmi 2.0（vm）                                  │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
   │
   ▼
┌─ L6  库复用决策（2026-10-02 第十八轮：先问库，再写码） ─────────────────────────────────────────────┐
│ 已落地（净增 12 包）：swc_ts_fast_strip =58.0.0 换掉 src/ts_transpiler.rs 的 76 行自建 SWC 驱动      │
│        StripOnly 原地擦除（行号保真）· enum / 参数属性走同库 Transform（旧实现是静默擦除）           │
│ 复用树内（0 新依赖）：wasmtime 22 → WebAssembly 全局 · tiny_http 0.12 · brotli 9.0 · notify 8.2       │
│ 参照不依赖：LLRT llrt_events / llrt_abort / llrt_buffer / llrt_stream_web（rquickjs ^0.11）          │
│           deno_web / deno_node（deno_core ^0.412，V8）· deno_ast（swc 旧树，会拉第二棵）             │
│ 引擎自带：DOMException（quickjs-ng 0.15.1，AbortError 20 / TimeoutError 23）→ 关闭 1 条具名分歧      │
│ 排除登记：rquickjs-extra（<0.12）· wasmi 2.0（MSRV 1.86）· oxc_resolver 11.24（MSRV 1.95，待决策）  │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

图例：每个框里的"库"一行就是该层实际依赖的 crate；L2 与 L2b 的分界就是
"已 Rust 化"与"待迁移"的分界。第七轮新增 L2c：可复用的 rquickjs 引擎原语。
第十七轮新增 L6：库复用决策（采纳 / 复用树内 / 参照不依赖 / 引擎自带 / 排除登记五档，
逐条证据见 §2.17）；第十八轮把 L6 的第一档从"采纳（调研）"改成"已落地"，并把
`swc_common/sourcemap` feature 带出的 11 个包记进代价（§2.18 B）。

---

## 6. 后续计划（每一步先问：有没有库，够不够得着）

| 步骤 | 库决策 | 产出 |
|---|---|---|
| **P2-B `process`（已完成）** | `sysinfo(system)` + `nix(resource,user,process,time)` | 42 个导出、EventEmitter 原型链、env Proxy；4 个差分测试 / 921 全绿 |
| **P2-C1 `fs` / `fs/promises` 所有权（已完成）** | 无新库：行为早在 `host.rs` / `fs_connector.rs`；本轮只搬模块对象与校验层 | `builtins/fs.rs` + `runtime/fs-module.js`（820 行，含 `ReadStream`/`WriteStream`）；43 + 18 个导出名逐项门禁；差分门 `node_fs_native_surface_matches_node` |
| **P2-C2 `fs` 原生面（已完成）** | `globset` + `walkdir`（`globSync`）、`filetime`（`utimesSync`）、`tempfile`（`mkdtemp`）、`nix`（`libc` 常量表）；`notify 8.2` + `notify-debouncer-full` 留给 `watch` | 43 个导出 / 18 个 promises 导出；`globSync` 支持数组模式 / `cwd` / `exclude` / `withFileTypes`；`fs.constants` 55 键由 `nix` 读平台值，macOS 已录制差分；**`fs.watch` 仍未接**（唯一剩余的 fs 面） |
| **P2-D `child_process`（已完成）** | `std::process` + 宿主 `host_child_read` / `host_child_wait`；`os_pipe` / `wait-timeout` / `shared_child` 是下一刀（真双向管道）的备选 | `runtime/child_process-module.js` 705 行搬出 prelude；`builtins/child_process.rs` 8 个导出；`fork` 是具名抛错 |
| **P2-E `events`(36)/`stream`(98)/`module`(51)/`readline`(14)（已完成）** | 无新依赖（类主体即实现）；`event-listener` / `tokio-stream` / `ropey` 只在改状态机与行缓冲时才需要 | 4 个片段搬出 prelude（`events` 450 行 / `stream` 760 / `readline` 275 / `module` 120）；registry 把 `events` 排在其余片段之前；readline 的 `terminal: true` 与 raw mode 仍是具名缺口 |
| **P2-F `timers`/`timers/promises`/`async_hooks`（已完成）** | 无新依赖：调度早在 `host_timer_after` / `host_timer_clear`；`AsyncLocalStorage` 是纯 JS 栈纪律 | 两个片段（130 行）搬出 prelude；`node:*` 到此全部 Rust 化 |
| **P2-G `worker_threads`(39)（选型已定，第九轮复核 `Ctx::spawn` 签名未变）** | rquickjs `AsyncRuntime` + `ContextBuilder::build_async` + `Ctx::spawn`（引擎能力，不是 crate；`futures` / `parallel` 已开，§2.8 P5 / §2.10 Q2）；`fork` 与它一起补齐 | 独立 QuickJS runtime + `MessagePort` 形状；`sourcemap` 只对带 map 的扩展启用 |
| ~~P1-续 TS 转译换库~~ **✔ 第十八轮已落地** | **`swc_ts_fast_strip =58.0.0`**（Apache-2.0）：`Mode::StripOnly` 替掉 `run_swc` / `transpile_inner`（76 行）的 `Globals`/`resolver`/`strip`/`Emitter` 装配。SWC 主体与 workspace pin 逐条相同 → **净增 12 包**（本体 + `swc_common/sourcemap` feature 带出的 11 个，见 §2.18 B） | 保留 `prepare.rs`（hashbang / import attributes）、`json_to_esm`、`transpile_as_es`、`SourceKind` 判定；验收 = 1,041 测试全绿 / 53 suite + 覆盖门 31/31 + `ts_transpiler.rs` 0 新增 clippy 告警；`enum` / 参数属性改走同库 `Mode::Transform`（值真的存在），其余构造原地擦除（行号保真） |
| ~~P3-1 `typebox`~~ **✔ 第九轮已落地** | 无新依赖（规则自建）；分工 = **规则进 Rust、顺序留 JS** | 24 个虚拟模块之一；`enum_members(order, values)` + `literal_keys_of(schema)` 两个 op；`Optional` / `Readonly` 的活值标记留 JS（§2.10 P3 段） |
| ~~P3-续-1 `visibleWidth` 纠正层~~ **✔ 第十六轮已落地，分歧 0** | `unicode-width 0.2.2` 留作主引擎；纠正层的表全部取自 **`icu_properties 2.3`**（已在 `Cargo.lock`，加 direct 依赖零新增包）+ 11 个 legacy 码位硬编码。**不用 `string-width` 的移植版**：`\p{RGI_Emoji}` 无 crate（§2.15.2） | 交付 `src/tui/width.rs` 465 行。三条纠正：① EAW 改读 `CodePointMapData::<EastAsianWidth>`，**不用 `unicode-width` 的表**（它的表 = UAX #11 + emoji pass，把 EAW=N 的 `U+17A4` 判成 2；换表后 231 个 Jamo 分歧自动消失，无需 special case）② **`WIDE_BY_DEFAULT` 16 段**（`EastAsianWidth.txt` 的 `@missing` 规则：ICU4X 的 EAW 只覆盖已分配码位，`get-east-asian-width` 覆盖到未分配的；916 / 196,608 个 astral 码位靠这条）③ 非对称的 `zeroWidthRegex` / `nonPrintingCharRegex` / `terminalSpacingMarkRegex`（上游的不对称：zero-width 是 DI ∪ Control ∪ Mark ∪ Surrogate，non-printing 把 Control 换成 Format，`U+0600` 靠这个归零）。实测分歧 0：BMP 63,456 + 平面 1-3 196,608 + 两码点簇 380,736 |
| ~~P3-续-2 `wrapTextWithAnsi` 的 `AnsiCodeTracker`~~ **✔ 第十六轮已落地** | 无新依赖：tracker 状态机自建（11 个布尔 + 2 个颜色槽 + 1 个超链接槽，约 120 行），`splitIntoTokensWithAnsi` 的 CJK 断点用 `icu_properties` 的 `Script`/`ScriptExtensions`（已在图） | 三件全部落地：① 续行重发 `active_codes()`；② 折断行追加 `line_end_reset()`（`ESC[24m` + OSC 8 close，**不用 `ESC[0m`**，否则背景色丢且下一行的 `active_codes()` 不知已清）；③ 逐字符断行（Han / Hiragana / Katakana / Hangul / Bopomofo）。实测 `wrap_text("ESC[31mone two three fourESC[0m", 10)` = `["ESC[31mone two", "ESC[31mthree fourESC[0m"]`，与上游一致。**顺带删掉一个 prelude 继承的分歧**：`wrap_text` 曾有 `if width == 0 { 1 }`，上游没有——`wrapTextWithAnsi("ab", 0)` 是 `["", "a", "b"]`，注释原写"否则死循环"是错的（`break_long_word` 每轮消费一个字素簇）。**同轮还收回一个更宽的 ANSI 扫描器**：`strip_terminal_sequences` 曾自建 CSI 终结符 `0x40`–`0x7E` + 8-bit CSI + Fe + PM/DCS 的宽语法，而上游 `stripTerminalSequences` 只调 `extractAnsiCode`（终结符只有 `m G K H J`）。更"正确"在这里是 bug：`visibleWidth` 是公开 SDK 导出，扩展能观察到差异。`src/tui/escape.rs` 238 → 170 行 |
| P3-2 `ctx.ui` 全通道（prelude 449–771，约 512 行） | 无新依赖：渲染侧已在 `pi-tui`（ratatui 0.30.2 / crossterm 0.29），宿主侧已有 `ui_leases.rs` + region op 可复用 | 计划要求"由 Rust 构建"；边界是 TUI 组件类（`__pi_ui_components` 560–653）留 JS，其余 region / lease / dispose 进 Rust |
| P3-3 autocomplete 链（772–1128，约 356 行） | **无库**（`nucleo-matcher` 只能做 TUI 候选排序，见 §2.10 本轮判定）；`crokey 1.5.0` 只在 P3-4 键解析上可选 | 计划要求"链在 JS，最内层 base provider 在 Rust" |
| P3-4 SDK 键解析 / 换行 / 模糊 | `crokey` 1.5.0（键，**需先对齐 crossterm 键名**）；`textwrap` / `nucleo-matcher` **明确不搬**（输出字节对扩展可见） | 见 §2.10 本轮选型判定 |
| P3-5 SDK 模块本体（3096–5590，约 2,500 行） | 无库 | 绝大部分是 TUI 组件类，计划明确**留 JS 片段**；要 Rust 化的是"命名空间表 + 导出清单指纹" |
| ~~P4a `node:http` server~~ **✔ 第八轮已落地** | `tiny_http 0.12`（**已接线**）：每 server 一个 OS 线程（`recv_timeout` 50 ms 轮询 + `unblock()` 关闭），listener 生命周期由 `HttpServers` 持有，`Drop` 关闭全部 | 交付集 = 17 个导出：`createServer` / `Server` / `IncomingMessage` / `ServerResponse` / `STATUS_CODES` / `METHODS` / `maxHeaderSize` / `maxIdleHTTPParsers` / `setMaxIdleHTTPParsers` / `validateHeaderName` / `validateHeaderValue` + 6 个客户端半边具名抛错；目标是 `pi-mcp-adapter` 的 OAuth 回调 |
| ~~P4b-3 `Intl.NumberFormat`~~ **✔ 已落地**（`src/intl/number.rs` 2,531 行 + 2 个 op） | `icu_decimal 2.3`（已在树）+ **`icu_experimental 0.6::dimension` ⇣**（currency / percent / unit）+ `fixed_decimal 0.7.2`（已在树，承接全部数值选项的预舍入）。**没有 `icu` 元 crate 的 `NumberFormatter`——ICU4X 2.3 无此类型**；scientific / formatRange 无库，保持登记分歧 | 先在 `fixed_decimal` 上做完 6 个数值选项与 `roundingIncrement`，再交给 formatter 渲染；分歧表 21 → 目标是 11（删 10 条 locale/notation 路径，留下 scientific + 2 条 range + shapes） |
| **P4c 七个缺失 `Intl` 构造器（第十六轮降级为 P6）** | `icu_collator 2.3` ⇣ / `icu_list 2.3` ⇣ / `icu_datetime 2.3`（已在树）/ `icu_locale 2.3.1` ⇣ / `icu_experimental::{displaynames,relativetime,duration} 0.6` ⇣ —— **七个全部有库**，只缺 6 个包的 `cargo fetch`（`icu_collator` / `icu_list` / `icu_locale 2.3.1` 三个需 fetch；`icu_datetime` 与 `icu_experimental` 已在树） | `shapes.absent` 那条分歧归零。风险不是算法而是**数据体积**：`icu_collator` 的 baked collation 是本仓目前最大的单块数据，`.so` 体积与启动耗时要先量再决定是否全量接。**第十六轮降级理由（实测）**：这七个构造器在 299 包 / 119.6 MB 真实扩展代码里出现 **0 次**（`Segmenter` 88 / `NumberFormat` 2 / `PluralRules` 1，三个都已落地）。库齐但没人用 → 让位给 `WebSocket`（54 次引用，`tungstenite` 一行依赖） |
| **P4b Web globals + Intl 其余** | `reqwest`/`http`/`bytes` + `tungstenite 0.28`（缓存实扫）+ `hickory-resolver 0.25.2`（缓存）+ **`urlpattern 0.6`（需一次 fetch）**（URLPattern）+ `web-time`（performance 细分） | `Intl` 数据进 Rust、形状自建（§2.3）。**第十七轮修正**：`DOMException` 是引擎自带的类（不是 prelude 片段，也不等 P0''），abort 理由与 `getRandomValues` 已改抛它；**`hickory-resolver` 缓存里是 0.25.2**（0.26 需一次 fetch） |
| **P4d Web 平台面补齐（第十二轮排，第十六轮提到 P2-G 之前；第十七轮定库，见 §2.17；W1 第十九轮已落地）** | `Event`/`EventTarget`/`CustomEvent`/`AbortSignal`：无引擎外库，以 **LLRT 已发布的 `llrt_events`/`llrt_abort`（rquickjs ^0.11）为语义参照**，自建派发算法；`navigator`/`setImmediate`/`gc`/`reportError` 自建薄层（`num_cpus` 在缓存，`gc` 用 `Runtime::run_gc`）；`Blob`/`File` → `mime_guess 2.0.5`（缓存）+ 可选 `deno_media_type 0.4.0`，`FormData` multipart 自建 ~120 行；`WebSocket` → `tungstenite 0.28`（缓存）；`Compression/DecompressionStream` → `flate2`（树内）+ `brotli 9.0`（缓存）；`ReadableStream` 家族 → `whatwg_streams` 候选（alpha，先读不接）+ 自建 JS 形状；`Worker`/`MessageChannel` → rquickjs `AsyncRuntime`（树内）；**`WebAssembly` → `wasmtime 22`（树内，0 新 crate，§2.17 D2）** | 八批 W1..W8，按语料引用排序：~~**W1** `Event` 187 + `EventTarget` 70 + `CustomEvent` 32（以 LLRT `Emitter` 语义为参照自建）~~ **✔ 第十九轮已落地**（`Event`/`EventTarget`/`CustomEvent`/`MessageEvent` + `AbortSignal extends EventTarget`；48 观测点差分门 0 分歧，§2.19）· **W2** `navigator` 57 + `setImmediate` 42 + `gc` 29 + `reportError` 21（薄 stub；`gc` 用 `Runtime::run_gc`）· **W3** `WebSocket` 54（**`tungstenite 0.28`，离线可得**）· **W4** `Compression/DecompressionStream` 8（**`brotli 9.0` + `flate2 1.1`，都在图**）· **W5** `File` 211 + `Blob` 64 + `FormData` 35（`mime_guess 2.0.5`；multipart 自建 ~120 行，`multer` 是 axum 绑定）· **W6** `structuredClone` 49（`own_keys` + `get` + `set_prototype` 够用；accessor / `Map` / `Set` / `Date` 四类自建编码）· **W7** `ReadableStream` 66 + `WritableStream` 16 + `TransformStream` 15（引擎级自建；Rust 侧算法参考 `whatwg_streams` alpha）· **W8** `Worker` 49 + `MessageChannel/Port` 24（rquickjs `AsyncRuntime` 0.12.2 已有） |
| **P5 兼容性防线** | 无库（差分门自建） | 79/79 示例 + 真实 npm 语料 + `llrt` 兼容矩阵 + `pi_agent_rust` 逐项 diff；clippy 告警清零 |
| ~~**P6a `fs.watch`**~~ **✔ 第二十九轮已落地** | `notify 8.2.0`（MSRV 1.77，**已接线**；根 `Cargo.toml` 的 `notify = "6.1"` 死声明同轮改成 `=8.2.0`） | `EventKind` → `"rename"` / `"change"` 折叠自建 + 录制差分（`tests/fs_watch.rs`） |
| **P6b `zlib` Brotli 家族** | `brotli 9.0.0`（已在缓存） | `createBrotliCompress` / `Decompress` + `brotliCompressSync` / `DecompressSync` |
| ~~**P6c `fs` 描述符族**~~ **✔ 第三十轮已落地** | **0 新依赖**——`std::fs::OpenOptions` + `File::sync_all` / `sync_data` / `set_len`。`fsync(2)` 是 libc，`forbid(unsafe_code)` 的 crate 不该自己发 syscall | 12 个成员（`open` / `close` / `fsync` / `fdatasync` / `ftruncate` 各 sync + callback 两形）。**不发内核 fd**：发 `AtomicU64` 描述符 + `parking_lot::Mutex<HashMap<u64, File>>`，否则 `closeSync(1)` 能关宿主 stdout。node 那张 15 字符串的怪 flags 表是**抄下来的**（`as+` 合法 / `a+s` 非法 / `sr+` 合法 / `s+r` 非法）。PLAN §5.36 |
| ~~**`path.win32`（语料 87 次引用）**~~ **✔ 第三十轮已落地** | **0 新依赖**，且**无库可用**——`nodejs_path` 0.0.8 的 `win32` 是 49 行残桩、`sugar_path` 是 host-native（posix 上不认反斜杠）、`normalizefs-win` 依赖 Windows-only 的 `windows` crate、`path-slash` 只做斜杠互转。完整判据见 §2.28 | 11 个新 op（`path.win32.*`）+ `_makeLong` 别名 + 与 `path.posix` 的**互相引用身份**。node 的 `win32` 与 `posix` 是两个不共享函数体的对象字面量，四个 root matcher 互不相同，所以是 1,383 行转写而不是一个 flag。差分门 92 路径 × 6 函数**逐字节 0 差异**（`tests/path_win32.rs`）。PLAN §5.37 |
| ~~**P6d `fs.readSync` / `writeSync` / `read` / `write`（55 次引用）**~~ **✔ 第三十一轮已落地** | 无库——这是**引擎边界**不是算法问题。**前置比计划里写的便宜**：rquickjs 0.14 的 `TypedArray::as_raw` 是 **safe fn**（契约是「valid until next JS run」），所以 `pi-extensions-ffi` 不必新增访问器，只需把 `NonNull<[u8]> → &mut [u8]` 这一步收进已有的岛；`readSync` / `writeSync` / `read` / `write` 也不必新增宿主 import——四个 op 走 `host_node_call` 已有的第三个参数 | `fs` 导出 56 → **60**。`NodePayload` 改双向（`bytes` import 方向 / `storage` 回调方向，方向由 `fills_payload(op)` 决定）。import 闭包的 payload 参数从 `Opt<TypedArray<u8>>` 改成 `Opt<Value>`——否则 `Int8Array` / `DataView` 会在**参数绑定阶段**被拒，来不及抛 node 的 `ERR_INVALID_ARG_TYPE`。顺带修掉两个真实缺陷：带 position 的读必须是 `pread(2)`（原 `seek`+`read` 会移动文件偏移）、`errno_code` 表缺 `EBADF(9)`。差分门 `tests/fs_buffer_io.rs` 逐字节 0 分歧。PLAN §5.38.1 |
| ~~**P6e `FileHandle` + `Dir`（21 次引用，成员轴头部）**~~ **✔ 第三十六轮已落地** | **0 新依赖**——`nix` 加 `fs` feature 拿 `fchown`（`nix 0.29` 早已在 `Cargo.lock` 里作为传递依赖，加的是 edge 不是包）；`fchmod` 用 `Permissions::from_mode`（掩 `0o7777`）、`futimes` 用 `filetime::set_file_handle_times`、`ReadDir` 用 `std`。**类身份无库可换**：`JsClass` 是引擎能力不是 crate，`unsafe impl JsLifetime` 撞 `#![forbid(unsafe_code)]` | 阶段三。**第三十二轮把这一步的前置从"未验证"变成"已验证"** **第三十六轮的实测结论是前置成立但仍然不能做**：`FileHandle` 的 18 个成员与 `Dir` 的 7 个在 `runtime/fs-module.js`（形状），`File` / `ReadDir` 在 `src/fs_descriptors.rs` / 新增的 `src/fs_dir.rs`（资源）——**形状留 JS、资源留 Rust 是这条边界下唯一正确的分工**，与 `Stats` / `Dirent` / `URL` / 两个 stream 壳子同一条。差分门 `tests/fs_handles.rs`（327 行探针 / 2 条已登记分歧 / 5 个声明缺口）。§2.30 B · §2.34 |
| **P0'' rquickjs 0.14 升级（独立提交）** | 本仓 `[patch.crates-io]` 的 vendored 口子（先例：`vendor/cpufeatures`，早期 `vendor/rquickjs-core`） | 换回安全的 `as_bytes`（unsafe 只在 vendored crate 内），拿到 `execute_pending_job` 不吞异常 / `Object::instance_of` 不留挂起异常 / `Params::is_constructor` 三个修复，外加 **`Exception::throw_dom` + `intrinsic::DOMException`**（Rust op 直接抛 DOMException）。**第十七轮修正：`DOMException` 本来就有**（引擎自带，§2.17 D1），P0'' 的收益是"更省事的抛法"而非"能不能抛" |
| **P0'（引擎层，独立提交）** | rquickjs 已有的 `ModuleDef` / `BuiltinLoader` / `Bundle`；`macro` 需从 `rquickjs-core` 换成 `rquickjs` | 数据表类导出改原生模块；`include_str!` 片段可换 `embed!` 字节码；**升级见 §2.8 P4（0.14 有 `DOMException`，先过 vendored patch 这一关）** |

**排序按生态压力，不按阶段编号（第十二轮定，第十六轮用 119.6 MB 语料重排）。**
实测口径 D（§2.16 E）给出的顺序：

1. **P4d Web 平台面 W1..W8** — 缺口 1,029 次引用 / 21.3%，`File` 211 + `Event` 187 占 38%
2. **P2-G `worker_threads`** — `node:worker_threads` 21 个导入点 + `Worker` 49 次引用；
   引擎底座 `AsyncRuntime` 在 0.12.2 就有，**不必等 P0''**
3. **P5 差分门通用化** — `similar 2.7.0` + `proptest 1.11.0`，都离线可得。
   **排在 3 而不是最后，因为第 1、2 步都要靠它验收**。
   ⚠ 第三十二轮在 `assert` 里试过把 `similar` 换上去并否决了（§2.30 A），**与这一步不冲突**：
   那次是拿它当**运行时实现**，输出要逐字节等于 node；这一步是拿它当**测试期差分工具**，
   只需要说"两段文本哪里不一样"。同一个 crate，两种问法，答案相反。
4. ~~**P6a `fs.watch`**~~ ✔ 第二十九轮 · ~~**P6c `fs` 描述符族**~~ ✔ 第三十轮
   — 成员轴第一次运行把这两项顶到头部，**排期是工具改写的，不是估的**（PLAN §5.36.1）
5. ~~**`path.win32`**~~ ✔ 第三十轮 — 87 次引用，1,383 行转写，0 依赖（§2.28）
6. **P6b zlib Brotli** — `brotli 9.0.0` 已在缓存，改动最小
7. ~~**P6d `fs.readSync` / `writeSync` / `read` / `write`**~~ ✔ 第三十一轮 — 55 次引用
8. **P6e `FileHandle` + `Dir`** — ~~`fs/promises.open` 21 次引用~~ **✔ 第三十六轮**；
   **`net.Socket` 15 次引用是新顶**。⚠ **这一项现在分成两半，而且这两半的答案相反**：
   前置（`Class::instance_proto` 能给 Rust 值挂任意 JS 原型）第三十二轮验证过了，
   但第三十六轮的实测结论是**前置成立、仍然不能做**——`JsClass` 的
   `unsafe impl JsLifetime` 撞 `#![forbid(unsafe_code)]`，所以**形状只能留
   `runtime/*.js`**。`fs` 这一族因此照 `Stats` / `Dirent` / `URL` 的样子做完了：
   Rust 推导数据、`fragment` 拥有形状、差分门钉两者（`fs-module.js` +1446 行，
   `src/fs_dir.rs` 新增 423 行，0 新依赖）。剩下的 `net.Socket` 是**同一个决策的
   第二次应用**，但它比 `FileHandle` 多一维：`Socket` 的状态由**活连接**驱动，
   而 `FileHandle` 的状态由内核对象驱动，后者 Rust 已经完全拿下了。⚠ 第五节里
   `stream` / `child_process` / `http` 三处"原型链做不到"的注释**仍然不能删**——
   P6d 与 P6e 证明的是**字节**与**形状**两件事都能挪，**活连接**这一维还没有
   任何一轮碰过（§2.34 C）
9. ~~**P6f `fs.Stats` 类 + symlink / readlink 族**~~ **✔ 第三十三轮** — 16 次引用，
   0 依赖，0 类构造。**这里有一处编号要说明**：本项原先叫"P6f `std::fs` 单函数小簇"
   （`linkSync` 7 + `symlinkSync` 2 + `promises.symlink` 4 + `readlinkSync` 2 +
   `promises.readlink` 1 + …），本轮把 `Stats` 和其中四个成员一起做掉了，就地占用
   P6f 这个字母更省事，而剩下的小簇改号 **P6i**。改名写在这里，是因为一个编号
   同时指两件事的时候，下一个读到它的人不会知道哪个是哪个
9b. **P6g `BigIntStats`** — `fs.statSync(p, { bigint: true })` 现在**接受并忽略**这个
    选项，返回一个比 `Stats` 窄的 `Stats`（14 个 `number` vs node 的 18 个 `BigInt`，
    且 `instanceof fs.Stats` 为 `false`——它是另一个类）。它差的不只是类型宽度：
    `*Ns` 是**精确纳秒数**，而 `*Ms` 推导已经把秒和纳秒折进一个 `f64`，折不回来。
    所以这是 op 通道上要开**第二个信封**（纳秒按字符串或两个整数传），不是把两个字段
    加宽。语料引用 0 次，所以排在 P6i 之后
9c. ~~**P6h `fs` 族的相对路径解析**~~ **✔ 第三十四轮** — **族级缺口，0 次引用，
    0 个成员，缺口表上完全不占一格**。`fs.statSync("x.txt")` 曾经送出去的是相对
    路径，连接器为做作用域检查先 canonicalize 父目录，而裸文件名的父目录是 `""`，
    `""` 没有 canonical 形式 → 固定 `ENOENT`。更糟的是
    `path.resolve("src/x.ts")` 指向 A、`fs.readFileSync("src/x.ts")` 打开 B
    （宿主进程真实 cwd）、`process.cwd()` 报 A，而作用域检查看的是同一个错路径。
    落点如上一轮所写（`NodeCallDeps` 加 `cwd`），实际做成了 `src/fs_paths.rs`
    一个模块、一个 `NodePath` 类型（spelled / resolved 两态，`Deref` 到
    resolved，23 处调用点一行未改）。⚠ 顺带说明它为什么值得单独一轮：它是
    [1m族级[/1m]的，不是成员级的——缺口表上它不是一格，是每一格（§2.32）
9d. ~~**P6i `std::fs` 剩余单函数小簇**~~ **✔ 第三十七轮做完 11/13，剩 `cpSync`**
    — `opendirSync` 1 + `promises.opendir` 2（并入第 8 步）+ `linkSync` 7 +
    `promises.link` 1 + `truncateSync` 2 + `fchmodSync` 2 已落地，**0 新依赖**。
    ⚠ `fchmodSync`（裸 fd 的 `fchmod`）在 P6e 已经有 op 了（`fs.fchmod`，
    `FileHandle.chmod` 在用），所以这一档补的是**入口**而不是 syscall。
    ⚠ 剩下 `cpSync` 1 次引用，**但它是整个 `fs` 面最复杂的一块**：`filter` 是
    用户的活 JS 谓词，过不了 JSON 桥，要用 `host_fs_cp_filter` host import
    反问 JS；遍历用已在树的 `walkdir`，且**每个条目都要过连接器的作用域检查**
    —— 这正是 `fs_extra` 被否决的原因（§2.35 B，否决理由里排第一的那条是安全）。
    所以 1 次引用 ≠ 1 天，**不要按引用数给这一档估工**
10. **P6 `Intl` 剩余七构造器** — 库齐、语料 0 次引用 → 最后
11. **P0'' rquickjs vendored 升级** — `execute_pending_job` / `instance_of` / `Params::is_constructor` / `Exception::throw_dom` 四项收益，独立提交
12. ~~**P1-续 TS 转译换 `swc_ts_fast_strip`**~~ — **✔ 第十八轮已完成**（净增 12 包，退役 76 行自建 SWC 驱动；内部实现替换，不动任何兼容面，所以排最后）

三条纪律贯穿每一步：

1. 先跑 `cargo add --dry-run` → `cargo fetch`（或 `--offline`）验证取得到，再说
   这个库能不能用（网络可达 ≠ 缓存命中，两个都要能说出来）；
2. 每搬走一个模块，必须同时有 Rust 行为 + `install_script` 模块对象 +
   Rust `EXPORTS` 清单，boot 时逐项比对；
3. 新增一条分歧必须先写清"为什么关不掉"，再登记规则，并且规则要能被证伪。

### 2.36 第三十八轮：P6j `fs.cp`（2026-10-03）

1 次语料引用，0 个新依赖。**§5.44.7 给这一档写下的方案是错的**，错在接缝
的形状上，所以这一节记的是那个错而不是一个「按计划完成」。

#### §5.44.7 预测的形状，与实际采用的形状

计划写的是 `host_fs_cp_filter(id, src, dst) -> Promise<bool>`：宿主维护一个
谓词注册表，`filter` 存进去拿一个 id，遍历每到一个条目就用 id 反问 JS。

**没有这么做**，因为 id 那一层只做一件事——把调用方本来就有的函数原样交还
回去。它不解决任何问题，只是把「传函数」换成「传句柄 + 一张表 + 一张表的
生命周期」，而后者要和 runtime 生命周期、并发、扩展卸载三件事挂钩。谓词是
**活 JS 值**，而 rquickjs 本来就能在一次调用里持有它：

```rust
// 一次调用里同时持有 Ctx 与 Function<'js>，两个生命周期天然是同一个
let mut filter: Box<dyn crate::fs_cp::Filter> = match filter.0 {
    Some(function) => Box::new(SyncFilter {
        ctx: function.ctx().clone(),   // ← 不必再单独传一个 Ctx 参数
        func: function,
    }),
    None => Box::new(crate::fs_cp::KeepAll),
};
```

`Function::ctx()` 是 rquickjs 自带的，所以 import **不需要** `Ctx` 参数。
这一点不是风格问题而是编译不过：带 `Ctx<'_>` 和 `Function<'_>` 两个参数的
闭包会被推成两个独立生命周期，而两者对 `'js` 都是不变的（invariant），
`SyncFilter` 要求它们相同，直接 `E0599`。

真正需要显式写出来的是**高阶生命周期**，而且只能写在返回类型里：

```rust
fn fs_cp_async_import(inner: Arc<Inner>)
    -> impl for<'a> Fn(String, String, String, Opt<Function<'a>>)
                  -> crate::fs_cp::Boxed<'a, rquickjs_core::Result<String>>
```

行内闭包写不出 `for<'a>`（每个 `'_` 都是新的推断变量），所以异步 import
必须由一个函数返回。`Boxed` 是 `LocalBoxFuture`，不是 `BoxFuture`——后者
要求 `Send`，而引擎里的 `Ctx` 含 `*mut c_void`，永远不会 `Send`。

#### 实测推翻的四条

写进代码之前先量，量出来的东西推翻了实现草稿里的四条假设：

| 草稿假设 | 实测（v24.16.0） |
|---|---|
| `filter` 必须返回 `boolean`，否则 `ERR_INVALID_RETURN_VALUE` | **真值判断**。`42` / `"yes"` / `{}` / `[]` 都复制，`undefined` / `null` / `0` / `""` 都跳过，六个都不报错。唯一被拒的是 `Promise` |
| 同上，消息里写死 `an instance of Promise` | 写的是**构造器名**：`class MyPromise extends Promise` 报 `an instance of MyPromise` |
| 根 `filter` 返回 false → `ENOENT` / `scandir` | **静默 no-op**，返回正常，目的地根本不创建。两种形态、六种组合（目录源 / 文件源 × 同步 / 异步 × 根 / 整树）全测过 |
| node 只有一套 `fs.cp` | **两套**（`cp-sync.js` / `cp.js`），错误信封整个不同 |

#### 唯一一处自建：`js_truthy`

`rquickjs` 0.14 **没有** `Value::is_truthy`，而引擎的 `JS_ToBool` 是裸 FFI
绑定，本 crate 的 `#![forbid(unsafe_code)]` 用不了。所以这里只能按 ECMAScript
的假值集合写一遍：`undefined` / `null` / `false` / `0` / `NaN` / `0n` / `""`。
这是**定义**而不是库的替代品，且是全仓唯一一处——其余每一个成员的真值判断
都在 JavaScript 侧（`if (filterResult)`），因为 op 通道返回的已经是布尔。

`BigInt` 一支收窄到 `i64`，收窄失败时返回 `true`：超出 `i64` 的 `BigInt`
不可能是零，所以「收窄失败」本身就是答案，而把它报成假值是**错**的答案
而不是不精确的答案。

#### 复用了什么

| 需要 | 用的是 | 不是 |
|---|---|---|
| 递归遍历 | **自写**（`copy_dir` 返回 boxed future） | `walkdir`——它按 `root` 递归，无法在每个条目上跑连接器的作用域检查。`fs.cp` 是唯一会**发明调用方没写过的路径**的 `fs` 成员，这是它必须在 Rust 里的全部理由 |
| 词法归一化 | `runtime::builtins::path::normalize` | 自己写 `..` / `.` 折叠 |
| 时间戳 | `filetime`（已在树） | `std::fs::File::set_times` |
| 连接器 | `FsConnector` | `std::fs` 直调 |
| 真值判断 | 自写（见上，唯一一处） | — |

### 2.37 第四十一轮：P6k `node:net` socket 半部（23 次引用，0 个新依赖）

`net.Socket` 15 次引用 + `net.createServer` 8 次，是缺口表上坐了很久的一格。
**这一轮的结论是：这一族没有一行 TCP 状态机可以省，`std` + `socket2` 已经全给了。**

#### 复用了什么

| 需要 | 用的是 | 不是 |
|---|---|---|
| DNS 解析 | `ToSocketAddrs`（`std`，即系统 `getaddrinfo`） | 任何解析器 crate |
| 出站连接 | `std::net::TcpStream::connect` | `async-net` / `tokio` —— 传输已经是每连接一线程的阻塞模型 |
| 监听 | `std::net::TcpListener` | 同上 |
| AF_UNIX 管道 | `std::os::net::{UnixStream, UnixListener}` | `nix` |
| 两个 socket option | `socket2`（`SockRef` 走 `AsFd`，**两族通用**） | 裸 `setsockopt` |
| keepalive 初值 | `socket2::TcpKeepalive::with_time` | 手写 `setsockopt(SO_KEEPALIVE)` |
| 回调进 JS | `rquickjs` 的 `Function::ctx()` + `Ctx::spawn` | 自建 trampoline / `unsafe` |

`Stream` / `Bound` 是两个枚举（TCP / Unix 两个变体），**支持管道不是第二套实现，
是同一套状态机多一个变体**。这是「能用库就不自己实现」在本轮最直接的一次兑现：
`socket2::SockRef` 的 `AsFd` 让 `set_no_delay` / `set_keepalive` 两个方法对
AF_INET 和 AF_UNIX 都成立，不需要分叉。

#### 唯一一处必须自写：读 / 命令单循环

`std` 没有 `poll`，所以「一边读 socket 一边收 `write` / `destroy` / `pause` 命令」
这个循环必须手写。做法是 `set_read_timeout(READ_TICK)` 把阻塞读变成**带超时的
非阻塞读**，每轮先 `try_recv` 排空命令队列再读一次。没有它，一个 `destroy()`
要等对端的下一个字节才生效——这正是 §5.46.1 判据 4 要排除的挂起。

#### 判据 1–6 的最终落点

§5.46.1 写下的六条判据全部由 `tests/net_tcp.rs` 钉住（`fixtures/net_tcp_node.json`，
node v24.16.0 录制）。本轮落地时实测推翻了草稿里的五条，其中两条根在
`runtime/stream-module.js`（`push(null)` 无限递归、`end()` 抢发 `close`），
是 `net` 的差分门顺带照出来的 `node:stream` 真 bug。逐条见
`docs/PLAN_PI_EXT_RUST_NATIVE.md` §5.46.2。

#### 边界：形状留 JavaScript，资源留 Rust

`net_tcp.rs` 里**没有一行 `use rquickjs`**，和 `fs_cp.rs` 一样。`Socket` / `Server`
的类主体在 `runtime/net-module.js`，`Socket extends Duplex` 继承的是本宿主已经
正确的 `node:stream`，所以 `pipe()` / `for await` / `read()` / 背压是继承来的
而不是重写的。这一族因此和 `fs_cp` 一起，构成了「事件型活对象的接缝」这个
可复用的形状：**Rust 持有资源与状态，JS 持有原型链与事件记账，中间的活 `Function`
由 rquickjs 的 `Ctx::spawn` 托管。**

#### 门

`cargo test` 1237 / 74 suite / 0 失败 · `clippy` 0 · `coverage` exit 0 ·
成员轴 99.2% → 99.4%（+23 成员）· 新增依赖 **0**。
