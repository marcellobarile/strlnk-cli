//! Reads the last speed test result from the Starlink router. The router
//! keeps the samples of the test the Starlink app ran; strlnk only reads
//! them and never starts a test. The newest result is saved to a file, so
//! it survives a restart and the router dropping its copy.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use super::grpc::{Clock, Connection, DishConn, SystemClock, Transport};
use super::request::DishRequest;
use super::{decode, DishError, DishEvent, DishSource, SpeedTest};

/// Time between two reads, and between reconnect attempts.
const POLL: Duration = Duration::from_secs(30);
pub const DEFAULT_ROUTER: &str = "192.168.1.1:9000";
/// File name of the saved result, in the cache directory.
pub const STORE_FILE: &str = "speedtest.json";

/// Polls the router at `endpoint` every 30 s and sends each new result as
/// `DishEvent::Speedtest`. A saved result in `store` is sent first. Router
/// errors are never fatal: the next poll reconnects.
pub struct Router {
    pub endpoint: String,
    pub store: Option<PathBuf>,
}

impl DishSource for Router {
    fn run(self: Box<Self>, tx: Sender<DishEvent>) {
        let mut transport = RouterTransport {
            endpoint: self.endpoint.clone(),
        };
        router_loop(&mut transport, &mut SystemClock, self.store.as_deref(), &tx);
    }
}

struct RouterTransport {
    endpoint: String,
}

impl Transport for RouterTransport {
    type Conn = DishConn;

    fn connect(&mut self) -> Result<DishConn, DishError> {
        DishConn::connect(&self.endpoint, &DishRequest::ROUTER)
    }
}

/// Sends the saved result, then reads the router every `POLL`. A result
/// with a new id is stamped with the current time, saved and sent. Any
/// error drops the connection until the next poll. Returns when the
/// receiver is gone.
pub(crate) fn router_loop<T: Transport, C: Clock>(
    transport: &mut T,
    clock: &mut C,
    store: Option<&Path>,
    tx: &Sender<DishEvent>,
) {
    let mut last = store.and_then(load);
    if let Some(t) = &last {
        if tx.send(DishEvent::Speedtest(t.clone())).is_err() {
            return;
        }
    }
    let mut conn: Option<T::Conn> = None;
    loop {
        if conn.is_none() {
            conn = transport.connect().ok();
        }
        if let Some(c) = conn.as_mut() {
            let read = c
                .call_raw(DishRequest::GetSpeedtestStatus)
                .and_then(|b| decode::speedtest(c.pool(), &b));
            match read {
                Ok(Some(mut t)) if last.as_ref().map(|l| l.id) != Some(t.id) => {
                    t.at = clock.unix_now();
                    if let Some(path) = store {
                        let _ = save(path, &t);
                    }
                    if tx.send(DishEvent::Speedtest(t.clone())).is_err() {
                        return;
                    }
                    last = Some(t);
                }
                Ok(_) => {}
                Err(_) => conn = None,
            }
        }
        clock.sleep(POLL);
    }
}

/// Reads a saved result, or `None` when the file is missing or invalid.
fn load(path: &Path) -> Option<SpeedTest> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some(SpeedTest {
        id: v.get("id")?.as_u64()?,
        down_mbps: v.get("down_mbps")?.as_f64()?,
        up_mbps: v.get("up_mbps")?.as_f64()?,
        at: v.get("at")?.as_f64()?,
    })
}

