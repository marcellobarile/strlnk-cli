use std::collections::VecDeque;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Sparkline};

use super::theme::{block, kv, short_name, Theme};
use crate::dish::LinkState;
use crate::geo::{slot_index, slot_start};
use crate::orbit::SatView;
use crate::state::AppState;

const MASK_EL_DEG: f64 = 25.0;
const SLOT_LEN_S: f64 = 15.0;
const NONE: &str = "—";

fn link_text(l: &LinkState) -> &'static str {
    match l {
        LinkState::Connected => "CONNECTED",
        LinkState::NoDish => "NO DISH",
        LinkState::ApiChanged(_) => "API CHANGED",
    }
}

/// `HH:MM:SS` UTC of `unix`, or `--:--:--` before the first tick.
fn clock(unix: Option<f64>) -> String {
    match unix {
        Some(t) => {
            let s = t.rem_euclid(86_400.0) as u64;
            format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        }
        None => "--:--:--".into(),
    }
}

/// Orbit data age: `TLE 4d` from one day, `TLE 3h` below.
pub fn tle_age(age_s: f64) -> String {
    let s = age_s.max(0.0) as u64;
    if s >= 86_400 {
        format!("TLE {}d", s / 86_400)
    } else {
        format!("TLE {}h", s / 3600)
    }
}

fn sat_name(s: &AppState, id: u32) -> String {
    s.views
        .iter()
        .find(|v| v.norad_id == id)
        .map_or_else(|| id.to_string(), |v| short_name(&v.name))
}

/// View of the estimated serving satellite, if it is in the current views.
pub fn est_view(s: &AppState) -> Option<&SatView> {
    let best = s.estimate.as_ref()?.best;
    s.views.iter().find(|v| v.norad_id == best)
}

/// `SL-1234 72%`, `SEARCHING`, or `no orbit data`.
fn est_text(s: &AppState) -> String {
    match (&s.estimate, s.has_orbits()) {
        (_, false) => "no orbit data".into(),
        (None, true) => "SEARCHING".into(),
        (Some(e), true) => format!("{} {:.0}%", sat_name(s, e.best), e.confidence * 100.0),
    }
}

/// Top bar: name, UTC clock, link state, estimate and orbit data age.
pub fn header(s: &AppState, th: &Theme, since_start: f64) -> Paragraph<'static> {
    let dot = if ((since_start * 1.5) as u64).is_multiple_of(2) {
        "●"
    } else {
        "○"
    };
    let link_c = if s.link == LinkState::Connected {
        th.hi
    } else {
        th.alert
    };
    let mut spans = vec![
        Span::styled(
            " ▲ STRLNK//PASS-MON ",
            Style::default()
                .fg(th.bg)
                .bg(th.hi)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  UTC {}  ", clock(s.now())),
            Style::default().fg(th.hi),
        ),
        Span::styled(
            format!("{dot} {}", link_text(&s.link)),
            Style::default().fg(link_c).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  EST {}", est_text(s)),
            Style::default().fg(th.alert),
        ),
    ];
    if let Some(a) = s.orbit_age_s {
        spans.push(Span::styled(
            format!("  {}", tle_age(a)),
            Style::default().fg(th.mid),
        ));
    }
    Paragraph::new(Line::from(spans))
}

pub fn footer(th: &Theme) -> Paragraph<'static> {
    Paragraph::new(Line::from(Span::styled(
        " [+/-] zoom   [Q/^C] quit",
        Style::default().fg(th.lo),
    )))
}

fn bar(frac: f64, n: usize) -> String {
    let k = (frac.clamp(0.0, 1.0) * n as f64).round() as usize;
    format!("{}{}", "▮".repeat(k), "▯".repeat(n - k))
}

fn fmt_uptime(s: u64) -> String {
    format!(
        "{}d {:02}:{:02}:{:02}",
        s / 86400,
        s / 3600 % 24,
        s / 60 % 60,
        s % 60
    )
}

/// Telemetry panel rows; dish values read `—` without telemetry.
pub fn tel_lines(s: &AppState, th: &Theme) -> Vec<Line<'static>> {
    let link_c = if s.link == LinkState::Connected {
        th.hi
    } else {
        th.alert
    };
    let alts = s.estimate.as_ref().map_or_else(Vec::new, |e| {
        e.runners_up.iter().map(|&id| sat_name(s, id)).collect()
    });
    let alt = if alts.is_empty() {
        NONE.to_string()
    } else {
        alts.join(" · ")
    };
    let view = est_view(s);
    let (azel, range) = match view {
        Some(v) => (
            format!("{:05.1}° / {:04.1}°", v.az, v.el),
            format!("{:.0} km", v.range_km),
        ),
        None => (NONE.into(), NONE.into()),
    };
    let now = s.now().unwrap_or(0.0);
    let next = slot_start(slot_index(now) + 1) - now;
    let visible = if s.has_orbits() {
        let n = s.views.iter().filter(|v| v.el >= MASK_EL_DEG).count();
        format!("{n} sats > {MASK_EL_DEG:.0}°")
    } else {
        NONE.into()
    };
    let age = s.orbit_age_s.map_or_else(|| NONE.into(), tle_age);

    let mut lines = vec![
        kv(th, "STATE", link_text(&s.link).into(), link_c),
        kv(th, "EST", est_text(s), th.alert),
        kv(th, "  ALT", alt, th.mid),
        kv(th, "  AZ/EL", azel, th.mid),
        kv(th, "  RANGE", range, th.mid),
        kv(
            th,
            "NEXT SLOT",
            format!("T-{next:04.1}s {}", bar(1.0 - next / SLOT_LEN_S, 8)),
            th.mid,
        ),
    ];
    lines.extend(dish_lines(s, th));
    lines.push(kv(th, "LAST TEST", last_test(s), th.hi));
    lines.push(kv(th, "VISIBLE", visible, th.mid));
    lines.push(kv(th, "DATA AGE", age, th.mid));
    lines
}

