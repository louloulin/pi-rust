//! `/llama` glue (upstream `extensions/llama/index.ts` command handler): mount
//! the manager view as a full-width overlay and pump its session each tick.
//! The flow itself lives in [`crate::llama::manager`].

use pi_tui::app::App;
use pi_tui::CustomOptions;

use crate::llama::manager::{LlamaSession, NotifyLevel, SessionEvent};
use crate::llama::{apply_catalog, configured_server};

use super::InteractiveOptions;

/// `/llama`: start a manager session and show its view.
pub(super) fn open_llama(app: &mut App, options: &mut InteractiveOptions) {
    if options.pickers.llama.is_some() {
        app.info("/llama is already open".to_string());
        return;
    }
    let server = match configured_server() {
        Ok(Some(server)) => server,
        Ok(None) => {
            app.info("Configure llama.cpp with /login llama.cpp".to_string());
            return;
        }
        Err(error) => {
            app.info(format!("/llama: {error}"));
            return;
        }
    };
    match LlamaSession::start(server) {
        Ok((view, session)) => {
            app.open_custom(Box::new(view), CustomOptions::overlay());
            options.pickers.llama = Some(session);
        }
        Err(error) => app.info(format!("/llama: {error}")),
    }
}

/// Per tick: forward the session's notifications, apply catalog updates to
/// the live router and model list, and close the view once the manager ends.
pub(super) fn drain_llama(app: &mut App, options: &mut InteractiveOptions) {
    let Some(session) = options.pickers.llama.as_mut() else {
        return;
    };
    let finished = session.is_finished();
    let events = session.drain();
    let server = session.server.clone();
    for event in events {
        match event {
            SessionEvent::Notify(message, NotifyLevel::Info) => app.info(message),
            SessionEvent::Notify(message, NotifyLevel::Warning) => {
                app.info(format!("warning: {message}"))
            }
            SessionEvent::Notify(message, NotifyLevel::Error) => {
                app.info(format!("error: {message}"))
            }
            SessionEvent::Catalog {
                catalog,
                router_autoload,
            } => {
                let Some(router) = options.router.as_mut() else {
                    continue;
                };
                if let Err(error) = apply_catalog(
                    router,
                    &mut options.models,
                    &server,
                    &catalog,
                    router_autoload,
                ) {
                    app.info(format!("/llama: {error}"));
                }
            }
        }
    }
    if finished {
        app.close_custom(None);
        options.pickers.llama = None;
    }
}
