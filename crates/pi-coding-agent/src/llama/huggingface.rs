//! Hugging Face GGUF search for `/llama` downloads (upstream
//! `extensions/llama/huggingface.ts`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

const DEFAULT_HUGGING_FACE_URL: &str = "https://huggingface.co";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

fn quantization_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[-_.])((?:UD-)?(?:IQ\d(?:_[A-Z0-9]+)+|Q\d(?:_[A-Z0-9]+)+|BF16|F16|F32|MXFP\d(?:_[A-Z0-9]+)*))$",
        )
        .expect("quantization pattern")
    })
}

fn shard_suffix() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"-\d{5}-of-\d{5}$").expect("shard pattern"))
}

/// A search hit.
#[derive(Debug, Clone, PartialEq)]
pub struct HuggingFaceModel {
    /// `owner/name`.
    pub id: String,
    /// Download count.
    pub downloads: u64,
}

/// One quantization of a repository.
#[derive(Debug, Clone, PartialEq)]
pub struct HuggingFaceQuantization {
    /// Upper-case name such as `Q4_K_M`.
    pub name: String,
    /// Total bytes when every shard reported a size.
    pub size: Option<u64>,
}

/// Gating of a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gated {
    /// Open.
    No,
    /// Terms must be accepted.
    Auto,
    /// A maintainer approves each user.
    Manual,
}

/// Repository details.
#[derive(Debug, Clone, PartialEq)]
pub struct HuggingFaceModelDetails {
    /// Canonical id.
    pub id: String,
    /// Access gating.
    pub gated: Gated,
    /// Quantizations, `Q4_K_M` first, then by size.
    pub quantizations: Vec<HuggingFaceQuantization>,
}

