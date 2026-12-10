use std::collections::HashSet;
use std::sync::OnceLock;

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::Span;
use ratatui::widgets::canvas::{Canvas, Context, Line as CLine, Points};
use ratatui::widgets::Widget;

use super::panels::est_view;
use super::theme::{block, scale, short_name, Theme};
use crate::geo::sky_xy;
use crate::orbit::Pass;
use crate::osm::{Way, WayKind};
use crate::state::AppState;

/// Cell width / cell height in physical pixels; 0.5 until the terminal
/// reports its pixel size.
pub static CELL_ASPECT: OnceLock<f64> = OnceLock::new();

const MASK_EL_DEG: f64 = 25.0;
const MAX_LABELS: usize = 9;
const TITLE: &str = "GROUND SECTOR // SKY OVERLAY";
/// Sky horizon radius as a fraction of the map half-side.
pub(super) const SKY_R: f64 = 0.92;
const OTHER_TRAJ: f64 = 0.45;

/// Map bounds in metres for a bordered `area`, so one metre spans the same
/// physical length on both axes and `half` fits the shorter side.
pub fn square_bounds(area: Rect, half: f64) -> ([f64; 2], [f64; 2]) {
    let w = area.width.saturating_sub(2).max(1) as f64;
    let h = area.height.saturating_sub(2).max(1) as f64;
    let ratio = w * CELL_ASPECT.get().copied().unwrap_or(0.5) / h;
    let (xh, yh) = if ratio >= 1.0 {
        (half * ratio, half)
    } else {
        (half, half / ratio)
    };
    ([-xh, xh], [-yh, yh])
}

struct Label {
    x: f64,
    y: f64,
    text: String,
}

/// Names of the longest distinct named roads of tier 2 and up, uppercased
/// and placed at the middle point of their way.
fn labels(ways: &[Way]) -> Vec<Label> {
    let mut named: Vec<(f64, Label)> = ways
        .iter()
        .filter(|w| w.kind == WayKind::Road && w.tier >= 2 && !w.pts.is_empty())
        .filter_map(|w| {
            let name = w.name.as_ref()?;
            let len: f64 = w
                .pts
                .windows(2)
                .map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1))
                .sum();
            let (x, y) = w.pts[w.pts.len() / 2];
            Some((
                len,
                Label {
                    x,
                    y,
                    text: name.to_uppercase(),
                },
            ))
        })
        .collect();
    named.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut seen = HashSet::new();
    named
        .into_iter()
        .filter(|(_, l)| seen.insert(l.text.clone()))
        .take(MAX_LABELS)
        .map(|(_, l)| l)
        .collect()
}

/// Braille dot grid of a canvas, with ratatui's mapping
/// (`(x - left) * (res - 1) / width`, truncated).
#[derive(Clone, Copy)]
struct Dots {
    left: f64,
    top: f64,
    ux: f64,
    uy: f64,
}

/// `per` is dots per cell: (2, 4) for braille, (1, 2) for half blocks.
/// `area` includes the 1-cell border.
fn dot_units(area: Rect, xb: [f64; 2], yb: [f64; 2], per: (f64, f64)) -> Dots {
    let w = area.width.saturating_sub(2).max(1) as f64 * per.0;
    let h = area.height.saturating_sub(2).max(1) as f64 * per.1;
    Dots {
        left: xb[0],
        top: yb[1],
        ux: (xb[1] - xb[0]) / (w - 1.0).max(1.0),
        uy: (yb[1] - yb[0]) / (h - 1.0).max(1.0),
    }
}

impl Dots {
    /// One dot snapped to the grid, so the glyph never deforms while moving.
    fn stamp(&self, ctx: &mut Context, x: f64, y: f64, color: Color) {
        let i = ((x - self.left) / self.ux).floor();
        let j = ((self.top - y) / self.uy).floor();
        let p = [(
            self.left + (i + 0.5) * self.ux,
            self.top - (j + 0.5) * self.uy,
        )];
        ctx.draw(&Points { coords: &p, color });
    }
}

/// Braille layer: streets, the 25° ring, trajectories in teal, labels,
/// scale and attribution. In gfx mode only the text is drawn, over the image.
pub fn map_canvas<'a>(s: &'a AppState, th: Theme, area: Rect, gfx: bool) -> impl Widget + 'a {
    let (xb, yb) = square_bounds(area, s.half_m);
    let half = xb[1].min(yb[1]);
    Canvas::default()
        .block(block(&th, TITLE))
        .marker(Marker::Braille)
        .x_bounds(xb)
        .y_bounds(yb)
        .paint(move |ctx| {
            if !gfx {
                draw_streets(ctx, s, &th);
                ctx.layer();
                draw_sky(ctx, s, &th, half * SKY_R);
            }
            ctx.layer();
            for l in labels(&s.ways) {
                if l.x.abs() < xb[1] && l.y.abs() < yb[1] {
                    ctx.print(l.x, l.y, Span::styled(l.text, Style::default().fg(th.lo)));
                }
            }
            ctx.print(
                xb[0] + half * 0.03,
                yb[0] + half * 0.04,
                Span::styled(
                    format!(
                        "SCALE {:>4.0} m  ·  {}  ·  © OpenStreetMap contributors",
                        s.half_m * 2.0,
                        s.site
                    ),
                    Style::default().fg(th.lo),
                ),
            );
            ctx.print(
                0.0,
                yb[1] - half * 0.06,
                Span::styled("N", Style::default().fg(th.mid)),
            );
        })
}

