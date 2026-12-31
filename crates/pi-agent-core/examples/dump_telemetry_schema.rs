//! Print the agent telemetry schemas as JSON.
//!
//! `scripts/telemetry_schema_parity.py` runs this and diffs the output
//! against the schema literal in
//! `packages/agent/src/harness/telemetry.ts`, so the two language ports
//! cannot drift apart silently.
//!
//! ```sh
//! cargo run -q -p pi-agent-core --example dump_telemetry_schema
//! ```

use pi_agent_core::telemetry::{agent_telemetry_schemas, EVENT_TYPES, HOOK_NAMES};

fn main() {
    let payload = serde_json::json!({
        "schemas": agent_telemetry_schemas(),
        "hookNames": HOOK_NAMES,
        "eventTypes": EVENT_TYPES,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&payload).expect("schema serializes")
    );
}