fn payload_error(payload: Option<&Value>, fallback: &str) -> String {
    payload
        .and_then(|p| p.get("error"))
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn parse_rate_limit_delay(value: Option<&str>) -> Option<u64> {
    let value = value?;
    let index = value.find("t=")?;
    if index > 0 && !value[..index].ends_with(';') {
        return None;
    }
    let digits: String = value[index + 2..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// `HF_TOKEN`, else the first readable token file (`HF_TOKEN_PATH`,
/// `$HF_HOME/token`, `$XDG_CACHE_HOME/huggingface/token`,
/// `~/.cache/huggingface/token`).
pub fn find_hugging_face_token(env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(token) = env("HF_TOKEN")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
    {
        return Some(token);
    }
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !paths.contains(&path) {
            paths.push(path);
        }
    };
    if let Some(path) = env("HF_TOKEN_PATH").filter(|p| !p.is_empty()) {
        push(PathBuf::from(path));
    }
    if let Some(home) = env("HF_HOME").filter(|p| !p.is_empty()) {
        push(PathBuf::from(home).join("token"));
    }
    if let Some(cache) = env("XDG_CACHE_HOME").filter(|p| !p.is_empty()) {
        push(PathBuf::from(cache).join("huggingface").join("token"));
    }
    if let Some(home) = crate::paths::home_dir() {
        push(home.join(".cache").join("huggingface").join("token"));
    }
    paths.into_iter().find_map(|path| {
        let token = std::fs::read_to_string(path).ok()?.trim().to_string();
        (!token.is_empty()).then_some(token)
    })
}

/// Hugging Face API client.
#[derive(Clone)]
pub struct HuggingFaceClient {
    token: Option<String>,
    base_url: String,
    http: reqwest::Client,
}

impl HuggingFaceClient {
    /// `base_url` defaults to `https://huggingface.co`.
    pub fn new(token: Option<String>, base_url: Option<&str>) -> Self {
        Self {
            token,
            base_url: base_url
                .unwrap_or(DEFAULT_HUGGING_FACE_URL)
                .trim_end_matches('/')
                .to_string(),
            http: reqwest::Client::new(),
        }
    }

    async fn request(&self, path: &str) -> Result<Value, String> {
        let mut request = self
            .http
            .get(format!("{}{path}", self.base_url))
            .timeout(REQUEST_TIMEOUT);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let headers = response.headers().clone();
        let payload = response.json::<Value>().await.ok();
        if status.is_success() {
            return payload.ok_or_else(|| "Hugging Face returned an invalid response".to_string());
        }
        if status.as_u16() == 429 {
            let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
            let delay = header("retry-after")
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|d| *d > 0)
                .or_else(|| parse_rate_limit_delay(header("ratelimit")));
            return Err(match delay {
                Some(delay) => format!("Hugging Face rate limit reached; retry in {delay}s"),
                None => "Hugging Face rate limit reached".to_string(),
            });
        }
        Err(payload_error(
            payload.as_ref(),
            &format!("Hugging Face returned HTTP {}", status.as_u16()),
        ))
    }

    /// Top 20 GGUF repositories matching `query`, by downloads.
    pub async fn search(&self, query: &str) -> Result<Vec<HuggingFaceModel>, String> {
        let params = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("search", query)
            .append_pair("filter", "gguf")
            .append_pair("sort", "downloads")
            .append_pair("direction", "-1")
            .append_pair("limit", "20")
            .finish();
        let payload = self.request(&format!("/api/models?{params}")).await?;
        let Some(items) = payload.as_array() else {
            return Err("Hugging Face returned invalid search results".to_string());
        };
        Ok(items
            .iter()
            .filter_map(|item| {
                Some(HuggingFaceModel {
                    id: item.get("id")?.as_str()?.to_string(),
                    downloads: item.get("downloads").and_then(Value::as_u64).unwrap_or(0),
                })
            })
            .collect())
    }

    /// Quantizations and gating of `id`.
    pub async fn details(&self, id: &str) -> Result<HuggingFaceModelDetails, String> {
        let encoded: Vec<String> = id
            .split('/')
            .map(|part| url::form_urlencoded::byte_serialize(part.as_bytes()).collect::<String>())
            .collect();
        let payload = self
            .request(&format!("/api/models/{}?blobs=true", encoded.join("/")))
            .await?;
        if !payload.is_object() {
            return Err("Hugging Face returned invalid model details".to_string());
        }
        Ok(parse_details(&payload, id))
    }
}

/// Group `.gguf` siblings by quantization (shards summed, `mmproj` skipped).
pub fn parse_details(payload: &Value, fallback_id: &str) -> HuggingFaceModelDetails {
    let mut sizes: BTreeMap<String, (u64, bool)> = BTreeMap::new();
    for file in payload
        .get("siblings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = file.get("rfilename").and_then(Value::as_str) else {
            continue;
        };
        if !name.to_lowercase().ends_with(".gguf") {
            continue;
        }
        let filename = name.rsplit('/').next().unwrap_or(name);
        if filename.to_lowercase().starts_with("mmproj") {
            continue;
        }
        let stem = &filename[..filename.len() - 5];
        let stem = shard_suffix().replace(stem, "");
        let Some(quantization) = quantization_pattern()
            .captures(&stem)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_uppercase())
        else {
            continue;
        };
        let entry = sizes.entry(quantization).or_insert((0, true));
        match file.get("size").and_then(Value::as_u64) {
            Some(size) => entry.0 += size,
            None => entry.1 = false,
        }
    }
    let mut quantizations: Vec<HuggingFaceQuantization> = sizes
        .into_iter()
        .map(|(name, (total, complete))| HuggingFaceQuantization {
            name,
            size: complete.then_some(total),
        })
        .collect();
    quantizations.sort_by(|left, right| {
        let recommended = |q: &HuggingFaceQuantization| q.name != "Q4_K_M";
        recommended(left)
            .cmp(&recommended(right))
            .then_with(|| {
                left.size
                    .unwrap_or(u64::MAX)
                    .cmp(&right.size.unwrap_or(u64::MAX))
            })
            .then_with(|| left.name.cmp(&right.name))
    });
    HuggingFaceModelDetails {
        id: payload
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(fallback_id)
            .to_string(),
        gated: match payload.get("gated").and_then(Value::as_str) {
            Some("auto") => Gated::Auto,
            Some("manual") => Gated::Manual,
            _ => Gated::No,
        },
        quantizations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_shards_and_skips_mmproj() {
        let payload = json!({
            "id": "org/model-GGUF",
            "gated": "manual",
            "siblings": [
                {"rfilename": "model-Q8_0.gguf", "size": 800},
                {"rfilename": "model-Q4_K_M-00001-of-00002.gguf", "size": 100},
                {"rfilename": "sub/model-Q4_K_M-00002-of-00002.gguf", "size": 150},
                {"rfilename": "mmproj-model-F16.gguf", "size": 5},
                {"rfilename": "model-UD-IQ2_XXS.gguf"},
                {"rfilename": "README.md", "size": 1},
            ]
        });
        let details = parse_details(&payload, "fallback");
        assert_eq!(details.id, "org/model-GGUF");
        assert_eq!(details.gated, Gated::Manual);
        let names: Vec<_> = details
            .quantizations
            .iter()
            .map(|q| (q.name.as_str(), q.size))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Q4_K_M", Some(250)),
                ("Q8_0", Some(800)),
                ("UD-IQ2_XXS", None)
            ]
        );
    }

    #[test]
    fn rate_limit_header_is_parsed() {
        assert_eq!(parse_rate_limit_delay(Some("\"api\";r=0;t=42")), Some(42));
        assert_eq!(parse_rate_limit_delay(Some("t=7")), Some(7));
        assert_eq!(parse_rate_limit_delay(Some("at=7")), None);
        assert_eq!(parse_rate_limit_delay(None), None);
    }

    #[test]
    fn token_comes_from_env_before_files() {
        let env = |name: &str| (name == "HF_TOKEN").then(|| " abc ".to_string());
        assert_eq!(find_hugging_face_token(&env).as_deref(), Some("abc"));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tok");
        std::fs::write(&file, "from-file\n").unwrap();
        let path = file.display().to_string();
        let env = move |name: &str| (name == "HF_TOKEN_PATH").then(|| path.clone());
        assert_eq!(find_hugging_face_token(&env).as_deref(), Some("from-file"));
    }
}
