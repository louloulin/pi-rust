//! Fixtures and helpers shared by the `pi-bench` benches.
//!
//! The benchmarks live in `benches/`; this crate exists only because a Cargo
//! bench target has to belong to a package. Nothing here is product code.

#![forbid(unsafe_code)]

/// A realistic OpenAI-style SSE body: 400 small deltas plus a final usage block.
///
/// Sized to the shape a real turn produces rather than to a round number: the
/// point of the benchmark is the per-event parse cost, and a two-event fixture
/// would measure the loop overhead instead.
pub fn sse_fixture() -> String {
    let mut body = String::new();
    for index in 0..400 {
        body.push_str(&format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"chunk {index} \"}}}}]}}\n\n"
        ));
    }
    body.push_str(
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1024,\"completion_tokens\":2048}}\n\n",
    );
    body.push_str("data: [DONE]\n\n");
    body
}

/// A JSONL session transcript holding `turns` free-form extension entries.
///
/// Uses the `extension` entry shape rather than full user/assistant messages
/// so the fixture stays valid as the message schema grows; what the benchmark
/// measures is per-line parse + SQLite append throughput, which is entry-shape
/// independent. The first line is the session header the reader requires.
pub fn session_jsonl_fixture(turns: usize) -> String {
    let mut body = String::from(
        "{\"type\":\"header\",\"id\":\"bench\",\"created_at\":\"2026-10-12T00:00:00Z\",\"version\":\"0.1.0\"}\n",
    );
    for turn in 0..turns {
        body.push_str(&format!(
            "{{\"type\":\"extension\",\"extension\":\"bench\",\"kind\":\"turn\",\"payload\":{{\"index\":{turn},\"text\":\"question {turn}\"}}}}\n"
        ));
    }
    body
}
