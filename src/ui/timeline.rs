use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::theme::{block, short_name, Theme};
use crate::geo::slot_index;
use crate::orbit::Pass;
use crate::state::AppState;

const WINDOW_S: f64 = 360.0;
const NAME_W: usize = 13;
const MASK_EL_DEG: f64 = 25.0;
/// Half the 5 s spacing of pass track samples.
const SAMPLE_TOL_S: f64 = 2.5;
const TITLE: &str = "PASS TIMELINE // NEXT 6 MIN > 25°";

/// Elevation band glyph: `░` 25–40°, `▒` 40–55°, `▓` 55–70°, `█` above;
/// `None` below the 25° mask.
pub fn band(el: f64) -> Option<&'static str> {
    if el < MASK_EL_DEG {
        None
    } else if el < 40.0 {
        Some("░")
    } else if el < 55.0 {
        Some("▒")
    } else if el < 70.0 {
        Some("▓")
    } else {
        Some("█")
    }
}

/// Elevation of `p` at `t` from its nearest track sample, if `t` is inside
/// the pass and a sample lies within half a sample step.
fn el_at(p: &Pass, t: f64) -> Option<f64> {
    if t < p.aos || t > p.los {
        return None;
    }
    p.track
        .iter()
        .filter(|s| (s.0 - t).abs() <= SAMPLE_TOL_S)
        .min_by(|a, b| (a.0 - t).abs().total_cmp(&(b.0 - t).abs()))
        .map(|s| s.2)
}

/// One row per pass over the next 6 min, the estimated satellite first, then
/// passes already up (by LOS), then upcoming ones (by AOS); block density
/// encodes elevation and the second row marks the 15 s slots.
pub fn pass_timeline(s: &AppState, th: Theme, area: Rect) -> Paragraph<'static> {
    let blk = block(&th, TITLE);
    let dim = Style::default().fg(th.lo);
    if !s.has_orbits() {
        return Paragraph::new(Line::from(Span::styled("no orbit data", dim))).block(blk);
    }
    let now = s.now().unwrap_or(0.0);
    let w = (area.width.saturating_sub(2) as usize)
        .saturating_sub(NAME_W)
        .max(1);
    let col_t = |c: usize| now + c as f64 * WINDOW_S / w as f64;

    let mut axis = vec![' '; w];
    for m in 0..=(WINDOW_S / 60.0) as usize {
        let c = (m as f64 * 60.0 / WINDOW_S * w as f64) as usize;
        let label = if m == 0 {
            "NOW".to_string()
        } else {
            format!("+{m}m")
        };
        for (k, ch) in label.chars().enumerate() {
            if c + k < w {
                axis[c + k] = ch;
            }
        }
    }
    let mut lines = vec![Line::from(vec![
        Span::styled(format!("{:<NAME_W$}", "SAT    MAXEL"), dim),
        Span::styled(axis.into_iter().collect::<String>(), dim),
    ])];

    let slot_now = slot_index(now);
    let mut slot_line = vec![Span::styled(format!("{:<NAME_W$}", "15s SLOTS"), dim)];
    slot_line.extend((0..w).map(|c| {
        let slot = slot_index(col_t(c));
        let (ch, col) = if slot == slot_now {
            ("▀", th.alert)
        } else if slot % 2 == 0 {
            ("▀", th.lo)
        } else {
            ("▔", th.faint)
        };
        Span::styled(ch, Style::default().fg(col))
    }));
    lines.push(Line::from(slot_line));

    let best = s.estimate.as_ref().map(|e| e.best);
    let end = now + WINDOW_S;
    let mut rows: Vec<(f64, &Pass)> = s
        .passes
        .iter()
        .filter(|p| p.los > now && p.aos < end)
        .map(|p| {
            let key = if Some(p.norad_id) == best {
                -1e18
            } else if p.aos <= now {
                p.los - 1e12
            } else {
                p.aos
            };
            (key, p)
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));

    for (_, p) in rows
        .into_iter()
        .take(area.height.saturating_sub(4) as usize)
    {
        let me = Some(p.norad_id) == best;
        let name_style = Style::default()
            .fg(if me { th.alert } else { th.mid })
            .add_modifier(if me {
                Modifier::BOLD
            } else {
                Modifier::empty()
            });
        let mut spans = vec![Span::styled(
            format!("{:<9}{:>2.0}° ", short_name(&p.name), p.max_el),
            name_style,
        )];
        spans.extend((0..w).map(|c| {
            let (ch, col) = match el_at(p, col_t(c)).and_then(|el| band(el).map(|b| (b, el))) {
                Some((ch, el)) => (
                    ch,
                    if me {
                        th.alert
                    } else if el >= 55.0 {
                        th.hi
                    } else {
                        th.mid
                    },
                ),
                None => ("·", th.faint),
            };
            Span::styled(ch, Style::default().fg(col))
        }));
        lines.push(Line::from(spans));
    }
    Paragraph::new(lines).block(blk)
}
