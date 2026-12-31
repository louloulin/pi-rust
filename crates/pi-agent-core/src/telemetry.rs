//! Telemetry vocabulary for the agent loop — the Rust counterpart of
//! `packages/agent/src/harness/telemetry.ts`.
//!
//! The *contract* lives in [`pi_telemetry`] (the Rust port of
//! `packages/telemetry`); this module owns the agent-side vocabulary: the
//! span and attribute names, the declared schema, and the glue that turns
//! domain errors into span statuses.
//!
//! [`AI_TELEMETRY_SCHEMA`] and [`HARNESS_TELEMETRY_SCHEMA`] are declared here
//! as data, mirroring the TypeScript `as const satisfies
//! TelemetrySchemaDefinition` literals field for field — same span names, same
//! attribute keys, same value vocabularies, same parent relationships, same
//! `errorWhen` wording. In TypeScript the schema is a compile-time contract; in
//! Rust it is serializable data an exporter can load and a test can diff
//! against the upstream source.
//!
//! # What is emitted
//!
//! Instrumentation is strictly opt-in: [`AgentConfig::telemetry`] defaults to
//! `None`, in which case the loop records nothing and takes no clones on the
//! hot path. When a [`TelemetryContext`](pi_telemetry::TelemetryContext) is
//! installed the loop emits:
//!
//! | Span | Covers | Parent |
//! |------|--------|--------|
//! | `pi.harness.run` | one [`AgentLoop::run`](crate::AgentLoop::run) invocation | root or external |
//! | `pi.harness.turn` | one assistant response plus its tool batch | `pi.harness.run` |
//! | `pi.ai.request` | one logical provider request | `pi.harness.turn` |
//! | `pi.harness.tool` | one tool execution | `pi.harness.turn` |
//! | `pi.harness.hook` | one registered hook handler invocation | `pi.harness.turn` |
//! | `pi.harness.sleep` | one retry backoff delay | `pi.harness.turn` |
//! | `pi.harness.event_handler` | one passive event listener invocation | `pi.harness.turn` |
//!
//! The remaining four harness spans — `pi.harness.compaction`,
//! `pi.harness.navigation`, `pi.harness.checkpoint` and `pi.harness.step` —
//! are declared but not yet emitted. They are the *durable-operation* spans:
//! every one of them is keyed on `pi.session.id` / `pi.lane.name` /
//! `pi.operation.id`, the identity triple the upstream harness assigns to
//! admitted operations in
//! `packages/agent/src/harness/runtime/drive/`. pi-rust's loop has no lane or
//! durable-operation concept yet, so there is nothing honest to fill those
//! attributes with. They are declared so the schema an exporter validates
//! against stays 1:1, and they will be emitted when the durable-execution layer
//! lands.
//!
//! Span and attribute names mirror the upstream schema so an exporter
//! configured for the TypeScript harness keeps working with the Rust port.
//! Attributes never carry prompts, completions, tool arguments or tool
//! output — only identifiers, provider metadata, usage counters and error
//! classes, matching the data policy documented on
//! [`AttributeValue`](pi_telemetry::AttributeValue).

use indexmap::IndexMap;
use pi_protocol::{Api, AssistantMessage, StopReason, ToolResult};
use pi_telemetry::{
    define_telemetry_schema, IntoTelemetryError, SpanAttributes, SpanError,
    TelemetryAttributeCardinality, TelemetryAttributeDefinition, TelemetryAttributeType,
    TelemetryAttributeValues, TelemetryParentDefinition, TelemetrySchemaDefinition,
    TelemetrySpanDefinition, TelemetryStatusDefault, TelemetryStatusRule,
};

use crate::agent_loop::AgentError;

/// Dotted span names emitted (or, where noted in the module docs, declared) by
/// the agent loop.
pub mod span_name {
    /// One `AgentLoop::run` invocation.
    pub const HARNESS_RUN: &str = "pi.harness.run";
    /// One admitted in-process manual compaction invocation.
    pub const HARNESS_COMPACTION: &str = "pi.harness.compaction";
    /// One admitted in-process navigation invocation.
    pub const HARNESS_NAVIGATION: &str = "pi.harness.navigation";
    /// One run checkpoint.
    pub const HARNESS_CHECKPOINT: &str = "pi.harness.checkpoint";
    /// One assistant response and its tool batch.
    pub const HARNESS_TURN: &str = "pi.harness.turn";
    /// One durable retry attempt.
    pub const HARNESS_STEP: &str = "pi.harness.step";
    /// One tool execution.
    pub const HARNESS_TOOL: &str = "pi.harness.tool";
    /// One registered hook handler invocation.
    pub const HARNESS_HOOK: &str = "pi.harness.hook";
    /// One retry delay.
    pub const HARNESS_SLEEP: &str = "pi.harness.sleep";
    /// One passive event listener invocation.
    pub const HARNESS_EVENT_HANDLER: &str = "pi.harness.event_handler";
    /// One committed session transaction.
    pub const SESSION_WRITE: &str = "pi.session.write";
    /// One logical request to an AI provider.
    pub const AI_REQUEST: &str = "pi.ai.request";
}

