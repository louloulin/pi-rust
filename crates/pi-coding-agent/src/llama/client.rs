//! llama.cpp router-mode HTTP client (upstream `extensions/llama/client.ts`).

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Status block of one catalog entry. `value` is kept as the server's string
/// (`unloaded`, `loading`, `loaded`, `downloading`, `sleeping`) so a newer
/// server's extra states do not fail the whole catalog.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct LlamaStatus {
    /// Lifecycle state.
    pub value: String,
    /// Launch arguments of the model process.
    #[serde(default)]
    pub args: Vec<String>,
    /// The last load failed.
    #[serde(default)]
    pub failed: bool,
    /// Exit code of the failed process.
    #[serde(default)]
    pub exit_code: Option<i64>,
    /// Per-file download progress.
    #[serde(default)]
    pub progress: Option<Value>,
}

/// `architecture` block.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct LlamaArchitecture {
    /// Accepted modalities (`text`, `image`).
    #[serde(default)]
    pub input_modalities: Vec<String>,
    /// Produced modalities (`text`, `decisions`).
    #[serde(default)]
    pub output_modalities: Vec<String>,
}

/// `meta` block.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct LlamaMeta {
    /// Runtime context size.
    #[serde(default)]
    pub n_ctx: Option<u64>,
    /// Training context size.
    #[serde(default)]
    pub n_ctx_train: Option<u64>,
    /// Size in bytes.
    #[serde(default)]
    pub size: Option<u64>,
}

/// One entry of `GET /models`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct LlamaModelInfo {
    /// Model id.
    pub id: String,
    /// Alternative names.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Lifecycle.
    pub status: LlamaStatus,
    /// Modalities.
    #[serde(default)]
    pub architecture: Option<LlamaArchitecture>,
    /// Where the entry comes from (`preset`, `cache`, ...).
    #[serde(default)]
    pub source: Option<String>,
    /// Runtime metadata.
    #[serde(default)]
    pub meta: Option<LlamaMeta>,
}

impl LlamaModelInfo {
    /// `loaded` or `sleeping`.
    pub fn is_loaded(&self) -> bool {
        matches!(self.status.value.as_str(), "loaded" | "sleeping")
    }
}

/// `GET /props` fields pi reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LlamaServerProps {
    /// Router autoload flag.
    pub models_autoload: Option<bool>,
    /// Chat template of a loaded model.
    pub chat_template: Option<String>,
}

/// One `/models/sse` event.
#[derive(Debug, Clone, PartialEq)]
pub struct LlamaModelEvent {
    /// Model the event is about.
    pub model: String,
    /// Event name.
    pub event: String,
    /// Event payload.
    pub data: Option<Value>,
}

/// Progress of a load or download.
#[derive(Debug, Clone, PartialEq)]
pub struct LlamaProgress {
    /// Short description.
    pub message: String,
    /// 0..=1 when known.
    pub ratio: Option<f64>,
    /// Extra text such as byte counts.
    pub detail: Option<String>,
}

/// Progress callback.
pub type OnProgress = Arc<dyn Fn(LlamaProgress) + Send + Sync>;

fn error_message(payload: Option<&Value>, fallback: &str) -> String {
    payload
        .and_then(|p| p.get("error"))
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

/// Progress of a model load event (`progress.{stages,current|stage,value}`).
pub fn parse_load_progress(data: &Value) -> Option<LlamaProgress> {
    let progress = data.get("progress")?.as_object()?;
    let stage = progress
        .get("current")
        .and_then(Value::as_str)
        .or_else(|| progress.get("stage").and_then(Value::as_str));
    let stages: Vec<&str> = progress
        .get("stages")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let stage_ratio = progress
        .get("value")
        .and_then(Value::as_f64)
        .map(|v| v.clamp(0.0, 1.0));
    let mut ratio = stage_ratio;
    if let Some(stage) = stage {
        if !stages.is_empty() {
            if let Some(index) = stages.iter().position(|s| *s == stage) {
                ratio = Some((index as f64 + stage_ratio.unwrap_or(0.0)) / stages.len() as f64);
            }
        }
    }
    Some(LlamaProgress {
        message: match stage {
            Some(stage) => format!("Loading {}", stage.replace('_', " ")),
            None => "Loading model".to_string(),
        },
        ratio,
        detail: None,
    })
}

/// Progress of a download event: summed `{done,total}` over the files.
pub fn parse_download_progress(data: &Value) -> Option<LlamaProgress> {
    let files = data
        .get("progress")
        .filter(|p| p.is_object())
        .unwrap_or(data);
    let (mut done, mut total) = (0.0_f64, 0.0_f64);
    for value in files.as_object()?.values() {
        let (Some(d), Some(t)) = (
            value.get("done").and_then(Value::as_f64),
            value.get("total").and_then(Value::as_f64),
        ) else {
            continue;
        };
        done += d;
        total += t;
    }
    if total <= 0.0 {
        return None;
    }
    Some(LlamaProgress {
        message: "Downloading model".to_string(),
        ratio: Some(done / total),
        detail: Some(format!(
            "{} / {}",
            format_bytes(done as u64),
            format_bytes(total as u64)
        )),
    })
}

/// `1.50 MiB` style size.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = units[0];
    for next in &units[1..] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    if value >= 10.0 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.2} {unit}")
    }
}

