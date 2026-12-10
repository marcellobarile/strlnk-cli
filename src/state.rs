//! Everything the UI shows, updated from dish events and a wall-clock tick.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::dish::{DishEvent, LinkState, ObstructionMap, SpeedTest, Telemetry};
use crate::estimate::{self, Estimate, Inputs};
use crate::geo::{slot_index, LatLon};
use crate::obsmap::newly_lit;
use crate::orbit::{Orbits, Pass, SatView};
use crate::osm::Way;
use crate::passes::{self, PassKey, PassSet};

const HIST_LEN: usize = 240;
const MAX_EVENTS: usize = 40;
const MASK_EL_DEG: f64 = 25.0;
const VIEWS_EVERY_S: f64 = 0.25;
const PASSES_EVERY_S: f64 = 30.0;
const DEFAULT_HALF_M: f64 = 420.0;
const MIN_HALF_M: f64 = 80.0;
const MAX_HALF_M: f64 = 720.0;
/// A cache this young was written by the fetch that just ran.
const FRESH_AGE_S: f64 = 1.0;

pub struct AppState {
    pub site: LatLon,
    pub ways: Vec<Way>,
    pub link: LinkState,
    pub telemetry: Option<Telemetry>,
    pub map: Option<ObstructionMap>,
    /// Ping in whole ms, oldest first.
    pub ping_hist: VecDeque<u64>,
    /// Download rate in bits per second, oldest first.
    pub down_hist: VecDeque<u64>,
    /// Highest download and upload rates seen this session, in bit/s.
    pub peak_down_bps: f64,
    pub peak_up_bps: f64,
    /// Last speed test the Starlink app ran, read from the router.
    pub last_test: Option<SpeedTest>,
    pub views: Vec<SatView>,
    pub passes: Vec<Pass>,
    /// Full AOS-to-LOS track of each pass in `passes`.
    tracks: HashMap<PassKey, Vec<(f64, f64, f64)>>,
    pub estimate: Option<Estimate>,
    /// Newest first, each prefixed with `HH:MM:SS` UTC.
    pub events: VecDeque<String>,
    /// Half the map side in metres.
    pub half_m: f64,
    pub orbit_age_s: Option<f64>,
    orbits: Option<Arc<Orbits>>,
    estimator: fn(&Inputs) -> Option<Estimate>,
    now: Option<f64>,
    /// Notes raised before the first tick, stamped by it.
    pending: Vec<String>,
    views_at: Option<f64>,
    passes_at: Option<f64>,
    slot: Option<i64>,
    /// Newly lit map cells `(row, col, unix)` of the current slot.
    new_cells: Vec<(usize, usize, f64)>,
    /// Current-slot cells the last estimate already saw.
    estimated_cells: usize,
    /// Last slot seen without a `Connected` link; the estimate resumes in
    /// a later slot.
    offline_slot: Option<i64>,
    /// Satellites at or above the mask at the last view refresh, by id.
    above: Option<HashMap<u32, String>>,
}

impl AppState {
    /// State before any dish event or tick; notes the orbit cache age.
    pub fn new(
        site: LatLon,
        ways: Vec<Way>,
        orbits: Option<Orbits>,
        orbit_age_s: Option<f64>,
    ) -> Self {
        let mut s = AppState {
            site,
            ways,
            link: LinkState::NoDish,
            telemetry: None,
            map: None,
            ping_hist: VecDeque::with_capacity(HIST_LEN),
            down_hist: VecDeque::with_capacity(HIST_LEN),
            peak_down_bps: 0.0,
            peak_up_bps: 0.0,
            last_test: None,
            views: Vec::new(),
            passes: Vec::new(),
            tracks: HashMap::new(),
            estimate: None,
            events: VecDeque::with_capacity(MAX_EVENTS),
            half_m: DEFAULT_HALF_M,
            orbit_age_s,
            orbits: orbits.map(Arc::new),
            estimator: estimate::estimate,
            now: None,
            pending: Vec::new(),
            views_at: None,
            passes_at: None,
            slot: None,
            new_cells: Vec::new(),
            estimated_cells: 0,
            offline_slot: None,
            above: None,
        };
        s.note_orbit_age();
        s
    }