/// Attribute keys recorded on the spans above.
pub mod attribute_name {
    /// Logical provider operation.
    pub const AI_OPERATION: &str = "pi.ai.operation";
    /// Selected provider id.
    pub const AI_PROVIDER: &str = "pi.ai.provider";
    /// Requested model id.
    pub const AI_MODEL: &str = "pi.ai.model";
    /// Provider API family.
    pub const AI_API: &str = "pi.ai.api";
    /// Whether the operation returns a stream.
    pub const AI_STREAMING: &str = "pi.ai.streaming";
    /// Whether the operation requests or participates in deferred execution.
    pub const AI_DEFERRED: &str = "pi.ai.deferred";
    /// Concrete response model reported by the provider.
    pub const AI_RESPONSE_MODEL: &str = "pi.ai.response.model";
    /// Provider response id.
    pub const AI_RESPONSE_ID: &str = "pi.ai.response.id";
    /// Normalized terminal stop reason.
    pub const AI_RESPONSE_STOP_REASON: &str = "pi.ai.response.stop_reason";
    /// Final HTTP status.
    pub const AI_HTTP_STATUS_CODE: &str = "pi.ai.http.status_code";
    /// Reported input tokens.
    pub const AI_USAGE_INPUT_TOKENS: &str = "pi.ai.usage.input_tokens";
    /// Reported output tokens.
    pub const AI_USAGE_OUTPUT_TOKENS: &str = "pi.ai.usage.output_tokens";
    /// Reported cache-read tokens.
    pub const AI_USAGE_CACHE_READ_TOKENS: &str = "pi.ai.usage.cache_read_tokens";
    /// Reported cache-write tokens.
    pub const AI_USAGE_CACHE_WRITE_TOKENS: &str = "pi.ai.usage.cache_write_tokens";
    /// Reported reasoning tokens.
    pub const AI_USAGE_REASONING_TOKENS: &str = "pi.ai.usage.reasoning_tokens";
    /// Reported total tokens.
    pub const AI_USAGE_TOTAL_TOKENS: &str = "pi.ai.usage.total_tokens";
    /// Reported total cost.
    pub const AI_USAGE_COST: &str = "pi.ai.usage.cost";
    /// Streamed update chunk count.
    pub const AI_STREAM_CHUNK_COUNT: &str = "pi.ai.stream.chunk_count";
    /// Elapsed milliseconds to the first update chunk.
    pub const AI_STREAM_TIME_TO_FIRST_CHUNK_MS: &str = "pi.ai.stream.time_to_first_chunk_ms";
    /// Provider / transport error class.
    pub const AI_ERROR_TYPE: &str = "pi.ai.error.type";

    /// Session id.
    pub const SESSION_ID: &str = "pi.session.id";
    /// Lane name.
    pub const LANE_NAME: &str = "pi.lane.name";
    /// Durable operation id.
    pub const OPERATION_ID: &str = "pi.operation.id";
    /// Whether the invocation resumes durable work.
    pub const OPERATION_RECOVERY: &str = "pi.operation.recovery";
    /// Operation kind (`run` / `compaction` / `navigation`).
    pub const OPERATION_KIND: &str = "pi.operation.kind";
    /// Operation outcome.
    pub const OPERATION_OUTCOME: &str = "pi.operation.outcome";
    /// Stable operation error code.
    pub const ERROR_CODE: &str = "pi.error.code";
    /// Low-cardinality operation error class.
    pub const ERROR_TYPE: &str = "pi.error.type";

    /// Checkpoint purpose.
    pub const CHECKPOINT_KIND: &str = "pi.checkpoint.kind";
    /// Invocation-local turn id.
    pub const TURN_ID: &str = "pi.turn.id";
    /// Retryable step kind.
    pub const STEP_KIND: &str = "pi.step.kind";
    /// One-based durable attempt number.
    pub const STEP_ATTEMPT: &str = "pi.step.attempt";
    /// Compaction trigger.
    pub const COMPACTION_REASON: &str = "pi.compaction.reason";
    /// Attempt outcome.
    pub const STEP_OUTCOME: &str = "pi.step.outcome";

    /// Tool name.
    pub const TOOL_NAME: &str = "pi.tool.name";
    /// Tool call id.
    pub const TOOL_CALL_ID: &str = "pi.tool.call_id";
    /// Declared replay policy.
    pub const TOOL_REPLAY: &str = "pi.tool.replay";
    /// Whether this is recovery execution.
    pub const TOOL_RECOVERY: &str = "pi.tool.recovery";
    /// Whether the tool execution produced an error result.
    pub const TOOL_IS_ERROR: &str = "pi.tool.is_error";

    /// Hook name.
    pub const HOOK_NAME: &str = "pi.hook.name";
    /// Optional hook registration metadata.
    pub const HOOK_REGISTRATION_ID: &str = "pi.hook.registration_id";
    /// Handler outcome.
    pub const HOOK_OUTCOME: &str = "pi.hook.outcome";

    /// Requested delay in milliseconds.
    pub const SLEEP_DELAY_MS: &str = "pi.sleep.delay_ms";
    /// Delay outcome.
    pub const SLEEP_OUTCOME: &str = "pi.sleep.outcome";

    /// Delivered harness event type.
    pub const EVENT_TYPE: &str = "pi.event.type";

    /// Number of writes in a session transaction.
    pub const SESSION_ITEM_COUNT: &str = "pi.session.item_count";
    /// Distinct write kinds in a session transaction.
    pub const SESSION_ITEM_KINDS: &str = "pi.session.item_kinds";
    /// First committed sequence in a session transaction.
    pub const SESSION_FIRST_SEQ: &str = "pi.session.first_seq";
    /// Last committed sequence in a session transaction.
    pub const SESSION_LAST_SEQ: &str = "pi.session.last_seq";
}

/// Every value [`attribute_name::HOOK_NAME`] may take, in upstream
/// declaration order.
///
/// Mirrors `HOOK_NAMES` in `packages/agent/src/harness/telemetry.ts`.
pub const HOOK_NAMES: [&str; 11] = [
    "before_run",
    "before_drive",
    "before_run_end",
    "transform_context",
    "before_request",
    "before_payload",
    "after_response",
    "before_tool",
    "after_tool",
    "before_compaction",
    "before_navigation",
];

