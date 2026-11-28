use crate::renderer::Renderer;
use crate::HumanError;
use crate::PlainRenderer;
use effigy_core::widgets::{MessageBlock, SummaryCounts};

#[test]
fn renders_blocks_without_color_when_disabled() {
    let mut renderer = PlainRenderer::new(Vec::<u8>::new(), false);

    renderer
        .error_block(
            &MessageBlock::new("Task failed", "Unable to resolve task")
                .with_hint("Use `effigy tasks --task <name>`"),
        )
        .expect("render error block");

    let rendered = String::from_utf8(renderer.into_inner()).expect("utf8");
    assert_eq!(
        rendered,
        "[error] Task failed\n  Unable to resolve task\n  hint: Use `effigy tasks --task <name>`\n"
    );
}

#[test]
fn renders_section_and_summary_without_color_when_disabled() {
    let mut renderer = PlainRenderer::new(Vec::<u8>::new(), false);

    renderer.section("Task Catalogs").expect("section");
    renderer
        .summary(SummaryCounts {
            ok: 4,
            warn: 1,
            err: 0,
        })
        .expect("summary");

    let rendered = String::from_utf8(renderer.into_inner()).expect("utf8");
    assert_eq!(
        rendered,
        "Task Catalogs\n─────────────\nsummary  ok:4  warn:1  err:0\n"
    );
}

#[test]
fn human_error_renderer_obeys_its_color_setting() {
    let error = HumanError::new("failed `effigy`").next_action("run `effigy check`");

    let mut plain = PlainRenderer::new(Vec::<u8>::new(), false);
    plain.human_error(&error).expect("plain human error");
    let plain = String::from_utf8(plain.into_inner()).expect("utf8");
    assert_eq!(plain, format!("{}\n", error.render_text()));
    assert!(!plain.contains('\u{1b}'));

    let mut colored = PlainRenderer::new(Vec::<u8>::new(), true);
    colored.human_error(&error).expect("colored human error");
    let colored = String::from_utf8(colored.into_inner()).expect("utf8");
    assert!(colored.contains('\u{1b}'));
    assert!(colored.contains("failed "));
    assert!(colored.contains('`'));
    assert!(colored.contains("effigy"));
}

#[test]
fn multiline_message_block_only_styles_backticks_paired_on_one_line() {
    let theme = crate::theme::Theme::default();
    let mut renderer = PlainRenderer::new(Vec::<u8>::new(), true);
    renderer
        .error_block(&MessageBlock::new(
            "Task failed",
            "unmatched `opening\nthen closing`\nvalid `effigy check`",
        ))
        .expect("render multiline message block");
    let rendered = String::from_utf8(renderer.into_inner()).expect("utf8");
    let inline_code_style = theme.inline_code.render().to_string();
    assert!(rendered.contains(&format!("{inline_code_style}effigy check")));
    assert!(!rendered.contains(&format!("{inline_code_style}opening\nthen closing")));
    assert_eq!(
        strip_ansi(&rendered),
        "[error] Task failed\n  unmatched `opening\nthen closing`\nvalid `effigy check`\n"
    );
}

fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for code in chars.by_ref() {
                if code == 'm' {
                    break;
                }
            }
        } else {
            plain.push(ch);
        }
    }
    plain
}
