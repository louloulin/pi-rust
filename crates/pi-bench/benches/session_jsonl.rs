//! Session transcript I/O: JSONL -> SQLite migration and SQLite -> JSONL
//! rendering over the same 200-turn fixture the latency report uses.

use std::path::PathBuf;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use pi_bench::session_jsonl_fixture;
use pi_session::{migrate_jsonl, render_jsonl, SessionReader};

const TURNS: usize = 200;

/// A scratch directory that removes itself when the benchmark ends.
///
/// Criterion keeps every `iter` closure's temporary paths alive until the
/// process exits, so the directory is created once per benchmark and reused.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("pi-bench-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bench_session_jsonl(criterion: &mut Criterion) {
    let scratch = Scratch::new("session");
    let jsonl = session_jsonl_fixture(TURNS);
    let source = scratch.path("session.jsonl");
    std::fs::write(&source, &jsonl).expect("write fixture");

    // One migrated DB is the read-side fixture; rendering it is a pure read.
    let fixture_db = scratch.path("fixture.sqlite");
    migrate_jsonl(&source, &fixture_db).expect("seed db");
    let reader = SessionReader::open(&fixture_db).expect("open seeded db");

    let mut group = criterion.benchmark_group("pi-session/jsonl");
    group.throughput(Throughput::Bytes(jsonl.len() as u64));

    let destination = scratch.path("migrated.sqlite");
    group.bench_function("migrate_200_turns", |bencher| {
        bencher.iter(|| {
            migrate_jsonl(&source, &destination).expect("migrate");
        });
    });

    group.bench_function("render_200_turns", |bencher| {
        bencher.iter(|| {
            let rendered = render_jsonl(&reader, "bench").expect("render");
            debug_assert!(rendered.contains("\"type\":\"header\""));
            rendered
        });
    });

    group.finish();
}

criterion_group!(benches, bench_session_jsonl);
criterion_main!(benches);