/// Every value [`attribute_name::EVENT_TYPE`] may take, in upstream
/// declaration order.
///
/// Mirrors `EVENT_TYPES` in `packages/agent/src/harness/telemetry.ts`. This is
/// the upstream *harness* event union; pi-rust's
/// [`AgentEvent`](crate::events::AgentEvent) covers a subset of it (the
/// run/turn/message/tool bracket events), which is enough for the spans it
/// emits today.
pub const EVENT_TYPES: [&str; 28] = [
    "run_start",
    "run_resume",
    "run_suspend",
    "operation_abort",
    "run_end",
    "fault",
    "handler_error",
    "turn_start",
    "turn_end",
    "retry_scheduled",
    "retry_start",
    "retry_end",
    "message_start",
    "message_update",
    "message_end",
    "tool_start",
    "tool_update",
    "tool_end",
    "entry_added",
    "queue_update",
    "value_update",
    "config_update",
    "compaction_start",
    "compaction_end",
    "navigation_start",
    "navigation_end",
    "lane_created",
    "usage",
];

// ---------------------------------------------------------------------------
// Schema construction helpers
// ---------------------------------------------------------------------------

/// Shorthand for the attribute map a span declares.
type Attributes = IndexMap<String, TelemetryAttributeDefinition>;

/// Shorthand for the span map a schema declares.
type Spans = IndexMap<String, TelemetrySpanDefinition>;

/// One declared attribute. `required` is `Some` only for start attributes —
/// end attributes omit the key entirely, matching the upstream JSON shape.
fn attribute(
    description: &str,
    value_type: TelemetryAttributeType,
    required: Option<bool>,
) -> TelemetryAttributeDefinition {
    TelemetryAttributeDefinition {
        description: description.to_owned(),
        value_type,
        required,
        sensitive: None,
        cardinality: None,
        values: None,
        element_values: None,
        examples: None,
    }
}

/// A start attribute every emitter of the span must supply.
fn required(description: &str, value_type: TelemetryAttributeType) -> TelemetryAttributeDefinition {
    attribute(description, value_type, Some(true))
}

/// A start attribute some emitters omit.
fn optional(description: &str, value_type: TelemetryAttributeType) -> TelemetryAttributeDefinition {
    attribute(description, value_type, Some(false))
}

/// An end attribute — captured when the span settles, never `required`.
fn end(description: &str, value_type: TelemetryAttributeType) -> TelemetryAttributeDefinition {
    attribute(description, value_type, None)
}

/// Attribute-map sugar: each entry is inserted under its own key.
trait AttributeMapExt {
    /// Insert `name -> definition` pairs in declaration order.
    fn with(
        self,
        entries: impl IntoIterator<Item = (&'static str, TelemetryAttributeDefinition)>,
    ) -> Self;
}

impl AttributeMapExt for Attributes {
    fn with(
        mut self,
        entries: impl IntoIterator<Item = (&'static str, TelemetryAttributeDefinition)>,
    ) -> Self {
        self.extend(
            entries
                .into_iter()
                .map(|(name, definition)| (name.to_owned(), definition)),
        );
        self
    }
}

/// Attribute sugar: enumerated values, allowed element values, cardinality.
trait AttributeDefExt {
    /// Declare the enumerated values of a `string` attribute.
    fn values_of(self, values: &[&str]) -> Self;
    /// Declare the allowed element values of an array attribute.
    fn elements_of(self, values: &[&str]) -> Self;
    /// Declare the expected cardinality bucket.
    fn cardinality_of(self, cardinality: TelemetryAttributeCardinality) -> Self;
}

impl AttributeDefExt for TelemetryAttributeDefinition {
    fn values_of(mut self, values: &[&str]) -> Self {
        self.values = Some(TelemetryAttributeValues::Strings(
            values.iter().map(|value| (*value).to_owned()).collect(),
        ));
        self
    }

    fn elements_of(mut self, values: &[&str]) -> Self {
        self.element_values = Some(TelemetryAttributeValues::Strings(
            values.iter().map(|value| (*value).to_owned()).collect(),
        ));
        self
    }

