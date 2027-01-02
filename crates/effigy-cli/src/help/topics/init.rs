use super::super::{HelpRenderer, HelpResult};
use super::shared::{render_info_notices, render_options_section, render_usage_section};

pub(crate) fn render_init_help<R: HelpRenderer + ?Sized>(renderer: &mut R) -> HelpResult<()> {
    renderer.section("init Help")?;
    render_info_notices(renderer, &["Create a starter effigy.toml. An agent with the Effigy skill can finish setup: npx skills add inflatable-cookie/effigy -g"])?;
    render_usage_section(renderer, &["effigy init [--dry-run] [--force] [--json]"])?;
    render_options_section(
        renderer,
        &[
            ("--dry-run", "Print the starter without writing."),
            ("--force", "Overwrite an existing effigy.toml."),
            ("--json", "Render machine-readable payload."),
            ("-h, --help", "Print command help"),
        ],
    )?;
    Ok(())
}
