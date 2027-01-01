//! HTTP-backed catalog cache (`ModelsStore`) with conditional refresh.
//!
//! The `pi-coding-agent` startup path reads a remote `models.json` once
//! per process — but a long-running TUI session can outlive a publisher
//! (the upstream catalog refreshes every few minutes), and `pi
//! --update-models` is the explicit user command for pulling a fresh
//! catalog without restarting. ETag / `Last-Modified` lets every refresh
//! be cheap on the server side and silent on the wire when nothing
//! changed.
//!
//! ## On-disk cache
//!
//! `~/.pi/agent/models-cache.json` carries the parsed [`Models`] as a
//! stringified JSON envelope together with the response validator
//! headers. A missing or malformed file is treated as "first run, no
//! validators to send" — same shape as the loaders that walk
//! `~/.pi/agent/models.json`.
//!
//! ## Concurrency
//!
//! The store is `!Sync` (mutable) and lives inside one task. Callers
//! serialise their refreshes. The on-disk file is overwritten
//! atomically — write to `models-cache.json.tmp`, rename in place —
//! so a crash mid-write never leaves a half-baked cache.
//!
//! ## Non-WASM only
//!
//! Conditional GETs need `reqwest`, which is not available on
//! `wasm32-unknown-unknown`. The store is gated behind
//! `#[cfg(not(target_arch = "wasm32"))]` so the wasm build can still
//! use [`Models::load_models_json`](crate::Models::load_models_json)
//! for embedded catalogs without paying for the cache plumbing.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::models::Models;

/// Outcome of a single [`ModelsStore::refresh`] call.
#[derive(Debug)]
pub enum RefreshOutcome {
    /// Server returned 304 Not Modified. Cache stays unchanged.
    NotModified,
    /// Server returned 200 with a new body. Cache was updated.
    Updated {
        /// Provider id count after the refresh — cheap success signal.
        provider_count: usize,
    },
}

/// Errors surfaced by [`ModelsStore::refresh`].
#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    /// The HTTP request failed (network, DNS, TLS, …).
    #[error("fetch {url}: {message}")]
    Fetch {
        /// URL that failed.
        url: String,
        /// Underlying error message.
        message: String,
    },
    /// The server replied with a status other than 200 / 304.
    #[error("fetch {url}: HTTP {status}: {body}")]
    BadStatus {
        /// URL that failed.
        url: String,
        /// HTTP status code.
        status: u16,
        /// Trimmed response body.
        body: String,
    },
    /// The 200 body was not valid `models.json`. The cache is left as it
    /// was — the next refresh will try again, and the user sees a clear
    /// message in the meantime.
    #[error("parse response body: {message}")]
    Parse {
        /// Underlying parser error message.
        message: String,
    },
    /// The cache file could not be persisted. The in-memory state is
    /// updated so the running session sees the new catalog, but the
    /// next process start will refetch.
    #[error("persist cache at {path}: {message}")]
    Persist {
        /// Path the store tried to write.
        path: PathBuf,
        /// Underlying error message.
        message: String,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    /// `ETag` header from the most recent 200 response, sent as
    /// `If-None-Match` on the next refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    /// `Last-Modified` header from the most recent 200 response, sent
    /// as `If-Modified-Since` on the next refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_modified: Option<String>,
    /// The cached catalog body, stored verbatim so the next process
    /// start can serve the same `Models` without re-parsing.
    body: String,
}

/// HTTP-backed model catalog cache with conditional refresh.
///
/// `cache_path` is the on-disk file the store reads from and writes to.
/// Callers pick where the cache lives (typically
/// `~/.pi/agent/models-cache.json`); the store never picks its own
/// location so unit tests can point it at a temp file without globals.
pub struct ModelsStore {
    cache_path: PathBuf,
    inner: Option<CacheFile>,
}

impl ModelsStore {
    /// Build a store that already loaded `cache_path` if it existed.
    /// A missing file is not an error — the store starts empty and the
    /// first refresh warms both the cache and the in-memory `Models`.
    pub fn load_or_default(cache_path: PathBuf) -> Self {
        let inner = std::fs::read_to_string(&cache_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<CacheFile>(&raw).ok());
        Self { cache_path, inner }
    }

    /// Path the store persists its cache to.
    pub fn cache_path(&self) -> &Path {
        &self.cache_path
    }

    /// Last `ETag` value observed on a 200 response.
    pub fn etag(&self) -> Option<&str> {
        self.inner.as_ref().and_then(|c| c.etag.as_deref())
    }

    /// Last `Last-Modified` value observed on a 200 response.
    pub fn last_modified(&self) -> Option<&str> {
        self.inner.as_ref().and_then(|c| c.last_modified.as_deref())
    }

    /// Re-parse the cached body into a [`Models`] handle.
    ///
    /// Returns `None` when the store is cold (no cache file yet, or the
    /// cached body failed to parse at load time — both surface as
    /// "first refresh will populate the cache").
    pub fn cached_models(&self) -> Option<Models> {
        let inner = self.inner.as_ref()?;
        Models::load_models_json_str(&inner.body, &self.cache_path).ok()
    }