    fn cardinality_of(mut self, cardinality: TelemetryAttributeCardinality) -> Self {
        self.cardinality = Some(cardinality);
        self
    }
}

fn high() -> TelemetryAttributeCardinality {
    TelemetryAttributeCardinality::High
}

fn low() -> TelemetryAttributeCardinality {
    TelemetryAttributeCardinality::Low
}

/// Shorthand for a required start `string` attribute.
fn req_str(description: &str) -> TelemetryAttributeDefinition {
    required(description, TelemetryAttributeType::String)
}

/// Shorthand for an optional start `string` attribute.
fn opt_str(description: &str) -> TelemetryAttributeDefinition {
    optional(description, TelemetryAttributeType::String)
}

/// Shorthand for a required start `number` attribute.
fn req_num(description: &str) -> TelemetryAttributeDefinition {
    required(description, TelemetryAttributeType::Number)
}

/// Shorthand for a required start `boolean` attribute.
fn req_bool(description: &str) -> TelemetryAttributeDefinition {
    required(description, TelemetryAttributeType::Boolean)
}

/// Shorthand for an optional start `boolean` attribute.
fn opt_bool(description: &str) -> TelemetryAttributeDefinition {
    optional(description, TelemetryAttributeType::Boolean)
}

/// Shorthand for an end `string` attribute.
fn end_str(description: &str) -> TelemetryAttributeDefinition {
    end(description, TelemetryAttributeType::String)
}

/// Shorthand for an end `number` attribute.
fn end_num(description: &str) -> TelemetryAttributeDefinition {
    end(description, TelemetryAttributeType::Number)
}

/// Shorthand for an end `boolean` attribute.
fn end_bool(description: &str) -> TelemetryAttributeDefinition {
    end(description, TelemetryAttributeType::Boolean)
}

/// The `operationStartAttributes` shared by the three admitted-operation spans
/// (`run`, `compaction`, `navigation`).
///
/// Mirrors the `operationStartAttributes` literal upstream.
fn operation_start_attributes() -> Attributes {
    Attributes::new().with([
        (
            attribute_name::SESSION_ID,
            req_str("Session id").cardinality_of(high()),
        ),
        (
            attribute_name::LANE_NAME,
            req_str("Lane name").cardinality_of(high()),
        ),
        (
            attribute_name::OPERATION_ID,
            req_str("Durable operation id").cardinality_of(high()),
        ),
        (
            attribute_name::OPERATION_RECOVERY,
            req_bool("Whether this invocation resumes durable work"),
        ),
    ])
}

/// The `operationErrorAttributes` shared by the admitted-operation spans.
fn operation_error_attributes() -> Attributes {
    Attributes::new().with([
        (
            attribute_name::ERROR_CODE,
            end_str("Stable operation error code").cardinality_of(low()),
        ),
        (
            attribute_name::ERROR_TYPE,
            end_str("Low-cardinality operation error class").cardinality_of(low()),
        ),
    ])
}

/// Assemble one admitted-operation span: the shared start attributes plus the
/// span's own `pi.operation.kind`, and the shared end attributes plus the
/// span's own `pi.operation.outcome`.
fn operation_span(
    description: &str,
    kind: &str,
    outcomes: &[&str],
    error_when: &str,
) -> TelemetrySpanDefinition {
    let mut start_attributes = operation_start_attributes();
    start_attributes.extend([(
        attribute_name::OPERATION_KIND.to_owned(),
        req_str(match kind {
            "run" => "Run operation kind",
            "compaction" => "Compaction operation kind",
            _ => "Navigation operation kind",
        })
        .values_of(&[kind]),
    )]);
    let mut end_attributes = Attributes::new().with([(
        attribute_name::OPERATION_OUTCOME,
        end_str(match kind {
            "run" => "Run invocation outcome",
            "compaction" => "Compaction invocation outcome",
            _ => "Navigation invocation outcome",
        })
        .values_of(outcomes),
    )]);
    end_attributes.extend(operation_error_attributes());
    TelemetrySpanDefinition {
        description: description.to_owned(),
        parents: TelemetryParentDefinition::RootOrExternal,
        start_attributes,
        end_attributes,
        events: None,
        status: TelemetryStatusRule {
            default: TelemetryStatusDefault::Ok,
            error_when: error_when.to_owned(),
        },
    }
}

/// Parent definition for a span that may only nest under the named spans.
fn parents(names: &[&str]) -> TelemetryParentDefinition {
    TelemetryParentDefinition::Spans {
        spans: names.iter().map(|name| (*name).to_owned()).collect(),
    }
}

// ---------------------------------------------------------------------------
// The schemas
// ---------------------------------------------------------------------------

/// Telemetry schema for agent-owned provider requests.
///
/// Mirrors `AI_TELEMETRY_SCHEMA` in
/// `packages/agent/src/harness/telemetry.ts`.
pub static AI_TELEMETRY_SCHEMA: std::sync::LazyLock<TelemetrySchemaDefinition> =
    std::sync::LazyLock::new(|| {
        define_telemetry_schema(TelemetrySchemaDefinition {
            version: 1,
            spans: Spans::from([(
                span_name::AI_REQUEST.to_owned(),
                TelemetrySpanDefinition {
                    description: "One logical request to an AI provider".to_owned(),
                    parents: TelemetryParentDefinition::Any,
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::AI_OPERATION,
                            req_str("Logical provider operation").values_of(&[
                                "stream",
                                "fetch_deferred",
                                "cancel_deferred",
                                "generate_images",
                            ]),
                        ),
                        (attribute_name::AI_PROVIDER, req_str("Selected provider id")),
                        (attribute_name::AI_MODEL, req_str("Requested model id")),
                        (attribute_name::AI_API, req_str("Provider API id")),
                        (
                            attribute_name::AI_STREAMING,
                            req_bool("Whether this operation returns a stream"),
                        ),
                        (
                            attribute_name::AI_DEFERRED,
                            opt_bool(
                                "Whether the operation requests or participates in deferred \
                                 execution",
                            ),
                        ),
                    ]),
                    end_attributes: Attributes::new().with([
                        (
                            attribute_name::AI_RESPONSE_MODEL,
                            end_str("Concrete response model"),
                        ),
                        (
                            attribute_name::AI_RESPONSE_ID,
                            end_str("Provider response id").cardinality_of(high()),
                        ),
                        (
                            attribute_name::AI_RESPONSE_STOP_REASON,
                            end_str("Normalized terminal response reason").values_of(&[
                                "stop", "length", "tool_use", "error", "aborted", "deferred",
                            ]),
                        ),
                        (
                            attribute_name::AI_HTTP_STATUS_CODE,
                            end_num("Final HTTP status"),
                        ),
                        (
                            attribute_name::AI_USAGE_INPUT_TOKENS,
                            end_num("Reported input tokens"),
                        ),
                        (
                            attribute_name::AI_USAGE_OUTPUT_TOKENS,
                            end_num("Reported output tokens"),
                        ),
                        (
                            attribute_name::AI_USAGE_CACHE_READ_TOKENS,
                            end_num("Reported cache-read tokens"),
                        ),
                        (
                            attribute_name::AI_USAGE_CACHE_WRITE_TOKENS,
                            end_num("Reported cache-write tokens"),
                        ),
                        (
                            attribute_name::AI_USAGE_REASONING_TOKENS,
                            end_num("Reported reasoning tokens"),
                        ),
                        (
                            attribute_name::AI_USAGE_TOTAL_TOKENS,
                            end_num("Reported total tokens"),
                        ),
                        (
                            attribute_name::AI_USAGE_COST,
                            end_num("Reported total cost"),
                        ),
                        (
                            attribute_name::AI_STREAM_CHUNK_COUNT,
                            end_num("Streamed update chunk count"),
                        ),
                        (
                            attribute_name::AI_STREAM_TIME_TO_FIRST_CHUNK_MS,
                            end_num("Elapsed milliseconds to first update chunk"),
                        ),
                        (
                            attribute_name::AI_ERROR_TYPE,
                            end_str("Provider or transport error class").cardinality_of(low()),
                        ),
                    ]),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "The operation throws or returns an error result".to_owned(),
                    },
                },
            )]),
        })
    });
