pub mod fetch;
pub mod omm;

use crate::geo::{azel_from_enu, LatLon};
pub use omm::Sat;

/// Where one satellite appears from the site at one instant.
#[derive(Debug, Clone, PartialEq)]
pub struct SatView {
    pub norad_id: u32,
    pub name: String,
    pub az: f64,
    pub el: f64,
    pub range_km: f64,
}

/// One pass above the elevation mask.
#[derive(Debug, Clone, PartialEq)]
pub struct Pass {
    pub norad_id: u32,
    pub name: String,
    pub aos: f64,
    pub los: f64,
    pub max_el: f64,
    pub track: Vec<(f64, f64, f64)>,
}

const WGS84_A_KM: f64 = 6378.137;
const WGS84_F: f64 = 1.0 / 298.257_223_563;
const J2000_UNIX: f64 = 946_728_000.0;
const SECONDS_PER_JULIAN_YEAR: f64 = 365.25 * 86_400.0;
const MASK_EL_DEG: f64 = 25.0;
const COARSE_STEP_S: f64 = 30.0;
const COARSE_EL_DEG: f64 = 15.0;
const FINE_STEP_S: f64 = 5.0;
const SCAN_MARGIN_S: f64 = 600.0;

/// Propagates a set of satellites and looks at them from one ground site.
pub struct Orbits {
    sats: Vec<Sat>,
    observer: Observer,
}

impl Orbits {
    pub fn new(sats: Vec<Sat>, site: LatLon) -> Self {
        Orbits {
            sats,
            observer: Observer::new(site),
        }
    }

    /// Every satellite above the horizon (el > 0) at `unix`.
    pub fn views(&self, unix: f64) -> Vec<SatView> {
        self.sats
            .iter()
            .filter_map(|sat| {
                let (az, el, range_km) = self.look(sat, unix)?;
                (el > 0.0).then(|| SatView {
                    norad_id: sat.norad_id,
                    name: sat.name.clone(),
                    az,
                    el,
                    range_km,
                })
            })
            .collect()
    }

    /// `(unix, az, el)` samples for one satellite from `from` to `to`
    /// inclusive every `step_s`, at any elevation. Empty for an unknown id
    /// or a non-positive step.
    pub fn track(&self, norad_id: u32, from: f64, to: f64, step_s: f64) -> Vec<(f64, f64, f64)> {
        match self.sats.iter().find(|s| s.norad_id == norad_id) {
            Some(sat) => self.samples(sat, from, to, step_s),
            None => Vec::new(),
        }
    }

    /// Passes above the 25° mask that overlap `[from, from + horizon_s]`.
    /// `aos`/`los` are the first and last 5 s samples at or above 25°, and
    /// may lie outside the window; `max_el` is the pass maximum; `track`
    /// holds the pass samples inside the window only.
    pub fn passes(&self, from: f64, horizon_s: f64) -> Vec<Pass> {
        let to = from + horizon_s;
        self.sats
            .iter()
            .flat_map(|sat| self.sat_passes(sat, from, to))
            .collect()
    }

    fn sat_passes(&self, sat: &Sat, from: f64, to: f64) -> Vec<Pass> {
        let coarse = self.samples(sat, from - SCAN_MARGIN_S, to + SCAN_MARGIN_S, COARSE_STEP_S);
        runs(&coarse, COARSE_EL_DEG)
            .into_iter()
            .flat_map(|(a, b)| {
                let fine = self.samples(sat, a - COARSE_STEP_S, b + COARSE_STEP_S, FINE_STEP_S);
                runs_of_samples(&fine, MASK_EL_DEG)
            })
            .filter_map(|pass| {
                let track: Vec<_> = pass
                    .iter()
                    .copied()
                    .filter(|p| (from..=to).contains(&p.0))
                    .collect();
                (!track.is_empty()).then(|| Pass {
                    norad_id: sat.norad_id,
                    name: sat.name.clone(),
                    aos: pass[0].0,
                    los: pass[pass.len() - 1].0,
                    max_el: pass.iter().map(|p| p.2).fold(f64::MIN, f64::max),
                    track,
                })
            })
            .collect()
    }

