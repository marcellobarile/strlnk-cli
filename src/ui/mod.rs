//! Text UI: header, map panel (braille, or text labels over the image in
//! gfx mode), telemetry, sparklines, pass timeline, event log, footer.

mod crt;
pub mod map_braille;
pub mod map_gfx;
mod panels;
pub mod theme;
mod timeline;

use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::state::AppState;
use theme::{Theme, GREEN};

const MIN_W: u16 = 160;
const MIN_H: u16 = 45;
const BOOT_S: f64 = 3.2;
const PING_MAX_MS: u64 = 110;
const DOWN_MAX_BPS: u64 = 320_000_000;

/// Per-frame UI inputs that are not app state.
pub struct UiState {
    /// The map image is drawn under the text; the map panel shows text only.
    pub gfx: bool,
    /// Seconds since start, for the boot screen, blinking and the CRT band.
    pub since_start: f64,
    /// Seed for this frame's CRT flicker and static.
    pub rng: u64,
}

/// Draws one frame and returns the map rect inside its border, `None` on
/// the boot screen or when the terminal is too small.
pub fn render(f: &mut Frame, s: &AppState, ui: &UiState) -> Option<Rect> {
    let area = f.area();
    if area.width < MIN_W || area.height < MIN_H {
        let msg = format!(
            " terminal {}×{} is too small, need {MIN_W}×{MIN_H}",
            area.width, area.height
        );
        f.render_widget(Paragraph::new(Line::from(msg)), area);
        return None;
    }
    let th = GREEN;
    let mut rng = crt::Rng::new(ui.rng);
    if ui.since_start < BOOT_S {
        f.render_widget(panels::boot(s, &th, ui.since_start), area);
        crt::crt(f.buffer_mut(), &th, ui.since_start, ui.gfx, &mut rng);
        return None;
    }
    let map = render_main(f, s, ui, &th);
    crt::crt(f.buffer_mut(), &th, ui.since_start, ui.gfx, &mut rng);
    Some(map)
}

