//! Blocking gRPC client for the dish. Each public function drives its own
//! current-thread tokio runtime, so callers use plain sync code from any
//! thread that is not already inside a tokio runtime.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use prost::Message as _;
use prost_reflect::DescriptorPool;
use prost_types::{FileDescriptorProto, FileDescriptorSet};
use tokio::runtime::Runtime;
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};
use tonic::codegen::http::uri::PathAndQuery;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Status};
use tonic_reflection::pb::v1alpha::server_reflection_client::ServerReflectionClient;
use tonic_reflection::pb::v1alpha::server_reflection_request::MessageRequest;
use tonic_reflection::pb::v1alpha::server_reflection_response::MessageResponse;
use tonic_reflection::pb::v1alpha::ServerReflectionRequest;

use super::request::{check_api, encode_request, DishRequest};
use super::{decode, DishError, DishEvent, DishSource, LinkState, SERVICE};

const TIMEOUT: Duration = Duration::from_secs(5);
/// Poll tick: the map is fetched every tick (2 Hz), status every other (1 Hz).
const TICK: Duration = Duration::from_millis(500);
const BACKOFF_CAP: Duration = Duration::from_secs(10);
const HANDLE_PATH: &str = "/SpaceX.API.Device.Device/Handle";

/// An open connection to the dish plus the descriptor pool reflected from it.
/// Methods block on an owned current-thread runtime.
pub struct DishConn {
    // Dropped before `runtime`, which must outlive the channel's tasks.
    channel: Channel,
    pool: DescriptorPool,
    runtime: Runtime,
}

impl DishConn {
    /// Connects to `endpoint` (`host:port` or a URI), reflects the API and
    /// checks it still has the fields that `reqs` rely on.
    pub fn connect(endpoint: &str, reqs: &[DishRequest]) -> Result<DishConn, DishError> {
        let runtime = new_runtime()?;
        let channel = runtime.block_on(open_channel(endpoint))?;
        let fds = runtime.block_on(reflect(channel.clone()))?;
        let pool = DescriptorPool::from_file_descriptor_set(fds)
            .map_err(|e| DishError::Reflection(e.to_string()))?;
        check_api(&pool, reqs)?;
        Ok(DishConn {
            channel,
            pool,
            runtime,
        })
    }

    /// Sends one allow-listed request and returns the raw encoded
    /// `SpaceX.API.Device.Response` bytes.
    pub fn call_raw(&mut self, req: DishRequest) -> Result<Vec<u8>, DishError> {
        let body = encode_request(&self.pool, req)?;
        let mut grpc = tonic::client::Grpc::new(self.channel.clone());
        self.runtime.block_on(async move {
            grpc.ready()
                .await
                .map_err(|e| DishError::Unreachable(e.to_string()))?;
            let path = PathAndQuery::from_static(HANDLE_PATH);
            let resp = grpc
                .unary(tonic::Request::new(body), path, BytesCodec)
                .await
                .map_err(status_error)?;
            Ok(resp.into_inner())
        })
    }

    pub fn pool(&self) -> &DescriptorPool {
        &self.pool
    }
}

/// Polls the real dish at `endpoint` and reconnects with backoff while it
/// is unreachable. A response field that no longer decodes is reported and
/// polling goes on. Reflection failures and API mismatches at connect or
/// on the `Handle` call are fatal: `run` sends `Link(ApiChanged(..))`
/// naming the endpoint and returns.
pub struct GrpcDish {
    pub endpoint: String,
}

impl DishSource for GrpcDish {
    fn run(self: Box<Self>, tx: Sender<DishEvent>) {
        let mut transport = GrpcTransport {
            endpoint: self.endpoint.clone(),
        };
        poll_loop(&mut transport, &mut SystemClock, &self.endpoint, &tx);
    }
}

/// An open dish connection with its reflected descriptors.
pub(crate) trait Connection {
    fn call_raw(&mut self, req: DishRequest) -> Result<Vec<u8>, DishError>;
    fn pool(&self) -> &DescriptorPool;
}