/// The management URL of a server: http(s) only, no query / fragment /
/// trailing slash / `/v1` suffix.
pub fn normalize_llama_server_url(value: &str) -> Result<String, String> {
    let mut url = url::Url::parse(value.trim()).map_err(|e| format!("Invalid server URL: {e}"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("Server URL must use http or https".to_string());
    }
    url.set_fragment(None);
    url.set_query(None);
    let path = url.path().trim_end_matches('/');
    let path = path.strip_suffix("/v1").unwrap_or(path);
    let path = if path.is_empty() { "/" } else { path };
    let path = path.to_string();
    url.set_path(&path);
    Ok(url.to_string().trim_end_matches('/').to_string())
}

/// The OpenAI-compatible base URL (`<server>/v1`).
pub fn llama_inference_url(server_url: &str) -> Result<String, String> {
    Ok(format!("{}/v1", normalize_llama_server_url(server_url)?))
}

/// Split complete SSE frames off `buffer` and return their `data:` payloads.
pub fn drain_sse_frames(buffer: &mut String) -> Vec<String> {
    if buffer.contains('\r') {
        *buffer = buffer.replace("\r\n", "\n");
    }
    let mut out = Vec::new();
    while let Some(boundary) = buffer.find("\n\n") {
        let frame: String = buffer.drain(..boundary + 2).collect();
        let data = frame
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim_start)
            .collect::<Vec<_>>()
            .join("\n");
        if !data.is_empty() {
            out.push(data);
        }
    }
    out
}

/// A llama.cpp router server.
#[derive(Debug, Clone)]
pub struct LlamaClient {
    server_url: String,
    api_key: Option<String>,
    http: reqwest::Client,
}