    /// `(unix, az, el)` at `from + i * step_s` up to `to`, skipping instants
    /// where propagation fails.
    fn samples(&self, sat: &Sat, from: f64, to: f64, step_s: f64) -> Vec<(f64, f64, f64)> {
        if step_s <= 0.0 || to < from {
            return Vec::new();
        }
        let n = ((to - from) / step_s + 1e-9).floor() as usize;
        (0..=n)
            .filter_map(|i| {
                let t = from + i as f64 * step_s;
                self.look(sat, t).map(|(az, el, _)| (t, az, el))
            })
            .collect()
    }

    /// Azimuth, elevation (degrees) and range (km) of `sat` at `unix`.
    fn look(&self, sat: &Sat, unix: f64) -> Option<(f64, f64, f64)> {
        let minutes = sgp4::MinutesSinceEpoch((unix - sat.epoch) / 60.0);
        let teme = sat.consts.propagate(minutes).ok()?.position;
        let gmst = sgp4::iau_epoch_to_sidereal_time((unix - J2000_UNIX) / SECONDS_PER_JULIAN_YEAR);
        let (s, c) = gmst.sin_cos();
        let ecef = [
            c * teme[0] + s * teme[1],
            -s * teme[0] + c * teme[1],
            teme[2],
        ];
        Some(self.observer.look(ecef))
    }
}

/// Inclusive `(start, end)` times of maximal runs of samples with el above
/// `min_el`.
fn runs(samples: &[(f64, f64, f64)], min_el: f64) -> Vec<(f64, f64)> {
    runs_of_samples(samples, min_el)
        .into_iter()
        .map(|run| (run[0].0, run[run.len() - 1].0))
        .collect()
}

/// Maximal runs of consecutive samples with el at or above `min_el`.
fn runs_of_samples(samples: &[(f64, f64, f64)], min_el: f64) -> Vec<Vec<(f64, f64, f64)>> {
    samples
        .chunk_by(|a, b| (a.2 >= min_el) == (b.2 >= min_el))
        .filter(|run| run[0].2 >= min_el)
        .map(<[_]>::to_vec)
        .collect()
}

/// Ground site on the WGS84 ellipsoid at height 0: ECEF position and the
/// trigonometry of its local east/north/up frame.
struct Observer {
    ecef: [f64; 3],
    sin_lat: f64,
    cos_lat: f64,
    sin_lon: f64,
    cos_lon: f64,
}

impl Observer {
    fn new(site: LatLon) -> Self {
        let (sin_lat, cos_lat) = site.lat.to_radians().sin_cos();
        let (sin_lon, cos_lon) = site.lon.to_radians().sin_cos();
        let e2 = WGS84_F * (2.0 - WGS84_F);
        let n = WGS84_A_KM / (1.0 - e2 * sin_lat * sin_lat).sqrt();
        Observer {
            ecef: [
                n * cos_lat * cos_lon,
                n * cos_lat * sin_lon,
                n * (1.0 - e2) * sin_lat,
            ],
            sin_lat,
            cos_lat,
            sin_lon,
            cos_lon,
        }
    }