/// Opens a connection: connect, then reflect. A failure to connect is
/// `Unreachable`; a reflection failure is `Reflection`.
pub(crate) trait Transport {
    type Conn: Connection;
    fn connect(&mut self) -> Result<Self::Conn, DishError>;
}

pub(crate) trait Clock {
    fn sleep(&mut self, d: Duration);
    fn unix_now(&self) -> f64;
}

impl Connection for DishConn {
    fn call_raw(&mut self, req: DishRequest) -> Result<Vec<u8>, DishError> {
        DishConn::call_raw(self, req)
    }

    fn pool(&self) -> &DescriptorPool {
        DishConn::pool(self)
    }
}

struct GrpcTransport {
    endpoint: String,
}

impl Transport for GrpcTransport {
    type Conn = DishConn;

    fn connect(&mut self) -> Result<DishConn, DishError> {
        DishConn::connect(&self.endpoint, &DishRequest::DISH)
    }
}

pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }

    fn unix_now(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    }
}

/// Delay before reconnect attempt `n` (0-based): 1, 2, 4, 8, then 10 s.
fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1u64 << attempt.min(4)).min(BACKOFF_CAP)
}

/// The fatal-error message for `e`, or `None` if `e` is a connection
/// problem worth retrying.
fn fatal_message(endpoint: &str, e: &DishError) -> Option<String> {
    match e {
        DishError::Unreachable(_) => None,
        DishError::Reflection(m) => Some(format!("reflection: {endpoint}: {m}")),
        DishError::ApiChanged(m) => Some(format!("{endpoint}: {m}")),
    }
}

/// Connects, polls until the connection fails, and reconnects. Sends
/// `NoDish` once per outage and `Connected` once a new connection has
/// served a poll. Every failure waits `backoff`, which resets only after a
/// served poll, so a dish that accepts connections but fails every call
/// is retried at 1, 2, 4 … 10 s without flapping. Returns when the
/// receiver is gone or on a fatal error.
pub(crate) fn poll_loop<T: Transport, C: Clock>(
    transport: &mut T,
    clock: &mut C,
    endpoint: &str,
    tx: &Sender<DishEvent>,
) {
    let mut down_reported = false;
    let mut attempt = 0;
    loop {
        let err = match transport.connect() {
            Ok(mut conn) => match poll(&mut conn, clock, tx) {
                Polled::ReceiverGone => return,
                Polled::Failed { served, err } => {
                    if served {
                        attempt = 0;
                        down_reported = false;
                    }
                    err
                }
            },
            Err(e) => e,
        };
        if let Some(m) = fatal_message(endpoint, &err) {
            let _ = tx.send(DishEvent::Link(LinkState::ApiChanged(m)));
            return;
        }
        if !down_reported {
            if tx.send(DishEvent::Link(LinkState::NoDish)).is_err() {
                return;
            }
            down_reported = true;
        }
        clock.sleep(backoff(attempt));
        attempt = attempt.saturating_add(1);
    }
}

enum Polled {
    ReceiverGone,
    /// A call failed; `served` is true if at least one poll succeeded first.
    Failed {
        served: bool,
        err: DishError,
    },
}