fn dish_lines(s: &AppState, th: &Theme) -> Vec<Line<'static>> {
    let Some(t) = &s.telemetry else {
        return ["PING", "DROP", "DOWN NOW", "UP NOW", "OBSTRUCT", "UPTIME"]
            .into_iter()
            .map(|k| kv(th, k, NONE.into(), th.mid))
            .collect();
    };
    let drop = t.drop_rate * 100.0;
    let obstr = t.fraction_obstructed * 100.0;
    vec![
        kv(
            th,
            "PING",
            format!("{:5.1} ms {}", t.ping_ms, bar(t.ping_ms / 100.0, 8)),
            if t.ping_ms > 60.0 { th.alert } else { th.hi },
        ),
        kv(
            th,
            "DROP",
            format!("{drop:5.2} %"),
            if drop > 1.0 { th.alert } else { th.mid },
        ),
        kv(th, "DOWN NOW", rate(t.down_bps, s.peak_down_bps), th.hi),
        kv(th, "UP NOW", rate(t.up_bps, s.peak_up_bps), th.hi),
        kv(
            th,
            "OBSTRUCT",
            format!("{obstr:5.2} % {}", bar(obstr / 10.0, 8)),
            th.mid,
        ),
        kv(th, "UPTIME", fmt_uptime(t.uptime_s), th.mid),
    ]
}

/// Current rate and session peak: `  0.5 Mb/s  PEAK 69.7`.
fn rate(now_bps: f64, peak_bps: f64) -> String {
    format!("{:6.1} Mb/s  PEAK {:.1}", now_bps / 1e6, peak_bps / 1e6)
}

/// Median rates of the last app speed test and the UTC time strlnk first
/// saw it: `195↓ / 44↑ Mb/s · 09:16`, or `—` before any test.
fn last_test(s: &AppState) -> String {
    match &s.last_test {
        Some(t) => format!(
            "{:.0}↓ / {:.0}↑ Mb/s · {}",
            t.down_mbps,
            t.up_mbps,
            &clock(Some(t.at))[..5]
        ),
        None => NONE.into(),
    }
}

/// Sparkline titles: `PING 31 ms` and `DOWN 175 Mb/s · PEAK 210`, or `—`
/// values.
pub fn spark_titles(s: &AppState) -> (String, String) {
    match &s.telemetry {
        Some(t) => (
            format!("PING {:.0} ms", t.ping_ms),
            format!(
                "DOWN {:.0} Mb/s · PEAK {:.0}",
                t.down_bps / 1e6,
                s.peak_down_bps / 1e6
            ),
        ),
        None => (format!("PING {NONE}"), format!("DOWN {NONE}")),
    }
}

pub fn spark<'a>(
    data: &'a [u64],
    th: &Theme,
    title: &'a str,
    color: Color,
    max: u64,
) -> Sparkline<'a> {
    Sparkline::default()
        .block(block(th, title))
        .data(data)
        .max(max)
        .style(Style::default().fg(color))
}

/// The newest `n` values of `h`, oldest first.
pub fn tail(h: &VecDeque<u64>, n: usize) -> Vec<u64> {
    h.iter().skip(h.len().saturating_sub(n)).copied().collect()
}

/// Newest events first, as many as fit in `rows`.
pub fn event_log(s: &AppState, th: &Theme, rows: usize) -> Paragraph<'static> {
    let lines: Vec<Line> = s
        .events
        .iter()
        .take(rows)
        .map(|l| {
            let c = if l.contains("EST") {
                th.alert
            } else if l.contains("AOS") {
                th.mid
            } else {
                th.lo
            };
            Line::from(Span::styled(l.clone(), Style::default().fg(c)))
        })
        .collect();
    Paragraph::new(lines).block(block(th, "EVENT LOG"))
}

/// Boot screen typed out at 160 characters per second.
pub fn boot(s: &AppState, th: &Theme, since_start: f64) -> Paragraph<'static> {
    let tle = match s.orbit_age_s {
        _ if !s.has_orbits() => "NO DATA".to_string(),
        Some(a) => format!("OK ({})", tle_age(a)),
        None => "OK".to_string(),
    };
    let script = [
        "STRLNK-OS v0.0 // PHOSPHOR TERMINAL".to_string(),
        "MEM CHECK ............................ 640K OK".to_string(),
        format!(
            "LINK DISH ............................ {}",
            link_text(&s.link)
        ),
        format!("LOAD TLE CELESTRAK/STARLINK .......... {tle}"),
        format!(
            "LOAD OSM VECTOR SECTOR ............... {} WAYS",
            s.ways.len()
        ),
        format!("LOCK POS {} ...... OK", s.site),
        "PROPAGATE SGP4 ....................... OK".to_string(),
        String::new(),
        ">> ACQUIRING SIGNAL_".to_string(),
    ];
    let mut left = (since_start * 160.0) as usize;
    let mut lines = vec![Line::from(""), Line::from("")];
    for l in &script {
        let shown: String = l.chars().take(left).collect();
        lines.push(Line::from(Span::styled(
            format!("   {shown}"),
            Style::default().fg(th.hi),
        )));
        left = left.saturating_sub(l.chars().count());
        if left == 0 {
            break;
        }
    }
    Paragraph::new(lines)
}
