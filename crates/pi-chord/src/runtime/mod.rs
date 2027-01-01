//! The rewritten Chord runtime: contracts, objects, links and reload.
//!
//! This is the Rust port of the layer of `packages/chord` that sits above
//! delta and replicated state. It lives beside the older facet/service model
//! ([`crate::facets`], [`crate::services`]) rather than inside it, because the
//! two have different vocabularies; upstream's `host.ts` / `object.ts` /
//! `connection.ts` replace that model.
//!
//! | Module | Upstream | Contents |
//! | --- | --- | --- |
//! | [`errors`] | `errors.ts` | `ChordError`, codes, `forbidden`, `invalid` |
//! | [`schema`] | `schema.ts` | canonical JSON, `hash64`, `normalize`, `fits` |
//! | [`contract`] | `contract.ts` | `remote`, `local`, descriptions, `coverage`, `bind`, placement |
//! | [`wire`] | `wire.ts` | `Frame`, `PROTOCOL_VERSION`, wire errors |
//! | [`publish`] | `publish.ts` | the FIFO notification queue |
//! | [`registry`] | `registry.ts` | registry declarations |
//! | [`types`] | `types.ts` | `Ctx`, `Readable`, `StateEvent`, `RefStatus`, `Shape` |
//! | [`link`] | `link.ts` | `Link`, memory / IPC / WebSocket transports, payload packing |
//! | [`output`] | `output.ts` | `OutputBuffer`, `bound_output`, `Progress` |
//! | [`sched`] | (promises, `AbortSignal`, timers) | `CancelToken`, `Settle`, `Inflight`, `Clock`, `Runtime` |
//! | [`cell`] | `cell.ts` | state cells and derivations |

pub mod cell;
pub mod contract;
pub mod declare;
pub mod errors;
pub mod host;
pub mod link;
pub mod object;
pub mod output;
pub mod publish;
pub mod registry;
pub mod sched;
pub mod schema;
pub mod service;
pub mod types;
pub mod wire;