/// Polls `conn` until a call fails or the receiver is gone. Sends
/// `Connected` just before the data of the first successful poll. A
/// response that does not fully decode is not a failure: each distinct
/// problem is sent once as `ApiChanged`, the rest of the data still goes
/// out, and polling keeps its cadence.
fn poll<C: Connection, K: Clock>(conn: &mut C, clock: &mut K, tx: &Sender<DishEvent>) -> Polled {
    let mut served = false;
    let mut reported = HashSet::new();
    let send = |served: &mut bool, ev: DishEvent| {
        if !*served {
            *served = true;
            if tx.send(DishEvent::Link(LinkState::Connected)).is_err() {
                return false;
            }
        }
        tx.send(ev).is_ok()
    };
    let mut report = |served: &mut bool, problems: Vec<String>| {
        problems
            .into_iter()
            .filter(|m| reported.insert(m.clone()))
            .all(|m| send(served, DishEvent::Link(LinkState::ApiChanged(m))))
    };
    for tick in 0u64.. {
        if tick % 2 == 0 {
            let bytes = match conn.call_raw(DishRequest::GetStatus) {
                Ok(b) => b,
                Err(err) => return Polled::Failed { served, err },
            };
            let sent = match decode::telemetry(conn.pool(), &bytes) {
                Ok((t, problems)) => {
                    report(&mut served, problems) && send(&mut served, DishEvent::Telemetry(t))
                }
                Err(e) => report(&mut served, vec![e.into_message()]),
            };
            if !sent {
                return Polled::ReceiverGone;
            }
        }
        let bytes = match conn.call_raw(DishRequest::GetObstructionMap) {
            Ok(b) => b,
            Err(err) => return Polled::Failed { served, err },
        };
        let sent = match decode::obstruction_map(conn.pool(), &bytes) {
            Ok((m, problems)) => {
                report(&mut served, problems)
                    && send(&mut served, DishEvent::Map(m, clock.unix_now()))
            }
            Err(e) => report(&mut served, vec![e.into_message()]),
        };
        if !sent {
            return Polled::ReceiverGone;
        }
        clock.sleep(TICK);
    }
    Polled::ReceiverGone
}

/// Fetches the dish's descriptors over reflection (`v1alpha`), starting from
/// the `Device` service and walking dependencies with `file_by_filename`.
/// Files are returned dependencies-first.
pub fn fetch_descriptors(endpoint: &str) -> Result<FileDescriptorSet, DishError> {
    let runtime = new_runtime()?;
    runtime.block_on(async {
        let channel = open_channel(endpoint).await?;
        reflect(channel).await
    })
}

fn new_runtime() -> Result<Runtime, DishError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| DishError::Unreachable(format!("tokio runtime: {e}")))
}

async fn open_channel(endpoint: &str) -> Result<Channel, DishError> {
    let uri = if endpoint.contains("://") {
        endpoint.to_string()
    } else {
        format!("http://{endpoint}")
    };
    Endpoint::from_shared(uri)
        .map_err(|e| DishError::Unreachable(format!("bad endpoint {endpoint}: {e}")))?
        .connect_timeout(TIMEOUT)
        .timeout(TIMEOUT)
        .connect()
        .await
        .map_err(|e| DishError::Unreachable(format!("{endpoint}: {e}")))
}

async fn reflect(channel: Channel) -> Result<FileDescriptorSet, DishError> {
    let mut client = ServerReflectionClient::new(channel);
    let mut files: HashMap<String, FileDescriptorProto> = HashMap::new();
    let mut requested: HashSet<String> = HashSet::new();
    let mut pending = ask(
        &mut client,
        MessageRequest::FileContainingSymbol(SERVICE.into()),
    )
    .await?;
    while let Some(fdp) = pending.pop() {
        if files.contains_key(fdp.name()) {
            continue;
        }
        for dep in &fdp.dependency {
            if !files.contains_key(dep) && requested.insert(dep.clone()) {
                pending
                    .extend(ask(&mut client, MessageRequest::FileByFilename(dep.clone())).await?);
            }
        }
        files.insert(fdp.name().to_string(), fdp);
    }
    Ok(FileDescriptorSet {
        file: dependency_order(files),
    })
}

/// Sends one reflection request on its own stream and decodes every file
/// descriptor in the first reply.
async fn ask(
    client: &mut ServerReflectionClient<Channel>,
    request: MessageRequest,
) -> Result<Vec<FileDescriptorProto>, DishError> {
    let req = ServerReflectionRequest {
        host: String::new(),
        message_request: Some(request),
    };
    let mut stream = client
        .server_reflection_info(tokio_stream::once(req))
        .await
        .map_err(reflection_status)?
        .into_inner();
    let reply = stream
        .message()
        .await
        .map_err(reflection_status)?
        .ok_or_else(|| DishError::Reflection("empty reflection stream".into()))?;
    match reply.message_response {
        Some(MessageResponse::FileDescriptorResponse(r)) => r
            .file_descriptor_proto
            .iter()
            .map(|b| {
                FileDescriptorProto::decode(b.as_slice())
                    .map_err(|e| DishError::Reflection(e.to_string()))
            })
            .collect(),
        Some(MessageResponse::ErrorResponse(e)) => Err(DishError::Reflection(format!(
            "code {}: {}",
            e.error_code, e.error_message
        ))),
        other => Err(DishError::Reflection(format!(
            "unexpected reply: {other:?}"
        ))),
    }
}

