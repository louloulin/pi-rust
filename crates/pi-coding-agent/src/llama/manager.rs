//! The `/llama` command flow (upstream `extensions/llama/index.ts`): read the
//! catalog, show the model list, and run load / unload / download actions
//! through [`LlamaUi`]. Registry side effects (publishing the catalog as the
//! `llama.cpp` provider, notifications) go through [`ManagerHost`].

use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;

use super::client::{format_bytes, LlamaClient, LlamaModelInfo};
use super::huggingface::{find_hugging_face_token, Gated, HuggingFaceClient};
use super::provider::router_autoload_enabled;
use super::ui::{ConnectionChoice, LlamaManagerAction, LlamaUi, LlamaViewHandle, ProgressOutcome};
use super::{publish_classifiers, LlamaServer};

const CATALOG_TIMEOUT: Duration = Duration::from_secs(15);

/// Notification severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyLevel {
    /// Plain information.
    Info,
    /// Something the user should look at.
    Warning,
    /// A failed action.
    Error,
}

/// What the manager needs from the application.
#[async_trait]
pub trait ManagerHost: Send {
    /// Publish `catalog` (the server's current model list) to the model
    /// registry, so `/model` sees what is selectable now.
    async fn sync_catalog(
        &mut self,
        catalog: &[LlamaModelInfo],
        server_url: &str,
    ) -> Result<(), String>;
    /// Show a message outside the manager screen.
    fn notify(&mut self, message: &str, level: NotifyLevel);
}

fn model_is_loaded(model: &LlamaModelInfo) -> bool {
    matches!(model.status.value.as_str(), "loaded" | "sleeping")
}

/// Network-ish failures get a friendly message instead of the raw error.
pub fn is_connection_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("could not connect")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("network")
}

fn connection_error_message(error: &str) -> String {
    if is_connection_error(error) {
        "Could not connect to the server.".to_string()
    } else {
        error.to_string()
    }
}

/// `owner/repo[:quant]` into its parts.
pub fn parse_hugging_face_model(value: &str) -> (String, Option<String>) {
    let search_from = value.find('/').map_or(0, |i| i + 1);
    match value[search_from..].find(':') {
        Some(offset) => {
            let colon = search_from + offset;
            (
                value[..colon].to_string(),
                Some(value[colon + 1..].to_string()),
            )
        }
        None => (value.to_string(), None),
    }
}

/// Drives one `/llama` session.
pub struct LlamaManager<'a, H: ManagerHost> {
    /// The screens.
    pub ui: &'a mut LlamaUi,
    /// The configured server.
    pub client: &'a LlamaClient,
    /// Hugging Face access for downloads.
    pub hugging_face: &'a HuggingFaceClient,
    /// Registry and notifications.
    pub host: &'a mut H,
}

