//! Raster map for terminals with the Kitty graphics protocol, ported from
//! spike demo A: streets, the 25° ring, teal trajectories, the beam,
//! satellite dots and the dish, then scanlines and a vignette. The image
//! sits under the text layer, so the ratatui labels stay on top.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use ratatui::layout::Rect;
use ratatui::style::Color;
use tiny_skia::{
    FillRule, LineCap, Paint, Path, PathBuilder, Pixmap, Stroke, StrokeDash, Transform,
};

use super::map_braille::SKY_R;
use super::panels::est_view;
use super::theme::{Theme, GREEN};
use crate::geo::sky_xy;
use crate::kitty::Presenter;
use crate::osm::WayKind;
use crate::state::AppState;

const MAX_W: f64 = 1100.0;
const MASK_EL_DEG: f64 = 25.0;
const SHOW_EVERY: Duration = Duration::from_millis(100);
const BEAM_ALPHA: f64 = 235.0;

/// Glow alpha of the beam: `235 · (0.25 + 0.75 · confidence)`, truncated.
pub fn beam_alpha(confidence: f64) -> u8 {
    (BEAM_ALPHA * (0.25 + 0.75 * confidence.clamp(0.0, 1.0))) as u8
}

fn rgb(c: Color) -> (u8, u8, u8) {
    match c {
        Color::Rgb(r, g, b) => (r, g, b),
        _ => (255, 255, 255),
    }
}

fn paint(c: Color, a: u8) -> Paint<'static> {
    let (r, g, b) = rgb(c);
    let mut p = Paint::default();
    p.set_color_rgba8(r, g, b, a);
    p.anti_alias = true;
    p
}

fn polyline(mut pts: impl Iterator<Item = (f32, f32)>) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let (x, y) = pts.next()?;
    pb.move_to(x, y);
    for (x, y) in pts {
        pb.line_to(x, y);
    }
    pb.finish()
}

fn stroke(pm: &mut Pixmap, path: &Path, c: Color, a: u8, width: f32, dash: Option<(f32, f32)>) {
    let mut s = Stroke {
        width,
        line_cap: LineCap::Round,
        ..Default::default()
    };
    s.dash = dash.and_then(|(on, off)| StrokeDash::new(vec![on, off], 0.0));
    pm.stroke_path(path, &paint(c, a), &s, Transform::identity(), None);
}

