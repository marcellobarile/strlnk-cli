//! `--demo` data: the orbit and OSM test fixtures, compiled in, so the demo
//! needs no network at all.

use crate::dish::{DishEvent, LinkState};
use crate::geo::LatLon;
use crate::orbit::{omm, Orbits};
use crate::osm::{self, Way};
use crate::passes;
use crate::state::AppState;

const OMM: &str = include_str!("../tests/fixtures/orbit/starlink_sample.json");
const OSM: &str = include_str!("../tests/fixtures/osm/sample.osm");

/// The demo clock starts here, the orbit fixture's reference instant
/// (2026-12-10 00:00 UTC), when 50 of its 250 satellites are above 25°. At
/// other times the sample often has none up, and the map would be empty.
pub const EPOCH: f64 = 1_796_860_800.0;

pub fn ways(site: LatLon) -> Vec<Way> {
    osm::parse(OSM, site)
}

pub fn orbits(site: LatLon) -> Orbits {
    Orbits::new(omm::parse(OMM).0, site)
}

/// Demo state at `unix` with views, passes and the estimate filled in
/// synchronously, as the first frames of a demo run would show them (the
/// fake dish reports `Connected` at once).
pub fn state(site: LatLon, unix: f64) -> AppState {
    let mut s = AppState::new(site, ways(site), Some(orbits(site)), None);
    s.on_dish(DishEvent::Link(LinkState::Connected));
    s.tick(unix);
    if let Some((orbits, from)) = s.take_pass_request(unix) {
        s.set_passes(passes::compute(&orbits, from));
    }
    s
}