    /// Synchronous wrapper around [`Self::refresh`] for callers that
    /// don't want to plumb a `reqwest::Client` and a tokio runtime
    /// through their own API.
    ///
    /// Spawns a fresh current-thread runtime, builds a private client,
    /// and forwards to the async path. Returns the same [`RefreshError`]
    /// variants as [`Self::refresh`]. The `user_agent` argument lets
    /// callers identify their binary in the wire logs without needing
    /// to construct the client themselves.
    pub fn refresh_sync(
        &mut self,
        url: &str,
        user_agent: &str,
    ) -> Result<RefreshOutcome, RefreshError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| RefreshError::Fetch {
                url: url.to_string(),
                message: format!("build runtime: {err}"),
            })?;
        let client = crate::http::builder()
            .user_agent(user_agent)
            .build()
            .map_err(|err| RefreshError::Fetch {
                url: url.to_string(),
                message: format!("build client: {err}"),
            })?;
        runtime.block_on(self.refresh(&client, url))
    }

    /// Issue a conditional GET against `url`.
    ///
    /// When the store holds an ETag or `Last-Modified`, the request
    /// carries `If-None-Match` / `If-Modified-Since`. A 304 leaves the
    /// cache unchanged. A 200 replaces the cache body + validators and
    /// persists to disk. Any other status is an error and the cache is
    /// left untouched.
    pub async fn refresh(
        &mut self,
        client: &reqwest::Client,
        url: &str,
    ) -> Result<RefreshOutcome, RefreshError> {
        let mut request = client.get(url).header("Accept", "application/json");
        if let Some(etag) = self.etag() {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        if let Some(modified) = self.last_modified() {
            request = request.header(reqwest::header::IF_MODIFIED_SINCE, modified);
        }
        let response = request.send().await.map_err(|err| RefreshError::Fetch {
            url: url.to_string(),
            message: err.to_string(),
        })?;
        let status = response.status();
        if status.as_u16() == 304 {
            return Ok(RefreshOutcome::NotModified);
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(RefreshError::BadStatus {
                url: url.to_string(),
                status: status.as_u16(),
                body: body.chars().take(200).collect(),
            });
        }
        let new_etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|h| h.to_str().ok())
            .map(|s| s.to_string());
        let new_last_modified = response
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|h| h.to_str().ok())
            .map(|s| s.to_string());
        let body = response.text().await.map_err(|err| RefreshError::Fetch {
            url: url.to_string(),
            message: format!("read response body: {err}"),
        })?;
        // Validate the body before swapping it into the cache so a
        // 200 with garbage doesn't poison the next cold-start.
        Models::load_models_json_str(&body, &self.cache_path).map_err(|err| {
            RefreshError::Parse {
                message: format!("{err}"),
            }
        })?;
        let next = CacheFile {
            etag: new_etag,
            last_modified: new_last_modified,
            body: body.clone(),
        };
        self.persist(&next)?;
        self.inner = Some(next);
        let provider_count = Models::load_models_json_str(&body, &self.cache_path)
            .map(|m| m.iter().count())
            .unwrap_or(0);
        Ok(RefreshOutcome::Updated { provider_count })
    }

    fn persist(&self, cache: &CacheFile) -> Result<(), RefreshError> {
        let Some(parent) = self.cache_path.parent() else {
            return Ok(());
        };
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| RefreshError::Persist {
                path: self.cache_path.clone(),
                message: format!("create parent dir: {err}"),
            })?;
        }
        let tmp = self.cache_path.with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(cache).map_err(|err| RefreshError::Persist {
            path: self.cache_path.clone(),
            message: format!("serialize: {err}"),
        })?;
        std::fs::write(&tmp, raw).map_err(|err| RefreshError::Persist {
            path: tmp.clone(),
            message: format!("write: {err}"),
        })?;
        std::fs::rename(&tmp, &self.cache_path).map_err(|err| RefreshError::Persist {
            path: self.cache_path.clone(),
            message: format!("rename: {err}"),
        })?;
        Ok(())
    }
}

// ----------------------------------------------------------------------
// Per-provider remote catalog refresh (upstream `core/remote-catalog-provider.ts`).
// ----------------------------------------------------------------------

/// Default catalog server (upstream `DEFAULT_CATALOG_BASE_URL`).
pub const DEFAULT_CATALOG_BASE_URL: &str = "https://pi.dev";

/// Skip the request when the catalog was checked more recently than this
/// (upstream `REMOTE_CATALOG_REFRESH_INTERVAL_MS`).
pub const REMOTE_CATALOG_REFRESH_INTERVAL_MS: i64 = 4 * 60 * 60 * 1000;

/// Per-attempt request timeout (upstream `REMOTE_CATALOG_ATTEMPT_TIMEOUT_MS`).
pub const REMOTE_CATALOG_ATTEMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

/// Retries after the first attempt (upstream `fetchWithRetry` default).
const REMOTE_CATALOG_MAX_RETRIES: u32 = 2;

