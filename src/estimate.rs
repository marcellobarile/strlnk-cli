//! Best guess at which visible satellite is serving the dish in a slot.
//!
//! Each candidate above 25° gets a heuristic score. `confidence` is the
//! margin between the two best scores on a fixed scale: it says how
//! clearly the winner stands out, not how likely it is to be right. It
//! stays at or below 0.9 unless a newly lit cell of this slot matched the
//! winner's track, so a full score needs direct evidence.

use crate::dish::ObstructionMap;
use crate::geo::{azel_from_enu, slot_index, LatLon};
use crate::obsmap::{cell_azel, lit_near};
use crate::orbit::{Orbits, SatView};

pub struct Inputs<'a> {
    pub views: &'a [SatView],
    pub map: Option<&'a ObstructionMap>,
    /// Newly lit cells `(row, col, unix)`.
    pub new_cells: &'a [(usize, usize, f64)],
    /// Dish boresight `(az, el)` in degrees.
    pub boresight: (f64, f64),
    pub tilt_deg: f64,
    pub site: LatLon,
    pub orbits: &'a Orbits,
    pub slot: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Estimate {
    pub best: u32,
    pub confidence: f64,
    pub runners_up: Vec<u32>,
}

/// Lowest elevation a satellite can serve from.
const MIN_EL_DEG: f64 = 25.0;
/// Neighbourhood, in cells, sampled around a candidate on the map.
const LIT_RADIUS_CELLS: usize = 2;
/// Degrees of boresight offset that cost one point of score.
const BORESIGHT_SCALE_DEG: f64 = 90.0;
/// Starlink avoids pointing within this many degrees of the GEO arc.
const GEO_EXCLUSION_DEG: f64 = 10.0;
const GEO_PENALTY: f64 = 0.5;
/// A new cell this close to a candidate's track is direct evidence.
const NEW_CELL_MATCH_DEG: f64 = 3.0;
const NEW_CELL_BOOST: f64 = 10.0;
const MAX_RUNNERS_UP: usize = 3;
/// Score margin between the two best candidates treated as a clear win.
const CLEAR_WIN_MARGIN: f64 = 0.5;
/// Highest confidence without a new-cell match for the winner.
const UNCONFIRMED_CAP: f64 = 0.9;

const EARTH_RADIUS_KM: f64 = 6378.137;
const GEO_RADIUS_KM: f64 = 42_164.0;

