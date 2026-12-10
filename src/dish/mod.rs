pub mod decode;
pub mod fake;
pub mod grpc;
pub mod request;
pub mod router;

use std::fmt;
use std::sync::mpsc::Sender;

pub use fake::FakeDish;
pub use grpc::GrpcDish;
pub use router::Router;

/// Fully-qualified names on the dish's `SpaceX.API.Device` gRPC API.
pub const SERVICE: &str = "SpaceX.API.Device.Device";
pub const REQUEST_MESSAGE: &str = "SpaceX.API.Device.Request";
pub const RESPONSE_MESSAGE: &str = "SpaceX.API.Device.Response";

#[derive(Debug, Clone, PartialEq)]
pub enum DishError {
    /// The dish could not be reached, or the call failed in transport.
    Unreachable(String),
    /// The reflection service failed or returned unusable descriptors.
    Reflection(String),
    /// The dish API no longer matches what strlnk expects.
    ApiChanged(String),
}

impl fmt::Display for DishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DishError::Unreachable(m) => write!(f, "dish unreachable: {m}"),
            DishError::Reflection(m) => write!(f, "dish reflection failed: {m}"),
            DishError::ApiChanged(m) => write!(f, "dish API changed: {m}"),
        }
    }
}

impl std::error::Error for DishError {}

impl DishError {
    /// The message without the kind prefix that `Display` adds.
    pub fn into_message(self) -> String {
        match self {
            DishError::Unreachable(m) | DishError::Reflection(m) | DishError::ApiChanged(m) => m,
        }
    }
}

/// One `dish_get_status` sample, in the dish's own units (ms, fraction 0..1,
/// bits per second, seconds, degrees).
#[derive(Debug, Clone, PartialEq)]
pub struct Telemetry {
    pub ping_ms: f64,
    pub drop_rate: f64,
    pub down_bps: f64,
    pub up_bps: f64,
    pub fraction_obstructed: f64,
    pub uptime_s: u64,
    pub software_version: String,
    pub boresight_az: f64,
    pub boresight_el: f64,
    pub tilt_deg: f64,
    pub gps_valid: bool,
    pub gps_sats: u32,
}

/// Reference frame of an obstruction map: `Earth` is north-up around the
/// zenith, `Ut` is the dish face around its boresight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Frame {
    Earth,
    Ut,
    #[default]
    Unknown,
}

/// The dish's sky map, row-major. `snr` is -1 where the dish has no data
/// and 0..1 where it has seen sky (1 = clear).
#[derive(Debug, Clone, PartialEq)]
pub struct ObstructionMap {
    pub rows: usize,
    pub cols: usize,
    pub snr: Vec<f32>,
    pub max_theta_deg: f64,
    pub min_el_deg: f64,
    pub frame: Frame,
}

/// The last speed test the Starlink app ran, read from the router.
/// Rates are medians of the test's samples, in Mb/s. `at` is the unix
/// time strlnk first saw this result.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeedTest {
    pub id: u64,
    pub down_mbps: f64,
    pub up_mbps: f64,
    pub at: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LinkState {
    Connected,
    NoDish,
    /// The dish answered but its API is not what strlnk expects.
    /// A response field that no longer decodes is reported once per
    /// connection and polling goes on. A mismatch at connect or on the
    /// `Handle` call ends the dish thread; the message then names the
    /// endpoint, and a `reflection: ` one also ends the app.
    ApiChanged(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum DishEvent {
    Telemetry(Telemetry),
    /// A map and the unix time (seconds) it was received.
    Map(ObstructionMap, f64),
    Link(LinkState),
    /// A speed test result from the router, new or loaded from disk.
    Speedtest(SpeedTest),
}

/// A producer of dish events. `run` blocks on the calling thread and
/// returns when the receiver is gone or the link fails fatally.
pub trait DishSource: Send {
    fn run(self: Box<Self>, tx: Sender<DishEvent>);
}

#[cfg(test)]
pub(crate) mod fixtures {
    use prost::Message as _;
    use prost_reflect::DescriptorPool;

    pub fn bytes(name: &str) -> Vec<u8> {
        let path = format!("{}/tests/fixtures/dish/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"))
    }

    pub fn descriptor_set() -> prost_types::FileDescriptorSet {
        prost_types::FileDescriptorSet::decode(bytes("descriptors.bin").as_slice())
            .expect("decode descriptors.bin")
    }

    pub fn pool() -> DescriptorPool {
        DescriptorPool::from_file_descriptor_set(descriptor_set()).expect("build pool")
    }

    /// The fixture pool with `field` deleted from `DishGetStatusResponse`,
    /// as if a firmware update had renamed it.
    pub fn pool_without_status_field(field: &str) -> DescriptorPool {
        let mut fds = descriptor_set();
        let msg = fds
            .file
            .iter_mut()
            .filter(|f| f.package() == "SpaceX.API.Device")
            .flat_map(|f| f.message_type.iter_mut())
            .find(|m| m.name() == "DishGetStatusResponse")
            .expect("status message in fixture");
        let before = msg.field.len();
        msg.field.retain(|f| f.name() != field);
        assert_eq!(msg.field.len(), before - 1, "{field} not in fixture");
        DescriptorPool::from_file_descriptor_set(fds).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    const FORBIDDEN: [&str; 3] = ["Handle", "tonic::client::Grpc", "BytesCodec"];

    /// True if `word` occurs in `text` as a whole identifier, so that
    /// `JoinHandle` does not count as `Handle`.
    fn contains_token(text: &str, word: &str) -> bool {
        let ident = |c: char| c.is_alphanumeric() || c == '_';
        text.match_indices(word).any(|(i, _)| {
            let before = text[..i].chars().next_back();
            let after = text[i + word.len()..].chars().next();
            !before.is_some_and(ident) && !after.is_some_and(ident)
        })
    }

    fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn only_dish_module_talks_grpc() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let dish = src.join("dish");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        assert!(files.len() > 3, "scan found too few files: {files:?}");
        for file in files.iter().filter(|f| !f.starts_with(&dish)) {
            let text = std::fs::read_to_string(file).unwrap();
            for word in FORBIDDEN {
                assert!(
                    !contains_token(&text, word),
                    "{} uses {word}; only src/dish/ may talk gRPC to the dish",
                    file.display()
                );
            }
        }
    }

    #[test]
    fn token_match_ignores_longer_identifiers() {
        assert!(contains_token("call(\"/Device/Handle\")", "Handle"));
        assert!(!contains_token("std::thread::JoinHandle<()>", "Handle"));
        assert!(contains_token("use x::BytesCodec;", "BytesCodec"));
    }
}