/// Orders files so each one follows all of its dependencies that are present.
fn dependency_order(mut files: HashMap<String, FileDescriptorProto>) -> Vec<FileDescriptorProto> {
    let mut names: Vec<String> = files.keys().cloned().collect();
    names.sort();
    let mut done = HashSet::new();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        visit(&name, &mut files, &mut done, &mut out);
    }
    out
}

fn visit(
    name: &str,
    files: &mut HashMap<String, FileDescriptorProto>,
    done: &mut HashSet<String>,
    out: &mut Vec<FileDescriptorProto>,
) {
    if !done.insert(name.to_string()) {
        return;
    }
    let Some(fdp) = files.remove(name) else {
        return;
    };
    for dep in &fdp.dependency {
        visit(dep, files, done, out);
    }
    out.push(fdp);
}

fn status_error(s: Status) -> DishError {
    match s.code() {
        Code::Unimplemented => DishError::ApiChanged(format!("{HANDLE_PATH}: {}", s.message())),
        _ => DishError::Unreachable(format!("{:?}: {}", s.code(), s.message())),
    }
}

/// A transport-level failure during reflection (the dish went away) is
/// `Unreachable` and retried; anything else is a fatal `Reflection` error.
fn reflection_status(s: Status) -> DishError {
    let msg = format!("{:?}: {}", s.code(), s.message());
    match s.code() {
        Code::Unavailable | Code::DeadlineExceeded | Code::Cancelled => DishError::Unreachable(msg),
        _ => DishError::Reflection(msg),
    }
}

/// Passes request and response bodies through as raw bytes.
#[derive(Debug, Clone, Copy, Default)]
struct BytesCodec;

impl Codec for BytesCodec {
    type Encode = Vec<u8>;
    type Decode = Vec<u8>;
    type Encoder = BytesCodec;
    type Decoder = BytesCodec;

    fn encoder(&mut self) -> Self::Encoder {
        BytesCodec
    }

    fn decoder(&mut self) -> Self::Decoder {
        BytesCodec
    }
}

impl Encoder for BytesCodec {
    type Item = Vec<u8>;
    type Error = Status;

    fn encode(&mut self, item: Vec<u8>, dst: &mut EncodeBuf<'_>) -> Result<(), Status> {
        bytes::BufMut::put_slice(dst, &item);
        Ok(())
    }
}