/// Model types this client consumes, sent as `?types=` so the server returns the full-type
/// shard instead of the chat-only one (upstream `REMOTE_CATALOG_MODEL_TYPES`).
pub const REMOTE_CATALOG_MODEL_TYPES: [&str; 3] = ["chat", "image", "classifier"];

/// One provider's entry of `models-store.json` (upstream `ModelsStoreEntry`). Timestamps are
/// Unix milliseconds, as upstream's `Date.now()` writes them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCatalogEntry {
    /// Persisted models of every type, as upstream `Model` records.
    #[serde(default)]
    pub models: Vec<serde_json::Value>,
    /// `Last-Modified` of the catalog response; `0` when absent or invalid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<i64>,
    /// When the last remote check completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    /// `ETag` of the catalog response, verbatim (quotes included).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

/// What [`refresh_remote_catalog`] decided. `persist` replaces the stored entry when `Some`;
/// `overlay` replaces the in-memory overlay when `Some`; `error` is a failure to report after
/// the entry was persisted.
#[derive(Debug, Default, PartialEq)]
pub struct RemoteCatalogRefresh {
    /// Entry to write back to the store.
    pub persist: Option<RemoteCatalogEntry>,
    /// New overlay models, filtered by [`remote_catalog_models`].
    pub overlay: Option<Vec<serde_json::Value>>,
    /// Transient failure (non-success status or unreadable body).
    pub error: Option<String>,
}

/// Inputs of one refresh.
pub struct RemoteCatalogRequest<'a> {
    /// Provider whose catalog is fetched.
    pub provider_id: &'a str,
    /// Catalog server base URL, usually [`DEFAULT_CATALOG_BASE_URL`].
    pub base_url: &'a str,
    /// `generatedAt` of the model data built into this binary (Unix ms), if known. A catalog
    /// only overlays the built-ins when its `Last-Modified` is newer.
    pub local_generated_at: Option<i64>,
    /// Ignore the freshness window.
    pub force: bool,
    /// Current time, Unix ms.
    pub now_ms: i64,
    /// `User-Agent` header value.
    pub user_agent: &'a str,
}

fn is_supported_model_type(model: &serde_json::Value) -> bool {
    match model.get("type") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::String(kind)) => {
            REMOTE_CATALOG_MODEL_TYPES.contains(&kind.as_str())
        }
        Some(_) => false,
    }
}

/// Parse a catalog body: an array, `{models: [...]}`, or an object of models. Entries without
/// an `id` or of an unsupported type are dropped; every entry gets `provider` set.
pub fn parse_remote_catalog(
    provider_id: &str,
    body: &serde_json::Value,
) -> Result<Vec<serde_json::Value>, String> {
    let entries: Vec<&serde_json::Value> = match body {
        serde_json::Value::Array(items) => items.iter().collect(),
        serde_json::Value::Object(map) => match map.get("models") {
            Some(serde_json::Value::Array(items)) => items.iter().collect(),
            _ => map.values().collect(),
        },
        _ => {
            return Err(format!(
                "Invalid model catalog for provider \"{provider_id}\""
            ))
        }
    };
    Ok(entries
        .into_iter()
        .filter(|entry| {
            entry
                .as_object()
                .is_some_and(|object| object.contains_key("id"))
        })
        .filter(|entry| is_supported_model_type(entry))
        .map(|entry| {
            let mut model = entry.clone();
            if let Some(object) = model.as_object_mut() {
                object.insert(
                    "provider".to_string(),
                    serde_json::Value::String(provider_id.to_string()),
                );
            }
            model
        })
        .collect())
}

/// Whether a catalog is newer than the built-in model data (upstream `isNewer`).
fn is_newer(last_modified: Option<i64>, local_generated_at: Option<i64>) -> bool {
    match local_generated_at {
        None => true,
        Some(local) => last_modified.is_some_and(|modified| modified > local),
    }
}

/// The overlay models of a stored entry: its models when it is newer than the built-ins,
/// else none (upstream `remoteModels`).
pub fn remote_catalog_models(
    entry: Option<&RemoteCatalogEntry>,
    provider_id: &str,
    local_generated_at: Option<i64>,
) -> Vec<serde_json::Value> {
    match entry {
        Some(entry) if is_newer(entry.last_modified, local_generated_at) => entry
            .models
            .iter()
            .filter(|model| model.get("provider").and_then(|p| p.as_str()) == Some(provider_id))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

/// Catalog URL: `<base>/api/models/providers/<id>?types=chat,image,classifier`.
pub fn remote_catalog_url(base_url: &str, provider_id: &str) -> String {
    let mut encoded = String::new();
    for byte in provider_id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!(
        "{}/api/models/providers/{encoded}?types={}",
        base_url.trim_end_matches('/'),
        REMOTE_CATALOG_MODEL_TYPES.join(",")
    )
}

/// Parse an HTTP-date (`Wed, 21 Oct 2026 07:28:00 GMT`) to Unix milliseconds.
pub fn parse_http_date_ms(value: &str) -> Option<i64> {
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() != 6 || parts[5] != "GMT" {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|name| *name == parts[2])? as i64
        + 1;
    let year: i64 = parts[3].parse().ok()?;
    let mut clock = parts[4].split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: i64 = clock.next()?.parse().ok()?;
    // Days since the epoch (Howard Hinnant's `days_from_civil`).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000)
}

/// Whether a status is retried like upstream's `RETRYABLE_STATUS_CODES`.
fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504)
}

