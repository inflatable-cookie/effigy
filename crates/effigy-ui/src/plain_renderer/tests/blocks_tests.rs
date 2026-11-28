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