/// Telemetry schema for the harness spans.
///
/// Mirrors `HARNESS_TELEMETRY_SCHEMA` in
/// `packages/agent/src/harness/telemetry.ts`.
pub static HARNESS_TELEMETRY_SCHEMA: std::sync::LazyLock<TelemetrySchemaDefinition> =
    std::sync::LazyLock::new(|| {
        let mut spans = Spans::new();
        spans.extend([
            (
                span_name::HARNESS_RUN.to_owned(),
                operation_span(
                    "One admitted in-process run invocation",
                    "run",
                    &["completed", "aborted", "failed", "suspended"],
                    "The run fails or throws",
                ),
            ),
            (
                span_name::HARNESS_COMPACTION.to_owned(),
                operation_span(
                    "One admitted in-process manual compaction invocation",
                    "compaction",
                    &["completed", "declined", "aborted", "failed"],
                    "The compaction fails or throws",
                ),
            ),
            (
                span_name::HARNESS_NAVIGATION.to_owned(),
                operation_span(
                    "One admitted in-process navigation invocation",
                    "navigation",
                    &["completed", "declined", "aborted", "failed"],
                    "The navigation fails or throws",
                ),
            ),
        ]);
        spans.extend([
            (
                span_name::HARNESS_CHECKPOINT.to_owned(),
                TelemetrySpanDefinition {
                    description: "One run checkpoint".to_owned(),
                    parents: parents(&[span_name::HARNESS_RUN]),
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::LANE_NAME,
                            req_str("Lane name").cardinality_of(high()),
                        ),
                        (
                            attribute_name::OPERATION_ID,
                            req_str("Durable operation id").cardinality_of(high()),
                        ),
                        (
                            attribute_name::CHECKPOINT_KIND,
                            req_str("Checkpoint purpose").values_of(&["normal", "abort_reconcile"]),
                        ),
                    ]),
                    end_attributes: Attributes::new(),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "Checkpoint work throws".to_owned(),
                    },
                },
            ),
            (
                span_name::HARNESS_TURN.to_owned(),
                TelemetrySpanDefinition {
                    description: "One assistant response and its tool batch".to_owned(),
                    parents: parents(&[span_name::HARNESS_RUN]),
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::LANE_NAME,
                            req_str("Lane name").cardinality_of(high()),
                        ),
                        (
                            attribute_name::OPERATION_ID,
                            req_str("Durable operation id").cardinality_of(high()),
                        ),
                        (
                            attribute_name::TURN_ID,
                            req_str("Invocation-local turn id").cardinality_of(high()),
                        ),
                    ]),
                    end_attributes: Attributes::new(),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "Turn work throws".to_owned(),
                    },
                },
            ),
            (
                span_name::HARNESS_STEP.to_owned(),
                TelemetrySpanDefinition {
                    description: "One durable retry attempt".to_owned(),
                    parents: parents(&[
                        span_name::HARNESS_TURN,
                        span_name::HARNESS_CHECKPOINT,
                        span_name::HARNESS_COMPACTION,
                        span_name::HARNESS_NAVIGATION,
                    ]),
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::LANE_NAME,
                            req_str("Lane name").cardinality_of(high()),
                        ),
                        (
                            attribute_name::OPERATION_ID,
                            req_str("Durable operation id").cardinality_of(high()),
                        ),
                        (
                            attribute_name::STEP_KIND,
                            req_str("Retryable step kind").values_of(&[
                                "assistant",
                                "compaction",
                                "branch_summary",
                            ]),
                        ),
                        (
                            attribute_name::STEP_ATTEMPT,
                            req_num("One-based durable attempt number"),
                        ),
                        (
                            attribute_name::COMPACTION_REASON,
                            opt_str("Compaction trigger").values_of(&[
                                "manual",
                                "threshold",
                                "overflow",
                            ]),
                        ),
                    ]),
                    end_attributes: Attributes::new().with([(
                        attribute_name::STEP_OUTCOME,
                        end_str("Attempt outcome").values_of(&[
                            "succeeded",
                            "retry",
                            "failed",
                            "aborted",
                            "deferred",
                            "overflow",
                        ]),
                    )]),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "The attempt retries, fails, or throws".to_owned(),
                    },
                },
            ),
            (
                span_name::HARNESS_TOOL.to_owned(),
                TelemetrySpanDefinition {
                    description: "One raw phase-2 tool execution".to_owned(),
                    parents: parents(&[span_name::HARNESS_TURN, span_name::HARNESS_RUN]),
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::LANE_NAME,
                            req_str("Lane name").cardinality_of(high()),
                        ),
                        (
                            attribute_name::OPERATION_ID,
                            req_str("Durable operation id").cardinality_of(high()),
                        ),
                        (
                            attribute_name::TURN_ID,
                            opt_str("Invocation-local live turn id").cardinality_of(high()),
                        ),
                        (attribute_name::TOOL_NAME, req_str("Tool name")),
                        (
                            attribute_name::TOOL_CALL_ID,
                            req_str("Tool call id").cardinality_of(high()),
                        ),
                        (
                            attribute_name::TOOL_REPLAY,
                            req_str("Declared replay policy").values_of(&["never", "safe"]),
                        ),
                        (
                            attribute_name::TOOL_RECOVERY,
                            req_bool("Whether this is recovery execution"),
                        ),
                    ]),
                    end_attributes: Attributes::new().with([(
                        attribute_name::TOOL_IS_ERROR,
                        end_bool("Whether raw phase-2 execution returned an error"),
                    )]),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "Raw phase-2 execution returns an error".to_owned(),
                    },
                },
            ),
            (
                span_name::HARNESS_HOOK.to_owned(),
                TelemetrySpanDefinition {
                    description: "One registered hook handler invocation".to_owned(),
                    parents: TelemetryParentDefinition::Any,
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::LANE_NAME,
                            req_str("Lane name").cardinality_of(high()),
                        ),
                        (
                            attribute_name::OPERATION_ID,
                            opt_str("Durable operation id when accepted").cardinality_of(high()),
                        ),
                        (
                            attribute_name::HOOK_NAME,
                            req_str("Hook name").values_of(&HOOK_NAMES),
                        ),
                        (
                            attribute_name::HOOK_REGISTRATION_ID,
                            opt_str("Optional hook registration metadata"),
                        ),
                    ]),
                    end_attributes: Attributes::new().with([(
                        attribute_name::HOOK_OUTCOME,
                        end_str("Handler outcome").values_of(&[
                            "completed",
                            "skipped",
                            "blocked",
                            "failed",
                        ]),
                    )]),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "The handler throws".to_owned(),
                    },
                },
            ),
            (
                span_name::HARNESS_SLEEP.to_owned(),
                TelemetrySpanDefinition {
                    description: "One retry delay".to_owned(),
                    parents: parents(&[
                        span_name::HARNESS_RUN,
                        span_name::HARNESS_COMPACTION,
                        span_name::HARNESS_NAVIGATION,
                        span_name::HARNESS_TURN,
                        span_name::HARNESS_CHECKPOINT,
                    ]),
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::OPERATION_ID,
                            req_str("Durable operation id").cardinality_of(high()),
                        ),
                        (
                            attribute_name::SLEEP_DELAY_MS,
                            req_num("Requested delay in milliseconds"),
                        ),
                    ]),
                    end_attributes: Attributes::new().with([(
                        attribute_name::SLEEP_OUTCOME,
                        end_str("Delay outcome").values_of(&["elapsed", "aborted"]),
                    )]),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "Sleep work throws".to_owned(),
                    },
                },
            ),
            (
                span_name::HARNESS_EVENT_HANDLER.to_owned(),
                TelemetrySpanDefinition {
                    description: "One passive event listener invocation".to_owned(),
                    parents: TelemetryParentDefinition::Any,
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::EVENT_TYPE,
                            req_str("Delivered harness event type")
                                .cardinality_of(low())
                                .values_of(&EVENT_TYPES),
                        ),
                        (
                            attribute_name::LANE_NAME,
                            opt_str("Lane name for lane-scoped events").cardinality_of(high()),
                        ),
                    ]),
                    end_attributes: Attributes::new(),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "The listener throws".to_owned(),
                    },
                },
            ),
            (
                span_name::SESSION_WRITE.to_owned(),
                TelemetrySpanDefinition {
                    description: "One committed session transaction".to_owned(),
                    parents: TelemetryParentDefinition::Any,
                    start_attributes: Attributes::new().with([
                        (
                            attribute_name::SESSION_ID,
                            req_str("Session id").cardinality_of(high()),
                        ),
                        (
                            attribute_name::LANE_NAME,
                            opt_str("Lane name when supplied by the caller").cardinality_of(high()),
                        ),
                        (
                            attribute_name::OPERATION_ID,
                            opt_str("Durable operation id when supplied by the caller")
                                .cardinality_of(high()),
                        ),
                        (
                            attribute_name::SESSION_ITEM_COUNT,
                            req_num("Number of writes in the transaction"),
                        ),
                        (
                            attribute_name::SESSION_ITEM_KINDS,
                            required(
                                "Distinct write kinds in the transaction",
                                TelemetryAttributeType::StringArray,
                            )
                            .elements_of(&["entry", "usage", "value", "list"]),
                        ),
                    ]),
                    end_attributes: Attributes::new().with([
                        (
                            attribute_name::SESSION_FIRST_SEQ,
                            end_num("First committed sequence in the transaction"),
                        ),
                        (
                            attribute_name::SESSION_LAST_SEQ,
                            end_num("Last committed sequence in the transaction"),
                        ),
                    ]),
                    events: None,
                    status: TelemetryStatusRule {
                        default: TelemetryStatusDefault::Ok,
                        error_when: "Storage rejects the transaction".to_owned(),
                    },
                },
            ),
        ]);
        define_telemetry_schema(TelemetrySchemaDefinition { version: 1, spans })
    });

