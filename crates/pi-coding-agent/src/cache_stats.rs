//! Prompt-cache waste detection (upstream `core/cache-stats.ts`).
//!
//! A turn "misses" when tokens that were in the previous request's prompt
//! (and so should be cache reads) are billed again. The scan walks the
//! session entries in order, remembering the previous request, and counts a
//! miss when the shortfall exceeds the breakpoint-granularity noise floor.

use pi_protocol::Usage;

use crate::settings::SettingsSnapshot;

/// Prompt-cache TTL: idle gaps longer than this are worth mentioning as the
/// likely cause of a miss (Anthropic's default is 5 minutes).
pub const CACHE_TTL_MS: i64 = 5 * 60 * 1000;

/// Per-turn misses at or below this are cache breakpoint granularity noise.
const NOISE_FLOOR_TOKENS: i64 = 1024;

/// A counted cache miss on one assistant message.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheMiss {
    /// Prompt tokens that were in the previous prompt but not read from cache.
    pub missed_tokens: u64,
    /// Extra dollars paid versus a full hit; 0 when pricing is unknown.
    pub missed_cost: f64,
    /// Milliseconds since the previous request.
    pub idle_ms: i64,
    /// The model differs from the previous request's.
    pub model_changed: bool,
}

/// Totals over a session.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CacheWasteTotals {
    /// Sum of [`CacheMiss::missed_tokens`].
    pub missed_tokens: u64,
    /// Sum of [`CacheMiss::missed_cost`].
    pub missed_cost: f64,
    /// Number of counted misses.
    pub miss_count: u32,
}

/// One real assistant request.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheTurn {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model: String,
    /// Milliseconds since the epoch.
    pub timestamp_ms: i64,
    /// Reported usage.
    pub usage: Usage,
}

/// The session entries the scan cares about.
#[derive(Debug, Clone, PartialEq)]
pub enum CacheEntry {
    /// A compaction or branch summary: the context legitimately changed.
    Reset,
    /// A persisted cache-warming refresh (`usage` entry of kind `cache_warm`).
    Warm(CacheTurn),
    /// An assistant message.
    Assistant(CacheTurn),
}

/// Pricing lookup, `$/million` tokens (upstream `ModelPriceSource`).
pub trait ModelPriceSource {
    /// Cache-read price per million tokens, when the model is known.
    fn cache_read_per_million(&self, provider: &str, model: &str) -> Option<f64>;
}

#[derive(Debug, Clone)]
struct PreviousRequest {
    prompt_tokens: i64,
    model_key: String,
    timestamp_ms: i64,
    /// Sticky: an earlier request in this segment reported cache activity.
    /// Tells a total miss on a cache-read-only provider from a provider that
    /// never reports caching.
    reported_cache: bool,
}

fn prompt_tokens(usage: &Usage) -> i64 {
    i64::from(usage.input) + i64::from(usage.cache_read) + i64::from(usage.cache_write)
}

fn model_key(turn: &CacheTurn) -> String {
    format!("{}/{}", turn.provider, turn.model)
}

fn detect_miss(
    prev: Option<&PreviousRequest>,
    turn: &CacheTurn,
    models: &dyn ModelPriceSource,
) -> Option<CacheMiss> {
    let usage = &turn.usage;
    let prompt = prompt_tokens(usage);
    let prev = prev?;
    let cache_activity = i64::from(usage.cache_read) + i64::from(usage.cache_write);
    // A zero-cache turn only counts when cache activity was reported before.
    if prompt <= 0 || (cache_activity == 0 && !prev.reported_cache) {
        return None;
    }
    let missed = prev.prompt_tokens.min(prompt) - i64::from(usage.cache_read);
    if missed <= NOISE_FLOOR_TOKENS {
        return None;
    }

    // Missed tokens land in the input or cacheWrite buckets, so the paid rate
    // comes from this message's own cost breakdown.
    let paid_tokens = f64::from(usage.input) + f64::from(usage.cache_write);
    let paid_per_token = if paid_tokens > 0.0 {
        (usage.cost.input + usage.cost.cache_write) / paid_tokens
    } else {
        0.0
    };
    let read_per_token = if usage.cache_read > 0 {
        usage.cost.cache_read / f64::from(usage.cache_read)
    } else {
        models
            .cache_read_per_million(&turn.provider, &turn.model)
            .unwrap_or(0.0)
            / 1_000_000.0
    };
    Some(CacheMiss {
        missed_tokens: missed as u64,
        missed_cost: missed as f64 * (paid_per_token - read_per_token).max(0.0),
        idle_ms: (turn.timestamp_ms - prev.timestamp_ms).max(0),
        model_changed: model_key(turn) != prev.model_key,
    })
}