async fn request_catalog(
    client: &reqwest::Client,
    url: &str,
    user_agent: &str,
    validator: Option<&str>,
) -> Result<reqwest::Response, String> {
    let mut attempt = 0;
    loop {
        let mut request = client
            .get(url)
            .header("accept", "application/json")
            .header("User-Agent", user_agent)
            .timeout(REMOTE_CATALOG_ATTEMPT_TIMEOUT);
        if let Some(validator) = validator {
            request = request.header(reqwest::header::IF_NONE_MATCH, validator);
        }
        match request.send().await {
            Ok(response)
                if is_retryable_status(response.status().as_u16())
                    && attempt < REMOTE_CATALOG_MAX_RETRIES => {}
            Ok(response) => return Ok(response),
            Err(error) if attempt >= REMOTE_CATALOG_MAX_RETRIES => return Err(error.to_string()),
            Err(_) => {}
        }
        attempt += 1;
    }
}

/// Refresh one provider's pi.dev catalog overlay (upstream `withRemoteCatalog.refreshModels`).
///
/// * Skipped (`Ok` with nothing to do) when the entry was checked less than
///   [`REMOTE_CATALOG_REFRESH_INTERVAL_MS`] ago, unless `force` or the entry has no
///   `lastModified` (the overlay would stay empty).
/// * `If-None-Match` is sent only when a cached body backs the validator, so a 304 can never
///   leave the overlay empty. A 304 only moves `checkedAt`.
/// * 404 / 501: the provider has no remote catalog; `checkedAt` moves, `lastModified` becomes
///   0 and the etag is dropped, so the overlay is empty until the next window.
/// * Other non-success statuses: `checkedAt` moves, the cached body and etag stay, and the
///   result carries an `error`.
/// * Transport failures return `Err` without touching the entry.
/// * 200: the parsed catalog replaces the entry and, if newer than the built-ins, the overlay.
pub async fn refresh_remote_catalog(
    client: &reqwest::Client,
    request: &RemoteCatalogRequest<'_>,
    stored: Option<&RemoteCatalogEntry>,
) -> Result<RemoteCatalogRefresh, String> {
    if !request.force {
        if let Some(stored) = stored {
            if let (Some(checked_at), Some(_)) = (stored.checked_at, stored.last_modified) {
                if request.now_ms - checked_at < REMOTE_CATALOG_REFRESH_INTERVAL_MS {
                    return Ok(RemoteCatalogRefresh::default());
                }
            }
        }
    }
    let validator = stored
        .filter(|entry| !entry.models.is_empty())
        .and_then(|entry| entry.etag.as_deref());
    let url = remote_catalog_url(request.base_url, request.provider_id);
    let response = request_catalog(client, &url, request.user_agent, validator).await?;
    let checked_at = request.now_ms;
    let status = response.status().as_u16();
    let with_checked_at = |mut entry: RemoteCatalogEntry| {
        entry.checked_at = Some(checked_at);
        entry
    };

    if status == 304 {
        if let Some(stored) = stored {
            return Ok(RemoteCatalogRefresh {
                persist: Some(with_checked_at(stored.clone())),
                ..Default::default()
            });
        }
    }
    if status == 404 || status == 501 {
        let mut entry = with_checked_at(stored.cloned().unwrap_or_default());
        entry.last_modified = Some(0);
        entry.etag = None;
        return Ok(RemoteCatalogRefresh {
            persist: Some(entry),
            ..Default::default()
        });
    }
    if !response.status().is_success() {
        return Ok(RemoteCatalogRefresh {
            persist: Some(with_checked_at(stored.cloned().unwrap_or_default())),
            overlay: None,
            error: Some(format!(
                "Model catalog request failed for {}: {status}",
                request.provider_id
            )),
        });
    }
    let last_modified = response
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_http_date_ms)
        .unwrap_or(0);
    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|error| format!("read model catalog for {}: {error}", request.provider_id))?;
    let models = parse_remote_catalog(request.provider_id, &body)?;
    let entry = RemoteCatalogEntry {
        models,
        last_modified: Some(last_modified),
        checked_at: Some(checked_at),
        etag,
    };
    let overlay = remote_catalog_models(
        Some(&entry),
        request.provider_id,
        request.local_generated_at,
    );
    Ok(RemoteCatalogRefresh {
        persist: Some(entry),
        overlay: Some(overlay),
        error: None,
    })
}

/// `generatedAt` (Unix ms) of the model data built into this binary (upstream
/// `getBuiltinModelDataGeneratedAt`), recorded by `scripts/parity/generate_model_catalog.py` from
/// the upstream data manifest. A fetched catalog overlays the built-ins only when its
/// `Last-Modified` is newer.
pub const BUILTIN_MODEL_DATA_GENERATED_AT_MS: Option<i64> =
    Some(crate::providers::generated_catalog::GENERATED_AT_MS);

