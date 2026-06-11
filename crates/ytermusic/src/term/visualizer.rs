use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
    widgets::{Block, Widget},
};

/// Sub-cell vertical block characters, from empty (0/8) to full (8/8).
const BLOCKS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

/// An animated equalizer / spectrum widget. It paints a row of spaced vertical
/// bars whose heights are given as ratios in `[0.0, 1.0]`. Heights are rendered
/// with sub-cell precision using the eighth-block characters.
pub struct Equalizer<'a> {
    block: Option<Block<'a>>,
    levels: &'a [f32],
    /// Solid color used when `gradient` is false (paused / stopped).
    base_style: Style,
    /// When true, bars are colored green→yellow→red from bottom to top.
    gradient: bool,
}

impl<'a> Equalizer<'a> {
    pub fn new(levels: &'a [f32]) -> Self {
        Self {
            block: None,
            levels,
            base_style: Style::default(),
            gradient: false,
        }
    }

    pub fn block(mut self, block: Block<'a>) -> Self {
        self.block = Some(block);
        self
    }

    pub fn base_style(mut self, style: Style) -> Self {
        self.base_style = style;
        self
    }

    pub fn gradient(mut self, gradient: bool) -> Self {
        self.gradient = gradient;
        self
    }

    /// Color for a cell at vertical fraction `frac` (0.0 = bottom, 1.0 = top).
    fn cell_color(&self, frac: f32) -> Color {
        if !self.gradient {
            return self.base_style.fg.unwrap_or(Color::Reset);
        }
        if frac < 0.5 {
            Color::Green
        } else if frac < 0.8 {
            Color::Yellow
        } else {
            Color::Red
        }
    }
}

impl<'a> Widget for Equalizer<'a> {
    fn render(mut self, area: Rect, buf: &mut Buffer) {
        let inner = match self.block.take() {
            Some(b) => {
                let inner = b.inner(area);
                b.render(area, buf);
                inner
            }
            None => area,
        };
        if inner.width == 0 || inner.height == 0 || self.levels.is_empty() {
            return;
        }

        let rows = inner.height;
        // One bar every two columns (bar + gap) so the bars read as distinct.
        let bar_count = ((inner.width as usize + 1) / 2).max(1);

        for bar in 0..bar_count {
            let x = inner.left() + (bar * 2) as u16;
            if x >= inner.right() {
                break;
            }
            // Sample the level buffer across the available bars.
            let level = if self.levels.len() == bar_count {
                self.levels[bar]
            } else {
                let idx = bar * self.levels.len() / bar_count;
                self.levels[idx.min(self.levels.len() - 1)]
            }
            .clamp(0.0, 1.0);

            let total_eighths = (level * rows as f32 * 8.0).round() as i32;
            for row in 0..rows {
                // row 0 is the bottom of the bar.
                let y = inner.bottom() - 1 - row;
                let remaining = total_eighths - (row as i32) * 8;
                let symbol = if remaining >= 8 {
                    BLOCKS[8]
                } else if remaining <= 0 {
                    BLOCKS[0]
                } else {
                    BLOCKS[remaining as usize]
                };
                let frac = (row as f32 + 1.0) / rows as f32;
                buf.get_mut(x, y)
                    .set_symbol(symbol)
                    .set_fg(self.cell_color(frac));
            }
        }
    }
}
