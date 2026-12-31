//! LUM-TS-Rule — 屏顶整宽 `─` 规则线（批次 1.5）。
//!
//! 上游 `interactive-mode.ts` 在每屏顶部画一条 `DynamicBorder` 把 chrome
//! 与正文分开。本测试固定该行为：80 列首屏 → row 0 整宽 `─`、row 1 是
//! header 第 1 行。
//!
//! `render_snapshot` 是 `/transcript` 导出用的扁平快照,内部会跳过屏顶规
//! 则线,所以这条行为要直接走交互路径 —— 调 `render_to_buffer`,把整宽
//! `─` 行钉死在 row 0。`render_snapshot` 的剥离规则在
//! `app/mod.rs::render_snapshot` 的注释里有写。

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: Some("Faux".into()),
        context_window: 1024,
        max_output_tokens: 256,
    }
}

fn app() -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    App::new(
        &agent,
        AppConfig {
            session_id: "top-rule-line".into(),
            ..AppConfig::default()
        },
    )
}

/// 把整个交互帧写到独立 buffer,与屏幕无关。
fn render(app: &mut App, width: u16, height: u16) -> Buffer {
    let area = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let mut buf = Buffer::empty(area);
    app.render_to_buffer(area, &mut buf);
    buf
}

/// 把 buffer 的一行抓成 String —— 比 `RenderSnapshot::lines` 更稳,因为
/// `render_snapshot` 会 `trim_end` 并把首行 `─` 规则线抹掉。
fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
    (0..width)
        .map(|x| {
            buf.cell((x, y))
                .expect("cell in bounds")
                .symbol()
                .to_string()
        })
        .collect()
}

#[test]
fn first_row_is_a_full_width_horizontal_rule() {
    // 80×24 是计划里钉死的回归尺寸。
    let mut app = app();
    let buf = render(&mut app, 80, 24);
    let rule = row_text(&buf, 0, 80);
    assert_eq!(
        rule.chars().count(),
        80,
        "the rule row should fill the full viewport width (got {:?})",
        rule
    );
    assert!(
        rule.chars().all(|c| c == '─'),
        "row 0 should be all `─`, got {:?}",
        rule
    );
}

#[test]
fn the_rule_row_appears_even_when_the_header_is_empty() {
    // 上游 header 折叠态为 0 行时规则线仍要存在 —— 它是屏幕 chrome,
    // 不是 header 的一部分。
    let mut app = app();
    let buf = render(&mut app, 40, 12);
    let rule = row_text(&buf, 0, 40);
    assert_eq!(rule.chars().count(), 40);
    assert!(
        rule.chars().all(|c| c == '─'),
        "row 0 should be all `─` even with no header, got {:?}",
        rule
    );
}

#[test]
fn rule_row_is_absent_when_the_terminal_has_no_rows() {
    // 退化情况:0 行视口。计划允许此时跳过规则线(与 plan_chrome 的
    // `total >= 1` 守门一致),不让规则线吞掉唯一一行。
    let mut app = app();
    let buf = render(&mut app, 80, 0);
    assert_eq!(buf.area.height, 0, "no rows means nothing to draw");
}

#[test]
fn rule_row_does_not_replace_the_header() {
    // 视觉布局上:row 0 = 规则线,row 1 才是正文区第一行。
    // 即便 plan_chrome 计算 header 高度有变化,规则线与正文必须并存。
    let mut app = app();
    let buf = render(&mut app, 80, 24);
    assert!(
        buf.area.height >= 2,
        "buffer should have at least rule + at least one chrome row"
    );
    // row 0 必须是规则线,row 1 之后才是 chrome/正文。
    let row0 = row_text(&buf, 0, 80);
    assert!(
        row0.chars().all(|c| c == '─'),
        "row 0 must be the rule (got {:?})",
        row0
    );
    // row 1 必须不是另一条规则线 —— 它要么是空,要么包含非 `─` 字符
    // (header 或消息顶)。`render_to_buffer` 不会 `trim_end`,所以空行
    // 仍写成 80 个空格,这里用全 `─` 来否定。
    let row1 = row_text(&buf, 1, 80);
    assert!(
        !row1.chars().all(|c| c == '─'),
        "row 1 must not be another rule row (got {:?})",
        row1
    );
}