/// Writes `t` to `path`, creating the parent directory.
fn save(path: &Path, t: &SpeedTest) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let v = serde_json::json!({
        "id": t.id,
        "down_mbps": t.down_mbps,
        "up_mbps": t.up_mbps,
        "at": t.at,
    });
    std::fs::write(path, v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message as _;
    use prost_reflect::DescriptorPool;
    use std::sync::mpsc;

    fn fixture(name: &str) -> Vec<u8> {
        let path = format!(
            "{}/tests/fixtures/router/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"))
    }

    fn pool() -> DescriptorPool {
        let fds =
            prost_types::FileDescriptorSet::decode(fixture("descriptors.bin").as_slice()).unwrap();
        DescriptorPool::from_file_descriptor_set(fds).unwrap()
    }

    struct FakeConn(DescriptorPool);

    impl Connection for FakeConn {
        fn call_raw(&mut self, req: DishRequest) -> Result<Vec<u8>, DishError> {
            assert_eq!(req, DishRequest::GetSpeedtestStatus, "router got {req:?}");
            Ok(fixture("speedtest_status.bin"))
        }

        fn pool(&self) -> &DescriptorPool {
            &self.0
        }
    }

    /// Refuses the first `refusals` connects, then serves the fixture.
    struct FakeTransport {
        refusals: usize,
        pool: DescriptorPool,
    }

    impl Transport for FakeTransport {
        type Conn = FakeConn;

        fn connect(&mut self) -> Result<FakeConn, DishError> {
            if self.refusals > 0 {
                self.refusals -= 1;
                return Err(DishError::Unreachable("refused".into()));
            }
            Ok(FakeConn(self.pool.clone()))
        }
    }

    /// Counts sleeps and panics on sleep `limit + 1`, which ends the
    /// otherwise endless loop under `catch_unwind`.
    struct FakeClock {
        sleeps: usize,
        limit: usize,
    }

    impl Clock for FakeClock {
        fn sleep(&mut self, d: Duration) {
            assert_eq!(d, POLL);
            self.sleeps += 1;
            assert!(self.sleeps <= self.limit, "end of test run");
        }

        fn unix_now(&self) -> f64 {
            1_800_000_000.0
        }
    }

    /// Runs the loop for `polls` polls and returns every event it sent.
    fn run(refusals: usize, store: Option<&Path>, polls: usize) -> Vec<DishEvent> {
        let mut transport = FakeTransport {
            refusals,
            pool: pool(),
        };
        let (tx, rx) = mpsc::channel();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            router_loop(
                &mut transport,
                &mut FakeClock {
                    sleeps: 0,
                    limit: polls,
                },
                store,
                &tx,
            )
        }));
        assert!(
            result.is_err(),
            "loop returned while the receiver was alive"
        );
        rx.try_iter().collect()
    }

    fn fixture_test(at: f64) -> SpeedTest {
        SpeedTest {
            id: 2_794_662_838,
            down_mbps: 194.9375,
            up_mbps: 44.375,
            at,
        }
    }

    #[test]
    fn new_result_sent_once_and_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("sub").join(STORE_FILE);
        let events = run(2, Some(&store), 5);
        assert_eq!(
            events,
            vec![DishEvent::Speedtest(fixture_test(1_800_000_000.0))]
        );
        assert_eq!(load(&store), Some(fixture_test(1_800_000_000.0)));
    }

    #[test]
    fn saved_result_sent_first_and_keeps_its_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join(STORE_FILE);
        save(&store, &fixture_test(1_700_000_000.0)).unwrap();
        let events = run(0, Some(&store), 3);
        assert_eq!(
            events,
            vec![DishEvent::Speedtest(fixture_test(1_700_000_000.0))]
        );
        assert_eq!(load(&store), Some(fixture_test(1_700_000_000.0)));
    }

    #[test]
    fn invalid_store_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join(STORE_FILE);
        std::fs::write(&store, "{not json").unwrap();
        assert_eq!(load(&store), None);
        assert_eq!(load(&dir.path().join("missing.json")), None);
    }

    /// Reads the real router once. Run with `--ignored` on the dish LAN.
    #[test]
    #[ignore]
    fn live_router_reads_last_test() {
        let mut conn = DishConn::connect(DEFAULT_ROUTER, &DishRequest::ROUTER).unwrap();
        let bytes = conn.call_raw(DishRequest::GetSpeedtestStatus).unwrap();
        println!("{:?}", decode::speedtest(conn.pool(), &bytes).unwrap());
    }

    #[test]
    fn router_api_check_passes_on_router_fixture() {
        crate::dish::request::check_api(&pool(), &DishRequest::ROUTER).unwrap();
    }
}
