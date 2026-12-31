//! `/session` — session info and stats.
//!
//! Upstream `handleSessionCommand` (`interactive-mode.ts:6711`) renders
//! `AgentSession.getSessionStats()` (`agent-session.ts:4213`): the session
//! file and id, message counts by role, tool calls / results, token totals and
//! cost, all summed over **every** stored entry (not just the active branch).
//!
//! The cache-warming block, the per-model cost breakdown and the cache
//! re-billing line come from [`SessionCacheInfo`] (`usage-totals.ts`'s
//! `getUsageCostBreakdown`, `cache-stats.ts`'s `computeCacheWaste`).

use serde_json::Value;

use crate::cache_stats::CacheWasteTotals;
use crate::cache_warmer::{format_cache_warming_status, CacheWarmingStatus};
use crate::settings::CacheWarmingMode;

/// Upstream `SessionStats`, minus `contextUsage`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionStats {
    /// User messages.
    pub user_messages: usize,
    /// Assistant messages.
    pub assistant_messages: usize,
    /// Tool calls inside assistant messages.
    pub tool_calls: usize,
    /// Tool result messages.
    pub tool_results: usize,
    /// Every `message` entry.
    pub total_messages: usize,
    /// Input tokens.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Cache-read tokens.
    pub cache_read: u64,
    /// Cache-write tokens.
    pub cache_write: u64,
    /// Total cost in dollars.
    pub cost: f64,
}