impl LlamaClient {
    /// `server_url` is normalized; a bad scheme is an error.
    pub fn new(server_url: &str, api_key: Option<String>) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            server_url: normalize_llama_server_url(server_url)?,
            api_key: api_key.filter(|k| !k.is_empty()),
            http,
        })
    }

    /// Normalized management URL.
    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    fn builder(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.server_url));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        request
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut request = self.builder(method, path).timeout(REQUEST_TIMEOUT);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|e| connection_error(&e))?;
        let status = response.status();
        let payload = response.json::<Value>().await.ok();
        if !status.is_success() {
            return Err(error_message(
                payload.as_ref(),
                &format!("llama.cpp returned HTTP {}", status.as_u16()),
            ));
        }
        Ok(payload.unwrap_or(Value::Null))
    }

    /// `GET /models` (`?reload=1` re-scans the cache).
    pub async fn list(&self, reload: bool) -> Result<Vec<LlamaModelInfo>, String> {
        let path = if reload {
            "/models?reload=1"
        } else {
            "/models"
        };
        let payload = self.request(reqwest::Method::GET, path, None).await?;
        let Some(data) = payload.get("data").and_then(Value::as_array) else {
            return Err("llama.cpp returned an invalid model catalog".to_string());
        };
        data.iter()
            .map(|entry| serde_json::from_value::<LlamaModelInfo>(entry.clone()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "Server is not running in llama.cpp router mode".to_string())
    }

    /// `GET /props`, for one model without autoloading it when `model` is set.
    pub async fn props(&self, model: Option<&str>) -> Result<LlamaServerProps, String> {
        let path = match model {
            Some(model) => {
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("model", model)
                    .append_pair("autoload", "false")
                    .finish();
                format!("/props?{query}")
            }
            None => "/props".to_string(),
        };
        let payload = self.request(reqwest::Method::GET, &path, None).await?;
        Ok(LlamaServerProps {
            models_autoload: payload.get("models_autoload").and_then(Value::as_bool),
            chat_template: payload
                .get("chat_template")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }

    /// `POST /models/load`.
    pub async fn load(&self, model: &str) -> Result<(), String> {
        self.request(
            reqwest::Method::POST,
            "/models/load",
            Some(json!({ "model": model })),
        )
        .await
        .map(|_| ())
    }

    /// `POST /models/unload`.
    pub async fn unload(&self, model: &str) -> Result<(), String> {
        self.request(
            reqwest::Method::POST,
            "/models/unload",
            Some(json!({ "model": model })),
        )
        .await
        .map(|_| ())
    }

    /// Unload, then poll until the model reports `unloaded` (or vanishes).
    pub async fn unload_and_wait(
        &self,
        model: &str,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.unload(model).await?;
        loop {
            let models = self.list(false).await?;
            match models.iter().find(|m| m.id == model) {
                None => return Ok(()),
                Some(entry) if entry.status.value == "unloaded" => return Ok(()),
                _ => {}
            }
            sleep(Duration::from_millis(100), cancel).await?;
        }
    }

    /// `POST /models` starts a download.
    pub async fn download(&self, model: &str) -> Result<(), String> {
        self.request(
            reqwest::Method::POST,
            "/models",
            Some(json!({ "model": model })),
        )
        .await
        .map(|_| ())
    }

    /// Follow `GET /models/sse` until the stream ends or `cancel` fires.
    /// Malformed events are ignored; catalog polling stays authoritative.
    pub async fn watch(
        &self,
        on_event: impl Fn(LlamaModelEvent),
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        use futures::StreamExt;
        let response = self
            .builder(reqwest::Method::GET, "/models/sse")
            .send()
            .await
            .map_err(|e| connection_error(&e))?;
        if !response.status().is_success() {
            return Err(format!(
                "llama.cpp SSE returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let mut stream = response.bytes_stream();
        let mut buffer = String::new();
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                chunk = stream.next() => chunk,
            };
            let Some(chunk) = chunk else { return Ok(()) };
            let chunk = chunk.map_err(|e| e.to_string())?;
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            for data in drain_sse_frames(&mut buffer) {
                let Ok(value) = serde_json::from_str::<Value>(&data) else {
                    continue;
                };
                let (Some(model), Some(event)) = (
                    value.get("model").and_then(Value::as_str),
                    value.get("event").and_then(Value::as_str),
                ) else {
                    continue;
                };
                on_event(LlamaModelEvent {
                    model: model.to_string(),
                    event: event.to_string(),
                    data: value.get("data").cloned(),
                });
            }
        }
    }

    /// Load `model` and wait for it to be `loaded`, reporting SSE progress.
    pub async fn load_and_wait(
        &self,
        model: &str,
        on_progress: OnProgress,
        cancel: &CancellationToken,
    ) -> Result<LlamaModelInfo, String> {
        #[derive(Default)]
        struct Seen {
            loaded: bool,
            error: Option<String>,
        }
        let seen = Arc::new(Mutex::new(Seen::default()));
        let watcher = cancel.child_token();
        let watch_task = {
            let client = self.clone();
            let model = model.to_string();
            let seen = seen.clone();
            let on_progress = on_progress.clone();
            let token = watcher.clone();
            tokio::spawn(async move {
                let _ = client
                    .watch(
                        |event| {
                            if event.model != model
                                || (event.event != "model_status" && event.event != "status_change")
                            {
                                return;
                            }
                            let status = event
                                .data
                                .as_ref()
                                .and_then(|d| d.get("status"))
                                .and_then(Value::as_str);
                            match status {
                                Some("loaded") => seen.lock().loaded = true,
                                Some("unloaded") => {
                                    seen.lock().error = Some("Model failed to load".to_string())
                                }
                                _ => {}
                            }
                            if let Some(progress) =
                                event.data.as_ref().and_then(parse_load_progress)
                            {
                                on_progress(progress);
                            }
                        },
                        &token,
                    )
                    .await;
            })
        };
        let result = async {
            self.load(model).await?;
            on_progress(LlamaProgress {
                message: "Loading model".into(),
                ratio: None,
                detail: None,
            });
            loop {
                if cancel.is_cancelled() {
                    return Err("Cancelled".to_string());
                }
                let models = self.list(false).await?;
                let entry = models.into_iter().find(|m| m.id == model);
                if let Some(entry) = entry.as_ref().filter(|e| e.status.value == "loaded") {
                    return Ok(entry.clone());
                }
                let (event_loaded, event_error) = {
                    let seen = seen.lock();
                    (seen.loaded, seen.error.clone())
                };
                if event_loaded && entry.is_none() {
                    return Ok(LlamaModelInfo {
                        id: model.to_string(),
                        status: LlamaStatus {
                            value: "loaded".into(),
                            ..LlamaStatus::default()
                        },
                        ..LlamaModelInfo::default()
                    });
                }
                if entry.as_ref().is_some_and(|e| e.status.failed) || event_error.is_some() {
                    return Err(match entry.as_ref().and_then(|e| e.status.exit_code) {
                        Some(code) => format!("Model exited with code {code}"),
                        None => event_error.unwrap_or_else(|| "Model failed to load".into()),
                    });
                }
                sleep(Duration::from_millis(250), cancel).await?;
            }
        }
        .await;
        watcher.cancel();
        watch_task.abort();
        result
    }

    /// Download `model` and return the reloaded catalog once it finished.
    pub async fn download_and_wait(
        &self,
        model: &str,
        on_progress: OnProgress,
        cancel: &CancellationToken,
    ) -> Result<Vec<LlamaModelInfo>, String> {
        #[derive(Default)]
        struct Seen {
            finished: bool,
            failure: Option<String>,
            downloading: bool,
        }
        let seen = Arc::new(Mutex::new(Seen::default()));
        let watcher = cancel.child_token();
        let watch_task = {
            let client = self.clone();
            let model = model.to_string();
            let seen = seen.clone();
            let on_progress = on_progress.clone();
            let token = watcher.clone();
            tokio::spawn(async move {
                let _ = client
                    .watch(
                        |event| {
                            if event.model != model {
                                return;
                            }
                            match event.event.as_str() {
                                "download_finished" => seen.lock().finished = true,
                                "download_failed" => {
                                    seen.lock().failure =
                                        Some(error_message(event.data.as_ref(), "Download failed"))
                                }
                                "download_progress" => {
                                    seen.lock().downloading = true;
                                    if let Some(p) =
                                        event.data.as_ref().and_then(parse_download_progress)
                                    {
                                        on_progress(p);
                                    }
                                }
                                _ => {}
                            }
                        },
                        &token,
                    )
                    .await;
            })
        };
        let result = async {
            self.download(model).await?;
            on_progress(LlamaProgress {
                message: "Downloading model".into(),
                ratio: None,
                detail: None,
            });
            let mut polls = 0;
            loop {
                if cancel.is_cancelled() {
                    return Err("Cancelled".to_string());
                }
                if let Some(failure) = seen.lock().failure.clone() {
                    return Err(failure);
                }
                let models = self.list(false).await?;
                polls += 1;
                let entry = models.iter().find(|m| m.id == model);
                if let Some(entry) = entry.filter(|e| e.status.value == "downloading") {
                    seen.lock().downloading = true;
                    if let Some(p) = entry
                        .status
                        .progress
                        .as_ref()
                        .and_then(parse_download_progress)
                    {
                        on_progress(p);
                    }
                } else {
                    let (finished, downloading) = {
                        let seen = seen.lock();
                        (seen.finished, seen.downloading)
                    };
                    if finished || (entry.is_some() && (downloading || polls >= 2)) {
                        return self.list(true).await;
                    }
                }
                sleep(Duration::from_millis(500), cancel).await?;
            }
        }
        .await;
        watcher.cancel();
        watch_task.abort();
        result
    }
}

async fn sleep(duration: Duration, cancel: &CancellationToken) -> Result<(), String> {
    tokio::select! {
        _ = cancel.cancelled() => Err("Cancelled".to_string()),
        _ = tokio::time::sleep(duration) => Ok(()),
    }
}

fn connection_error(error: &reqwest::Error) -> String {
    if error.is_timeout() || error.is_connect() {
        "Could not connect to the server.".to_string()
    } else {
        error.to_string()
    }
}