    /// Replaces the orbit data (a late load or a refresh) and makes views
    /// and passes due at the next tick.
    pub fn set_orbits(&mut self, orbits: Orbits, age_s: Option<f64>) {
        self.orbits = Some(Arc::new(orbits));
        self.orbit_age_s = age_s;
        self.views_at = None;
        self.passes_at = None;
        self.note_orbit_age();
    }

    /// The orbits and start instant of a pass computation, when one is due
    /// (every 30 s); marks it as requested.
    pub fn take_pass_request(&mut self, unix: f64) -> Option<(Arc<Orbits>, f64)> {
        let orbits = self.orbits.as_ref()?;
        if !is_due(self.passes_at, unix, PASSES_EVERY_S) {
            return None;
        }
        self.passes_at = Some(unix);
        Some((orbits.clone(), unix))
    }

    pub fn set_passes(&mut self, set: PassSet) {
        self.passes = set.passes;
        self.tracks = set.tracks;
    }

    /// Full AOS-to-LOS track of `p`, or its in-window samples when the full
    /// track is unknown.
    pub fn full_track<'a>(&'a self, p: &'a Pass) -> &'a [(f64, f64, f64)] {
        self.tracks.get(&passes::key(p)).unwrap_or(&p.track)
    }

    fn note_orbit_age(&mut self) {
        match self.orbit_age_s {
            Some(a) if a < FRESH_AGE_S => self.note("TLE refreshed".into()),
            Some(a) => self.note(format!("TLE cache {}", fmt_age(a))),
            None => {}
        }
    }

    /// Applies one event from the dish source.
    pub fn on_dish(&mut self, ev: DishEvent) {
        match ev {
            DishEvent::Telemetry(t) => {
                push_hist(&mut self.ping_hist, t.ping_ms.round().max(0.0) as u64);
                push_hist(&mut self.down_hist, t.down_bps.round().max(0.0) as u64);
                self.peak_down_bps = self.peak_down_bps.max(t.down_bps);
                self.peak_up_bps = self.peak_up_bps.max(t.up_bps);
                self.telemetry = Some(t);
            }
            DishEvent::Map(m, unix) => {
                if let Some(prev) = &self.map {
                    let cells = newly_lit(prev, &m);
                    self.new_cells
                        .extend(cells.into_iter().map(|(r, c)| (r, c, unix)));
                }
                self.map = Some(m);
            }
            DishEvent::Link(l) => {
                let msg = match &l {
                    LinkState::Connected => "LINK CONNECTED".to_string(),
                    LinkState::NoDish => "LINK NO DISH".to_string(),
                    LinkState::ApiChanged(m) => format!("API CHANGED {m}"),
                };
                if l != LinkState::Connected {
                    self.telemetry = None;
                    self.estimate = None;
                    self.offline_slot = self.now.map(slot_index).or(self.offline_slot);
                }
                if l == LinkState::NoDish {
                    // The first map after the outage is only a baseline.
                    self.map = None;
                    self.new_cells.clear();
                    self.estimated_cells = 0;
                }
                self.link = l;
                self.note(msg);
            }
            DishEvent::Speedtest(t) => {
                self.note(format!(
                    "SPEEDTEST {:.0}↓ {:.0}↑ Mb/s",
                    t.down_mbps, t.up_mbps
                ));
                self.last_test = Some(t);
            }
        }
    }

    /// Advances to wall-clock `unix`: views at most every 250 ms and the
    /// estimate on the first tick of each slot and
    /// again on any tick after new cells of that slot arrived. Without a
    /// `Connected` link there is no estimate; it resumes in the first slot
    /// that starts after the link is back.
    pub fn tick(&mut self, unix: f64) {
        self.now = Some(unix);
        for msg in std::mem::take(&mut self.pending) {
            self.note(msg);
        }
        if let Some(orbits) = &self.orbits {
            if is_due(self.views_at, unix, VIEWS_EVERY_S) {
                self.views_at = Some(unix);
                let views = orbits.views(unix);
                self.apply_views(views);
            }
        }
        let slot = slot_index(unix);
        let new_slot = self.slot != Some(slot);
        if new_slot {
            self.slot = Some(slot);
            self.new_cells.retain(|c| slot_index(c.2) >= slot);
        }
        if self.link != LinkState::Connected {
            self.offline_slot = Some(slot);
        }
        let linked =
            self.link == LinkState::Connected && self.offline_slot.is_none_or(|o| slot > o);
        let slot_cells = self
            .new_cells
            .iter()
            .filter(|c| slot_index(c.2) == slot)
            .count();
        if linked && (new_slot || slot_cells > self.estimated_cells) {
            self.estimated_cells = slot_cells;
            self.run_estimate(slot);
        }
    }

