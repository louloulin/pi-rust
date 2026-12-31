//! Frame-render cost of the fullscreen `App`.
//!
//! The TUI's per-frame work is what the interactive loop pays every
//! `render_interval` tick; the parity report's §6.3 idle-redraw finding is a
//! *scheduling* question, but the per-frame *cost* is a separate measurement
//! and lives here. Two numbers matter:
//!
//! * `render_200_messages` — a full repaint of a 200-message transcript at
//!   100×30, which is what a keystroke forces when the frame is dirty;
//! * `render_incremental_diff` — `render_to_buffer` twice over the same
//!   terminal, which is what a no-op tick costs (the diff path a correct
//!   `App::dirty` gate would take).
//!
//! The fixture is built through the public `App` API only, so it stays
//! representative if the internal widget tree changes.

use std::sync::Arc;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use pi_agent_core::events::AssistantMessageUpdate;
use pi_agent_core::{Agent, AgentEvent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{
    Api, AssistantMessage, Content, Message, Model, ProviderId, Role, StopReason, TextContent,
    Usage,
};
use pi_tui::app::{App, AppConfig};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;
const TURNS: usize = 200;

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: Some("Faux".into()),
        context_window: 8192,
        max_output_tokens: 1024,
    }
}

fn user_message(text: String) -> Message {
    Message {
        role: Role::User,
        content: vec![Content::Text(TextContent { text })],
        model: None,
    }
}

/// An `App` holding `TURNS` user/assistant exchanges and one tool block.
fn app_with_transcript() -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let mut app = App::new(
        &agent,
        AppConfig {
            session_id: "bench-frames".into(),
            ..AppConfig::default()
        },
    );
    app.apply_agent_event(AgentEvent::UserMessage(user_message(
        "warm up the viewport".into(),
    )));
    for turn in 0..TURNS {
        let reply = format!("assistant turn {turn}: {}", "lorem ipsum ".repeat(6));
        app.apply_agent_event(AgentEvent::MessageStart {
            message: pi_protocol::Message {
                role: pi_protocol::Role::Assistant,
                content: Vec::new(),
                model: Some("faux-model".into()),
            },
        });
        app.apply_agent_event(AgentEvent::MessageUpdate(
            AssistantMessageUpdate::TextDelta {
                delta: reply.clone(),
            },
        ));
        app.apply_agent_event(AgentEvent::MessageEnd {
            message: AssistantMessage {
                model: "faux-model".into(),
                content: vec![Content::Text(TextContent { text: reply })],
                stop_reason: StopReason::Stop,
                usage: Usage::default(),
                error_message: None,
            },
        });
        app.apply_agent_event(AgentEvent::UserMessage(user_message(format!(
            "follow-up {turn}"
        ))));
    }
    // Prime the layout caches so the benchmark measures steady-state frames,
    // not the first-frame cold path.
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    app
}

fn bench_tui_frames(criterion: &mut Criterion) {
    let mut app = app_with_transcript();
    let area = Rect::new(0, 0, WIDTH, HEIGHT);

    let mut group = criterion.benchmark_group("pi-tui/frames");
    group.throughput(Throughput::Elements(TURNS as u64));
    group.bench_function("render_200_messages", |bencher| {
        let mut buffer = Buffer::empty(area);
        bencher.iter(|| {
            app.render_to_buffer(area, &mut buffer);
        });
    });

    // A second pass over an unchanged app: this is the cost the loop pays when
    // it repaints without a state change (see the report's idle-redraw note).
    group.bench_function("render_incremental_diff", |bencher| {
        let mut buffer = Buffer::empty(area);
        app.render_to_buffer(area, &mut buffer);
        bencher.iter(|| {
            app.render_to_buffer(area, &mut buffer);
        });
    });
    group.finish();
}

criterion_group!(benches, bench_tui_frames);
criterion_main!(benches);
