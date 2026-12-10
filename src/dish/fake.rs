//! A simulated dish for `--demo`: telemetry follows the spike's random walk
//! and the obstruction map has a lit northern half that slowly grows.

use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{DishEvent, DishSource, Frame, LinkState, ObstructionMap, Telemetry};
use crate::obsmap;

const TICK: Duration = Duration::from_millis(500);
const MAP_SIZE: usize = 123;
const NEW_CELL_CHANCE: f64 = 0.02;

/// Emits `Connected`, then telemetry at 1 Hz and the map at 2 Hz, like the
/// real dish. Runs until the receiver is dropped.
pub struct FakeDish {
    pub seed: u64,
}

impl DishSource for FakeDish {
    fn run(self: Box<Self>, tx: Sender<DishEvent>) {
        let mut sim = Sim::new(self.seed);
        if tx.send(DishEvent::Link(LinkState::Connected)).is_err() {
            return;
        }
        for tick in 0u64.. {
            if tick % 2 == 0 && tx.send(DishEvent::Telemetry(sim.step_telemetry())).is_err() {
                return;
            }
            if tx.send(DishEvent::Map(sim.step_map(), unix_now())).is_err() {
                return;
            }
            std::thread::sleep(TICK);
        }
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

struct Rng(u64);

impl Rng {
    /// Xorshift has a fixed point at 0, so the seed is mixed to stay non-zero.
    fn new(seed: u64) -> Rng {
        Rng((seed ^ 0x9E37_79B9_7F4A_7C15).max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.f()
    }
}

struct Sim {
    rng: Rng,
    tel: Telemetry,
    map: ObstructionMap,
}

impl Sim {
    fn new(seed: u64) -> Sim {
        let mut rng = Rng::new(seed);
        let map = initial_map(&mut rng);
        Sim {
            rng,
            tel: Telemetry {
                ping_ms: 31.0,
                drop_rate: 0.0,
                down_bps: 175e6,
                up_bps: 18e6,
                fraction_obstructed: 0.0042,
                uptime_s: 3 * 86400 + 4 * 3600 + 731,
                software_version: "demo".into(),
                boresight_az: 2.1,
                boresight_el: 70.6,
                tilt_deg: 19.4,
                gps_valid: true,
                gps_sats: 14,
            },
            map,
        }
    }

    /// One second of the spike's `step_tel` walk. The spike works in Mb/s
    /// and percent; `Telemetry` holds bps and a 0..1 fraction.
    fn step_telemetry(&mut self) -> Telemetry {
        let r = &mut self.rng;
        let t = &mut self.tel;
        let (mut ping, mut drop_pct) = (t.ping_ms, t.drop_rate * 100.0);
        let (mut down, mut up) = (t.down_bps / 1e6, t.up_bps / 1e6);
        ping += (31.0 - ping) * 0.15 + (r.f() - 0.5) * 7.0;
        if r.f() < 0.012 {
            ping += r.range(25.0, 70.0);
        }
        drop_pct = if r.f() < 0.03 {
            r.range(0.5, 4.0)
        } else {
            drop_pct * 0.7
        };
        down = (down + (175.0 - down) * 0.08 + (r.f() - 0.5) * 40.0).clamp(5.0, 320.0);
        up = (up + (18.0 - up) * 0.1 + (r.f() - 0.5) * 6.0).clamp(1.0, 40.0);
        t.ping_ms = ping.max(18.0);
        t.drop_rate = drop_pct / 100.0;
        t.down_bps = down * 1e6;
        t.up_bps = up * 1e6;
        t.uptime_s += 1;
        t.clone()
    }

    /// Occasionally lights one more cell of the dark southern half.
    fn step_map(&mut self) -> ObstructionMap {
        if self.rng.f() < NEW_CELL_CHANCE {
            let row = MAP_SIZE / 2 + (self.rng.next() as usize) % (MAP_SIZE / 2 + 1);
            let col = (self.rng.next() as usize) % MAP_SIZE;
            let i = row * MAP_SIZE + col;
            if self.map.snr[i] < 0.0 && in_disc(&self.map, row, col) {
                self.map.snr[i] = self.rng.range(0.0, 1.0) as f32;
            }
        }
        self.map.clone()
    }
}

fn in_disc(m: &ObstructionMap, row: usize, col: usize) -> bool {
    obsmap::cell_azel(m, row, col, 0.0, 0.0).is_some()
}

/// Earth-frame map, clear sky on the northern half of the disc, no data
/// elsewhere.
fn initial_map(rng: &mut Rng) -> ObstructionMap {
    let mut m = ObstructionMap {
        rows: MAP_SIZE,
        cols: MAP_SIZE,
        snr: vec![-1.0; MAP_SIZE * MAP_SIZE],
        max_theta_deg: 80.0,
        min_el_deg: 10.0,
        frame: Frame::Earth,
    };
    for row in 0..MAP_SIZE / 2 {
        for col in 0..MAP_SIZE {
            if in_disc(&m, row, col) {
                m.snr[row * MAP_SIZE + col] = rng.range(0.6, 1.0) as f32;
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn fake_telemetry_walks_around_spike_means() {
        let mut sim = Sim::new(7);
        let n = 2000;
        let (mut ping, mut down, mut up) = (0.0, 0.0, 0.0);
        for _ in 0..n {
            let t = sim.step_telemetry();
            assert!(
                t.ping_ms >= 18.0 && (0.0..=0.04).contains(&t.drop_rate),
                "{t:?}"
            );
            assert!((5e6..=320e6).contains(&t.down_bps) && (1e6..=40e6).contains(&t.up_bps));
            ping += t.ping_ms;
            down += t.down_bps;
            up += t.up_bps;
        }
        let n = f64::from(n);
        assert!((ping / n - 31.0).abs() < 5.0, "mean ping {}", ping / n);
        assert!(
            (down / n / 1e6 - 175.0).abs() < 20.0,
            "mean down {}",
            down / n
        );
        assert!((up / n / 1e6 - 18.0).abs() < 3.0, "mean up {}", up / n);
    }

    #[test]
    fn fake_map_lights_north_and_rarely_grows() {
        let mut sim = Sim::new(3);
        let first = sim.step_map();
        assert!(obsmap::lit_near(&first, 0.0, 45.0, 2) > 0.99);
        assert_eq!(obsmap::lit_near(&first, 180.0, 45.0, 2), 0.0);
        let mut last = first.clone();
        for _ in 0..1000 {
            last = sim.step_map();
        }
        let grown = obsmap::newly_lit(&first, &last).len();
        assert!((1..=40).contains(&grown), "grew {grown} cells in 1000 maps");
    }

    #[test]
    fn fake_dish_is_deterministic_per_seed() {
        let (mut a, mut b) = (Sim::new(11), Sim::new(11));
        for _ in 0..50 {
            assert_eq!(a.step_telemetry(), b.step_telemetry());
        }
        assert_eq!(a.step_map(), b.step_map());
        assert_ne!(Sim::new(0).step_telemetry(), Sim::new(1).step_telemetry());
    }

    #[test]
    fn fake_dish_stops_when_receiver_is_gone() {
        let (tx, rx) = mpsc::channel();
        drop(rx);
        Box::new(FakeDish { seed: 1 }).run(tx);
    }
}
