//! Frame-cost benchmark for the interactive render path.
//!
//! Drives the real `App::render_to_buffer` at a real terminal size over a
//! transcript shaped like a long session (many wrapped markdown blocks and
//! tool lines), then repeats the same loop while a streaming thinking item
//! grows delta by delta — the shape a real turn feeds the renderer.
//!
//! Run it in both profiles and compare:
//!
//! ```sh
//! cargo test -p pi-tui --test render_frame_perf -- --nocapture
//! cargo test -p pi-tui --release --test render_frame_perf -- --nocapture
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use pi_agent_core::{Agent, AgentEvent, AgentOptions, AssistantMessageUpdate};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Content, Message, Model, ProviderId, Role};
use pi_tui::{App, AppConfig};

fn faux_app() -> App {
    let agent = Agent::new(AgentOptions::new(
        Model {
            provider: ProviderId::new("faux"),
            id: "faux-model".into(),
            api: Api::Faux,
            label: Some("Faux".into()),
            context_window: 200_000,
            max_output_tokens: 8_192,
        },
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    App::new(&agent, AppConfig::default())
}

/// One wrapped markdown assistant block, ~600 chars — the shape of a real
/// answer paragraph list.
fn assistant_body(seed: usize) -> String {
    let words = [
        "layout", "cache", "stream", "delta", "wrap", "width", "frame", "markdown", "思考", "渲染",
    ];
    (0..90)
        .map(|i| {
            if i % 12 == 11 {
                "\n\n".to_string()
            } else {
                format!("{}{}", words[(i + seed) % words.len()], i % 7)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn seed_long_session(app: &mut App) {
    for turn in 0..12 {
        app.apply_agent_event(AgentEvent::UserMessage(Message {
            role: Role::User,
            content: vec![Content::text(format!(
                "question {turn} about the module layout and caches"
            ))],
            model: None,
        }));
        app.apply_agent_event(AgentEvent::MessageStart {
            message: Message {
                role: Role::Assistant,
                content: Vec::new(),
                model: Some("faux-model".into()),
            },
        });
        for chunk in assistant_body(turn).as_bytes().chunks(24) {
            app.apply_agent_event(AgentEvent::MessageUpdate(
                AssistantMessageUpdate::TextDelta {
                    delta: String::from_utf8_lossy(chunk).into_owned(),
                },
            ));
        }
        app.apply_agent_event(AgentEvent::MessageEnd {
            message: pi_protocol::AssistantMessage {
                model: "faux-model".into(),
                content: Vec::new(),
                stop_reason: pi_protocol::StopReason::Stop,
                usage: pi_protocol::Usage::default(),
                error_message: None,
            },
        });
    }
}

fn frame_area() -> ratatui::layout::Rect {
    ratatui::layout::Rect {
        x: 0,
        y: 0,
        width: 120,
        height: 40,
    }
}

fn render_n_frames(app: &mut App, frames: usize) -> (Duration, Duration) {
    let area = frame_area();
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let mut worst = Duration::ZERO;
    let start = Instant::now();
    for frame in 0..frames {
        let t0 = Instant::now();
        app.render_to_buffer(area, &mut buf);
        let took = t0.elapsed();
        if took > worst {
            worst = took;
        }
        // Keep the buffer from being optimised into a no-op.
        if buf[(0, 0)].symbol().is_empty() && frame == usize::MAX {
            panic!("unreachable");
        }
    }
    (start.elapsed(), worst)
}

#[test]
fn idle_frame_cost_over_a_long_transcript() {
    let mut app = faux_app();
    seed_long_session(&mut app);
    // Warm the layout cache the way a few live frames would.
    render_n_frames(&mut app, 3);
    let (total, worst) = render_n_frames(&mut app, 200);
    println!(
        "[idle]   200 frames over a 24-message transcript: total {total:?}, avg {:?}, worst {worst:?}",
        total / 200_u32
    );
}

#[test]
fn streaming_frame_cost_as_the_thinking_block_grows() {
    let mut app = faux_app();
    seed_long_session(&mut app);
    app.apply_agent_event(AgentEvent::MessageStart {
        message: Message {
            role: Role::Assistant,
            content: Vec::new(),
            model: Some("faux-model".into()),
        },
    });

    let area = frame_area();
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let delta = "plan the layout: measure the frame, cache the item lines, repaint the viewport. ";
    let frames = 200;
    let mut worst = Duration::ZERO;
    let start = Instant::now();
    for frame in 0..frames {
        // One SSE-sized delta per frame, like a real stream at ~20 deltas/s
        // against a 50 ms render beat.
        app.apply_agent_event(AgentEvent::MessageUpdate(
            AssistantMessageUpdate::ThinkingDelta {
                delta: delta.to_string(),
            },
        ));
        let t0 = Instant::now();
        app.render_to_buffer(area, &mut buf);
        let took = t0.elapsed();
        if frame >= frames / 2 && took > worst {
            // Worst of the back half, where the streamed item is large.
            worst = took;
        }
    }
    let total = start.elapsed();
    println!(
        "[stream] {frames} frames while thinking grows to ~{} chars: total {total:?}, avg {:?}, worst(second half) {worst:?}",
        delta.len() * frames,
        total / frames as u32
    );
}
