use prost_reflect::{DescriptorPool, DynamicMessage, Kind, Value};

use super::{DishError, REQUEST_MESSAGE, RESPONSE_MESSAGE};

/// The only requests strlnk may send to the dish or the router. All are
/// read-only. Adding a variant is a deliberate act: it breaks
/// `allow_list_is_exhaustive`.
// The names mirror the API's `get_*` request fields.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DishRequest {
    GetStatus,
    GetObstructionMap,
    /// Router only: reads the last speed test the Starlink app ran. It
    /// never starts a test.
    GetSpeedtestStatus,
}

impl DishRequest {
    #[cfg(test)]
    pub const ALL: [DishRequest; 3] = [
        DishRequest::GetStatus,
        DishRequest::GetObstructionMap,
        DishRequest::GetSpeedtestStatus,
    ];
    /// The requests sent to the dish.
    pub const DISH: [DishRequest; 2] = [DishRequest::GetStatus, DishRequest::GetObstructionMap];
    /// The requests sent to the router.
    pub const ROUTER: [DishRequest; 1] = [DishRequest::GetSpeedtestStatus];

    /// Field of `SpaceX.API.Device.Request` that selects this request.
    pub fn request_field(self) -> &'static str {
        match self {
            DishRequest::GetStatus => "get_status",
            DishRequest::GetObstructionMap => "dish_get_obstruction_map",
            DishRequest::GetSpeedtestStatus => "get_speedtest_status",
        }
    }

    /// Field of `SpaceX.API.Device.Response` that carries the answer.
    pub fn response_field(self) -> &'static str {
        match self {
            DishRequest::GetStatus => "dish_get_status",
            DishRequest::GetObstructionMap => "dish_get_obstruction_map",
            DishRequest::GetSpeedtestStatus => "get_speedtest_status",
        }
    }
}

/// Checks that the pool still has the `Request`/`Response` shape the
/// requests in `reqs` rely on: every request field exists and is a message,
/// and every response field exists. Returns `ApiChanged` otherwise.
pub fn check_api(pool: &DescriptorPool, reqs: &[DishRequest]) -> Result<(), DishError> {
    let req = message(pool, REQUEST_MESSAGE)?;
    let resp = message(pool, RESPONSE_MESSAGE)?;
    for &r in reqs {
        let field = req
            .get_field_by_name(r.request_field())
            .ok_or_else(|| missing(REQUEST_MESSAGE, r.request_field()))?;
        if !matches!(field.kind(), Kind::Message(_)) {
            return Err(DishError::ApiChanged(format!(
                "{REQUEST_MESSAGE}.{} is not a message",
                r.request_field()
            )));
        }
        resp.get_field_by_name(r.response_field())
            .ok_or_else(|| missing(RESPONSE_MESSAGE, r.response_field()))?;
    }
    Ok(())
}

/// Encodes a `SpaceX.API.Device.Request` with only `req.request_field()` set,
/// to an empty sub-message. This is the only way strlnk builds request bytes.
pub fn encode_request(pool: &DescriptorPool, req: DishRequest) -> Result<Vec<u8>, DishError> {
    let desc = message(pool, REQUEST_MESSAGE)?;
    let field = desc
        .get_field_by_name(req.request_field())
        .ok_or_else(|| missing(REQUEST_MESSAGE, req.request_field()))?;
    let Kind::Message(inner) = field.kind() else {
        return Err(DishError::ApiChanged(format!(
            "{REQUEST_MESSAGE}.{} is not a message",
            req.request_field()
        )));
    };
    let mut msg = DynamicMessage::new(desc);
    msg.set_field(&field, Value::Message(DynamicMessage::new(inner)));
    Ok(prost::Message::encode_to_vec(&msg))
}

fn message(
    pool: &DescriptorPool,
    name: &str,
) -> Result<prost_reflect::MessageDescriptor, DishError> {
    pool.get_message_by_name(name)
        .ok_or_else(|| DishError::ApiChanged(format!("message {name} not found")))
}

fn missing(message: &str, field: &str) -> DishError {
    DishError::ApiChanged(format!("field {message}.{field} not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message as _;

    fn fixture_pool() -> DescriptorPool {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/dish/descriptors.bin"
        );
        let bytes = std::fs::read(path).expect("read descriptors.bin fixture");
        let fds = prost_types::FileDescriptorSet::decode(bytes.as_slice()).expect("decode fds");
        DescriptorPool::from_file_descriptor_set(fds).expect("build pool")
    }

    #[test]
    fn allow_list_is_exhaustive() {
        for r in DishRequest::ALL {
            let pair = match r {
                DishRequest::GetStatus => ("get_status", "dish_get_status"),
                DishRequest::GetObstructionMap => {
                    ("dish_get_obstruction_map", "dish_get_obstruction_map")
                }
                DishRequest::GetSpeedtestStatus => ("get_speedtest_status", "get_speedtest_status"),
            };
            assert_eq!((r.request_field(), r.response_field()), pair);
        }
    }

    #[test]
    fn request_bytes_set_only_one_field() {
        let pool = fixture_pool();
        check_api(&pool, &DishRequest::ALL).unwrap();
        let desc = pool.get_message_by_name(REQUEST_MESSAGE).unwrap();
        for r in DishRequest::ALL {
            let bytes = encode_request(&pool, r).unwrap();
            let decoded = DynamicMessage::decode(desc.clone(), bytes.as_slice()).unwrap();
            let set: Vec<String> = decoded
                .fields()
                .map(|(f, _)| f.name().to_string())
                .collect();
            assert_eq!(set, vec![r.request_field().to_string()], "{r:?}");
        }
    }
}