/// Scores every candidate at or above 25° and returns the best one, up to
/// three runners-up in descending score order, and the score margin as
/// confidence (a single candidate counts as a clear win), capped at 0.9
/// unless the winner matched a new cell. `None` when no candidate is high
/// enough.
pub fn estimate(i: &Inputs) -> Option<Estimate> {
    let slot_cells: Vec<(f64, f64, f64)> = match i.map {
        Some(m) => i
            .new_cells
            .iter()
            .filter(|c| slot_index(c.2) == i.slot)
            .filter_map(|&(row, col, t)| {
                cell_azel(m, row, col, i.boresight.0, i.tilt_deg).map(|(az, el)| (az, el, t))
            })
            .collect(),
        None => Vec::new(),
    };
    let mut scored: Vec<(f64, u32, bool)> = i
        .views
        .iter()
        .filter(|v| v.el >= MIN_EL_DEG)
        .map(|v| {
            let (s, matched) = score(i, v, &slot_cells);
            (s, v.norad_id, matched)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let &(s1, best, matched) = scored.first()?;
    let margin = match scored.get(1) {
        None => 1.0,
        Some(&(s2, ..)) => {
            let c = ((s1 - s2) / CLEAR_WIN_MARGIN).clamp(0.0, 1.0);
            if c.is_finite() {
                c
            } else {
                0.0
            }
        }
    };
    let confidence = if matched {
        margin
    } else {
        margin.min(UNCONFIRMED_CAP)
    };
    Some(Estimate {
        best,
        confidence,
        runners_up: scored
            .iter()
            .skip(1)
            .take(MAX_RUNNERS_UP)
            .map(|s| s.1)
            .collect(),
    })
}

/// Heuristic score of one candidate (higher means more likely serving),
/// and whether one of `cells` (this slot's new cells as `(az, el, unix)`)
/// lies on its track.
fn score(i: &Inputs, v: &SatView, cells: &[(f64, f64, f64)]) -> (f64, bool) {
    let lit = i.map.map_or(0.0, |m| {
        f64::from(lit_near(m, v.az, v.el, LIT_RADIUS_CELLS))
    });
    let off_boresight = sky_sep(v.az, v.el, i.boresight.0, i.boresight.1) / BORESIGHT_SCALE_DEG;
    let geo = if geo_arc_distance(i.site, v.az, v.el) < GEO_EXCLUSION_DEG {
        GEO_PENALTY
    } else {
        0.0
    };
    let matched = cells.iter().any(|&c| on_track(i.orbits, v.norad_id, c));
    let boost = if matched { NEW_CELL_BOOST } else { 0.0 };
    (lit - off_boresight - geo + boost, matched)
}

/// Whether the satellite was within 3° of `(az, el)` at `unix`.
fn on_track(orbits: &Orbits, norad_id: u32, (az, el, unix): (f64, f64, f64)) -> bool {
    orbits
        .track(norad_id, unix, unix, 1.0)
        .first()
        .is_some_and(|&(_, taz, tel)| sky_sep(az, el, taz, tel) <= NEW_CELL_MATCH_DEG)
}

/// Angular distance in degrees from `(az, el)` to the nearest point of the
/// geostationary arc visible from `site`, sampled every 1° of longitude
/// on a spherical Earth. 180 when no part of the arc is above the horizon.
pub fn geo_arc_distance(site: LatLon, az: f64, el: f64) -> f64 {
    let (sin_lat, cos_lat) = site.lat.to_radians().sin_cos();
    let (sin_lon, cos_lon) = site.lon.to_radians().sin_cos();
    let obs = [
        EARTH_RADIUS_KM * cos_lat * cos_lon,
        EARTH_RADIUS_KM * cos_lat * sin_lon,
        EARTH_RADIUS_KM * sin_lat,
    ];
    (-180..180)
        .filter_map(|lon| {
            let (s, c) = f64::from(lon).to_radians().sin_cos();
            let [dx, dy, dz] = [
                GEO_RADIUS_KM * c - obs[0],
                GEO_RADIUS_KM * s - obs[1],
                -obs[2],
            ];
            let e = -sin_lon * dx + cos_lon * dy;
            let n = -sin_lat * cos_lon * dx - sin_lat * sin_lon * dy + cos_lat * dz;
            let u = cos_lat * cos_lon * dx + cos_lat * sin_lon * dy + sin_lat * dz;
            let (gaz, gel) = azel_from_enu(e, n, u);
            (gel > 0.0).then(|| sky_sep(az, el, gaz, gel))
        })
        .fold(180.0, f64::min)
}

/// Great-circle separation in degrees between two sky directions
/// (haversine, so it stays accurate and finite near 0°).
fn sky_sep(az1: f64, el1: f64, az2: f64, el2: f64) -> f64 {
    let (el1, el2) = (el1.to_radians(), el2.to_radians());
    let half_del = (el2 - el1) / 2.0;
    let half_daz = (az2 - az1).to_radians() / 2.0;
    let h = half_del.sin().powi(2) + el1.cos() * el2.cos() * half_daz.sin().powi(2);
    (2.0 * h.sqrt().min(1.0).asin()).to_degrees()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dish::Frame;
    use crate::orbit::omm;

    const SAMPLE: &str = include_str!("../tests/fixtures/orbit/starlink_sample.json");
    /// 2026-12-10T00:02:00Z: STARLINK-30981 (58494) is near az 299, el 72.
    const T: f64 = 1_796_860_920.0;
    const REAL_ID: u32 = 58494;

    fn site() -> LatLon {
        LatLon {
            lat: 25.997,
            lon: -97.156,
        }
    }

    fn orbits() -> Orbits {
        Orbits::new(omm::parse(SAMPLE).0, site())
    }

    fn view(norad_id: u32, az: f64, el: f64) -> SatView {
        SatView {
            norad_id,
            name: format!("SAT-{norad_id}"),
            az,
            el,
            range_km: 800.0,
        }
    }

    fn map(fill: f32) -> ObstructionMap {
        ObstructionMap {
            rows: 123,
            cols: 123,
            snr: vec![fill; 123 * 123],
            max_theta_deg: 80.0,
            min_el_deg: 10.0,
            frame: Frame::Earth,
        }
    }

    /// The map cell whose sky direction is closest to `(az, el)`.
    fn nearest_cell(m: &ObstructionMap, az: f64, el: f64) -> (usize, usize) {
        let mut best = (0, 0, f64::MAX);
        for row in 0..m.rows {
            for col in 0..m.cols {
                if let Some((caz, cel)) = cell_azel(m, row, col, 0.0, 0.0) {
                    let d = sky_sep(az, el, caz, cel);
                    if d < best.2 {
                        best = (row, col, d);
                    }
                }
            }
        }
        (best.0, best.1)
    }

    /// Sets every cell within `radius` cells of the one seeing `(az, el)`.
    fn paint(m: &mut ObstructionMap, az: f64, el: f64, radius: usize, snr: f32) {
        let (r, c) = nearest_cell(m, az, el);
        for rr in r.saturating_sub(radius)..=(r + radius).min(m.rows - 1) {
            for cc in c.saturating_sub(radius)..=(c + radius).min(m.cols - 1) {
                m.snr[rr * m.cols + cc] = snr;
            }
        }
    }

    fn inputs<'a>(
        views: &'a [SatView],
        map: Option<&'a ObstructionMap>,
        new_cells: &'a [(usize, usize, f64)],
        orbits: &'a Orbits,
    ) -> Inputs<'a> {
        Inputs {
            views,
            map,
            new_cells,
            boresight: (0.0, 90.0),
            tilt_deg: 0.0,
            site: site(),
            orbits,
            slot: slot_index(T),
        }
    }

    #[test]
    fn no_candidates_returns_none() {
        let orbits = orbits();
        let low = [view(1, 0.0, 24.9), view(2, 90.0, 10.0)];
        assert_eq!(estimate(&inputs(&low, None, &[], &orbits)), None);
        assert_eq!(estimate(&inputs(&[], None, &[], &orbits)), None);
        let m = map(1.0);
        assert_eq!(estimate(&inputs(&[], Some(&m), &[], &orbits)), None);
    }

    #[test]
    fn lit_area_wins() {
        let orbits = orbits();
        let views = [view(1, 0.0, 60.0), view(2, 270.0, 60.0)];
        let mut m = map(0.0);
        paint(&mut m, 270.0, 60.0, 2, 1.0);
        let e = estimate(&inputs(&views, Some(&m), &[], &orbits)).unwrap();
        assert_eq!(e.best, 2);
        assert_eq!(e.runners_up, vec![1]);
    }

    #[test]
    fn geo_arc_distance_due_south() {
        // Site at 26.0 N: the arc peaks near el 59.6 due south.
        assert!(geo_arc_distance(site(), 180.0, 59.6) < 1.0);
        assert!(geo_arc_distance(site(), 0.0, 60.0) > 55.0);
    }

    #[test]
    fn geo_arc_penalised() {
        let orbits = orbits();
        let views = [view(1, 180.0, 60.0), view(2, 0.0, 60.0)];
        let e = estimate(&inputs(&views, None, &[], &orbits)).unwrap();
        assert_eq!(e.best, 2);
    }

    #[test]
    fn new_cell_boost_dominates() {
        let orbits = orbits();
        let b = orbits
            .views(T)
            .into_iter()
            .find(|v| v.norad_id == REAL_ID)
            .unwrap();
        assert!(b.el >= 25.0);
        // A (synthetic, no orbit) sits on clear sky; B on dark sky.
        let views = [view(1, 300.0, 60.0), b.clone()];
        let mut m = map(0.0);
        paint(&mut m, 300.0, 60.0, 2, 1.0);
        let (row, col) = nearest_cell(&m, b.az, b.el);
        let without = estimate(&inputs(&views, Some(&m), &[], &orbits)).unwrap();
        assert_eq!(without.best, 1);
        let cells = [(row, col, T)];
        let with = estimate(&inputs(&views, Some(&m), &cells, &orbits)).unwrap();
        assert_eq!(with.best, REAL_ID);
        // A cell from another slot gives no boost.
        let stale = [(row, col, T - 60.0)];
        let e = estimate(&inputs(&views, Some(&m), &stale, &orbits)).unwrap();
        assert_eq!(e.best, 1);
    }

    #[test]
    fn confidence_low_when_close() {
        let orbits = orbits();
        let views = [view(1, 0.0, 60.0), view(2, 270.0, 60.5)];
        let m = map(1.0);
        let e = estimate(&inputs(&views, Some(&m), &[], &orbits)).unwrap();
        assert!(e.confidence < 0.2, "confidence {}", e.confidence);
    }

    #[test]
    fn single_candidate_capped_without_new_cell_match() {
        let orbits = orbits();
        let m = map(1.0);
        let one = [view(1, 0.0, 60.0)];
        let e = estimate(&inputs(&one, Some(&m), &[], &orbits)).unwrap();
        assert_eq!(e.confidence, 0.9);
        assert!(e.runners_up.is_empty());
    }

    #[test]
    fn clear_win_capped_without_new_cell_match() {
        let orbits = orbits();
        let views = [view(1, 0.0, 60.0), view(2, 270.0, 60.0)];
        let mut m = map(0.0);
        paint(&mut m, 270.0, 60.0, 2, 1.0);
        let e = estimate(&inputs(&views, Some(&m), &[], &orbits)).unwrap();
        assert_eq!((e.best, e.confidence), (2, 0.9));
    }

    #[test]
    fn new_cell_match_allows_full_confidence() {
        let orbits = orbits();
        let b = orbits
            .views(T)
            .into_iter()
            .find(|v| v.norad_id == REAL_ID)
            .unwrap();
        let m = map(0.0);
        let (row, col) = nearest_cell(&m, b.az, b.el);
        let cells = [(row, col, T)];
        let one = [b.clone()];
        let e = estimate(&inputs(&one, Some(&m), &cells, &orbits)).unwrap();
        assert_eq!((e.best, e.confidence), (REAL_ID, 1.0));
        let views = [view(1, 300.0, 60.0), b];
        let e = estimate(&inputs(&views, Some(&m), &cells, &orbits)).unwrap();
        assert_eq!((e.best, e.confidence), (REAL_ID, 1.0));
    }

    #[test]
    fn confidence_low_without_map() {
        let orbits = orbits();
        let views = [view(1, 0.0, 89.9), view(2, 0.0, 89.8)];
        let e = estimate(&inputs(&views, None, &[], &orbits)).unwrap();
        assert_eq!(e.best, 1);
        assert!(e.confidence < 0.2, "confidence {}", e.confidence);
    }

    #[test]
    fn runners_up_max_three_sorted() {
        let orbits = orbits();
        // Without a map, closer to the zenith boresight scores higher.
        let views: Vec<SatView> = (1..=6)
            .map(|id| view(id, 90.0, 30.0 + 10.0 * id as f64))
            .collect();
        let e = estimate(&inputs(&views, None, &[], &orbits)).unwrap();
        assert_eq!(e.best, 6);
        assert_eq!(e.runners_up, vec![5, 4, 3]);
    }
}