impl SessionStats {
    /// Sum the stats over upstream v4 entry payloads, given as
    /// `(type, payload)` pairs (the payload is the entry minus its base
    /// fields, as a `TranscriptStore` stages it).
    pub fn from_entries<'a>(entries: impl IntoIterator<Item = (&'a str, &'a Value)>) -> Self {
        let mut stats = Self::default();
        for (kind, payload) in entries {
            match kind {
                "usage" => stats.add_usage(payload.get("usage")),
                "branch_summary" | "compaction" => stats.add_usage(payload.get("usage")),
                "message" => {
                    let Some(message) = payload.get("message") else {
                        continue;
                    };
                    stats.total_messages += 1;
                    match message.get("role").and_then(Value::as_str) {
                        Some("user") => stats.user_messages += 1,
                        Some("toolResult") => {
                            stats.tool_results += 1;
                            stats.add_usage(message.get("usage"));
                        }
                        Some("assistant") => {
                            stats.assistant_messages += 1;
                            stats.tool_calls += message
                                .get("content")
                                .and_then(Value::as_array)
                                .map(|blocks| {
                                    blocks
                                        .iter()
                                        .filter(|block| {
                                            block.get("type").and_then(Value::as_str)
                                                == Some("toolCall")
                                        })
                                        .count()
                                })
                                .unwrap_or(0);
                            stats.add_usage(message.get("usage"));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        stats
    }

    /// Sum the stats over decoded entries (either storage backend), the way
    /// `from_entries` does over raw payloads: every entry counts, not just the
    /// active branch, and usage from compactions, branch summaries and
    /// `usage` entries is included (`getSessionStats`).
    pub fn from_flat_entries<'a>(
        entries: impl IntoIterator<Item = &'a pi_protocol::SessionEntry>,
    ) -> Self {
        use pi_protocol::{Content, SessionEntry};
        let mut stats = Self::default();
        for entry in entries {
            match entry {
                SessionEntry::UserMessage(_) => {
                    stats.total_messages += 1;
                    stats.user_messages += 1;
                }
                SessionEntry::AssistantMessage(message) => {
                    stats.total_messages += 1;
                    stats.assistant_messages += 1;
                    stats.tool_calls += message
                        .content
                        .iter()
                        .filter(|block| matches!(block, Content::ToolCall(_)))
                        .count();
                    stats.add_typed_usage(&message.usage);
                }
                SessionEntry::ToolResult(_) => {
                    stats.total_messages += 1;
                    stats.tool_results += 1;
                }
                SessionEntry::Compaction {
                    usage: Some(usage), ..
                } => stats.add_typed_usage(usage),
                SessionEntry::Extension {
                    extension,
                    kind,
                    payload,
                } => {
                    if extension == "usage" || extension == "branch_summary" {
                        stats.add_usage(payload.get("usage"));
                    } else if extension == "message" && !kind.is_empty() {
                        // `bashExecution`, `system` and other message roles
                        // with no dedicated variant are still messages.
                        stats.total_messages += 1;
                    } else if extension == "system" {
                        stats.total_messages += 1;
                    }
                }
                _ => {}
            }
        }
        stats
    }

    fn add_typed_usage(&mut self, usage: &pi_protocol::Usage) {
        self.input += u64::from(usage.input);
        self.output += u64::from(usage.output);
        self.cache_read += u64::from(usage.cache_read);
        self.cache_write += u64::from(usage.cache_write);
        self.cost += usage.cost.total;
    }

    fn add_usage(&mut self, usage: Option<&Value>) {
        let Some(usage) = usage else {
            return;
        };
        let number = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        self.input += number("input");
        self.output += number("output");
        self.cache_read += number("cacheRead");
        self.cache_write += number("cacheWrite");
        self.cost += usage
            .get("cost")
            .and_then(|cost| cost.get("total"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
    }

    /// `input + output + cacheRead + cacheWrite`.
    pub fn total_tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

/// What the `/session` block shows besides the stats.
#[derive(Debug, Clone, Default)]
pub struct SessionInfo<'a> {
    /// Display name, when set.
    pub name: Option<&'a str>,
    /// Backing file, `None` for an in-memory session.
    pub file: Option<&'a std::path::Path>,
    /// Session id.
    pub id: &'a str,
    /// Cache warming and cache cost details, when the session has a warmer.
    pub cache: Option<SessionCacheInfo>,
}

/// Cost and tokens attributed to one `provider/model` (or the shared
/// `Tools/summaries` bucket).
#[derive(Debug, Clone, PartialEq)]
pub struct UsageCostBreakdownEntry {
    /// `provider/model`, or `Tools/summaries`.
    pub key: String,
    /// Dollars.
    pub cost: f64,
    /// `input + output + cacheRead + cacheWrite`.
    pub tokens: u64,
}

/// What the `/session` block shows about prompt caching.
#[derive(Debug, Clone, Default)]
pub struct SessionCacheInfo {
    /// The `cacheWarming` setting.
    pub mode: CacheWarmingMode,
    /// The warmer's state; `None` when this session has no warmer.
    pub status: Option<CacheWarmingStatus>,
    /// Cumulative cache re-billing.
    pub waste: CacheWasteTotals,
    /// Cost per model, most expensive first.
    pub breakdown: Vec<UsageCostBreakdownEntry>,
    /// `provider/model` currently selected.
    pub selected_model: Option<String>,
    /// Unix ms the `Decision in ...` countdown is measured against.
    pub now_ms: i64,
}

/// Group model-attributed usage by model and all other usage into a
/// `Tools/summaries` bucket (upstream `getUsageCostBreakdown`). Input is
/// `(entry type, payload)` pairs, as for [`SessionStats::from_entries`].
pub fn usage_cost_breakdown<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a Value)>,
) -> Vec<UsageCostBreakdownEntry> {
    let mut totals: Vec<(String, SessionStats)> = Vec::new();
    let mut add = |key: String, usage: Option<&Value>| {
        let Some(usage) = usage else { return };
        let index = match totals.iter().position(|(k, _)| *k == key) {
            Some(index) => index,
            None => {
                totals.push((key, SessionStats::default()));
                totals.len() - 1
            }
        };
        totals[index].1.add_usage(Some(usage));
    };
    let text =
        |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    for (kind, payload) in entries {
        match kind {
            "message" => {
                let Some(message) = payload.get("message") else {
                    continue;
                };
                match message.get("role").and_then(Value::as_str) {
                    Some("assistant") => {
                        let model =
                            text(message, "responseModel").or_else(|| text(message, "model"));
                        let provider = text(message, "provider").unwrap_or_default();
                        add(
                            format!("{provider}/{}", model.unwrap_or_default()),
                            message.get("usage"),
                        );
                    }
                    Some("toolResult") => add("Tools/summaries".into(), message.get("usage")),
                    _ => {}
                }
            }
            "usage" => add(
                format!(
                    "{}/{}",
                    text(payload, "provider").unwrap_or_default(),
                    text(payload, "model").unwrap_or_default()
                ),
                payload.get("usage"),
            ),
            "branch_summary" | "compaction" => add("Tools/summaries".into(), payload.get("usage")),
            _ => {}
        }
    }
    let mut out: Vec<UsageCostBreakdownEntry> = totals
        .into_iter()
        .map(|(key, stats)| UsageCostBreakdownEntry {
            key,
            cost: stats.cost,
            tokens: stats.total_tokens(),
        })
        .filter(|entry| entry.cost > 0.0 || entry.tokens > 0)
        .collect();
    out.sort_by(|a, b| {
        b.cost
            .partial_cmp(&a.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// `toLocaleString()` for an integer in the `en-US` locale (`1,234,567`).
fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn warming_mode_name(mode: CacheWarmingMode) -> &'static str {
    match mode {
        CacheWarmingMode::Off => "off",
        CacheWarmingMode::Streaming => "streaming",
        CacheWarmingMode::Idle => "idle",
    }
}

/// The `/session` block, laid out like upstream's `renderInfo`.
pub fn render_session_info(info: &SessionInfo<'_>, stats: &SessionStats) -> String {
    let mut out = String::from("Session Info\n\n");
    if let Some(name) = info.name {
        out.push_str(&format!("Name: {name}\n"));
    }
    match info.file {
        Some(path) => out.push_str(&format!("File: {}\n", path.display())),
        None => out.push_str("File: In-memory\n"),
    }
    out.push_str(&format!("ID: {}\n\n", info.id));
    out.push_str("Messages\n");
    out.push_str(&format!("Total: {}\n", stats.total_messages));
    out.push_str(&format!("User: {}\n", stats.user_messages));
    out.push_str(&format!("Assistant: {}\n", stats.assistant_messages));
    out.push_str(&format!(
        "Tools: {} calls, {} results\n\n",
        stats.tool_calls, stats.tool_results
    ));
    out.push_str("Tokens\n");
    let prompt = stats.input + stats.cache_read + stats.cache_write;
    out.push_str(&format!("Input: {}\n", grouped(prompt)));
    if prompt > 0 && (stats.cache_read > 0 || stats.cache_write > 0) {
        out.push_str(&format!(
            "  Cached: {} ({:.1}%)\n",
            grouped(stats.cache_read),
            stats.cache_read as f64 / prompt as f64 * 100.0
        ));
        let written = if stats.cache_write > 0 {
            format!(" ({} written to cache)", grouped(stats.cache_write))
        } else {
            String::new()
        };
        out.push_str(&format!(
            "  Uncached: {}{written}\n",
            grouped(stats.input + stats.cache_write)
        ));
    }
    out.push_str(&format!("Output: {}\n", grouped(stats.output)));
    out.push_str(&format!("Total: {}\n", grouped(stats.total_tokens())));
    let cache = info.cache.as_ref();
    if let Some(cache) = cache {
        out.push_str("\nCache Warming\n");
        out.push_str(&format!("Mode: {}\n", warming_mode_name(cache.mode)));
        let status = match cache.status.as_ref() {
            Some(status) => format_cache_warming_status(status, cache.now_ms),
            None => "Inactive (cache warming unavailable)".to_string(),
        };
        out.push_str(&format!("Status: {status}\n"));
        if let Some(decision) = cache
            .status
            .as_ref()
            .and_then(|status| status.decision)
            .filter(|decision| decision.economics_available)
        {
            out.push_str(&format!("Cache miss penalty: ${:.3}\n", decision.miss_cost));
            out.push_str(&format!("Refresh cost: ${:.3}\n", decision.warm_cost));
        }
    }
    let waste = cache.map(|cache| cache.waste).unwrap_or_default();
    if stats.cost > 0.0 || waste.missed_tokens > 0 {
        out.push_str(&format!("\nCost\nTotal: ${:.3}\n", stats.cost));
        if let Some(cache) = cache {
            // A single entry repeats the total, unless it names a model other
            // than the selected one.
            let single_selected = cache.breakdown.len() == 1
                && Some(cache.breakdown[0].key.as_str()) == cache.selected_model.as_deref();
            if !single_selected {
                for entry in &cache.breakdown {
                    let tokens = pi_tui::components::status::format_tokens(
                        u32::try_from(entry.tokens).unwrap_or(u32::MAX),
                    );
                    out.push_str(&format!(
                        "  {}: ${:.3} ({tokens} tokens)\n",
                        entry.key, entry.cost
                    ));
                }
            }
        }
        if waste.missed_tokens > 0 {
            let misses = if waste.miss_count == 1 {
                "1 miss".to_string()
            } else {
                format!("{} misses", waste.miss_count)
            };
            let detail = format!("{} tokens, {misses}", grouped(waste.missed_tokens));
            if waste.missed_cost >= 0.0001 {
                out.push_str(&format!(
                    "Cache Re-billed: ${:.3} ({detail})\n",
                    waste.missed_cost
                ));
            } else {
                out.push_str(&format!("Cache Re-billed: {detail}\n"));
            }
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sums_messages_tokens_and_cost() {
        let user = json!({"message": {"role": "user", "content": []}});
        let assistant = json!({"message": {
            "role": "assistant",
            "content": [{"type": "text", "text": "x"}, {"type": "toolCall", "id": "1"}],
            "usage": {"input": 1000, "output": 200, "cacheRead": 500, "cacheWrite": 0,
                      "cost": {"total": 0.0125}}
        }});
        let result = json!({"message": {"role": "toolResult", "content": []}});
        let stats = SessionStats::from_entries([
            ("message", &user),
            ("message", &assistant),
            ("message", &result),
        ]);
        assert_eq!(stats.total_messages, 3);
        assert_eq!((stats.user_messages, stats.assistant_messages), (1, 1));
        assert_eq!((stats.tool_calls, stats.tool_results), (1, 1));
        assert_eq!(stats.total_tokens(), 1700);

        let text = render_session_info(
            &SessionInfo {
                name: Some("demo"),
                file: None,
                id: "abc",
                cache: None,
            },
            &stats,
        );
        assert!(text.contains("Name: demo"));
        assert!(text.contains("File: In-memory"));
        assert!(text.contains("Input: 1,500"));
        assert!(text.contains("Cached: 500 (33.3%)"));
        assert!(text.contains("Total: $0.013"));
    }

    #[test]
    fn groups_thousands() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn flat_entries_sum_every_entry_and_cost() {
        use pi_protocol::{AssistantMessage, Message, SessionEntry, StopReason, Usage};
        let mut usage = Usage {
            input: 10,
            output: 5,
            ..Usage::default()
        };
        usage.cost.total = 0.5;
        let entries = vec![
            SessionEntry::UserMessage(Message {
                role: pi_protocol::Role::User,
                content: vec![pi_protocol::Content::text("hi")],
                model: None,
            }),
            SessionEntry::AssistantMessage(AssistantMessage {
                model: "m".into(),
                content: vec![],
                stop_reason: StopReason::Stop,
                usage,
                error_message: None,
            }),
            pi_protocol::BashExecutionMessage {
                command: "ls".into(),
                output: String::new(),
                exit_code: Some(0),
                cancelled: false,
                truncated: false,
                full_output_path: None,
                timestamp: 1,
                exclude_from_context: true,
            }
            .to_entry(),
        ];
        let stats = SessionStats::from_flat_entries(&entries);
        assert_eq!(stats.total_messages, 3);
        assert_eq!((stats.user_messages, stats.assistant_messages), (1, 1));
        assert_eq!(stats.total_tokens(), 15);
        assert!((stats.cost - 0.5).abs() < 1e-9);
    }

    #[test]
    fn cache_sections_and_breakdown_render() {
        let assistant = |provider: &str, model: &str, cost: f64| {
            json!({"message": {
                "role": "assistant", "provider": provider, "model": model,
                "usage": {"input": 100, "output": 10, "cacheRead": 0, "cacheWrite": 0,
                          "cost": {"total": cost}}
            }})
        };
        let a = assistant("anthropic", "sonnet", 0.5);
        let b = assistant("openai", "gpt", 0.25);
        let warm = json!({"kind": "cache_warm", "provider": "anthropic", "model": "sonnet",
            "usage": {"input": 0, "output": 1, "cacheRead": 50000, "cacheWrite": 0,
                      "cost": {"total": 0.0}}});
        let rows = [("message", &a), ("message", &b), ("usage", &warm)];
        let breakdown = usage_cost_breakdown(rows);
        assert_eq!(breakdown[0].key, "anthropic/sonnet");
        assert_eq!(breakdown[1].key, "openai/gpt");
        let stats = SessionStats::from_entries(rows);
        let text = render_session_info(
            &SessionInfo {
                name: None,
                file: None,
                id: "abc",
                cache: Some(SessionCacheInfo {
                    mode: CacheWarmingMode::Idle,
                    status: None,
                    waste: CacheWasteTotals {
                        missed_tokens: 50_000,
                        missed_cost: 0.17,
                        miss_count: 2,
                    },
                    breakdown,
                    selected_model: Some("anthropic/sonnet".into()),
                    now_ms: 0,
                }),
            },
            &stats,
        );
        assert!(
            text.contains(
                "Cache Warming\nMode: idle\nStatus: Inactive (cache warming unavailable)"
            ),
            "{text}"
        );
        assert!(text.contains("  anthropic/sonnet: $0.500 ("), "{text}");
        assert!(
            text.contains("Cache Re-billed: $0.170 (50,000 tokens, 2 misses)"),
            "{text}"
        );
    }
}