/// Layout of spike demo A: map on the left; telemetry, sparklines, pass
/// timeline and event log on the right. Returns the inner map rect.
fn render_main(f: &mut Frame, s: &AppState, ui: &UiState, th: &Theme) -> Rect {
    let [hd, body, ft] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(10),
        Constraint::Length(1),
    ])
    .areas(f.area());
    f.render_widget(panels::header(s, th, ui.since_start), hd);
    f.render_widget(panels::footer(th), ft);
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(64), Constraint::Min(36)]).areas(body);
    let map = left.inner(Margin::new(1, 1));
    f.render_widget(map_braille::map_canvas(s, *th, left, ui.gfx), left);
    f.render_widget(
        map_braille::map_markers(s, *th, left, ui.gfx, ui.since_start),
        map,
    );

    let tel_lines = panels::tel_lines(s, th);
    let [tel, sparks, timeline, log] = Layout::vertical([
        Constraint::Length(tel_lines.len() as u16 + 2),
        Constraint::Length(5),
        Constraint::Min(8),
        Constraint::Length(7),
    ])
    .areas(right);
    f.render_widget(
        Paragraph::new(tel_lines).block(theme::block(th, "DISH TELEMETRY")),
        tel,
    );
    let [sp1, sp2] =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(sparks);
    let w = sp1.width.saturating_sub(2) as usize;
    let ping = panels::tail(&s.ping_hist, w);
    let down = panels::tail(&s.down_hist, w);
    let (pt, dt) = panels::spark_titles(s);
    f.render_widget(panels::spark(&ping, th, &pt, th.mid, PING_MAX_MS), sp1);
    f.render_widget(panels::spark(&down, th, &dt, th.hi, DOWN_MAX_BPS), sp2);
    f.render_widget(timeline::pass_timeline(s, *th, timeline), timeline);
    f.render_widget(
        panels::event_log(s, th, log.height.saturating_sub(2) as usize),
        log,
    );
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dish::{DishEvent, LinkState, Telemetry};
    use crate::estimate::Estimate;
    use crate::geo::LatLon;
    use crate::orbit::{Orbits, Pass, SatView};
    use crate::osm::{Way, WayKind};
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use ratatui::Terminal;

    const NOW: f64 = 1_762_000_000.0;
    const DAY: f64 = 86_400.0;

    fn site() -> LatLon {
        LatLon {
            lat: 25.997,
            lon: -97.156,
        }
    }

    fn view(id: u32, az: f64, el: f64) -> SatView {
        SatView {
            norad_id: id,
            name: format!("STARLINK-{id}"),
            az,
            el,
            range_km: 700.0,
        }
    }

    /// A pass rising before `NOW` with a 5 s track over the next 6 min.
    fn pass(id: u32, max_el: f64) -> Pass {
        let (aos, los) = (NOW - 60.0, NOW + 240.0);
        let track = (0..=72)
            .map(|k| NOW + k as f64 * 5.0)
            .filter(|&t| t <= los)
            .map(|t| {
                let u = (t - aos) / (los - aos);
                let el = 25.0 + (max_el - 25.0) * (1.0 - (2.0 * u - 1.0).powi(2));
                (t, 90.0 + 180.0 * u, el)
            })
            .collect();
        Pass {
            norad_id: id,
            name: format!("STARLINK-{id}"),
            aos,
            los,
            max_el,
            track,
        }
    }

    fn telemetry() -> Telemetry {
        Telemetry {
            ping_ms: 31.4,
            drop_rate: 0.001,
            down_bps: 175e6,
            up_bps: 18e6,
            fraction_obstructed: 0.0042,
            uptime_s: 100_000,
            software_version: "x".into(),
            boresight_az: 0.0,
            boresight_el: 90.0,
            tilt_deg: 0.0,
            gps_valid: true,
            gps_sats: 10,
        }
    }

    fn road() -> Way {
        Way {
            kind: WayKind::Road,
            tier: 2,
            name: Some("Via Roma".into()),
            pts: vec![(-300.0, -50.0), (0.0, -50.0), (300.0, -50.0)],
        }
    }

    /// Connected dish, orbit data, an estimate with three runners-up.
    fn connected() -> AppState {
        let mut s = AppState::new(
            site(),
            vec![road()],
            Some(Orbits::new(Vec::new(), site())),
            Some(5.0 * 3600.0),
        );
        s.tick(NOW);
        s.link = LinkState::Connected;
        s.telemetry = Some(telemetry());
        for v in [3, 31, 175, 200] {
            s.ping_hist.push_back(v);
            s.down_hist.push_back(v * 1_000_000);
        }
        s.views = vec![
            view(1234, 120.0, 60.0),
            view(2001, 200.0, 40.0),
            view(2002, 300.0, 30.0),
            view(2003, 10.0, 28.0),
        ];
        s.passes = vec![pass(1234, 80.0), pass(2001, 50.0)];
        s.estimate = Some(Estimate {
            best: 1234,
            confidence: 0.72,
            runners_up: vec![2001, 2002, 2003],
        });
        s
    }

    fn ui(gfx: bool) -> UiState {
        UiState {
            gfx,
            since_start: 10.0,
            rng: 7,
        }
    }

    /// Renders one frame; returns the screen rows and the map rect.
    fn draw(s: &AppState, ui: &UiState, w: u16, h: u16) -> (Vec<String>, Option<Rect>) {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut rect = None;
        t.draw(|f| rect = render(f, s, ui)).unwrap();
        let b = t.backend().buffer();
        let rows = (0..h)
            .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect();
        (rows, rect)
    }

    /// The screen as one string, with CRT static blanked out.
    fn screen(s: &AppState, ui: &UiState) -> String {
        draw(s, ui, 180, 50).0.join("\n").replace('·', " ")
    }

    #[test]
    fn snapshot_connected() {
        let out = screen(&connected(), &ui(false));
        for want in [
            "CONNECTED",
            "EST SL-1234 72%",
            "ALT ",
            "SL-2001   SL-2002   SL-2003",
            "PASS TIMELINE",
            "© OpenStreetMap contributors",
            "VIA ROMA",
            "TLE 5h",
            "[+/-] zoom",
            "[Q/^C] quit",
        ] {
            assert!(out.contains(want), "missing {want:?}\n{out}");
        }
    }

    #[test]
    fn snapshot_no_dish() {
        let mut s = connected();
        s.on_dish(DishEvent::Link(LinkState::NoDish));
        let out = screen(&s, &ui(false));
        assert!(out.contains("NO DISH"), "{out}");
        assert!(out.contains("EST SEARCHING"), "{out}");
        for k in [
            "PING",
            "DROP",
            "DOWN NOW",
            "UP NOW",
            "OBSTRUCT",
            "UPTIME",
            "LAST TEST",
        ] {
            assert!(out.contains(&format!("{k:<10}—")), "{k} not —\n{out}");
        }
        assert!(out.contains("SL-1234  80°"), "timeline row missing\n{out}");
    }

    #[test]
    fn snapshot_rates_show_peak_and_last_test() {
        let mut s = connected();
        s.on_dish(DishEvent::Telemetry(telemetry()));
        s.on_dish(DishEvent::Speedtest(crate::dish::SpeedTest {
            id: 1,
            down_mbps: 194.9,
            up_mbps: 44.4,
            at: NOW,
        }));
        let out = screen(&s, &ui(false));
        let at = &panels_clock(NOW);
        for want in [
            "DOWN NOW",
            "UP NOW",
            "PEAK 175.0",
            "195↓ / 44↑ Mb/s",
            at,
            "· PEAK 175",
        ] {
            let want = want.replace('·', " ");
            assert!(out.contains(&want), "missing {want:?}\n{out}");
        }
    }

    /// `HH:MM` UTC of `unix`.
    fn panels_clock(unix: f64) -> String {
        let s = unix.rem_euclid(86_400.0) as u64;
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    }

    #[test]
    fn snapshot_api_changed() {
        let mut s = connected();
        s.link = LinkState::ApiChanged("get_status: field".into());
        assert!(screen(&s, &ui(false)).contains("API CHANGED"));
    }

    #[test]
    fn snapshot_searching() {
        let mut s = connected();
        s.estimate = None;
        let out = screen(&s, &ui(false));
        assert!(out.contains("EST SEARCHING"), "{out}");
        assert!(!out.contains("no orbit data"), "{out}");
    }

    #[test]
    fn snapshot_no_orbit_data() {
        let mut s = AppState::new(site(), vec![road()], None, None);
        s.tick(NOW);
        s.link = LinkState::Connected;
        s.telemetry = Some(telemetry());
        let out = screen(&s, &ui(false));
        for want in [
            "GROUND SECTOR",
            "DISH TELEMETRY",
            "31.4 ms",
            "PASS TIMELINE",
        ] {
            assert!(out.contains(want), "missing {want:?}\n{out}");
        }
        assert!(out.matches("no orbit data").count() >= 2, "{out}");
        assert!(!out.contains("TLE "), "{out}");
    }

    #[test]
    fn snapshot_no_osm() {
        let mut s = connected();
        s.ways.clear();
        let (rows, rect) = draw(&s, &ui(false), 180, 50);
        let r = rect.expect("map rect");
        let braille = rows[r.y as usize..(r.y + r.height) as usize]
            .iter()
            .flat_map(|row| row.chars().skip(r.x as usize).take(r.width as usize))
            .filter(|c| ('\u{2801}'..='\u{28FF}').contains(c))
            .count();
        assert!(braille > 20, "sky overlay missing: {braille} braille cells");
        assert!(rows.join("\n").contains("© OpenStreetMap contributors"));
    }

    #[test]
    fn snapshot_stale_orbit_age() {
        let mut s = connected();
        s.orbit_age_s = Some(4.0 * DAY + 100.0);
        let (rows, _) = draw(&s, &ui(false), 180, 50);
        assert!(rows[0].contains("TLE 4d"), "{}", rows[0]);
    }

    #[test]
    fn snapshot_small_terminal() {
        let (rows, rect) = draw(&connected(), &ui(false), 80, 20);
        assert!(rect.is_none());
        let text: Vec<&String> = rows.iter().filter(|r| !r.trim().is_empty()).collect();
        assert_eq!(text.len(), 1, "{rows:#?}");
        assert!(text[0].contains("160×45"), "{}", text[0]);
    }

    #[test]
    fn boot_screen_first() {
        let mut u = ui(false);
        u.since_start = 1.0;
        let (rows, rect) = draw(&connected(), &u, 180, 50);
        assert!(rect.is_none());
        assert!(rows.join("\n").contains("STRLNK-OS"));
    }

    #[test]
    fn gfx_map_is_text_only() {
        let (rows, rect) = draw(&connected(), &ui(true), 180, 50);
        let r = rect.expect("map rect");
        let inside: String = rows[r.y as usize..(r.y + r.height) as usize]
            .iter()
            .map(|row| {
                row.chars()
                    .skip(r.x as usize)
                    .take(r.width as usize)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let shapes: Vec<char> = inside
            .chars()
            .filter(|c| ('\u{2801}'..='\u{28FF}').contains(c) || "▀▄█●".contains(*c))
            .collect();
        assert!(shapes.is_empty(), "shapes in gfx map: {shapes:?}");
        for want in [
            "VIA ROMA",
            "SCALE",
            "© OpenStreetMap contributors",
            "SL-1234 EL60°",
            "DISH",
        ] {
            assert!(inside.contains(want), "missing {want:?}\n{inside}");
        }
    }

    #[test]
    fn timeline_bands() {
        use timeline::band;
        assert_eq!(band(20.0), None);
        assert_eq!(band(30.0), Some("░"));
        assert_eq!(band(50.0), Some("▒"));
        assert_eq!(band(60.0), Some("▓"));
        assert_eq!(band(80.0), Some("█"));
    }

    #[test]
    fn tle_age_units() {
        assert_eq!(panels::tle_age(4.0 * DAY + 5.0), "TLE 4d");
        assert_eq!(panels::tle_age(DAY), "TLE 1d");
        assert_eq!(panels::tle_age(5.0 * 3600.0 + 59.0), "TLE 5h");
        assert_eq!(panels::tle_age(120.0), "TLE 0h");
    }

    /// Colours of the half-block marker layer alone, without the CRT pass.
    fn marker_colours(confidence: f64) -> Vec<Color> {
        let mut s = connected();
        s.views.truncate(1);
        s.estimate.as_mut().unwrap().confidence = confidence;
        let area = Rect::new(0, 0, 80, 40);
        let mut t = Terminal::new(TestBackend::new(80, 40)).unwrap();
        t.draw(|f| {
            f.render_widget(
                map_braille::map_markers(&s, GREEN, area, false, 0.5),
                area.inner(ratatui::layout::Margin::new(1, 1)),
            )
        })
        .unwrap();
        t.backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.fg)
            .collect()
    }

    #[test]
    fn beam_brightness_follows_confidence() {
        let faint = theme::scale(GREEN.alert, 0.25);
        assert!(marker_colours(0.0).contains(&faint));
        let full = marker_colours(1.0);
        assert!(!full.contains(&faint));
        assert!(full.iter().filter(|&&c| c == GREEN.alert).count() > 3);
    }
}