    /// Azimuth, elevation (degrees) and range (km) of an ECEF point in km.
    fn look(&self, target: [f64; 3]) -> (f64, f64, f64) {
        let [dx, dy, dz] = [
            target[0] - self.ecef[0],
            target[1] - self.ecef[1],
            target[2] - self.ecef[2],
        ];
        let e = -self.sin_lon * dx + self.cos_lon * dy;
        let n = -self.sin_lat * self.cos_lon * dx - self.sin_lat * self.sin_lon * dy
            + self.cos_lat * dz;
        let u =
            self.cos_lat * self.cos_lon * dx + self.cos_lat * self.sin_lon * dy + self.sin_lat * dz;
        let (az, el) = azel_from_enu(e, n, u);
        (az, el, (dx * dx + dy * dy + dz * dz).sqrt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const SAMPLE: &str = include_str!("../../tests/fixtures/orbit/starlink_sample.json");
    const REFERENCE: &str = include_str!("../../tests/fixtures/orbit/reference_azel.json");

    fn reference() -> Value {
        serde_json::from_str(REFERENCE).unwrap()
    }

    fn site() -> LatLon {
        let site = &reference()["site"];
        LatLon {
            lat: site["lat"].as_f64().unwrap(),
            lon: site["lon"].as_f64().unwrap(),
        }
    }

    fn orbits() -> Orbits {
        Orbits::new(omm::parse(SAMPLE).0, site())
    }

    fn az_diff(a: f64, b: f64) -> f64 {
        (a - b + 540.0).rem_euclid(360.0) - 180.0
    }

    #[test]
    fn azel_matches_reference() {
        let orbits = orbits();
        let entries = reference()["entries"].as_array().unwrap().clone();
        assert_eq!(entries.len(), 15);
        for e in entries {
            let id = e["norad_id"].as_u64().unwrap() as u32;
            let unix = e["unix"].as_f64().unwrap();
            let views = orbits.views(unix);
            let v = views
                .iter()
                .find(|v| v.norad_id == id)
                .unwrap_or_else(|| panic!("{id} not visible at {unix}"));
            let (az, el) = (e["az"].as_f64().unwrap(), e["el"].as_f64().unwrap());
            assert!(
                az_diff(v.az, az).abs() <= 0.2 && (v.el - el).abs() <= 0.2,
                "{id} at {unix}: got {:.4}/{:.4}, want {az}/{el}",
                v.az,
                v.el
            );
            let range = e["range_km"].as_f64().unwrap();
            assert!(
                (v.range_km - range).abs() <= 5.0,
                "{id} range {}",
                v.range_km
            );
        }
    }

    #[test]
    fn views_are_above_horizon() {
        let orbits = orbits();
        let views = orbits.views(reference()["entries"][0]["unix"].as_f64().unwrap());
        assert!(!views.is_empty());
        assert!(views
            .iter()
            .all(|v| v.el > 0.0 && (0.0..360.0).contains(&v.az)));
    }

    #[test]
    fn track_samples_inclusive_range() {
        let orbits = orbits();
        let t = reference()["entries"][0]["unix"].as_f64().unwrap();
        let track = orbits.track(58494, t, t + 60.0, 15.0);
        let times: Vec<f64> = track.iter().map(|p| p.0).collect();
        assert_eq!(times, vec![t, t + 15.0, t + 30.0, t + 45.0, t + 60.0]);
        assert!(orbits.track(1, t, t + 60.0, 15.0).is_empty());
    }

    #[test]
    fn passes_above_mask_only() {
        let orbits = orbits();
        let window = &reference()["passes_window"];
        let from = window["from_unix"].as_f64().unwrap();
        let horizon = window["horizon_s"].as_f64().unwrap();
        let passes = orbits.passes(from, horizon);
        assert!(!passes.is_empty());
        for p in &passes {
            assert!(p.max_el >= 25.0, "{} max_el {}", p.norad_id, p.max_el);
            assert!(p.aos <= p.los, "{} aos {} los {}", p.norad_id, p.aos, p.los);
            assert!(!p.track.is_empty());
            for &(t, _, el) in &p.track {
                assert!(
                    (from..=from + horizon).contains(&t),
                    "{} at {t}",
                    p.norad_id
                );
                assert!(el >= 25.0, "{} el {el} at {t}", p.norad_id);
            }
        }
    }

    /// Times `passes` over a full CelesTrak dump named by `STRLNK_FULL_OMM`.
    #[test]
    #[ignore]
    fn bench_passes_full_set() {
        let path = std::env::var("STRLNK_FULL_OMM").expect("STRLNK_FULL_OMM");
        let json = std::fs::read_to_string(path).unwrap();
        let (sats, _) = omm::parse(&json);
        let n = sats.len();
        let big = Orbits::new(sats, site());
        let t = reference()["entries"][0]["unix"].as_f64().unwrap();
        let start = std::time::Instant::now();
        let passes = big.passes(t, 390.0);
        eprintln!(
            "passes() over {n} sats: {:?} ({} passes)",
            start.elapsed(),
            passes.len()
        );
    }

    #[test]
    #[ignore]
    fn bench_views_full_constellation() {
        let orbits = orbits();
        let sats: Vec<Sat> = (0..50).flat_map(|_| orbits.sats.clone()).collect();
        let n = sats.len();
        let big = Orbits::new(sats, site());
        let t = reference()["entries"][0]["unix"].as_f64().unwrap();
        let start = std::time::Instant::now();
        let views = big.views(t);
        eprintln!(
            "views() over {n} sats: {:?} ({} visible)",
            start.elapsed(),
            views.len()
        );
    }
}
