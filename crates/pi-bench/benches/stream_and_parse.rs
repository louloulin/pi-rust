//! Hot paths on the streaming side of a provider turn: SSE frame parsing,
//! streaming-JSON repair, and retry backoff arithmetic.

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use futures::stream::{self, StreamExt};
use pi_ai::providers::openai::parse_sse;
use pi_ai::retry::{apply_retry_jitter, provider_retry_backoff_ms};
use pi_ai::StreamError;
use pi_ai::{parse_streaming_json, parse_value_with_repair};
use pi_bench::sse_fixture;

/// Drive the SSE parser to completion and count the events it yields.
///
/// The parser is a `Stream`, so the benchmark has to pull it rather than
/// call a synchronous entry point. `futures::executor::block_on` keeps this
/// free of a tokio runtime; the parse itself never awaits I/O.
fn drain_sse(body: &str) -> usize {
    let chunks: Vec<Result<bytes::Bytes, StreamError>> = body
        .as_bytes()
        .chunks(64)
        .map(|chunk| Ok(bytes::Bytes::copy_from_slice(chunk)))
        .collect();
    let source = stream::iter(chunks);
    let mut events = parse_sse(source, "bench-model".into());
    futures::executor::block_on(async move {
        let mut count = 0usize;
        while let Some(item) = events.next().await {
            item.expect("fixture is well-formed");
            count += 1;
        }
        count
    })
}

fn bench_stream_and_parse(criterion: &mut Criterion) {
    let body = sse_fixture();
    let mut group = criterion.benchmark_group("pi-ai/sse");
    group.throughput(Throughput::Bytes(body.len() as u64));
    group.bench_function("parse_400_deltas", |bencher| {
        bencher.iter(|| drain_sse(&body));
    });
    group.finish();

    let partial = r#"{"name":"read","input":{"path":"/tmp/very/long/path/that/is/still"#;
    let mut group = criterion.benchmark_group("pi-ai/json");
    group.bench_function("parse_streaming_json_partial", |bencher| {
        bencher.iter(|| parse_streaming_json(Some(partial)));
    });
    // `repair_json` rescues *string-literal* damage, not structural
    // truncation: this fixture carries a raw newline inside a string, which
    // strict serde_json rejects. A trailing comma or an unclosed brace is
    // deliberately not used here — neither is repairable.
    let damaged = "{\"text\":\"line1\nline2\",\"n\":1}";
    group.bench_function("parse_value_with_repair_control_char", |bencher| {
        bencher.iter(|| {
            let repaired = parse_value_with_repair(damaged).expect("repair escapes the newline");
            debug_assert!(repaired.is_object());
            repaired
        });
    });
    group.finish();

    let mut group = criterion.benchmark_group("pi-ai/retry");
    group.bench_function("backoff_schedule", |bencher| {
        bencher.iter(|| {
            let mut total = 0u64;
            for retry in 0..8u32 {
                total = total.wrapping_add(provider_retry_backoff_ms(retry));
                total = total.wrapping_add(apply_retry_jitter(total, 0.25));
            }
            total
        });
    });
    group.finish();
}

criterion_group!(benches, bench_stream_and_parse);
criterion_main!(benches);