fn disc(pm: &mut Pixmap, x: f32, y: f32, r: f32, c: Color, a: u8) {
    if let Some(p) = PathBuilder::from_circle(x, y, r) {
        pm.fill_path(
            &p,
            &paint(c, a),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

/// Glow = wide translucent strokes under a thin opaque one.
fn glow_stroke(pm: &mut Pixmap, path: &Path, c: Color, core: f32, a: u8) {
    stroke(pm, path, c, a / 5, core * 4.0, None);
    stroke(pm, path, c, a / 3, core * 2.2, None);
    stroke(pm, path, c, a, core, None);
}

/// Metres (or sky-plot units) to image pixels: origin at the image centre, y up.
#[derive(Clone, Copy)]
struct Proj {
    cx: f32,
    cy: f32,
    k: f32,
}

impl Proj {
    /// `half` metres fit the shorter image side, as in `square_bounds`.
    fn new(w: u32, h: u32, half: f64) -> Self {
        Proj {
            cx: w as f32 / 2.0,
            cy: h as f32 / 2.0,
            k: (w.min(h) as f32 / 2.0) / half as f32,
        }
    }

    fn p(&self, (x, y): (f64, f64)) -> (f32, f32) {
        (self.cx + x as f32 * self.k, self.cy - y as f32 * self.k)
    }
}

/// Image size in pixels for a cell rect, capped at 1100 px wide.
fn size(cols: u16, rows: u16, cell: (f64, f64)) -> (u32, u32) {
    let (w, h) = (cols as f64 * cell.0, rows as f64 * cell.1);
    let s = (MAX_W / w).min(1.0);
    (
        (w * s).round().max(1.0) as u32,
        (h * s).round().max(1.0) as u32,
    )
}

/// Line width unit, so strokes keep their weight across image sizes.
fn unit(w: u32, h: u32) -> f32 {
    (w.min(h) as f32 / 700.0).max(0.8)
}

/// Draws the map image; the static layer (background, streets) and the
/// post-process factors are cached until size, zoom or the ways change.
pub struct MapGfx {
    /// `(w, h, half_m bits, way count)` of the cached layer. Ways only
    /// change once, from none to the loaded set, so the count is enough.
    key: Option<(u32, u32, u64, usize)>,
    base: Option<Pixmap>,
    post: Vec<f32>,
    frame: Option<Pixmap>,
}

impl MapGfx {
    pub fn new() -> Self {
        MapGfx {
            key: None,
            base: None,
            post: Vec::new(),
            frame: None,
        }
    }

    /// Rebuilds the static layer when its key changed.
    fn base(&mut self, s: &AppState, th: &Theme, w: u32, h: u32) {
        let key = (w, h, s.half_m.to_bits(), s.ways.len());
        if self.key == Some(key) {
            return;
        }
        let mut pm = Pixmap::new(w, h).expect("non-zero image size");
        let (r, g, b) = rgb(th.bg);
        pm.fill(tiny_skia::Color::from_rgba8(r, g, b, 255));
        let pr = Proj::new(w, h, s.half_m);
        let u = unit(w, h);
        for wy in s.ways.iter().filter(|w| w.kind == WayKind::Building) {
            if let Some(path) = polyline(wy.pts.iter().map(|&p| pr.p(p))) {
                pm.fill_path(
                    &path,
                    &paint(th.faint, 70),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                stroke(&mut pm, &path, th.faint, 200, 0.7 * u, None);
            }
        }
        for tier in 0..=3u8 {
            for wy in s
                .ways
                .iter()
                .filter(|w| w.kind != WayKind::Building && w.tier == tier)
            {
                let Some(path) = polyline(wy.pts.iter().map(|&p| pr.p(p))) else {
                    continue;
                };
                match tier {
                    3 => glow_stroke(&mut pm, &path, th.mid, 1.8 * u, 230),
                    2 => glow_stroke(&mut pm, &path, th.lo, 1.3 * u, 230),
                    1 => stroke(&mut pm, &path, th.lo, 170, 0.9 * u, None),
                    _ => stroke(
                        &mut pm,
                        &path,
                        th.faint,
                        220,
                        0.7 * u,
                        Some((2.0 * u, 2.0 * u)),
                    ),
                }
            }
        }
        // Scanlines (one dark row in three) plus a soft vignette.
        self.post = (0..h)
            .flat_map(|y| {
                let scan = if y % 3 == 2 { 0.7 } else { 1.0 };
                (0..w).map(move |x| {
                    let dx = (x as f32 / w as f32 - 0.5) * 2.0;
                    let dy = (y as f32 / h as f32 - 0.5) * 2.0;
                    scan * (1.0 - 0.3 * (dx * dx + dy * dy) / 2.0)
                })
            })
            .collect();
        self.base = Some(pm);
        self.key = Some(key);
    }

    /// Full frame for a `cols`×`rows` cell rect with `cell` pixels per
    /// cell: static layer, trajectories, beam, satellites, dish, then the
    /// CRT post-process.
    pub fn render(&mut self, s: &AppState, cols: u16, rows: u16, cell: (f64, f64)) -> &Pixmap {
        let th = GREEN;
        let (w, h) = size(cols, rows, cell);
        self.base(s, &th, w, h);
        let mut pm = self.base.clone().expect("base layer built");
        let pr = Proj::new(w, h, s.half_m);
        let u = unit(w, h);
        let sky_r = s.half_m * SKY_R;
        let sky = |az: f64, el: f64| pr.p(sky_xy(az, el, sky_r));
        let now = s.now().unwrap_or(0.0);
        let est = est_view(s);
        let est_id = est.map(|v| v.norad_id);

        let rm = (90.0 - MASK_EL_DEG) / 90.0 * sky_r;
        let ring = polyline((0..=180).map(|i| {
            let a = (i as f64 * 2.0).to_radians();
            pr.p((rm * a.sin(), rm * a.cos()))
        }));
        if let Some(ring) = ring {
            stroke(&mut pm, &ring, th.lo, 200, u, Some((3.0 * u, 4.0 * u)));
        }
        for p in s.passes.iter().filter(|p| p.aos <= now && now <= p.los) {
            let track: Vec<(f64, f64, f64)> = s
                .full_track(p)
                .iter()
                .copied()
                .filter(|t| t.2 >= MASK_EL_DEG)
                .collect();
            let here = s
                .views
                .iter()
                .find(|v| v.norad_id == p.norad_id)
                .map(|v| sky(v.az, v.el));
            let past = track.iter().filter(|t| t.0 <= now).map(|t| sky(t.1, t.2));
            let future = track.iter().filter(|t| t.0 >= now).map(|t| sky(t.1, t.2));
            let (a_past, a_fut) = if est_id == Some(p.norad_id) {
                (110, 220)
            } else {
                (55, 120)
            };
            if let Some(path) = polyline(past.chain(here)) {
                stroke(&mut pm, &path, th.traj, a_past, u, None);
            }
            if let Some(path) = polyline(here.into_iter().chain(future)) {
                stroke(
                    &mut pm,
                    &path,
                    th.traj,
                    a_fut,
                    1.1 * u,
                    Some((4.0 * u, 3.0 * u)),
                );
            }
        }
        if let Some(v) = est {
            let conf = s.estimate.as_ref().map_or(0.0, |e| e.confidence);
            if let Some(path) = polyline([pr.p((0.0, 0.0)), sky(v.az, v.el)].into_iter()) {
                glow_stroke(&mut pm, &path, th.alert, 1.6 * u, beam_alpha(conf));
            }
        }
        for v in s.views.iter().filter(|v| v.el >= MASK_EL_DEG) {
            if Some(v.norad_id) != est_id {
                let (x, y) = sky(v.az, v.el);
                disc(&mut pm, x, y, 6.0 * u, th.hi, 40);
                disc(&mut pm, x, y, 2.6 * u, th.hi, 255);
            }
        }
        if let Some(v) = est {
            let (x, y) = sky(v.az, v.el);
            disc(&mut pm, x, y, 9.0 * u, th.alert, 45);
            disc(&mut pm, x, y, 3.4 * u, th.alert, 255);
        }
        let (x, y) = pr.p((0.0, 0.0));
        disc(&mut pm, x, y, 10.0 * u, th.alert, 40);
        disc(&mut pm, x, y, 4.0 * u, th.alert, 255);

        for (px, f) in pm
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&self.post)
        {
            px[0] = (px[0] as f32 * f) as u8;
            px[1] = (px[1] as f32 * f) as u8;
            px[2] = (px[2] as f32 * f) as u8;
        }
        self.frame.insert(pm)
    }
}

/// The map image on screen: renders and shows it at most every 100 ms, at
/// once when the map rect changes, and removes it when there is no map.
pub struct MapImage {
    gfx: MapGfx,
    presenter: Presenter,
    cell: (f64, f64),
    rect: Option<Rect>,
    shown_at: Option<Instant>,
}

impl MapImage {
    pub fn new(cell: (f64, f64)) -> Self {
        MapImage {
            gfx: MapGfx::new(),
            presenter: Presenter::new(),
            cell,
            rect: None,
            shown_at: None,
        }
    }

    /// Shows the map over `rect` (the inner map area, in cells). `None` or
    /// an empty rect removes a shown image instead.
    pub fn present(
        &mut self,
        out: &mut impl Write,
        s: &AppState,
        rect: Option<Rect>,
        now: Instant,
    ) -> io::Result<()> {
        let Some(r) = rect.filter(|r| r.width > 0 && r.height > 0) else {
            if self.rect.is_some() {
                self.clear(out)?;
            }
            return Ok(());
        };
        let due = self.rect != Some(r)
            || self
                .shown_at
                .is_none_or(|t| now.saturating_duration_since(t) >= SHOW_EVERY);
        if !due {
            return Ok(());
        }
        let pm = self.gfx.render(s, r.width, r.height, self.cell);
        self.presenter
            .show(out, r, pm.data(), pm.width(), pm.height())?;
        self.rect = Some(r);
        self.shown_at = Some(now);
        Ok(())
    }

    /// Removes every image; the next `present` shows at once.
    pub fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.rect = None;
        self.shown_at = None;
        self.presenter.clear(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo;
    use crate::geo::LatLon;
    use crate::kitty::DELETE_ALL;

    const SITE: LatLon = LatLon {
        lat: 25.997,
        lon: -97.156,
    };
    const CELL: (f64, f64) = (8.0, 16.0);

    fn rect(width: u16) -> Rect {
        Rect {
            x: 1,
            y: 2,
            width,
            height: 30,
        }
    }

    fn present(m: &mut MapImage, s: &AppState, r: Option<Rect>, at: Instant) -> String {
        let mut out = Vec::new();
        m.present(&mut out, s, r, at).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn beam_alpha_follows_confidence() {
        assert_eq!(beam_alpha(0.0), 58);
        assert_eq!(beam_alpha(1.0), 235);
    }

    #[test]
    fn render_png_nonblank() {
        let s = demo::state(SITE, demo::EPOCH);
        let mut g = MapGfx::new();
        let pm = g.render(&s, 113, 46, CELL);
        let px: Vec<&[u8; 4]> = pm.data().as_chunks::<4>().0.iter().collect();
        let bright = px
            .iter()
            .filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 3 + 13 + 6 + 30)
            .count();
        assert!(
            bright * 100 > px.len(),
            "{bright} of {} pixels brighter than the background",
            px.len()
        );
    }

    #[test]
    fn resize_triggers_clear() {
        let s = demo::state(SITE, demo::EPOCH);
        let mut m = MapImage::new(CELL);
        let t0 = Instant::now();
        let first = present(&mut m, &s, Some(rect(40)), t0);
        assert!(first.contains("a=T"), "first frame not shown");
        let second = present(&mut m, &s, Some(rect(50)), t0 + Duration::from_millis(200));
        let clear = second.find(DELETE_ALL).expect("no DELETE_ALL on resize");
        let image = second.find("a=T").expect("no image after resize");
        assert!(clear < image, "DELETE_ALL after the image");
    }

    #[test]
    fn show_throttled_to_100ms() {
        let s = demo::state(SITE, demo::EPOCH);
        let mut m = MapImage::new(CELL);
        let t0 = Instant::now();
        assert!(present(&mut m, &s, Some(rect(40)), t0).contains("a=T"));
        let early = present(&mut m, &s, Some(rect(40)), t0 + Duration::from_millis(50));
        assert!(early.is_empty(), "shown again after 50 ms");
        let due = present(&mut m, &s, Some(rect(40)), t0 + Duration::from_millis(100));
        assert!(due.contains("a=T"), "not shown after 100 ms");
    }

    #[test]
    fn no_rect_clears_once() {
        let s = demo::state(SITE, demo::EPOCH);
        let mut m = MapImage::new(CELL);
        let t0 = Instant::now();
        present(&mut m, &s, Some(rect(40)), t0);
        assert_eq!(present(&mut m, &s, None, t0), DELETE_ALL);
        assert!(present(&mut m, &s, None, t0).is_empty());
        let zero = present(&mut m, &s, Some(rect(0)), t0 + Duration::from_secs(1));
        assert!(zero.is_empty(), "zero-width rect shown: {zero:?}");
    }
}
