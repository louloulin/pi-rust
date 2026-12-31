//! Extension loaders for `pi-coding-agent`.
//!
//! Stage 0 wired a JSON-descriptor path (kept for compatibility). Stage
//! 3 adds the [`js_loader`] path which drives the embedded QuickJS
//! host from [`pi_extensions`]. Both paths coexist; the file extension
//! on disk decides which one runs.

pub mod api_surface;
pub mod autocomplete;
pub mod event_bus;
pub mod events;
pub mod extension_shortcuts;
pub mod hook;
pub mod input_event;
pub mod js_loader;
pub mod lifecycle;
pub mod loadout;
pub mod model_catalog;
pub mod model_registry_bridge;
pub mod nested_tools;
pub mod pi_ai_runner;
pub mod reach;
pub mod required_api;
pub mod sdk_toolkit;
pub mod session_bridge;
pub mod ui_bridge;
pub mod virtual_model_bridge;
pub mod wiring;