/// The combined span vocabulary an agent exporter validates against, in
/// upstream order (AI spans first).
///
/// Mirrors `AGENT_TELEMETRY_SCHEMAS`.
pub fn agent_telemetry_schemas() -> Vec<&'static TelemetrySchemaDefinition> {
    vec![&*AI_TELEMETRY_SCHEMA, &*HARNESS_TELEMETRY_SCHEMA]
}

// ---------------------------------------------------------------------------
// Runtime helpers
// ---------------------------------------------------------------------------

/// Stable string form of [`Api`], used for the `pi.ai.api` attribute.
pub fn api_name(api: Api) -> &'static str {
    match api {
        Api::OpenAiChatCompletions => "openai_chat_completions",
        Api::OpenAiResponses => "openai_responses",
        Api::AzureOpenAiResponses => "azure_openai_responses",
        Api::AnthropicMessages => "anthropic_messages",
        Api::GoogleGenerativeAi => "google_generative_ai",
        Api::BedrockConverse => "bedrock_converse",
        Api::CohereV2 => "cohere_v2",
        Api::GoogleVertex => "google_vertex",
        Api::OpenAiCodexResponses => "openai_codex_responses",
        Api::PiMessages => "pi_messages",
        Api::MistralConversations => "mistral_conversations",
        Api::Faux => "faux",
    }
}

/// Stable string form of [`StopReason`], used for `pi.ai.response.stop_reason`.
///
/// Five of the six upstream values map one-to-one. Two differences:
///
/// * [`StopReason::Empty`] — an assistant message the loop assembled with no
///   content at all — has no upstream counterpart. It records as `empty`,
///   which is outside the declared vocabulary; an exporter validating strictly
///   should treat it as a Rust-only extension.
/// * upstream's `deferred` has no Rust counterpart, because the deferred /
///   fetch-deferred provider operations are not implemented yet.
pub fn stop_reason_name(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Stop => "stop",
        StopReason::ToolUse => "tool_use",
        StopReason::MaxTokens => "length",
        StopReason::Aborted => "aborted",
        StopReason::Error => "error",
        StopReason::Empty => "empty",
    }
}