    /// Wall-clock unix time of the last tick, `None` before the first one.
    pub fn now(&self) -> Option<f64> {
        self.now
    }

    /// Whether orbit data was loaded, so satellites can be shown at all.
    pub fn has_orbits(&self) -> bool {
        self.orbits.is_some()
    }

    pub fn zoom_in(&mut self) {
        self.half_m = (self.half_m * 0.8).max(MIN_HALF_M);
    }

    pub fn zoom_out(&mut self) {
        self.half_m = (self.half_m * 1.25).min(MAX_HALF_M);
    }

    /// Replaces the views and notes satellites crossing the 25° mask. The
    /// first call only records who is up, so startup is not an AOS flood.
    fn apply_views(&mut self, views: Vec<SatView>) {
        let now_above: HashMap<u32, String> = views
            .iter()
            .filter(|v| v.el >= MASK_EL_DEG)
            .map(|v| (v.norad_id, v.name.clone()))
            .collect();
        if let Some(before) = self.above.take() {
            for v in views.iter().filter(|v| v.el >= MASK_EL_DEG) {
                if !before.contains_key(&v.norad_id) {
                    self.note(format!("AOS {} AZ{:03.0}", v.name, v.az));
                }
            }
            for (id, name) in &before {
                if !now_above.contains_key(id) {
                    self.note(format!("LOS {name}"));
                }
            }
        }
        self.above = Some(now_above);
        self.views = views;
    }

    /// Runs the estimator for `slot` and notes a change of serving satellite.
    fn run_estimate(&mut self, slot: i64) {
        let Some(orbits) = &self.orbits else {
            return;
        };
        let (boresight, tilt_deg) = self.telemetry.as_ref().map_or(((0.0, 90.0), 0.0), |t| {
            ((t.boresight_az, t.boresight_el), t.tilt_deg)
        });
        let next = (self.estimator)(&Inputs {
            views: &self.views,
            map: self.map.as_ref(),
            new_cells: &self.new_cells,
            boresight,
            tilt_deg,
            site: self.site,
            orbits,
            slot,
        });
        let old = self.estimate.as_ref().map(|e| e.best);
        if let Some(e) = &next {
            if old != Some(e.best) {
                let from = old.map_or_else(|| "----".to_string(), |id| self.sat_name(id));
                let msg = format!(
                    "EST {from} > {} ({:.0}%)",
                    self.sat_name(e.best),
                    e.confidence * 100.0
                );
                self.note(msg);
            }
        }
        self.estimate = next;
    }

    fn sat_name(&self, norad_id: u32) -> String {
        self.views
            .iter()
            .find(|v| v.norad_id == norad_id)
            .map_or_else(|| norad_id.to_string(), |v| v.name.clone())
    }

    /// Adds a timestamped event, newest first; queued until the first tick.
    pub fn note(&mut self, msg: String) {
        let Some(now) = self.now else {
            self.pending.push(msg);
            return;
        };
        self.events.push_front(format!("{} {msg}", hms(now)));
        self.events.truncate(MAX_EVENTS);
    }
}

fn push_hist(h: &mut VecDeque<u64>, v: u64) {
    if h.len() == HIST_LEN {
        h.pop_front();
    }
    h.push_back(v);
}

/// Whether `every_s` has passed since `last`, or the clock went backwards.
fn is_due(last: Option<f64>, unix: f64, every_s: f64) -> bool {
    last.is_none_or(|t| unix - t >= every_s || unix < t)
}

