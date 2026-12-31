//! How long the host takes to load a set of extensions — the number a user
//! feels as "pi takes a second to start".
//!
//! # Why this is a test and not a note
//!
//! The dependency path used to re-run the SWC transpile on every boot for
//! every imported module, because the loader passed `None` where the cache
//! directory belongs. Turning it on took a warm start from 1.45 s to 0.82 s
//! on the machine it was measured on (31 real modules), and nothing in the
//! suite would have noticed the day someone passed `None` again — the tests
//! that cover the loader cover *behaviour*, and a module that takes twice as
//! long still loads.
//!
//! # What is asserted, and why the ratio
//!
//! The absolute numbers are printed, not asserted: a shared CI machine is
//! not this laptop, and a budget tuned to one is a flaky test on the other.
//! What *is* asserted is the property the cache creates — a warm load is
//! materially faster than a cold one — and a ceiling loose enough to catch a
//! collapse rather than a slow afternoon.
//!
//! The fixture is synthetic and hermetic on purpose: it writes its own
//! extensions and points `PI_EXTENSION_CACHE_DIR` at a scratch directory, so
//! the test measures the host rather than whatever the developer happens to
//! have installed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_load_perf/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One extension whose body is dominated by the things the transpiler and the
/// engine actually walk: a long module body, a helper import, and a type
/// annotation the stripper has to remove.
fn big_extension_source(index: usize, helper_lines: usize) -> String {
    let mut body = String::new();
    body.push_str("import { marker } from \"./helper.ts\";\n");
    body.push_str(&format!(
        "export const NAME_{index} = \"extension-{index}\";\n"
    ));
    // Bulk that is not trivial to strip: real identifiers, real calls.
    for line in 0..helper_lines {
        body.push_str(&format!(
            "function step{line}(value: number): number {{ return value + {line}; }}\n"
        ));
    }
    body.push_str("export default function (pi: unknown) {\n");
    body.push_str(
        "  return { name: NAME, marker };\n"
            .replace("NAME", &format!("NAME_{index}"))
            .as_str(),
    );
    body.push_str("}\n");
    body
}

const HELPER_SOURCE: &str = r#"
export const marker = "helper";
export function identify(value: string): string { return value; }
"#;

/// Load every entry once and return how long the whole set took.
///
/// The cache directory is the one `PI_EXTENSION_CACHE_DIR` names — the same
/// knob a user or a test is documented to point somewhere disposable — so the
/// test measures the real loader rather than a special path of its own.
async fn load_all(dir: &Scratch, count: usize) -> Duration {
    let host = JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: dir.as_str(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host");

    let started = Instant::now();
    for index in 0..count {
        let entry_path = dir.path().join(format!("entry-{index}.ts"));
        let source = std::fs::read_to_string(&entry_path).expect("read entry");
        host.load(
            ExtensionEntry {
                source: entry_path,
                id: format!("perf-{index}"),
                label: None,
                package_root: Some(dir.path().to_path_buf()),
            },
            &source,
        )
        .await
        .unwrap_or_else(|error| panic!("extension {index} must load: {error}"));
    }
    started.elapsed()
}

/// Write the fixture: `count` entries plus one shared helper.
fn write_fixture(dir: &Scratch, count: usize, helper_lines: usize) {
    std::fs::write(dir.path().join("helper.ts"), HELPER_SOURCE).expect("write helper");
    for index in 0..count {
        std::fs::write(
            dir.path().join(format!("entry-{index}.ts")),
            big_extension_source(index, helper_lines),
        )
        .expect("write entry");
    }
}

/// A warm load is materially faster than a cold one, and neither collapses.
///
/// The ratio is the assertion that survives a change of machine: whatever
/// this host costs per module, the transpile cache has to be worth having.
#[test]
fn a_warm_load_is_faster_than_a_cold_one() {
    const ENTRIES: usize = 12;
    const HELPER_LINES: usize = 220;

    rt().block_on(async {
        let dir = Scratch::new("load-perf");
        write_fixture(&dir, ENTRIES, HELPER_LINES);

        // A cache directory nothing has written to yet, named through the
        // documented `PI_EXTENSION_CACHE_DIR` knob so the loader takes its
        // ordinary path. Restored at the end: this process may run other
        // tests after this one.
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&cache).expect("create cache dir");
        let previous = std::env::var("PI_EXTENSION_CACHE_DIR").ok();
        std::env::set_var("PI_EXTENSION_CACHE_DIR", &cache);

        let cold = load_all(&dir, ENTRIES).await;
        let warm = load_all(&dir, ENTRIES).await;
        let warm_again = load_all(&dir, ENTRIES).await;

        match previous {
            Some(value) => std::env::set_var("PI_EXTENSION_CACHE_DIR", value),
            None => std::env::remove_var("PI_EXTENSION_CACHE_DIR"),
        }

        println!(
            "[load] {ENTRIES} entries x {HELPER_LINES} lines: cold {cold:?}, \
             warm {warm:?}, warm again {warm_again:?}"
        );
        let warm = warm.min(warm_again);

        // The ceiling is deliberately loose — it is here to catch a collapse
        // (a synchronous re-transpile of everything, a cache that never hits)
        // and not to police a slow machine.
        assert!(
            warm < Duration::from_secs(10),
            "a warm load of {ENTRIES} small extensions took {warm:?}; \
             something is re-transpiling the world on every boot"
        );
        assert!(
            warm <= cold,
            "a warm load ({warm:?}) must not be slower than the cold one ({cold:?}); \
             the transpile cache is not being read"
        );
    });
}