impl Decoder for BytesCodec {
    type Item = Vec<u8>;
    type Error = Status;

    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Vec<u8>>, Status> {
        Ok(Some(
            bytes::Buf::copy_to_bytes(src, bytes::Buf::remaining(src)).to_vec(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dish::{fixtures, Telemetry};
    use std::collections::VecDeque;
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Mutex};

    const ENDPOINT: &str = "192.168.100.1:9200";

    /// Serves fixture bytes; fails with `Unreachable` once `calls` reaches
    /// `fail_at`.
    struct FakeConn {
        pool: DescriptorPool,
        calls: usize,
        fail_at: Option<usize>,
    }

    impl Connection for FakeConn {
        fn call_raw(&mut self, req: DishRequest) -> Result<Vec<u8>, DishError> {
            self.calls += 1;
            if Some(self.calls) == self.fail_at {
                return Err(DishError::Unreachable("connection reset".into()));
            }
            Ok(fixtures::bytes(match req {
                DishRequest::GetStatus => "get_status.bin",
                DishRequest::GetObstructionMap => "obstruction_map.bin",
                DishRequest::GetSpeedtestStatus => panic!("the dish loop sent a router request"),
            }))
        }

        fn pool(&self) -> &DescriptorPool {
            &self.pool
        }
    }

    /// Plays a script of connect outcomes; `Ok(fail_at)` reflects a fresh
    /// pool. Once the script is exhausted every connect succeeds.
    struct FakeTransport {
        script: VecDeque<Result<Option<usize>, DishError>>,
        reflections: Arc<Mutex<usize>>,
        pool: DescriptorPool,
    }

    impl Transport for FakeTransport {
        type Conn = FakeConn;

        fn connect(&mut self) -> Result<FakeConn, DishError> {
            let fail_at = self.script.pop_front().unwrap_or(Ok(None))?;
            *self.reflections.lock().unwrap() += 1;
            Ok(FakeConn {
                pool: self.pool.clone(),
                calls: 0,
                fail_at,
            })
        }
    }

    #[derive(Clone, Default)]
    struct FakeClock {
        sleeps: Arc<Mutex<Vec<Duration>>>,
    }

    impl Clock for FakeClock {
        fn sleep(&mut self, d: Duration) {
            self.sleeps.lock().unwrap().push(d);
        }

        fn unix_now(&self) -> f64 {
            1_800_000_000.0
        }
    }

    type Spawned = (
        Receiver<DishEvent>,
        FakeClock,
        Arc<Mutex<usize>>,
        std::thread::JoinHandle<()>,
    );

    fn spawn(script: Vec<Result<Option<usize>, DishError>>) -> Spawned {
        spawn_with(fixtures::pool(), script)
    }

    /// Runs `poll_loop` on a thread against a transport that reflects `pool`.
    fn spawn_with(pool: DescriptorPool, script: Vec<Result<Option<usize>, DishError>>) -> Spawned {
        let reflections = Arc::new(Mutex::new(0));
        let mut transport = FakeTransport {
            script: script.into(),
            reflections: reflections.clone(),
            pool,
        };
        let clock = FakeClock::default();
        let mut thread_clock = clock.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            poll_loop(&mut transport, &mut thread_clock, ENDPOINT, &tx);
        });
        (rx, clock, reflections, handle)
    }

    fn link(ev: &DishEvent) -> Option<&LinkState> {
        match ev {
            DishEvent::Link(l) => Some(l),
            _ => None,
        }
    }

    fn refused() -> Result<Option<usize>, DishError> {
        Err(DishError::Unreachable("connection refused".into()))
    }

    #[test]
    fn grpc_dish_reconnects() {
        // Three refusals, then a connection whose second call (the first
        // map poll) drops, then a healthy connection.
        let (rx, clock, reflections, handle) =
            spawn(vec![refused(), refused(), refused(), Ok(Some(2))]);
        let mut links = Vec::new();
        let mut telemetry = 0;
        while telemetry < 2 {
            let ev = rx.recv().expect("loop ended early");
            match link(&ev) {
                Some(l) => links.push(l.clone()),
                None if matches!(ev, DishEvent::Telemetry(_)) => telemetry += 1,
                None => {}
            }
        }
        drop(rx);
        handle.join().unwrap();
        use LinkState::*;
        assert_eq!(links, vec![NoDish, Connected, NoDish, Connected]);
        let secs = |s: u64| Duration::from_secs(s);
        let sleeps = clock.sleeps.lock().unwrap().clone();
        // The dropped connection had served a poll, so backoff restarts at 1 s.
        assert_eq!(
            sleeps[..4],
            [secs(1), secs(2), secs(4), secs(1)],
            "{sleeps:?}"
        );
        assert!(sleeps[4..].iter().all(|d| *d == TICK), "{sleeps:?}");
        assert_eq!(
            *reflections.lock().unwrap(),
            2,
            "reflection reruns on reconnect"
        );
    }

    #[test]
    fn connect_then_fail_backs_off_without_flapping() {
        // Six connections that fail their first call, then a fatal error to
        // end the loop.
        let mut script = vec![Ok(Some(1)); 6];
        script.push(Err(DishError::Reflection("stop".into())));
        let (rx, clock, reflections, handle) = spawn(script);
        handle.join().unwrap();
        let links: Vec<LinkState> = rx.iter().filter_map(|e| link(&e).cloned()).collect();
        assert_eq!(links.len(), 2, "{links:?}");
        assert_eq!(links[0], LinkState::NoDish);
        assert!(matches!(links[1], LinkState::ApiChanged(_)), "{links:?}");
        let secs: Vec<u64> = clock
            .sleeps
            .lock()
            .unwrap()
            .iter()
            .map(|d| d.as_secs())
            .collect();
        assert_eq!(secs, [1, 2, 4, 8, 10, 10]);
        assert_eq!(*reflections.lock().unwrap(), 6);
    }

    #[test]
    fn grpc_dish_polls_status_at_half_the_map_rate() {
        let (rx, _clock, _, handle) = spawn(vec![]);
        let events: Vec<DishEvent> = rx.iter().take(7).collect();
        drop(rx);
        handle.join().unwrap();
        let kinds: Vec<&str> = events
            .iter()
            .map(|e| match e {
                DishEvent::Link(_) => "link",
                DishEvent::Telemetry(_) => "tel",
                DishEvent::Map(..) => "map",
                DishEvent::Speedtest(_) => "speedtest",
            })
            .collect();
        assert_eq!(kinds, ["link", "tel", "map", "map", "tel", "map", "map"]);
        assert!(matches!(&events[2], DishEvent::Map(_, ts) if *ts == 1_800_000_000.0));
    }

    #[test]
    fn missing_status_field_reported_once_and_polling_continues() {
        let pool = fixtures::pool_without_status_field("pop_ping_latency_ms");
        let (rx, clock, reflections, handle) = spawn_with(pool, vec![]);
        let events: Vec<DishEvent> = rx.iter().take(12).collect();
        drop(rx);
        handle.join().unwrap();
        assert_eq!(link(&events[0]), Some(&LinkState::Connected), "{events:?}");
        let changed: Vec<&String> = events
            .iter()
            .filter_map(|e| match link(e) {
                Some(LinkState::ApiChanged(m)) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
        assert!(changed[0].contains("pop_ping_latency_ms"), "{}", changed[0]);
        assert!(matches!(
            events[1],
            DishEvent::Link(LinkState::ApiChanged(_))
        ));
        let tel: Vec<&Telemetry> = events
            .iter()
            .filter_map(|e| match e {
                DishEvent::Telemetry(t) => Some(t),
                _ => None,
            })
            .collect();
        let maps = events
            .iter()
            .filter(|e| matches!(e, DishEvent::Map(..)))
            .count();
        assert_eq!((tel.len(), maps), (4, 6), "{events:?}");
        assert!(
            tel.iter().all(|t| t.ping_ms == 0.0 && t.down_bps > 0.0),
            "{tel:?}"
        );
        assert!(clock.sleeps.lock().unwrap().iter().all(|d| *d == TICK));
        assert_eq!(*reflections.lock().unwrap(), 1, "no reconnect");
    }

    #[test]
    fn backoff_doubles_and_caps_at_10s() {
        let got: Vec<u64> = (0..7).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(got, [1, 2, 4, 8, 10, 10, 10]);
        assert_eq!(backoff(u32::MAX), BACKOFF_CAP);
    }

    #[test]
    fn reflection_failure_is_fatal() {
        let (rx, clock, _, handle) = spawn(vec![Err(DishError::Reflection(
            "Unimplemented: unknown service".into(),
        ))]);
        handle.join().unwrap();
        let events: Vec<DishEvent> = rx.iter().collect();
        assert_eq!(events.len(), 1, "{events:?}");
        let Some(LinkState::ApiChanged(m)) = link(&events[0]) else {
            panic!("expected ApiChanged, got {events:?}");
        };
        assert!(m.starts_with("reflection: ") && m.contains(ENDPOINT), "{m}");
        assert!(clock.sleeps.lock().unwrap().is_empty());
    }

    #[test]
    fn reflection_transport_errors_are_retried() {
        assert!(matches!(
            reflection_status(Status::unavailable("reset")),
            DishError::Unreachable(_)
        ));
        assert!(matches!(
            reflection_status(Status::unimplemented("no reflection")),
            DishError::Reflection(_)
        ));
    }
}