fn as_previous(turn: &CacheTurn, reported_cache: bool) -> Option<PreviousRequest> {
    let prompt = prompt_tokens(&turn.usage);
    if prompt <= 0 {
        return None;
    }
    Some(PreviousRequest {
        prompt_tokens: prompt,
        model_key: model_key(turn),
        timestamp_ms: turn.timestamp_ms,
        reported_cache: reported_cache
            || u64::from(turn.usage.cache_read) + u64::from(turn.usage.cache_write) > 0,
    })
}

struct Scan {
    prev: Option<PreviousRequest>,
    totals: CacheWasteTotals,
    /// `(entry index, miss)` in entry order.
    misses: Vec<(usize, CacheMiss)>,
}

fn scan(entries: &[CacheEntry], models: &dyn ModelPriceSource) -> Scan {
    let mut out = Scan {
        prev: None,
        totals: CacheWasteTotals::default(),
        misses: Vec::new(),
    };
    for (index, entry) in entries.iter().enumerate() {
        match entry {
            // Model switches are NOT exempt: they re-bill the full prompt.
            CacheEntry::Reset => out.prev = None,
            CacheEntry::Warm(turn) => {
                let prompt = prompt_tokens(&turn.usage);
                if prompt > 0 {
                    out.prev = Some(PreviousRequest {
                        prompt_tokens: prompt,
                        model_key: model_key(turn),
                        timestamp_ms: turn.timestamp_ms,
                        reported_cache: true,
                    });
                }
            }
            CacheEntry::Assistant(turn) => {
                if let Some(miss) = detect_miss(out.prev.as_ref(), turn, models) {
                    out.totals.missed_tokens += miss.missed_tokens;
                    out.totals.missed_cost += miss.missed_cost;
                    out.totals.miss_count += 1;
                    out.misses.push((index, miss));
                }
                let reported = out.prev.as_ref().is_some_and(|p| p.reported_cache);
                if let Some(next) = as_previous(turn, reported) {
                    out.prev = Some(next);
                }
            }
        }
    }
    out
}

/// Cumulative cache waste across a session.
pub fn compute_cache_waste(
    entries: &[CacheEntry],
    models: &dyn ModelPriceSource,
) -> CacheWasteTotals {
    scan(entries, models).totals
}

/// Every counted miss, keyed by the index of the assistant entry that paid
/// for it. Used to re-derive notices when the transcript is rebuilt.
pub fn collect_cache_misses(
    entries: &[CacheEntry],
    models: &dyn ModelPriceSource,
) -> Vec<(usize, CacheMiss)> {
    scan(entries, models).misses
}

/// Detect a miss on a just-completed message. `entries` must not yet contain
/// `turn` (message end fires before persistence).
pub fn detect_cache_miss(
    entries: &[CacheEntry],
    turn: &CacheTurn,
    models: &dyn ModelPriceSource,
) -> Option<CacheMiss> {
    detect_miss(scan(entries, models).prev.as_ref(), turn, models)
}

/// Prices from the model catalog (built-in specs and `models.json`), the
/// production [`ModelPriceSource`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CatalogPrices;

impl ModelPriceSource for CatalogPrices {
    fn cache_read_per_million(&self, provider: &str, model: &str) -> Option<f64> {
        pi_ai::ModelMeta::lookup(provider, model)
            .cost
            .map(|cost| cost.cache_read)
    }
}

/// One stored session row, as the scan reads it: the entry type (`message`,
/// `usage`, `compaction`, ...), its payload without base fields, and its
/// timestamp in milliseconds. This is the shape of a `StagedEntry` in the
/// session mirror and of a wire line minus its base fields.
pub type CacheRow<'a> = (&'a str, &'a serde_json::Value, i64);

/// Read a stored row as a scan entry. Rows the scan ignores give `None`.
///
/// An assistant message carries its `provider`, `model`, `usage` and a
/// millisecond `timestamp` on the wire (the in-memory `AssistantMessage` does
/// not), so the scan is fed from stored rows rather than from the typed
/// message. A message written without them reads as provider `""` and the
/// row's own timestamp.
pub fn cache_entry_from_row(
    kind: &str,
    payload: &serde_json::Value,
    timestamp_ms: i64,
) -> Option<CacheEntry> {
    use pi_protocol::UsageEntry;
    let turn = |provider: Option<&str>,
                model: Option<&str>,
                usage: Option<&serde_json::Value>,
                at: i64| {
        let usage: Usage = usage.and_then(|v| serde_json::from_value(v.clone()).ok())?;
        Some(CacheTurn {
            provider: provider.unwrap_or_default().to_string(),
            model: model.unwrap_or_default().to_string(),
            timestamp_ms: at,
            usage,
        })
    };
    match kind {
        "compaction" | "branch_summary" => Some(CacheEntry::Reset),
        "usage" => {
            let entry = UsageEntry::from_payload(payload).filter(UsageEntry::is_cache_warm)?;
            Some(CacheEntry::Warm(CacheTurn {
                provider: entry.provider,
                model: entry.model,
                timestamp_ms,
                usage: entry.usage,
            }))
        }
        "message" => {
            let message = payload.get("message")?;
            if message.get("role").and_then(serde_json::Value::as_str) != Some("assistant") {
                return None;
            }
            let at = message
                .get("timestamp")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(timestamp_ms);
            turn(
                message.get("provider").and_then(serde_json::Value::as_str),
                message.get("model").and_then(serde_json::Value::as_str),
                message.get("usage"),
                at,
            )
            .map(CacheEntry::Assistant)
        }
        _ => None,
    }
}