/// Error class recorded on `pi.ai.error.type` and in the span status.
pub fn agent_error_type(error: &AgentError) -> &'static str {
    match error {
        AgentError::Stream(_) => "stream",
        AgentError::Tool { .. } => "tool",
        AgentError::Provider(_) => "provider",
        AgentError::InvalidState(_) => "invalid_state",
    }
}

/// End attributes for a completed `pi.ai.request` span.
pub fn response_attributes(message: &AssistantMessage) -> SpanAttributes {
    let mut attributes = SpanAttributes::new();
    attributes.insert(
        attribute_name::AI_RESPONSE_MODEL.to_owned(),
        message.model.clone().into(),
    );
    attributes.insert(
        attribute_name::AI_RESPONSE_STOP_REASON.to_owned(),
        stop_reason_name(message.stop_reason).into(),
    );
    attributes.insert(
        attribute_name::AI_USAGE_INPUT_TOKENS.to_owned(),
        message.usage.input.into(),
    );
    attributes.insert(
        attribute_name::AI_USAGE_OUTPUT_TOKENS.to_owned(),
        message.usage.output.into(),
    );
    attributes.insert(
        attribute_name::AI_USAGE_CACHE_READ_TOKENS.to_owned(),
        message.usage.cache_read.into(),
    );
    attributes.insert(
        attribute_name::AI_USAGE_CACHE_WRITE_TOKENS.to_owned(),
        message.usage.cache_write.into(),
    );
    attributes.insert(
        attribute_name::AI_USAGE_TOTAL_TOKENS.to_owned(),
        message.usage.total.into(),
    );
    attributes
}

/// End attributes for a failed provider request. The span status itself is
/// set by the automatic `Err` handling in `start_span_with`.
pub fn request_error_attributes(error: &AgentError) -> SpanAttributes {
    let mut attributes = SpanAttributes::new();
    attributes.insert(
        attribute_name::AI_ERROR_TYPE.to_owned(),
        agent_error_type(error).into(),
    );
    attributes
}

/// End attributes for a tool execution.
pub fn tool_attributes(result: &ToolResult) -> SpanAttributes {
    let mut attributes = SpanAttributes::new();
    attributes.insert(
        attribute_name::TOOL_IS_ERROR.to_owned(),
        result.is_error.into(),
    );
    attributes
}

/// End attributes for a `pi.harness.sleep` span.
pub fn sleep_attributes(elapsed: bool) -> SpanAttributes {
    let mut attributes = SpanAttributes::new();
    attributes.insert(
        attribute_name::SLEEP_OUTCOME.to_owned(),
        if elapsed { "elapsed" } else { "aborted" }.into(),
    );
    attributes
}

/// End attributes for a `pi.harness.hook` span.
///
/// Upstream's outcome vocabulary distinguishes a handler that *ran* from one
/// that was never registered. pi-rust's hook adapter returns the loop's
/// default when nothing is registered, so the loop reports `skipped` for the
/// points that are optional (`before_run` / `transform_context` /
/// `before_tool` / `after_tool`) and `completed` for the ones it always runs.
pub fn hook_attributes(outcome: &'static str) -> SpanAttributes {
    let mut attributes = SpanAttributes::new();
    attributes.insert(attribute_name::HOOK_OUTCOME.to_owned(), outcome.into());
    attributes
}

