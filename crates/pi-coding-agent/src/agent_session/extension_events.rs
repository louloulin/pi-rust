//! Agent events -> extension events, shared by every mode.

use std::sync::Arc;

use pi_agent_core::AgentEvent;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;

use crate::extensions::event_bus::EventBus;
use crate::extensions::events::ExtensionEventMapper;
use crate::extensions::wiring::ExtensionRuntime;

/// Unix milliseconds, the timestamp upstream's `turn_start` carries.
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

/// Translate every agent event arriving on `events` and deliver the ones the
/// runtime subscribed to. Each translated event is also fanned out to `bus`
/// (in-process observers: telemetry, working-message transformer, tests) when
/// one is given. Ends when the agent drops its senders.
pub fn spawn_extension_event_pump(
    runtime: Arc<ExtensionRuntime>,
    bus: Option<Arc<EventBus>>,
    mut events: UnboundedReceiver<AgentEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut mapper = ExtensionEventMapper::new();
        while let Some(event) = events.recv().await {
            for extension_event in mapper.map(&event, now_millis()) {
                runtime.deliver_event(&extension_event).await;
                if let Some(bus) = bus.as_ref() {
                    bus.dispatch(&extension_event);
                }
            }
        }
    })
}