fn draw_streets(ctx: &mut Context, s: &AppState, th: &Theme) {
    for w in &s.ways {
        let c = [th.faint, th.lo, th.mid, th.hi][w.tier.min(3) as usize];
        for p in w.pts.windows(2) {
            ctx.draw(&CLine {
                x1: p[0].0,
                y1: p[0].1,
                x2: p[1].0,
                y2: p[1].1,
                color: c,
            });
        }
    }
}

/// The 25° ring and the full AOS-to-LOS tracks of the estimated and ALT
/// satellites that are up now. Other tracks would share the braille dots
/// of the streets and hide them.
fn draw_sky(ctx: &mut Context, s: &AppState, th: &Theme, sky_r: f64) {
    let rm = (90.0 - MASK_EL_DEG) / 90.0 * sky_r;
    let ring: Vec<(f64, f64)> = (0..120)
        .filter(|i| i % 2 == 0)
        .map(|i| {
            let a = (i as f64 * 3.0).to_radians();
            (rm * a.sin(), rm * a.cos())
        })
        .collect();
    ctx.draw(&Points {
        coords: &ring,
        color: th.lo,
    });
    let now = s.now().unwrap_or(0.0);
    let best = s.estimate.as_ref().map(|e| e.best);
    for p in tracked_passes(s, now) {
        let color = if Some(p.norad_id) == best {
            th.traj
        } else {
            scale(th.traj, OTHER_TRAJ)
        };
        let pts: Vec<(f64, f64)> = s
            .full_track(p)
            .iter()
            .filter(|t| t.2 >= MASK_EL_DEG)
            .map(|&(_, az, el)| sky_xy(az, el, sky_r))
            .collect();
        for seg in pts.windows(2) {
            ctx.draw(&CLine {
                x1: seg[0].0,
                y1: seg[0].1,
                x2: seg[1].0,
                y2: seg[1].1,
                color,
            });
        }
    }
}

/// Passes up at `now` whose track the braille map draws: the estimated
/// satellite and the ALT satellites only.
fn tracked_passes(s: &AppState, now: f64) -> impl Iterator<Item = &Pass> {
    let est = s.estimate.as_ref();
    s.passes.iter().filter(move |p| {
        p.aos <= now
            && now <= p.los
            && est.is_some_and(|e| e.best == p.norad_id || e.runners_up.contains(&p.norad_id))
    })
}

/// Half-block layer over the braille map: beam (brightness follows the
/// confidence), satellite dots, dish, and their labels. In gfx mode only
/// the labels.
pub fn map_markers<'a>(
    s: &'a AppState,
    th: Theme,
    area: Rect,
    gfx: bool,
    since_start: f64,
) -> impl Widget + 'a {
    let (xb, yb) = square_bounds(area, s.half_m);
    let half = xb[1].min(yb[1]);
    let u = dot_units(area, xb, yb, (1.0, 2.0));
    let blink = ((since_start * 2.0) as u64).is_multiple_of(2);
    let bold = |c: Color| Style::default().fg(c).add_modifier(Modifier::BOLD);
    Canvas::default()
        .marker(Marker::HalfBlock)
        .x_bounds(xb)
        .y_bounds(yb)
        .paint(move |ctx| {
            let sky_r = half * SKY_R;
            let est = est_view(s);
            let conf = s.estimate.as_ref().map_or(0.0, |e| e.confidence);
            if let (Some(v), false) = (est, gfx) {
                let (x, y) = sky_xy(v.az, v.el, sky_r);
                ctx.draw(&CLine {
                    x1: 0.0,
                    y1: 0.0,
                    x2: x,
                    y2: y,
                    color: scale(th.alert, 0.25 + 0.75 * conf.clamp(0.0, 1.0)),
                });
            }
            if !gfx {
                for v in s.views.iter().filter(|v| v.el >= MASK_EL_DEG) {
                    if Some(v.norad_id) != est.map(|e| e.norad_id) {
                        let (x, y) = sky_xy(v.az, v.el, sky_r);
                        u.stamp(ctx, x, y, th.hi);
                    }
                }
            }
            if let Some(v) = est {
                let (x, y) = sky_xy(v.az, v.el, sky_r);
                if !gfx {
                    u.stamp(ctx, x, y, th.alert);
                }
                ctx.print(
                    x + u.ux * 2.0,
                    y,
                    Span::styled(
                        format!("{} EL{:.0}°", short_name(&v.name), v.el),
                        bold(th.alert),
                    ),
                );
            }
            if !gfx {
                ctx.print(0.0, 0.0, Span::styled("●", bold(th.alert)));
            }
            if blink {
                ctx.print(
                    u.ux * 2.0,
                    -u.uy * 2.0,
                    Span::styled("DISH", bold(th.alert)),
                );
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::Estimate;
    use crate::geo::LatLon;

    fn pass(id: u32) -> Pass {
        Pass {
            norad_id: id,
            name: format!("STARLINK-{id}"),
            aos: 0.0,
            los: 100.0,
            max_el: 60.0,
            track: Vec::new(),
        }
    }

    #[test]
    fn braille_tracks_only_estimate_and_alts() {
        let site = LatLon {
            lat: 25.997,
            lon: -97.156,
        };
        let mut s = AppState::new(site, Vec::new(), None, None);
        s.passes = (1..=5).map(pass).collect();
        let ids = |s: &AppState| {
            tracked_passes(s, 50.0)
                .map(|p| p.norad_id)
                .collect::<Vec<_>>()
        };
        assert!(ids(&s).is_empty());
        s.estimate = Some(Estimate {
            best: 2,
            confidence: 0.5,
            runners_up: vec![4],
        });
        assert_eq!(ids(&s), vec![2, 4]);
        assert!(tracked_passes(&s, 150.0).next().is_none());
    }
}
