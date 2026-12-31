//! `editorPaddingX` insets the autocomplete dropdown (TS `Editor.render`
//! renders the list at `width - 2 * paddingX` and pads each side).

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig};
use pi_tui::autocomplete::{CombinedAutocompleteProvider, SlashCommand};
use pi_tui::input::{InputEvent, Key};
use pi_tui::message::MessageItem;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

const COLS: u16 = 60;
const ROWS: u16 = 14;

fn app() -> App {
    let model = Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: Some("Faux".into()),
        context_window: 2048,
        max_output_tokens: 512,
    };
    let agent = Agent::new(AgentOptions::new(
        model,
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let mut app = App::new(&agent, AppConfig::default());
    for _ in 0..8 {
        app.messages_mut()
            .push(MessageItem::user("transcript row".to_string()));
    }
    app.prompt_mut()
        .editor_mut()
        .set_autocomplete_provider(Arc::new(CombinedAutocompleteProvider::new(
            vec![SlashCommand::new("model").with_description("Choose a model")],
            ".",
        )));
    app
}

fn model_row_col(app: &mut App) -> usize {
    let area = Rect::new(0, 0, COLS, ROWS);
    let mut buf = Buffer::empty(area);
    app.render_to_buffer(area, &mut buf);
    for y in 0..ROWS {
        let text: String = (0..COLS)
            .map(|x| buf.cell((x, y)).unwrap().symbol().to_string())
            .collect();
        if text.contains("Choose a model") {
            return text.find("model").expect("label");
        }
    }
    panic!("dropdown not painted");
}

#[test]
fn dropdown_is_inset_by_editor_padding_x() {
    let mut app = app();
    let _ = app.render_snapshot(COLS, ROWS);
    let _ = app.step(InputEvent::Key(Key::char('/')));
    let base = model_row_col(&mut app);
    app.set_editor_padding_x(2);
    let padded = model_row_col(&mut app);
    assert_eq!(padded, base + 2);
}
