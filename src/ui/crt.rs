use ratatui::buffer::Buffer;
use ratatui::style::Color;

use super::theme::{scale, Theme};

/// Xorshift64 generator for CRT flicker and static.
pub struct Rng(u64);

impl Rng {
    /// A zero seed would stay zero forever, so it is mixed with a constant.
    pub fn new(seed: u64) -> Self {
        Rng((seed ^ 0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uniform in `[0, 1)`.
    pub fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// CRT pass: scanlines, vignette, a slow rolling refresh band, flicker and
/// sparse static. Static is off in gfx mode so no glyph lands on the image.
pub fn crt(buf: &mut Buffer, th: &Theme, since_start: f64, gfx: bool, rng: &mut Rng) {
    let area = buf.area;
    let (cx, cy) = (area.width as f64 / 2.0, area.height as f64 / 2.0);
    let band = (since_start * 6.0) % (area.height as f64 + 12.0) - 6.0;
    let flicker = if rng.f() < 0.04 { 0.9 } else { 1.0 };
    for y in area.top()..area.bottom() {
        let scan = if y % 2 == 1 { 0.8 } else { 1.0 };
        let roll = if (y as f64 - band).abs() < 2.0 {
            1.18
        } else {
            1.0
        };
        for x in area.left()..area.right() {
            let dx = (x as f64 - cx) / cx;
            let dy = (y as f64 - cy) / cy;
            let vig = 1.0 - 0.28 * (dx * dx + dy * dy) / 2.0;
            let f = scan * roll * vig * flicker;
            let noise = !gfx && rng.f() < 0.0015;
            if let Some(cell) = buf.cell_mut((x, y)) {
                if noise && cell.symbol() == " " {
                    cell.set_symbol("·");
                    cell.set_fg(th.faint);
                }
                cell.set_fg(scale(cell.fg, f));
                let bg = if cell.bg == Color::Reset {
                    th.bg
                } else {
                    cell.bg
                };
                cell.set_bg(scale(bg, if y % 2 == 1 { 0.55 } else { 1.0 }));
            }
        }
    }
}
