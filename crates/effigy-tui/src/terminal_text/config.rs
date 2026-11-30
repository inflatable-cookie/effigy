pub const MAX_LOG_LINES: usize = 2000;
use std::num::NonZeroU16;

pub const VT_PARSER_ROWS: NonZeroU16 = NonZeroU16::new(2000).expect("VT parser rows are non-zero");
pub const VT_PARSER_COLS: NonZeroU16 = NonZeroU16::new(240).expect("VT parser cols are non-zero");
pub const VT_PARSER_SCROLLBACK: usize = 8000;