impl<H: ManagerHost> LlamaManager<'_, H> {
    async fn sync(
        &mut self,
        catalog: Option<Vec<LlamaModelInfo>>,
    ) -> Result<Vec<LlamaModelInfo>, String> {
        let current = match catalog {
            Some(catalog) => catalog,
            None => tokio::time::timeout(CATALOG_TIMEOUT, self.client.list(true))
                .await
                .map_err(|_| "Model catalog refresh timed out.".to_string())??,
        };
        self.host
            .sync_catalog(&current, self.client.server_url())
            .await?;
        Ok(current)
    }

    /// The catalog, or `None` when the user gave up after connection errors.
    async fn read_catalog(&mut self) -> Option<Vec<LlamaModelInfo>> {
        loop {
            match self.sync(None).await {
                Ok(catalog) => return Some(catalog),
                Err(error) => {
                    let url = self.client.server_url().to_string();
                    if self
                        .ui
                        .connection_error(&url, &connection_error_message(&error))
                        .await
                        == ConnectionChoice::Close
                    {
                        return None;
                    }
                }
            }
        }
    }

    /// Run until the user closes the manager.
    pub async fn run(&mut self) {
        let Some(mut catalog) = self.read_catalog().await else {
            return;
        };
        loop {
            let url = self.client.server_url().to_string();
            let action = self.ui.show_models(&url, &catalog).await;
            let outcome = match action {
                LlamaManagerAction::Close => return,
                LlamaManagerAction::Download => self.download().await,
                LlamaManagerAction::Model(model) if model_is_loaded(&model) => {
                    self.unload(&model).await
                }
                LlamaManagerAction::Model(model) if model.status.value == "unloaded" => {
                    self.load(&catalog, &model).await
                }
                LlamaManagerAction::Model(model) => {
                    self.host.notify(
                        &format!("{} is {}", model.id, model.status.value),
                        NotifyLevel::Warning,
                    );
                    Ok(())
                }
            };
            let Some(refreshed) = self.read_catalog().await else {
                return;
            };
            catalog = refreshed;
            if let Err(error) = outcome {
                if !is_connection_error(&error) {
                    self.host.notify(&error, NotifyLevel::Error);
                }
            }
        }
    }

    async fn restore_loaded(&mut self, loaded: &[LlamaModelInfo]) -> Result<(), String> {
        self.host
            .notify("Restoring previously loaded models", NotifyLevel::Info);
        for model in loaded {
            let none = tokio_util::sync::CancellationToken::new();
            self.client
                .load_and_wait(&model.id, std::sync::Arc::new(|_| {}), &none)
                .await?;
        }
        self.sync(None).await.map(|_| ())
    }

    async fn load(
        &mut self,
        catalog: &[LlamaModelInfo],
        target: &LlamaModelInfo,
    ) -> Result<(), String> {
        let loaded: Vec<LlamaModelInfo> = catalog
            .iter()
            .filter(|m| m.id != target.id && model_is_loaded(m))
            .cloned()
            .collect();
        let mut replace = false;
        if !loaded.is_empty() {
            let title = format!(
                "{} model{} loaded",
                loaded.len(),
                if loaded.len() == 1 { " is" } else { "s are" }
            );
            let choice = self
                .ui
                .select(
                    &title,
                    &["Unload all and load", "Keep loaded and load", "Cancel"],
                )
                .await;
            match choice.as_deref() {
                None | Some("Cancel") => return Ok(()),
                Some(choice) => replace = choice == "Unload all and load",
            }
        }
        if replace {
            let none = tokio_util::sync::CancellationToken::new();
            for model in &loaded {
                self.client.unload_and_wait(&model.id, &none).await?;
            }
        }
        let client = self.client.clone();
        let id = target.id.clone();
        let result = self
            .ui
            .run_with_progress(
                "Loading model",
                &target.id,
                "Starting\u{2026}",
                ("Stop loading?", &target.id),
                |token, on_progress| {
                    let client = client.clone();
                    let id = id.clone();
                    async move { client.load_and_wait(&id, on_progress, &token).await }
                },
                || async { self.client.unload(&target.id).await },
            )
            .await;
        match result {
            Ok(ProgressOutcome::Cancelled) => {
                if replace {
                    self.restore_loaded(&loaded).await?;
                }
                Ok(())
            }
            Ok(ProgressOutcome::Completed(_)) => {
                let refreshed = self.sync(None).await?;
                let is_loaded = refreshed
                    .iter()
                    .find(|m| m.id == target.id)
                    .is_some_and(|m| m.status.value == "loaded");
                let message = if is_loaded {
                    format!("Loaded {}", target.id)
                } else {
                    format!("Load started for {}", target.id)
                };
                self.host.notify(&message, NotifyLevel::Info);
                Ok(())
            }
            Err(error) => {
                if replace {
                    let _ = self.restore_loaded(&loaded).await;
                }
                Err(error)
            }
        }
    }

    async fn unload(&mut self, model: &LlamaModelInfo) -> Result<(), String> {
        if !self.ui.confirm("Unload model?", &model.id).await {
            return Ok(());
        }
        let none = tokio_util::sync::CancellationToken::new();
        self.client.unload_and_wait(&model.id, &none).await?;
        self.sync(None).await?;
        self.host
            .notify(&format!("Unloaded {}", model.id), NotifyLevel::Info);
        Ok(())
    }

    async fn download(&mut self) -> Result<(), String> {
        let hugging_face = self.hugging_face.clone();
        let Some(selected) = self
            .ui
            .search_models(|query| {
                let hugging_face = hugging_face.clone();
                Box::pin(async move { hugging_face.search(&query).await })
            })
            .await
        else {
            return Ok(());
        };
        let (repository, mut quantization) = parse_hugging_face_model(&selected);
        self.ui.show_status("Loading model details", &repository);
        let details = self.hugging_face.details(&repository).await?;
        if details.gated != Gated::No {
            let approval = if details.gated == Gated::Manual {
                "Manual approval is required"
            } else {
                "Accept the access terms"
            };
            let title = format!(
                "Hugging Face access required\n{id}\n\n{approval} at:\nhttps://huggingface.co/{id}\n\nThe llama.cpp server needs HF_TOKEN with access.",
                id = details.id
            );
            if self
                .ui
                .select(&title, &["Continue", "Back"])
                .await
                .as_deref()
                != Some("Continue")
            {
                return Ok(());
            }
        }
        if quantization.is_none() && !details.quantizations.is_empty() {
            let labels: Vec<String> = details
                .quantizations
                .iter()
                .map(|entry| {
                    let mut parts: Vec<String> = Vec::new();
                    if let Some(size) = entry.size {
                        parts.push(format_bytes(size));
                    }
                    if entry.name == "Q4_K_M" {
                        parts.push("recommended".to_string());
                    }
                    if parts.is_empty() {
                        entry.name.clone()
                    } else {
                        format!("{} \u{b7} {}", entry.name, parts.join(" \u{b7} "))
                    }
                })
                .collect();
            let options: Vec<&str> = labels.iter().map(String::as_str).collect();
            let Some(choice) = self
                .ui
                .select(&format!("Select quantization\n{}", details.id), &options)
                .await
            else {
                return Ok(());
            };
            let Some(index) = labels.iter().position(|l| *l == choice) else {
                return Ok(());
            };
            quantization = Some(details.quantizations[index].name.clone());
        }
        let model = match &quantization {
            Some(q) => format!("{}:{q}", details.id),
            None => details.id.clone(),
        };
        let client = self.client.clone();
        let name = model.clone();
        let result = self
            .ui
            .run_with_progress(
                "Downloading model",
                &model,
                "Starting\u{2026}",
                ("Stop download?", &model),
                |token, on_progress| {
                    let client = client.clone();
                    let name = name.clone();
                    async move { client.download_and_wait(&name, on_progress, &token).await }
                },
                || async { self.client.unload(&model).await },
            )
            .await?;
        let ProgressOutcome::Completed(catalog) = result else {
            return Ok(());
        };
        self.sync(Some(catalog)).await?;
        self.host
            .notify(&format!("Downloaded {model}"), NotifyLevel::Info);
        Ok(())
    }
}