impl IntoTelemetryError for AgentError {
    fn telemetry_error(&self) -> SpanError {
        SpanError::new(agent_error_type(self), self.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(schema: &'static TelemetrySchemaDefinition, name: &str) -> TelemetrySpanDefinition {
        schema
            .spans
            .get(name)
            .unwrap_or_else(|| panic!("`{name}` must be declared"))
            .clone()
    }

    #[test]
    fn both_schemas_are_version_one_and_cover_every_upstream_span() {
        assert_eq!(AI_TELEMETRY_SCHEMA.version, 1);
        assert_eq!(HARNESS_TELEMETRY_SCHEMA.version, 1);
        assert_eq!(AI_TELEMETRY_SCHEMA.spans.len(), 1);
        assert_eq!(HARNESS_TELEMETRY_SCHEMA.spans.len(), 11);
        // Declaration order matches the upstream literal.
        assert_eq!(
            HARNESS_TELEMETRY_SCHEMA.spans.keys().collect::<Vec<_>>(),
            vec![
                span_name::HARNESS_RUN,
                span_name::HARNESS_COMPACTION,
                span_name::HARNESS_NAVIGATION,
                span_name::HARNESS_CHECKPOINT,
                span_name::HARNESS_TURN,
                span_name::HARNESS_STEP,
                span_name::HARNESS_TOOL,
                span_name::HARNESS_HOOK,
                span_name::HARNESS_SLEEP,
                span_name::HARNESS_EVENT_HANDLER,
                span_name::SESSION_WRITE,
            ]
        );
    }

    #[test]
    fn parent_relationships_match_the_upstream_literal() {
        assert_eq!(
            span(&AI_TELEMETRY_SCHEMA, span_name::AI_REQUEST).parents,
            TelemetryParentDefinition::Any
        );
        let harness = &*HARNESS_TELEMETRY_SCHEMA;
        for name in [
            span_name::HARNESS_RUN,
            span_name::HARNESS_COMPACTION,
            span_name::HARNESS_NAVIGATION,
        ] {
            assert_eq!(
                span(harness, name).parents,
                TelemetryParentDefinition::RootOrExternal,
                "`{name}` is a root span"
            );
        }
        for name in [
            span_name::HARNESS_CHECKPOINT,
            span_name::HARNESS_TURN,
            span_name::HARNESS_TOOL,
            span_name::HARNESS_SLEEP,
        ] {
            assert!(
                matches!(
                    span(harness, name).parents,
                    TelemetryParentDefinition::Spans { .. }
                ),
                "`{name}` must name its allowed parents"
            );
        }
        for name in [
            span_name::HARNESS_HOOK,
            span_name::HARNESS_EVENT_HANDLER,
            span_name::SESSION_WRITE,
        ] {
            assert_eq!(
                span(harness, name).parents,
                TelemetryParentDefinition::Any,
                "`{name}` accepts any parent"
            );
        }
        // Every named parent must itself be a declared span.
        for (_, definition) in harness.spans.iter() {
            if let TelemetryParentDefinition::Spans { spans } = &definition.parents {
                for parent in spans {
                    assert!(
                        harness.spans.contains_key(parent),
                        "`{parent}` is referenced as a parent but never declared"
                    );
                }
            }
        }
    }

    #[test]
    fn end_attributes_never_declare_required() {
        for schema in agent_telemetry_schemas() {
            for (name, definition) in schema.spans.iter() {
                for (attribute, spec) in definition.end_attributes.iter() {
                    assert!(
                        spec.required.is_none(),
                        "`{name}` end attribute `{attribute}` must omit `required`"
                    );
                }
            }
        }
    }

    #[test]
    fn enumerated_values_match_the_upstream_vocabularies() {
        let harness = &*HARNESS_TELEMETRY_SCHEMA;
        let values = |name: &str, attribute: &str| -> Vec<String> {
            let Some(TelemetryAttributeValues::Strings(values)) = harness
                .spans
                .get(name)
                .and_then(|span| span.start_attributes.get(attribute))
                .and_then(|definition| definition.values.as_ref())
            else {
                panic!("`{name}` must declare values for `{attribute}`");
            };
            values.clone()
        };
        assert_eq!(
            values(span_name::HARNESS_RUN, attribute_name::OPERATION_KIND),
            ["run"]
        );
        assert_eq!(
            values(
                span_name::HARNESS_COMPACTION,
                attribute_name::OPERATION_KIND
            ),
            ["compaction"]
        );
        assert_eq!(
            values(
                span_name::HARNESS_NAVIGATION,
                attribute_name::OPERATION_KIND
            ),
            ["navigation"]
        );
        assert_eq!(
            values(
                span_name::HARNESS_CHECKPOINT,
                attribute_name::CHECKPOINT_KIND
            ),
            ["normal", "abort_reconcile"]
        );
        assert_eq!(
            values(span_name::HARNESS_STEP, attribute_name::STEP_KIND),
            ["assistant", "compaction", "branch_summary"]
        );
        assert_eq!(
            values(span_name::HARNESS_STEP, attribute_name::COMPACTION_REASON),
            ["manual", "threshold", "overflow"]
        );
        assert_eq!(
            values(span_name::HARNESS_TOOL, attribute_name::TOOL_REPLAY),
            ["never", "safe"]
        );
        assert_eq!(
            values(span_name::HARNESS_HOOK, attribute_name::HOOK_NAME),
            HOOK_NAMES
        );
        assert_eq!(
            values(span_name::HARNESS_EVENT_HANDLER, attribute_name::EVENT_TYPE),
            EVENT_TYPES
        );
        let Some(TelemetryAttributeValues::Strings(kinds)) = harness
            .spans
            .get(span_name::SESSION_WRITE)
            .and_then(|span| {
                span.start_attributes
                    .get(attribute_name::SESSION_ITEM_KINDS)
            })
            .and_then(|definition| definition.element_values.as_ref())
        else {
            panic!("`pi.session.write` must declare element values for the write kinds");
        };
        assert_eq!(kinds, &["entry", "usage", "value", "list"]);
    }

    #[test]
    fn error_when_wording_matches_the_upstream_literal() {
        let expected = [
            (span_name::HARNESS_RUN, "The run fails or throws"),
            (
                span_name::HARNESS_COMPACTION,
                "The compaction fails or throws",
            ),
            (
                span_name::HARNESS_NAVIGATION,
                "The navigation fails or throws",
            ),
            (span_name::HARNESS_CHECKPOINT, "Checkpoint work throws"),
            (span_name::HARNESS_TURN, "Turn work throws"),
            (
                span_name::HARNESS_STEP,
                "The attempt retries, fails, or throws",
            ),
            (
                span_name::HARNESS_TOOL,
                "Raw phase-2 execution returns an error",
            ),
            (span_name::HARNESS_HOOK, "The handler throws"),
            (span_name::HARNESS_SLEEP, "Sleep work throws"),
            (span_name::HARNESS_EVENT_HANDLER, "The listener throws"),
            (span_name::SESSION_WRITE, "Storage rejects the transaction"),
        ];
        for (name, wording) in expected {
            assert_eq!(
                span(&HARNESS_TELEMETRY_SCHEMA, name).status.error_when,
                wording
            );
        }
        assert_eq!(
            span(&AI_TELEMETRY_SCHEMA, span_name::AI_REQUEST)
                .status
                .error_when,
            "The operation throws or returns an error result"
        );
    }

    #[test]
    fn the_schema_serializes_to_the_upstream_json_shape() {
        let json = serde_json::to_value(&*HARNESS_TELEMETRY_SCHEMA).expect("schema serializes");
        assert_eq!(json["version"], 1);
        let tool = &json["spans"][span_name::HARNESS_TOOL];
        assert_eq!(tool["parents"]["kind"], "spans");
        assert_eq!(
            tool["parents"]["spans"],
            serde_json::json!([span_name::HARNESS_TURN, span_name::HARNESS_RUN])
        );
        assert_eq!(
            tool["startAttributes"][attribute_name::TOOL_REPLAY]["values"],
            serde_json::json!(["never", "safe"])
        );
        assert_eq!(
            tool["startAttributes"][attribute_name::TOOL_CALL_ID]["cardinality"],
            "high"
        );
        assert!(tool["endAttributes"][attribute_name::TOOL_IS_ERROR]
            .get("required")
            .is_none());
        assert_eq!(tool["status"]["default"], "ok");
    }
}