/// `HH:MM:SS` of the UTC time of day at `unix`.
fn hms(unix: f64) -> String {
    let s = unix.rem_euclid(86_400.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Largest whole unit of an age: `4d`, `3h`, `12m`, `0m`.
fn fmt_age(age_s: f64) -> String {
    let s = age_s.max(0.0) as u64;
    if s >= 86_400 {
        format!("{}d", s / 86_400)
    } else if s >= 3600 {
        format!("{}h", s / 3600)
    } else {
        format!("{}m", s / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dish::Frame;
    use std::cell::RefCell;

    /// `(slot, new_cells)` of one estimator call.
    type Call = (i64, Vec<(usize, usize, f64)>);

    thread_local! {
        /// Every estimator call on this thread.
        static CALLS: RefCell<Vec<Call>> = const { RefCell::new(Vec::new()) };
    }

    fn recording(i: &Inputs) -> Option<Estimate> {
        CALLS.with(|c| c.borrow_mut().push((i.slot, i.new_cells.to_vec())));
        None
    }

    fn calls() -> Vec<Call> {
        CALLS.with(|c| c.borrow().clone())
    }

    fn site() -> LatLon {
        LatLon {
            lat: 25.997,
            lon: -97.156,
        }
    }

    fn recording_state() -> AppState {
        let mut s = AppState::new(
            site(),
            Vec::new(),
            Some(Orbits::new(Vec::new(), site())),
            None,
        );
        s.estimator = recording;
        s.link = LinkState::Connected;
        s
    }

    fn fixed(_: &Inputs) -> Option<Estimate> {
        Some(Estimate {
            best: 7,
            confidence: 0.42,
            runners_up: vec![],
        })
    }

    fn map(snr: &[f32]) -> ObstructionMap {
        ObstructionMap {
            rows: 1,
            cols: snr.len(),
            snr: snr.to_vec(),
            max_theta_deg: 80.0,
            min_el_deg: 10.0,
            frame: Frame::Earth,
        }
    }

    fn view(norad_id: u32, az: f64, el: f64) -> SatView {
        SatView {
            norad_id,
            name: format!("STARLINK-{norad_id}"),
            az,
            el,
            range_km: 800.0,
        }
    }

    fn telemetry() -> Telemetry {
        Telemetry {
            ping_ms: 31.4,
            drop_rate: 0.0,
            down_bps: 175e6,
            up_bps: 18e6,
            fraction_obstructed: 0.0,
            uptime_s: 100,
            software_version: "x".into(),
            boresight_az: 0.0,
            boresight_el: 90.0,
            tilt_deg: 0.0,
            gps_valid: true,
            gps_sats: 10,
        }
    }

    fn texts(s: &AppState) -> Vec<String> {
        s.events.iter().map(|e| e[9..].to_string()).collect()
    }

    #[test]
    fn estimate_runs_once_per_slot() {
        let mut s = recording_state();
        for t in [12.0, 20.0, 26.9] {
            s.tick(t);
        }
        assert_eq!(calls().len(), 1);
        s.tick(27.0);
        let c = calls();
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].0, c[1].0), (0, 1));
    }

    #[test]
    fn new_cell_mid_slot_triggers_reestimate() {
        let mut s = recording_state();
        s.tick(12.0);
        s.on_dish(DishEvent::Map(map(&[-1.0, -1.0]), 15.0));
        s.on_dish(DishEvent::Map(map(&[-1.0, 1.0]), 16.0));
        s.tick(16.1);
        s.tick(20.0);
        let c = calls();
        assert_eq!(c.len(), 2);
        assert!(c[0].1.is_empty());
        assert_eq!(c[1], (0, vec![(0, 1, 16.0)]));
    }

    #[test]
    fn new_cells_collected_per_slot() {
        let mut s = recording_state();
        s.on_dish(DishEvent::Map(map(&[-1.0, -1.0, 0.5]), 13.0));
        s.on_dish(DishEvent::Map(map(&[1.0, -1.0, 0.5]), 14.0));
        s.tick(15.0);
        s.tick(27.0);
        let c = calls();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].1, vec![(0, 0, 14.0)]);
        assert!(c[1].1.is_empty(), "{:?}", c[1].1);
    }

    #[test]
    fn estimate_skipped_without_orbits() {
        let mut s = AppState::new(site(), Vec::new(), None, None);
        s.estimator = recording;
        s.tick(12.0);
        s.tick(27.0);
        assert!(calls().is_empty());
        assert!(s.views.is_empty() && s.passes.is_empty() && s.estimate.is_none());
    }

    #[test]
    fn aos_los_events() {
        let mut s = recording_state();
        s.tick(3600.0);
        s.apply_views(vec![view(7, 5.0, 20.0)]);
        s.apply_views(vec![view(7, 6.0, 30.0)]);
        s.apply_views(vec![view(7, 7.0, 31.0)]);
        s.apply_views(vec![view(7, 8.0, 24.0)]);
        assert_eq!(
            texts(&s),
            vec![
                "LOS STARLINK-7".to_string(),
                "AOS STARLINK-7 AZ006".to_string()
            ]
        );
        assert!(s.events[0].starts_with("01:00:00 "));
    }

    #[test]
    fn link_events() {
        let mut s = AppState::new(site(), Vec::new(), None, None);
        s.tick(0.0);
        s.on_dish(DishEvent::Telemetry(telemetry()));
        s.on_dish(DishEvent::Link(LinkState::NoDish));
        assert!(s.telemetry.is_none());
        s.on_dish(DishEvent::Link(LinkState::Connected));
        assert_eq!(s.link, LinkState::Connected);
        assert_eq!(texts(&s), vec!["LINK CONNECTED", "LINK NO DISH"]);
    }

    #[test]
    fn est_event_on_change() {
        let mut s = recording_state();
        s.estimator = fixed;
        s.tick(12.0);
        s.tick(27.0);
        assert_eq!(texts(&s), vec!["EST ---- > 7 (42%)"]);
    }

    #[test]
    fn telemetry_cleared_when_api_changes() {
        let mut s = recording_state();
        s.on_dish(DishEvent::Telemetry(telemetry()));
        s.on_dish(DishEvent::Link(LinkState::ApiChanged(
            "h:1: get_status".into(),
        )));
        assert!(s.telemetry.is_none());
    }

    #[test]
    fn first_map_after_outage_is_baseline_only() {
        let mut s = recording_state();
        s.tick(12.0);
        s.on_dish(DishEvent::Map(map(&[-1.0, -1.0, -1.0]), 13.0));
        s.on_dish(DishEvent::Link(LinkState::NoDish));
        assert!(s.map.is_none());
        s.on_dish(DishEvent::Link(LinkState::Connected));
        s.on_dish(DishEvent::Map(map(&[1.0, 1.0, -1.0]), 20.0));
        assert!(s.new_cells.is_empty(), "{:?}", s.new_cells);
        s.on_dish(DishEvent::Map(map(&[1.0, 1.0, 0.5]), 21.0));
        assert_eq!(s.new_cells, vec![(0, 2, 21.0)]);
    }

    #[test]
    fn outage_drops_new_cells_of_current_slot() {
        let mut s = recording_state();
        s.tick(12.0);
        s.on_dish(DishEvent::Map(map(&[-1.0, -1.0]), 13.0));
        s.on_dish(DishEvent::Map(map(&[1.0, -1.0]), 14.0));
        assert_eq!(s.new_cells.len(), 1);
        s.on_dish(DishEvent::Link(LinkState::NoDish));
        assert!(s.new_cells.is_empty());
    }

    #[test]
    fn estimate_hidden_without_link_until_next_slot() {
        let mut s = recording_state();
        s.estimator = fixed;
        s.tick(12.0);
        assert!(s.estimate.is_some());
        s.on_dish(DishEvent::Link(LinkState::NoDish));
        assert!(s.estimate.is_none(), "cleared at once");
        s.tick(27.0);
        assert!(s.estimate.is_none(), "not run while NO DISH");
        s.on_dish(DishEvent::Link(LinkState::Connected));
        s.on_dish(DishEvent::Map(map(&[-1.0, -1.0]), 30.0));
        s.on_dish(DishEvent::Map(map(&[1.0, -1.0]), 31.0));
        s.tick(31.5);
        assert!(s.estimate.is_none(), "not mid-slot after reconnect");
        s.tick(42.0);
        assert!(s.estimate.is_some(), "resumes on the next slot");
    }

    #[test]
    fn estimate_hidden_before_first_link() {
        let mut s = recording_state();
        s.link = LinkState::NoDish;
        s.estimator = fixed;
        s.tick(12.0);
        assert!(s.estimate.is_none());
    }

    #[test]
    fn estimate_hidden_while_api_changed() {
        let mut s = recording_state();
        s.estimator = fixed;
        s.tick(12.0);
        s.on_dish(DishEvent::Link(LinkState::ApiChanged("field x".into())));
        assert!(s.estimate.is_none());
        s.tick(27.0);
        assert!(s.estimate.is_none());
    }

    #[test]
    fn tle_events_stamped_at_first_tick() {
        let mut s = AppState::new(site(), Vec::new(), None, Some(4.0 * 86_400.0 + 5.0));
        assert!(s.events.is_empty());
        s.tick(45_296.0);
        assert_eq!(s.events, vec!["12:34:56 TLE cache 4d".to_string()]);
        let mut s = AppState::new(site(), Vec::new(), None, Some(0.0));
        s.tick(0.0);
        assert_eq!(texts(&s), vec!["TLE refreshed"]);
    }

    #[test]
    fn peaks_survive_outage_and_speedtest_noted() {
        let mut s = recording_state();
        let mut t = telemetry();
        t.up_bps = 30e6;
        s.on_dish(DishEvent::Telemetry(t.clone()));
        t.down_bps = 2e6;
        s.on_dish(DishEvent::Telemetry(t));
        s.on_dish(DishEvent::Link(LinkState::NoDish));
        assert_eq!((s.peak_down_bps, s.peak_up_bps), (175e6, 30e6));
        let test = SpeedTest {
            id: 1,
            down_mbps: 194.9,
            up_mbps: 44.4,
            at: 0.0,
        };
        s.on_dish(DishEvent::Speedtest(test.clone()));
        assert_eq!(s.last_test, Some(test));
        s.tick(1_800_000_000.0);
        assert!(
            texts(&s)
                .iter()
                .any(|e| e.ends_with("SPEEDTEST 195↓ 44↑ Mb/s")),
            "{:?}",
            texts(&s)
        );
    }

    #[test]
    fn histories_and_events_capped() {
        let mut s = AppState::new(site(), Vec::new(), None, None);
        s.tick(0.0);
        for _ in 0..300 {
            s.on_dish(DishEvent::Telemetry(telemetry()));
            s.on_dish(DishEvent::Link(LinkState::Connected));
        }
        assert_eq!(s.ping_hist.len(), 240);
        assert_eq!(s.down_hist.len(), 240);
        assert_eq!(s.ping_hist[0], 31);
        assert_eq!(s.down_hist[0], 175_000_000);
        assert_eq!(s.events.len(), 40);
    }

    #[test]
    fn pass_request_every_30s() {
        let mut s = recording_state();
        assert!(s.take_pass_request(100.0).is_some());
        assert!(s.take_pass_request(129.9).is_none());
        assert_eq!(s.take_pass_request(130.0).map(|r| r.1), Some(130.0));
    }

    #[test]
    fn late_orbits_make_passes_due() {
        let mut s = AppState::new(site(), Vec::new(), None, None);
        s.tick(0.0);
        assert!(s.take_pass_request(1.0).is_none());
        s.set_orbits(Orbits::new(Vec::new(), site()), Some(0.0));
        assert!(s.has_orbits() && s.take_pass_request(2.0).is_some());
        s.tick(3.0);
        assert_eq!(texts(&s), vec!["TLE refreshed"]);
    }

    #[test]
    fn full_track_from_pass_set() {
        let pass = Pass {
            norad_id: 7,
            name: "STARLINK-7".into(),
            aos: 10.0,
            los: 20.0,
            max_el: 40.0,
            track: vec![(15.0, 1.0, 30.0)],
        };
        let mut s = recording_state();
        s.passes = vec![pass.clone()];
        assert_eq!(s.full_track(&pass), &[(15.0, 1.0, 30.0)][..]);
        let full = vec![(10.0, 0.0, 25.0), (15.0, 1.0, 30.0), (20.0, 2.0, 25.0)];
        s.set_passes(PassSet {
            passes: vec![pass.clone()],
            tracks: [(passes::key(&pass), full.clone())].into(),
        });
        assert_eq!(s.full_track(&pass), &full[..]);
    }

    #[test]
    fn zoom_clamped() {
        let mut s = AppState::new(site(), Vec::new(), None, None);
        assert_eq!(s.half_m, 420.0);
        s.zoom_in();
        assert!((s.half_m - 336.0).abs() < 1e-9);
        for _ in 0..20 {
            s.zoom_in();
        }
        assert_eq!(s.half_m, 80.0);
        for _ in 0..20 {
            s.zoom_out();
        }
        assert_eq!(s.half_m, 720.0);
    }
}
