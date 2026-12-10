use std::fs;
use std::path::Path;

use prost::Message as _;
use prost_reflect::DynamicMessage;

use crate::dish::grpc::{fetch_descriptors, DishConn};
use crate::dish::request::DishRequest;
use crate::dish::{DishError, RESPONSE_MESSAGE};

/// Captures test fixtures from the dish at `endpoint` into `dir`: the
/// reflected `descriptors.bin` and one raw response per `DishRequest`.
/// Each request is sent exactly once.
pub fn run(endpoint: &str, dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(dir)?;
    let fds = fetch_descriptors(endpoint)?;
    fs::write(dir.join("descriptors.bin"), fds.encode_to_vec())?;

    let mut conn = DishConn::connect(endpoint, &DishRequest::DISH)?;
    for req in DishRequest::DISH {
        let bytes = conn.call_raw(req)?;
        check_response(&conn, req, &bytes)?;
        let path = dir.join(fixture_name(req));
        fs::write(&path, &bytes)?;
        println!("wrote {} ({} bytes)", path.display(), bytes.len());
    }
    Ok(())
}

fn fixture_name(req: DishRequest) -> &'static str {
    match req {
        DishRequest::GetStatus => "get_status.bin",
        DishRequest::GetObstructionMap => "obstruction_map.bin",
        DishRequest::GetSpeedtestStatus => "speedtest_status.bin",
    }
}

/// Refuses to save a response that does not carry `req.response_field()`.
fn check_response(conn: &DishConn, req: DishRequest, bytes: &[u8]) -> Result<(), DishError> {
    let desc = conn
        .pool()
        .get_message_by_name(RESPONSE_MESSAGE)
        .ok_or_else(|| DishError::ApiChanged(format!("message {RESPONSE_MESSAGE} not found")))?;
    let msg = DynamicMessage::decode(desc, bytes)
        .map_err(|e| DishError::ApiChanged(format!("decode {RESPONSE_MESSAGE}: {e}")))?;
    if msg.has_field_by_name(req.response_field()) {
        Ok(())
    } else {
        Err(DishError::ApiChanged(format!(
            "{RESPONSE_MESSAGE} for {req:?} lacks {}",
            req.response_field()
        )))
    }
}
