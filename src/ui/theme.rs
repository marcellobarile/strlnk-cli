use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};

/// Phosphor palette: four green intensities, background, highlight, and
/// the teal used for trajectories.
#[derive(Clone, Copy)]
pub struct Theme {
    pub hi: Color,
    pub mid: Color,
    pub lo: Color,
    pub faint: Color,
    pub bg: Color,
    pub alert: Color,
    pub traj: Color,
}

pub const GREEN: Theme = Theme {
    hi: Color::Rgb(160, 255, 170),
    mid: Color::Rgb(60, 205, 95),
    lo: Color::Rgb(30, 115, 52),
    faint: Color::Rgb(18, 62, 30),
    bg: Color::Rgb(3, 13, 6),
    alert: Color::Rgb(230, 255, 120),
    traj: Color::Rgb(70, 200, 220),
};

/// Multiplies each RGB channel by `f`, saturating at 255; non-RGB colours
/// pass through.
pub fn scale(c: Color, f: f64) -> Color {
    match c {
        Color::Rgb(r, g, b) => Color::Rgb(
            (r as f64 * f).min(255.0) as u8,
            (g as f64 * f).min(255.0) as u8,
            (b as f64 * f).min(255.0) as u8,
        ),
        other => other,
    }
}

/// Double-bordered panel with a bold `[ title ]`.
pub fn block<'a>(th: &Theme, title: &'a str) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(th.lo))
        .title(Span::styled(
            format!("[ {title} ]"),
            Style::default().fg(th.hi).add_modifier(Modifier::BOLD),
        ))
}

/// One `KEY      value` row: the key dim and padded to 10, the value bold.
pub fn kv(th: &Theme, k: &str, v: String, c: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{k:<10}"), Style::default().fg(th.lo)),
        Span::styled(v, Style::default().fg(c).add_modifier(Modifier::BOLD)),
    ])
}

/// `STARLINK-1234` → `SL-1234`.
pub fn short_name(name: &str) -> String {
    name.replace("STARLINK-", "SL-")
}
