//! Pass prediction off the UI thread: over the full constellation one
//! `Orbits::passes` call takes ~180 ms, far longer than a 33 ms frame.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use crate::orbit::{Orbits, Pass};

/// 360 s timeline window plus the 30 s refresh period, so the timeline's
/// right edge never runs past the last prediction.
pub const PASS_HORIZON_S: f64 = 390.0;
const TRACK_STEP_S: f64 = 5.0;

/// Identifies one pass: satellite and AOS instant.
pub type PassKey = (u32, u64);

pub fn key(p: &Pass) -> PassKey {
    (p.norad_id, p.aos.to_bits())
}

/// Passes over `[from, from + PASS_HORIZON_S]` and each one's full track
/// from AOS to LOS, not only its in-window samples.
#[derive(Debug, Default)]
pub struct PassSet {
    pub passes: Vec<Pass>,
    pub tracks: HashMap<PassKey, Vec<(f64, f64, f64)>>,
}

/// Computes a `PassSet` synchronously; the worker calls this on its thread.
pub fn compute(orbits: &Orbits, from: f64) -> PassSet {
    let passes = orbits.passes(from, PASS_HORIZON_S);
    let tracks = passes
        .iter()
        .map(|p| (key(p), orbits.track(p.norad_id, p.aos, p.los, TRACK_STEP_S)))
        .collect();
    PassSet { passes, tracks }
}

/// A background thread answering `request`s in order; it exits once the
/// worker is dropped.
pub struct PassWorker {
    tx: Sender<(Arc<Orbits>, f64)>,
    rx: Receiver<PassSet>,
}

impl PassWorker {
    pub fn spawn() -> Self {
        let (req_tx, req_rx) = mpsc::channel::<(Arc<Orbits>, f64)>();
        let (res_tx, res_rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (orbits, from) in req_rx {
                if res_tx.send(compute(&orbits, from)).is_err() {
                    return;
                }
            }
        });
        PassWorker {
            tx: req_tx,
            rx: res_rx,
        }
    }

    /// Queues a computation of the passes from `from`.
    pub fn request(&self, orbits: Arc<Orbits>, from: f64) {
        let _ = self.tx.send((orbits, from));
    }

    /// The newest finished result, if any arrived since the last call.
    pub fn latest(&self) -> Option<PassSet> {
        self.rx.try_iter().last()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::LatLon;
    use crate::orbit::omm;
    use std::time::{Duration, Instant};

    const SAMPLE: &str = include_str!("../tests/fixtures/orbit/starlink_sample.json");
    /// `passes_window.from_unix` of the orbit reference fixture.
    const FROM: f64 = 1_796_860_800.0;

    fn orbits() -> Orbits {
        let site = LatLon {
            lat: 25.997,
            lon: -97.156,
        };
        Orbits::new(omm::parse(SAMPLE).0, site)
    }

    #[test]
    fn full_tracks_span_aos_to_los() {
        let set = compute(&orbits(), FROM);
        assert!(!set.passes.is_empty());
        for p in &set.passes {
            let t = &set.tracks[&key(p)];
            assert_eq!(t.first().unwrap().0, p.aos, "{}", p.norad_id);
            assert!(
                t.last().unwrap().0 >= p.los - TRACK_STEP_S,
                "{}",
                p.norad_id
            );
            assert!(t.len() >= p.track.len(), "{}", p.norad_id);
        }
        assert!(
            set.passes.iter().any(|p| p.aos < FROM),
            "a pass already up has track before the window"
        );
    }

    #[test]
    fn horizon_covers_window_plus_refresh() {
        let set = compute(&orbits(), FROM);
        let end = set
            .passes
            .iter()
            .flat_map(|p| p.track.iter().map(|s| s.0))
            .fold(f64::MIN, f64::max);
        assert!(
            end > FROM + 360.0,
            "last in-window sample at +{}",
            end - FROM
        );
    }

    #[test]
    fn worker_matches_sync_compute() {
        let orbits = Arc::new(orbits());
        let w = PassWorker::spawn();
        w.request(orbits.clone(), FROM);
        let deadline = Instant::now() + Duration::from_secs(10);
        let set = loop {
            if let Some(set) = w.latest() {
                break set;
            }
            assert!(Instant::now() < deadline, "worker never answered");
            std::thread::sleep(Duration::from_millis(5));
        };
        let want = compute(&orbits, FROM);
        assert_eq!(set.passes, want.passes);
        assert_eq!(set.tracks, want.tracks);
    }
}