/// The scan entries of `rows`, in order.
pub fn cache_entries<'a>(rows: impl IntoIterator<Item = CacheRow<'a>>) -> Vec<CacheEntry> {
    rows.into_iter()
        .filter_map(|(kind, payload, at)| cache_entry_from_row(kind, payload, at))
        .collect()
}

/// Every counted miss keyed by the index of the stored row that paid for it
/// (the rebuilt transcript walks rows, not scan entries).
pub fn cache_misses_by_row<'a>(
    rows: impl IntoIterator<Item = CacheRow<'a>>,
    models: &dyn ModelPriceSource,
) -> Vec<(usize, CacheMiss)> {
    let mut entries = Vec::new();
    let mut row_of = Vec::new();
    for (index, (kind, payload, at)) in rows.into_iter().enumerate() {
        if let Some(entry) = cache_entry_from_row(kind, payload, at) {
            entries.push(entry);
            row_of.push(index);
        }
    }
    collect_cache_misses(&entries, models)
        .into_iter()
        .map(|(entry_index, miss)| (row_of[entry_index], miss))
        .collect()
}

/// `showCacheMissNotices` (default `false`).
pub fn show_cache_miss_notices(settings: &SettingsSnapshot) -> bool {
    settings
        .merged()
        .get("showCacheMissNotices")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// The transcript line for a miss, or `None` when it is too small to show
/// (upstream `addCacheMissNotice`).
pub fn format_cache_miss_notice(miss: &CacheMiss) -> Option<String> {
    if miss.missed_tokens < 20_000 && miss.missed_cost < 0.1 {
        return None;
    }
    let cost = if miss.missed_cost >= 0.01 {
        format!(" (~${:.2})", miss.missed_cost)
    } else {
        String::new()
    };
    let tokens = pi_tui::components::status::format_tokens(
        u32::try_from(miss.missed_tokens).unwrap_or(u32::MAX),
    );
    let label = if miss.model_changed {
        "Cache miss after model switch".to_string()
    } else if miss.idle_ms >= CACHE_TTL_MS {
        format!(
            "Cache miss after {}m idle",
            (miss.idle_ms as f64 / 60_000.0).round()
        )
    } else {
        "Cache miss".to_string()
    };
    Some(format!("{label}: {tokens} tokens re-billed{cost}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Prices(Option<f64>);
    impl ModelPriceSource for Prices {
        fn cache_read_per_million(&self, _: &str, _: &str) -> Option<f64> {
            self.0
        }
    }

    fn turn(model: &str, t: i64, input: u32, read: u32, write: u32) -> CacheTurn {
        let mut usage = Usage {
            input,
            cache_read: read,
            cache_write: write,
            ..Usage::default()
        };
        // $3/M input, $3.75/M write, $0.30/M read.
        usage.cost.input = f64::from(input) * 3.0 / 1e6;
        usage.cost.cache_write = f64::from(write) * 3.75 / 1e6;
        usage.cost.cache_read = f64::from(read) * 0.3 / 1e6;
        CacheTurn {
            provider: "anthropic".into(),
            model: model.into(),
            timestamp_ms: t,
            usage,
        }
    }

    fn assistant(model: &str, t: i64, input: u32, read: u32, write: u32) -> CacheEntry {
        CacheEntry::Assistant(turn(model, t, input, read, write))
    }

    #[test]
    fn first_turn_and_full_hits_are_not_misses() {
        let entries = [
            assistant("m", 0, 10, 0, 50_000),
            assistant("m", 1000, 100, 50_000, 0),
        ];
        let totals = compute_cache_waste(&entries, &Prices(None));
        assert_eq!(totals.miss_count, 0);
    }

    #[test]
    fn a_total_miss_is_priced_at_paid_minus_read_rate() {
        let entries = [
            assistant("m", 0, 10, 0, 50_000),
            // Idle 10 minutes, the whole 50k prompt written again.
            assistant("m", 600_000, 10, 0, 50_000),
        ];
        let misses = collect_cache_misses(&entries, &Prices(Some(0.3)));
        assert_eq!(misses.len(), 1);
        let (index, miss) = misses[0];
        assert_eq!(index, 1);
        assert_eq!(miss.missed_tokens, 50_010);
        assert_eq!(miss.idle_ms, 600_000);
        assert!(!miss.model_changed);
        // About 50k tokens * (3.75 - 0.30) / 1e6.
        assert!(
            (miss.missed_cost - 0.1725).abs() < 0.001,
            "{}",
            miss.missed_cost
        );
        let text = format_cache_miss_notice(&miss).unwrap();
        assert!(
            text.starts_with("Cache miss after 10m idle: 50k tokens re-billed (~$0.17"),
            "{text}"
        );
    }

    #[test]
    fn noise_below_the_floor_is_ignored() {
        let entries = [
            assistant("m", 0, 10, 0, 50_000),
            assistant("m", 1, 10, 49_500, 500),
        ];
        assert_eq!(compute_cache_waste(&entries, &Prices(None)).miss_count, 0);
    }

    #[test]
    fn providers_that_never_report_cache_are_ignored_until_they_do() {
        let entries = [
            assistant("m", 0, 50_000, 0, 0),
            assistant("m", 1, 50_000, 0, 0),
        ];
        assert_eq!(compute_cache_waste(&entries, &Prices(None)).miss_count, 0);
        // Cache-read-only provider: a zero-cache turn after a hit is a total miss.
        let entries = [
            assistant("m", 0, 1_000, 49_000, 0),
            assistant("m", 1, 50_000, 0, 0),
        ];
        let misses = collect_cache_misses(&entries, &Prices(Some(0.3)));
        assert_eq!(misses.len(), 1);
        assert_eq!(misses[0].1.missed_tokens, 50_000);
    }

    #[test]
    fn reset_clears_history_but_model_switch_does_not() {
        let entries = [
            assistant("a", 0, 10, 0, 50_000),
            CacheEntry::Reset,
            assistant("a", 1, 10, 0, 50_000),
        ];
        assert_eq!(compute_cache_waste(&entries, &Prices(None)).miss_count, 0);
        let entries = [
            assistant("a", 0, 10, 0, 50_000),
            assistant("b", 1, 10, 0, 50_000),
        ];
        let misses = collect_cache_misses(&entries, &Prices(None));
        assert!(misses[0].1.model_changed);
        assert_eq!(
            format_cache_miss_notice(&misses[0].1)
                .unwrap()
                .split(':')
                .next()
                .unwrap(),
            "Cache miss after model switch"
        );
    }

    #[test]
    fn warm_entries_refresh_the_baseline_and_detect_uses_prior_entries() {
        let entries = [CacheEntry::Warm(turn("m", 0, 10, 50_000, 0))];
        let next = turn("m", 1, 50_010, 0, 0);
        let miss = detect_cache_miss(&entries, &next, &Prices(Some(0.3))).unwrap();
        assert_eq!(miss.missed_tokens, 50_010 - 0);
        assert!(detect_cache_miss(&[], &next, &Prices(None)).is_none());
    }

    #[test]
    fn small_misses_produce_no_notice() {
        let miss = CacheMiss {
            missed_tokens: 5_000,
            missed_cost: 0.05,
            idle_ms: 0,
            model_changed: false,
        };
        assert!(format_cache_miss_notice(&miss).is_none());
    }

    #[test]
    fn stored_rows_feed_the_scan_and_misses_map_back_to_rows() {
        use serde_json::json;
        let message = |t: i64, input: u32, write: u32| {
            json!({"message": {"role": "assistant", "provider": "anthropic", "model": "m",
                "timestamp": t,
                "usage": {"input": input, "output": 1, "cacheRead": 0, "cacheWrite": write,
                          "cost": {"input": 0.00003, "cacheWrite": 0.1875, "total": 0.2}}}})
        };
        let user = json!({"message": {"role": "user", "content": []}});
        let first = message(0, 10, 50_000);
        let second = message(600_000, 10, 50_000);
        let rows = [
            ("message", &user, 0),
            ("message", &first, 0),
            ("message", &second, 0),
        ];
        let misses = cache_misses_by_row(rows, &CatalogPrices);
        assert_eq!(misses.len(), 1);
        assert_eq!(misses[0].0, 2, "row index, not scan index");
        assert_eq!(misses[0].1.idle_ms, 600_000);
        // A compaction row resets the baseline.
        let compaction = json!({"summary": "s"});
        let rows = [
            ("message", &first, 0),
            ("compaction", &compaction, 0),
            ("message", &second, 0),
        ];
        assert!(cache_misses_by_row(rows, &CatalogPrices).is_empty());
    }
}