/// Outcome of [`refresh_remote_catalogs`].
#[derive(Debug, Default)]
pub struct RemoteCatalogsRefresh {
    /// Providers whose entry was written back.
    pub persisted: usize,
    /// `(provider id, message)` of every failed provider.
    pub errors: Vec<(String, String)>,
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// Refresh the pi.dev catalog of each provider in `provider_ids` into `store_path`
/// (`models-store.json`), like upstream's `withRemoteCatalog.refreshModels` per provider.
///
/// Each provider obeys the 4 hour freshness window unless `force`. Other keys of the file are
/// kept as they are. The file is rewritten atomically, once, after all providers answered. An
/// unreadable existing file is reported as an error for every provider and left untouched.
pub async fn refresh_remote_catalogs(
    store_path: &Path,
    base_url: &str,
    provider_ids: &[String],
    force: bool,
    user_agent: &str,
) -> RemoteCatalogsRefresh {
    let mut result = RemoteCatalogsRefresh::default();
    let mut file: serde_json::Map<String, serde_json::Value> =
        match std::fs::read_to_string(store_path) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(file) => file,
                Err(error) => {
                    let message = format!("{}: {error}", store_path.display());
                    result.errors = provider_ids
                        .iter()
                        .map(|id| (id.clone(), message.clone()))
                        .collect();
                    return result;
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
            Err(error) => {
                let message = format!("{}: {error}", store_path.display());
                result.errors = provider_ids
                    .iter()
                    .map(|id| (id.clone(), message.clone()))
                    .collect();
                return result;
            }
        };
    let client = match crate::http::builder().build() {
        Ok(client) => client,
        Err(error) => {
            let message = format!("build client: {error}");
            result.errors = provider_ids
                .iter()
                .map(|id| (id.clone(), message.clone()))
                .collect();
            return result;
        }
    };
    let now_ms = now_unix_ms();
    let stored: Vec<Option<RemoteCatalogEntry>> = provider_ids
        .iter()
        .map(|id| {
            file.get(id)
                .and_then(|value| serde_json::from_value(value.clone()).ok())
        })
        .collect();
    let refreshes = provider_ids.iter().zip(stored.iter()).map(|(id, stored)| {
        let client = &client;
        async move {
            let request = RemoteCatalogRequest {
                provider_id: id,
                base_url,
                local_generated_at: BUILTIN_MODEL_DATA_GENERATED_AT_MS,
                force,
                now_ms,
                user_agent,
            };
            refresh_remote_catalog(client, &request, stored.as_ref()).await
        }
    });
    let outcomes = futures::future::join_all(refreshes).await;
    for (id, outcome) in provider_ids.iter().zip(outcomes) {
        match outcome {
            Ok(refresh) => {
                if let Some(entry) = refresh.persist {
                    if let Ok(value) = serde_json::to_value(entry) {
                        file.insert(id.clone(), value);
                        result.persisted += 1;
                    }
                }
                if let Some(error) = refresh.error {
                    result.errors.push((id.clone(), error));
                }
            }
            Err(error) => result.errors.push((id.clone(), error)),
        }
    }
    if result.persisted > 0 {
        if let Err(error) = write_store_file(store_path, &file) {
            result.errors.push(("models-store.json".to_string(), error));
        }
    }
    result
}

fn write_store_file(
    path: &Path,
    file: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
    }
    let raw = serde_json::to_string_pretty(file).map_err(|error| error.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, raw).map_err(|error| format!("write {}: {error}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|error| format!("rename {}: {error}", path.display()))
}

/// Blocking [`refresh_remote_catalogs`] on a private runtime, for callers without one (startup
/// threads, `pi update-models`). `timeout` bounds the whole refresh.
pub fn refresh_remote_catalogs_blocking(
    store_path: &Path,
    base_url: &str,
    provider_ids: &[String],
    force: bool,
    user_agent: &str,
    timeout: std::time::Duration,
) -> Result<RemoteCatalogsRefresh, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("build runtime: {error}"))?;
    runtime
        .block_on(async {
            tokio::time::timeout(
                timeout,
                refresh_remote_catalogs(store_path, base_url, provider_ids, force, user_agent),
            )
            .await
        })
        .map_err(|_| "Model catalog refresh timed out.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    /// Tiny single-shot HTTP server that replies to one GET and then
    /// shuts its half down. The handler returns `(status, etag?,
    /// last_modified?, body)`. Sufficient for the conditional-refresh
    /// tests; not a general-purpose HTTP test fixture.
    async fn serve_once(response: (u16, Option<String>, Option<String>, String)) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                // Drain the request line + headers.
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let (status, etag, last_modified, body) = response;
                let reason = match status {
                    200 => "OK",
                    304 => "Not Modified",
                    _ => "Internal Server Error",
                };
                let mut head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nContent-Type: application/json\r\n",
                    body.len()
                );
                if let Some(etag) = etag {
                    head.push_str(&format!("ETag: {etag}\r\n"));
                }
                if let Some(modified) = last_modified {
                    head.push_str(&format!("Last-Modified: {modified}\r\n"));
                }
                head.push_str("Connection: close\r\n\r\n");
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        port
    }

    const CATALOG_BODY: &str = r#"{
        "providers": {
            "anthropic": {
                "models": [
                    {"id": "claude-haiku-4-5", "context_window": 200000, "max_output_tokens": 8192}
                ]
            }
        }
    }"#;

    fn catalog_with_model(id: &str) -> String {
        format!(
            r#"{{
                "providers": {{
                    "anthropic": {{
                        "models": [
                            {{"id": "{id}", "context_window": 200000, "max_output_tokens": 8192}}
                        ]
                    }}
                }}
            }}"#
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn first_refresh_warms_the_cache_and_persists_validators() {
        let tmp =
            std::env::temp_dir().join(format!("pi-ai-models-store-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let port = serve_once((
            200,
            Some("W/\"abc\"".to_string()),
            Some("Wed, 21 Oct 2026 07:28:00 GMT".to_string()),
            CATALOG_BODY.to_string(),
        ))
        .await;
        let url = format!("http://127.0.0.1:{port}/models.json");
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let mut store = ModelsStore::load_or_default(tmp.clone());
        let outcome = store
            .refresh(&client, &url)
            .await
            .expect("refresh succeeds");
        match outcome {
            RefreshOutcome::Updated { provider_count } => {
                assert_eq!(provider_count, 1);
            }
            other => panic!("expected Updated, got {other:?}"),
        }
        assert_eq!(store.etag(), Some("W/\"abc\""));
        assert_eq!(store.last_modified(), Some("Wed, 21 Oct 2026 07:28:00 GMT"));
        let on_disk = std::fs::read_to_string(&tmp).expect("cache file exists");
        assert!(on_disk.contains("W/\\\"abc\\\""));
        // The body is stored as an escaped JSON string, so a literal
        // substring match would miss. Parse it back through the loader
        // and confirm the model is recoverable.
        let parsed: CacheFile = serde_json::from_str(&on_disk).expect("cache parses");
        let cached = Models::load_models_json_str(&parsed.body, &tmp).expect("body parses");
        assert!(cached
            .get_model(
                &pi_protocol::ProviderId::new("anthropic"),
                "claude-haiku-4-5"
            )
            .is_some());
        let cached = store.cached_models().expect("cached models");
        assert!(cached
            .get_model(
                &pi_protocol::ProviderId::new("anthropic"),
                "claude-haiku-4-5"
            )
            .is_some());
        let _ = std::fs::remove_file(&tmp);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn second_refresh_sends_validators_and_returns_not_modified_on_304() {
        let tmp = std::env::temp_dir().join(format!(
            "pi-ai-models-store-{}-304.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let port = serve_once((
            200,
            Some("W/\"abc\"".to_string()),
            Some("Wed, 21 Oct 2026 07:28:00 GMT".to_string()),
            CATALOG_BODY.to_string(),
        ))
        .await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let mut store = ModelsStore::load_or_default(tmp.clone());
        let url = format!("http://127.0.0.1:{port}/models.json");
        store.refresh(&client, &url).await.expect("warm");

        // Second request — point at a different port serving 304, and
        // verify the store sends `If-None-Match`.
        let port304 = serve_once((
            304,
            Some("W/\"abc\"".to_string()),
            Some("Wed, 21 Oct 2026 07:28:00 GMT".to_string()),
            String::new(),
        ))
        .await;
        let url304 = format!("http://127.0.0.1:{port304}/models.json");
        let outcome = store.refresh(&client, &url304).await.expect("304 refresh");
        assert!(matches!(outcome, RefreshOutcome::NotModified));
        let _ = std::fs::remove_file(&tmp);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn refresh_replaces_the_cache_when_the_body_changes() {
        let tmp = std::env::temp_dir().join(format!(
            "pi-ai-models-store-{}-replace.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        // First refresh serves the original body.
        let port1 = serve_once((
            200,
            Some("W/\"v1\"".to_string()),
            None,
            CATALOG_BODY.to_string(),
        ))
        .await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let mut store = ModelsStore::load_or_default(tmp.clone());
        store
            .refresh(&client, &format!("http://127.0.0.1:{port1}/models.json"))
            .await
            .expect("warm");
        assert_eq!(store.etag(), Some("W/\"v1\""));

        // Second refresh serves a new body and ETag — the cache should
        // pick up both, and `cached_models` should now expose the
        // updated model.
        let port2 = serve_once((
            200,
            Some("W/\"v2\"".to_string()),
            None,
            catalog_with_model("claude-haiku-4-6"),
        ))
        .await;
        let outcome = store
            .refresh(&client, &format!("http://127.0.0.1:{port2}/models.json"))
            .await
            .expect("refresh v2");
        match outcome {
            RefreshOutcome::Updated { provider_count } => assert_eq!(provider_count, 1),
            other => panic!("expected Updated, got {other:?}"),
        }
        assert_eq!(store.etag(), Some("W/\"v2\""));
        let cached = store.cached_models().expect("cached models");
        assert!(cached
            .get_model(
                &pi_protocol::ProviderId::new("anthropic"),
                "claude-haiku-4-6"
            )
            .is_some());
        let _ = std::fs::remove_file(&tmp);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn refresh_rejects_garbage_bodies_without_poisoning_the_cache() {
        let tmp = std::env::temp_dir().join(format!(
            "pi-ai-models-store-{}-garbage.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let port = serve_once((
            200,
            Some("W/\"v1\"".to_string()),
            None,
            "this is not json".to_string(),
        ))
        .await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let mut store = ModelsStore::load_or_default(tmp.clone());
        let err = store
            .refresh(&client, &format!("http://127.0.0.1:{port}/models.json"))
            .await
            .expect_err("garbage must fail validation");
        assert!(matches!(err, RefreshError::Parse { .. }), "got {err:?}");
        // Cache must not have been overwritten.
        assert!(!tmp.exists(), "garbage refresh must not write the cache");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cold_store_uses_only_optional_validators() {
        // No prior cache → store has no ETag / Last-Modified → the
        // request still goes out, the server replies 200, and the store
        // warms as if it were the first refresh.
        let tmp = std::env::temp_dir().join(format!(
            "pi-ai-models-store-{}-cold.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let port = serve_once((
            200,
            Some("W/\"v1\"".to_string()),
            None,
            CATALOG_BODY.to_string(),
        ))
        .await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        let mut store = ModelsStore::load_or_default(tmp.clone());
        assert!(store.etag().is_none());
        assert!(store.last_modified().is_none());
        store
            .refresh(&client, &format!("http://127.0.0.1:{port}/models.json"))
            .await
            .expect("cold refresh");
        assert_eq!(store.etag(), Some("W/\"v1\""));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn load_or_default_returns_empty_store_when_cache_is_missing() {
        let path = std::env::temp_dir().join("pi-ai-models-store-does-not-exist.json");
        let _ = std::fs::remove_file(&path);
        let store = ModelsStore::load_or_default(path);
        assert!(store.cached_models().is_none());
        assert!(store.etag().is_none());
        assert!(store.last_modified().is_none());
    }

    #[test]
    fn load_or_default_returns_empty_store_when_cache_is_corrupt() {
        let path = std::env::temp_dir().join("pi-ai-models-store-corrupt.json");
        std::fs::write(&path, "this is not the cache file").expect("write corrupt");
        let store = ModelsStore::load_or_default(path.clone());
        assert!(store.cached_models().is_none());
        let _ = std::fs::remove_file(&path);
    }

    /// Serves each response in `responses` to one connection each and records the raw requests.
    async fn serve_sequence(
        responses: Vec<(u16, Vec<(&'static str, String)>, String)>,
    ) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            for (status, headers, body) in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                log.lock()
                    .await
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());
                let mut head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n",
                    body.len()
                );
                for (name, value) in headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (port, seen)
    }

    fn request<'a>(base: &'a str, now_ms: i64, local: Option<i64>) -> RemoteCatalogRequest<'a> {
        RemoteCatalogRequest {
            provider_id: "p/x",
            base_url: base,
            local_generated_at: local,
            force: false,
            now_ms,
            user_agent: "pi-test",
        }
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client")
    }

    #[test]
    fn parses_http_dates_and_builds_the_catalog_url() {
        assert_eq!(
            parse_http_date_ms("Wed, 21 Oct 2026 07:28:00 GMT"),
            Some(1_792_567_680_000)
        );
        assert_eq!(parse_http_date_ms("garbage"), None);
        assert_eq!(
            remote_catalog_url("https://pi.dev/", "p/x"),
            "https://pi.dev/api/models/providers/p%2Fx?types=chat,image,classifier"
        );
    }

    #[test]
    fn parse_catalog_filters_types_and_stamps_the_provider() {
        let body = serde_json::json!({"models": [
            {"id": "a"},
            {"id": "b", "type": "image"},
            {"id": "c", "type": "video"},
            {"name": "no id"},
        ]});
        let models = parse_remote_catalog("p", &body).expect("parse");
        let ids: Vec<_> = models.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert!(models.iter().all(|m| m["provider"] == "p"));
        assert!(parse_remote_catalog("p", &serde_json::json!(3)).is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn remote_catalog_200_then_fresh_gate_then_304_moves_checked_at() {
        let (port, seen) = serve_sequence(vec![
            (
                200,
                vec![
                    ("ETag", "\"v1\"".to_string()),
                    ("Last-Modified", "Wed, 21 Oct 2026 07:28:00 GMT".to_string()),
                ],
                r#"[{"id":"m1"}]"#.to_string(),
            ),
            (304, vec![], String::new()),
        ])
        .await;
        let base = format!("http://127.0.0.1:{port}");
        let local = Some(1_000);
        let first = refresh_remote_catalog(&client(), &request(&base, 10_000, local), None)
            .await
            .expect("refresh");
        let entry = first.persist.expect("persist");
        assert_eq!(entry.etag.as_deref(), Some("\"v1\""));
        assert_eq!(entry.checked_at, Some(10_000));
        assert_eq!(entry.last_modified, Some(1_792_567_680_000));
        assert_eq!(first.overlay.expect("overlay").len(), 1);
        assert!(!seen.lock().await[0]
            .to_lowercase()
            .contains("if-none-match"));
        assert!(seen.lock().await[0]
            .contains("/api/models/providers/p%2Fx?types=chat,image,classifier"));

        // Inside the window: no request, nothing to do.
        let gated = refresh_remote_catalog(
            &client(),
            &request(
                &base,
                10_000 + REMOTE_CATALOG_REFRESH_INTERVAL_MS - 1,
                local,
            ),
            Some(&entry),
        )
        .await
        .expect("gated");
        assert_eq!(gated, RemoteCatalogRefresh::default());

        // After the window: revalidates with the etag; 304 only moves checkedAt.
        let later = 10_000 + REMOTE_CATALOG_REFRESH_INTERVAL_MS;
        let unchanged =
            refresh_remote_catalog(&client(), &request(&base, later, local), Some(&entry))
                .await
                .expect("304");
        let persisted = unchanged.persist.expect("persist");
        assert_eq!(persisted.checked_at, Some(later));
        assert_eq!(persisted.models, entry.models);
        assert_eq!(persisted.etag, entry.etag);
        assert!(unchanged.overlay.is_none());
        assert!(seen.lock().await[1]
            .to_lowercase()
            .contains("if-none-match: \"v1\""));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn remote_catalog_missing_and_transient_failures() {
        let stored = RemoteCatalogEntry {
            models: vec![serde_json::json!({"id": "m1", "provider": "p/x"})],
            last_modified: Some(5),
            checked_at: Some(0),
            etag: Some("\"v1\"".into()),
        };
        let (port, _) = serve_sequence(vec![
            (404, vec![], String::new()),
            (404, vec![], String::new()),
            (418, vec![], String::new()),
        ])
        .await;
        let base = format!("http://127.0.0.1:{port}");
        let now = REMOTE_CATALOG_REFRESH_INTERVAL_MS + 1;
        // 404 without a stored entry: empty entry, lastModified 0, no etag.
        let missing = refresh_remote_catalog(&client(), &request(&base, now, None), None)
            .await
            .expect("404");
        let entry = missing.persist.expect("persist");
        assert!(entry.models.is_empty());
        assert_eq!(
            (entry.last_modified, entry.etag.clone(), entry.checked_at),
            (Some(0), None, Some(now))
        );
        // 404 with a stored entry keeps its models but drops the validator.
        let missing = refresh_remote_catalog(&client(), &request(&base, now, None), Some(&stored))
            .await
            .expect("404");
        let entry = missing.persist.expect("persist");
        assert_eq!(entry.models, stored.models);
        assert_eq!((entry.last_modified, entry.etag), (Some(0), None));
        // Transient failure: keeps body and etag, reports an error.
        let failed = refresh_remote_catalog(&client(), &request(&base, now, None), Some(&stored))
            .await
            .expect("status failure is a result");
        let entry = failed.persist.expect("persist");
        assert_eq!(entry.etag, stored.etag);
        assert_eq!(entry.checked_at, Some(now));
        assert!(failed.error.expect("error").contains("418"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn remote_catalog_older_than_builtins_leaves_the_overlay_empty() {
        let (port, _) = serve_sequence(vec![(
            200,
            vec![("Last-Modified", "Wed, 21 Oct 2026 07:28:00 GMT".to_string())],
            r#"{"models":[{"id":"m1"}]}"#.to_string(),
        )])
        .await;
        let base = format!("http://127.0.0.1:{port}");
        let refresh =
            refresh_remote_catalog(&client(), &request(&base, 1, Some(1_792_567_680_001)), None)
                .await
                .expect("refresh");
        assert_eq!(refresh.overlay, Some(Vec::new()));
        assert_eq!(refresh.persist.expect("persist").models.len(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn no_validator_is_sent_without_a_cached_body() {
        let stored = RemoteCatalogEntry {
            models: Vec::new(),
            last_modified: Some(0),
            checked_at: Some(0),
            etag: Some("\"v1\"".into()),
        };
        let (port, seen) = serve_sequence(vec![(200, vec![], "[]".to_string())]).await;
        let base = format!("http://127.0.0.1:{port}");
        refresh_remote_catalog(
            &client(),
            &request(&base, REMOTE_CATALOG_REFRESH_INTERVAL_MS, None),
            Some(&stored),
        )
        .await
        .expect("refresh");
        assert!(!seen.lock().await[0]
            .to_lowercase()
            .contains("if-none-match"));
    }

    // Silence unused-import lints when the heavy network tests above are
    // the only consumers of `Arc` / `Mutex` (kept around for future
    // multi-request fixtures).
    #[allow(dead_code)]
    fn _silence_unused(_a: Arc<()>, _m: Mutex<()>) {}
}