/// What a running [`LlamaSession`] reports to the interactive loop.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// A message to show outside the manager screen.
    Notify(String, NotifyLevel),
    /// The server's current catalog. Classifier rows are already published;
    /// the loop applies the chat models to its live router and catalog.
    Catalog {
        /// Every model the server lists.
        catalog: Vec<LlamaModelInfo>,
        /// Whether unloaded presets are selectable.
        router_autoload: bool,
    },
}

/// [`ManagerHost`] that forwards to the loop over a channel.
struct ChannelHost {
    client: LlamaClient,
    events: UnboundedSender<SessionEvent>,
}

#[async_trait]
impl ManagerHost for ChannelHost {
    async fn sync_catalog(
        &mut self,
        catalog: &[LlamaModelInfo],
        server_url: &str,
    ) -> Result<(), String> {
        let router_autoload = router_autoload_enabled(&self.client, catalog).await;
        publish_classifiers(catalog, server_url, router_autoload)?;
        let _ = self.events.send(SessionEvent::Catalog {
            catalog: catalog.to_vec(),
            router_autoload,
        });
        Ok(())
    }

    fn notify(&mut self, message: &str, level: NotifyLevel) {
        let _ = self
            .events
            .send(SessionEvent::Notify(message.to_string(), level));
    }
}

/// One `/llama` manager running on its own task. The host mounts the
/// returned view, polls [`LlamaSession::drain`] each tick, and closes the view
/// when [`LlamaSession::is_finished`].
pub struct LlamaSession {
    /// The server this session manages.
    pub server: LlamaServer,
    events: UnboundedReceiver<SessionEvent>,
    task: JoinHandle<()>,
}

impl LlamaSession {
    /// Start the manager for `server`. Needs a tokio runtime.
    pub fn start(server: LlamaServer) -> Result<(LlamaViewHandle, LlamaSession), String> {
        let client = LlamaClient::new(&server.url, server.api_key.clone())?;
        let token = find_hugging_face_token(&|name| std::env::var(name).ok());
        let hugging_face = HuggingFaceClient::new(token, None);
        let (view, mut ui) = LlamaUi::new();
        let (events, receiver) = unbounded_channel();
        let mut host = ChannelHost {
            client: client.clone(),
            events,
        };
        let task = tokio::spawn(async move {
            LlamaManager {
                ui: &mut ui,
                client: &client,
                hugging_face: &hugging_face,
                host: &mut host,
            }
            .run()
            .await;
        });
        Ok((
            view,
            LlamaSession {
                server,
                events: receiver,
                task,
            },
        ))
    }

    /// Everything reported since the last call.
    pub fn drain(&mut self) -> Vec<SessionEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            out.push(event);
        }
        out
    }

    /// Whether the manager has returned (the user closed it).
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for LlamaSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl std::fmt::Debug for LlamaSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlamaSession")
            .field("server", &self.server.url)
            .finish_non_exhaustive()
    }
}
