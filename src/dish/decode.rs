//! Decodes raw `SpaceX.API.Device.Response` bytes into strlnk's types.
//!
//! A field that no longer exists in the reflected descriptors, or whose type
//! changed, reads as its default and is listed in the returned problems, so
//! the fields that still decode are kept. Only a response that cannot be
//! used at all is an `ApiChanged` error. An unset field reads as its proto3
//! default (0, false, empty string, empty sub-message).

use std::borrow::Cow;

use prost_reflect::{DescriptorPool, DynamicMessage, Kind, ReflectMessage, Value};

use super::request::DishRequest;
use super::{DishError, Frame, ObstructionMap, SpeedTest, Telemetry, RESPONSE_MESSAGE};

/// A decoded value plus one message per field that did not decode and
/// was replaced by its default.
pub type Decoded<T> = (T, Vec<String>);

/// Decodes a `get_status` response. Missing or retyped fields read as
/// their default and are named in the problems.
pub fn telemetry(pool: &DescriptorPool, resp: &[u8]) -> Result<Decoded<Telemetry>, DishError> {
    let s = payload(pool, resp, DishRequest::GetStatus)?;
    let mut p = Vec::new();
    let info = lenient(&mut p, Some(&s), |m| sub(m, "device_info"));
    let state = lenient(&mut p, Some(&s), |m| sub(m, "device_state"));
    let obstruction = lenient(&mut p, Some(&s), |m| sub(m, "obstruction_stats"));
    let alignment = lenient(&mut p, Some(&s), |m| sub(m, "alignment_stats"));
    let gps = lenient(&mut p, Some(&s), |m| sub(m, "gps_stats"));
    let s = Some(&s);
    let t = Telemetry {
        ping_ms: lenient(&mut p, s, |m| num(m, "pop_ping_latency_ms")),
        drop_rate: lenient(&mut p, s, |m| num(m, "pop_ping_drop_rate")),
        down_bps: lenient(&mut p, s, |m| num(m, "downlink_throughput_bps")),
        up_bps: lenient(&mut p, s, |m| num(m, "uplink_throughput_bps")),
        fraction_obstructed: lenient(&mut p, obstruction.as_ref(), |m| {
            num(m, "fraction_obstructed")
        }),
        uptime_s: lenient(&mut p, state.as_ref(), |m| uint(m, "uptime_s")),
        software_version: lenient(&mut p, info.as_ref(), |m| string(m, "software_version")),
        boresight_az: lenient(&mut p, s, |m| num(m, "boresight_azimuth_deg")),
        boresight_el: lenient(&mut p, s, |m| num(m, "boresight_elevation_deg")),
        tilt_deg: lenient(&mut p, alignment.as_ref(), |m| num(m, "tilt_angle_deg")),
        gps_valid: lenient(&mut p, gps.as_ref(), |m| boolean(m, "gps_valid")),
        gps_sats: lenient(&mut p, gps.as_ref(), |m| {
            u32::try_from(uint(m, "gps_sats")?).map_err(|_| kind_changed(m, "gps_sats"))
        }),
    };
    Ok((t, p))
}

/// Decodes a `dish_get_obstruction_map` response. The grid (`num_rows`,
/// `num_cols`, `snr`, `max_theta_deg`) is required: without it, or when
/// `snr` is not `num_rows * num_cols` long, the map is `ApiChanged`. A
/// missing `min_elevation_deg` reads as 0 and a missing frame as `Unknown`.
pub fn obstruction_map(
    pool: &DescriptorPool,
    resp: &[u8],
) -> Result<Decoded<ObstructionMap>, DishError> {
    let m = payload(pool, resp, DishRequest::GetObstructionMap)?;
    let rows = uint(&m, "num_rows")? as usize;
    let cols = uint(&m, "num_cols")? as usize;
    let snr = floats(&m, "snr")?;
    if snr.len() != rows * cols {
        return Err(DishError::ApiChanged(format!(
            "obstruction map has {} cells, expected {rows}x{cols}",
            snr.len()
        )));
    }
    let max_theta_deg = num(&m, "max_theta_deg")?;
    let mut p = Vec::new();
    let map = ObstructionMap {
        rows,
        cols,
        snr,
        max_theta_deg,
        min_el_deg: lenient(&mut p, Some(&m), |m| num(m, "min_elevation_deg")),
        frame: lenient(&mut p, Some(&m), |m| frame(m, "map_reference_frame")),
    };
    Ok((map, p))
}

/// Decodes a router `get_speedtest_status` response into the median
/// download and upload rates of its samples. `Ok(None)` means the router
/// holds no finished result: one direction has no samples. `at` stays 0;
/// the caller stamps the time it first saw the result.
pub fn speedtest(pool: &DescriptorPool, resp: &[u8]) -> Result<Option<SpeedTest>, DishError> {
    let r = payload(pool, resp, DishRequest::GetSpeedtestStatus)?;
    let Some(status) = sub(&r, "status")? else {
        return Ok(None);
    };
    let id = num(&status, "id")? as u64;
    let rates = |dir: &str| -> Result<Option<f64>, DishError> {
        match sub(&status, dir)? {
            Some(d) => Ok(median(floats(&d, "throughputs_mbps")?)),
            None => Ok(None),
        }
    };
    let (Some(down_mbps), Some(up_mbps)) = (rates("down")?, rates("up")?) else {
        return Ok(None);
    };
    Ok(Some(SpeedTest {
        id,
        down_mbps,
        up_mbps,
        at: 0.0,
    }))
}

/// Median of `v`, or `None` when `v` is empty.
fn median(mut v: Vec<f32>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f32::total_cmp);
    let n = v.len();
    let mid = if n % 2 == 1 {
        f64::from(v[n / 2])
    } else {
        (f64::from(v[n / 2 - 1]) + f64::from(v[n / 2])) / 2.0
    };
    Some(mid)
}

/// Reads one field of `m` with `get`. A failure is pushed onto `problems`
/// and reads as the default. A missing parent (`None`, already reported)
/// reads as the default without a new problem.
fn lenient<T: Default>(
    problems: &mut Vec<String>,
    m: Option<&DynamicMessage>,
    get: impl FnOnce(&DynamicMessage) -> Result<T, DishError>,
) -> T {
    let Some(m) = m else {
        return T::default();
    };
    get(m).unwrap_or_else(|e| {
        problems.push(e.into_message());
        T::default()
    })
}

/// Decodes `resp` as a `Response` and returns the sub-message that answers
/// `req`, which must be set.
fn payload(
    pool: &DescriptorPool,
    resp: &[u8],
    req: DishRequest,
) -> Result<DynamicMessage, DishError> {
    let desc = pool
        .get_message_by_name(RESPONSE_MESSAGE)
        .ok_or_else(|| DishError::ApiChanged(format!("message {RESPONSE_MESSAGE} not found")))?;
    let mut msg = DynamicMessage::decode(desc, resp)
        .map_err(|e| DishError::ApiChanged(format!("decode {RESPONSE_MESSAGE}: {e}")))?;
    let name = req.response_field();
    field(&msg, name)?;
    if !msg.has_field_by_name(name) {
        return Err(DishError::ApiChanged(format!(
            "{RESPONSE_MESSAGE}.{name} not set"
        )));
    }
    match msg.take_field_by_name(name) {
        Some(Value::Message(m)) => Ok(m),
        _ => Err(kind_changed(&msg, name)),
    }
}

fn field<'a>(m: &'a DynamicMessage, name: &str) -> Result<Cow<'a, Value>, DishError> {
    m.get_field_by_name(name).ok_or_else(|| {
        DishError::ApiChanged(format!(
            "field {}.{name} not found",
            m.descriptor().full_name()
        ))
    })
}

fn kind_changed(m: &DynamicMessage, name: &str) -> DishError {
    DishError::ApiChanged(format!(
        "field {}.{name} has an unexpected type",
        m.descriptor().full_name()
    ))
}

/// The sub-message `name`, as `Some` so that `lenient` reads `None` (a
/// sub-message that did not decode) as a missing parent.
fn sub(m: &DynamicMessage, name: &str) -> Result<Option<DynamicMessage>, DishError> {
    match field(m, name)?.into_owned() {
        Value::Message(v) => Ok(Some(v)),
        _ => Err(kind_changed(m, name)),
    }
}

fn num(m: &DynamicMessage, name: &str) -> Result<f64, DishError> {
    match *field(m, name)? {
        Value::F32(v) => Ok(f64::from(v)),
        Value::F64(v) => Ok(v),
        Value::U32(v) => Ok(f64::from(v)),
        Value::I32(v) => Ok(f64::from(v)),
        Value::U64(v) => Ok(v as f64),
        Value::I64(v) => Ok(v as f64),
        _ => Err(kind_changed(m, name)),
    }
}

fn uint(m: &DynamicMessage, name: &str) -> Result<u64, DishError> {
    match *field(m, name)? {
        Value::U32(v) => Ok(u64::from(v)),
        Value::U64(v) => Ok(v),
        _ => Err(kind_changed(m, name)),
    }
}

fn boolean(m: &DynamicMessage, name: &str) -> Result<bool, DishError> {
    match *field(m, name)? {
        Value::Bool(v) => Ok(v),
        _ => Err(kind_changed(m, name)),
    }
}

fn string(m: &DynamicMessage, name: &str) -> Result<String, DishError> {
    match &*field(m, name)? {
        Value::String(v) => Ok(v.clone()),
        _ => Err(kind_changed(m, name)),
    }
}

fn floats(m: &DynamicMessage, name: &str) -> Result<Vec<f32>, DishError> {
    let Value::List(items) = &*field(m, name)? else {
        return Err(kind_changed(m, name));
    };
    items
        .iter()
        .map(|v| v.as_f32().ok_or_else(|| kind_changed(m, name)))
        .collect()
}

fn frame(m: &DynamicMessage, name: &str) -> Result<Frame, DishError> {
    let value = field(m, name)?;
    let kind = m.descriptor().get_field_by_name(name).map(|f| f.kind());
    let (Some(Kind::Enum(enum_desc)), Value::EnumNumber(n)) = (kind, &*value) else {
        return Err(kind_changed(m, name));
    };
    Ok(match enum_desc.get_value(*n).as_ref().map(|v| v.name()) {
        Some("FRAME_EARTH") => Frame::Earth,
        Some("FRAME_UT") => Frame::Ut,
        _ => Frame::Unknown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dish::fixtures;
    use prost::Message as _;

    fn response_with_empty(pool: &DescriptorPool, field: &str) -> Vec<u8> {
        let desc = pool.get_message_by_name(RESPONSE_MESSAGE).unwrap();
        let fd = desc.get_field_by_name(field).unwrap();
        let Kind::Message(inner) = fd.kind() else {
            panic!("{field} is not a message");
        };
        let mut msg = DynamicMessage::new(desc);
        msg.set_field(&fd, Value::Message(DynamicMessage::new(inner)));
        msg.encode_to_vec()
    }

    fn router_pool() -> DescriptorPool {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/router/descriptors.bin"
        );
        let bytes = std::fs::read(path).expect("read router descriptors fixture");
        let fds = prost_types::FileDescriptorSet::decode(bytes.as_slice()).unwrap();
        DescriptorPool::from_file_descriptor_set(fds).unwrap()
    }

    #[test]
    fn decode_speedtest_fixture_takes_medians() {
        let pool = router_pool();
        let resp = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/router/speedtest_status.bin"
        ))
        .unwrap();
        let t = speedtest(&pool, &resp).unwrap().expect("finished test");
        assert_eq!(t.id, 2_794_662_838);
        assert!((t.down_mbps - 194.9375).abs() < 1e-9, "{}", t.down_mbps);
        assert!((t.up_mbps - 44.375).abs() < 1e-9, "{}", t.up_mbps);
    }

    #[test]
    fn decode_speedtest_without_samples_is_none() {
        let pool = router_pool();
        let resp = response_with_empty(&pool, "get_speedtest_status");
        assert_eq!(speedtest(&pool, &resp), Ok(None));
    }

    #[test]
    fn median_odd_even_empty() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(median(vec![]), None);
    }

    #[test]
    fn decode_status_fixture() {
        let (t, problems) =
            telemetry(&fixtures::pool(), &fixtures::bytes("get_status.bin")).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert!(!t.software_version.is_empty(), "{t:?}");
        assert!(t.ping_ms > 0.0, "{t:?}");
        assert!(t.tilt_deg > 0.0 && t.tilt_deg < 90.0, "{t:?}");
        assert!(t.uptime_s > 0 && t.gps_valid && t.gps_sats > 0, "{t:?}");
        assert!(
            (t.boresight_el + t.tilt_deg - 90.0).abs() < 0.1,
            "boresight el and tilt should sum to 90: {t:?}"
        );
    }

    #[test]
    fn decode_map_fixture() {
        let (m, problems) =
            obstruction_map(&fixtures::pool(), &fixtures::bytes("obstruction_map.bin")).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!((m.rows, m.cols, m.snr.len()), (123, 123, 15129));
        assert_eq!(m.max_theta_deg, 80.0);
        assert_eq!(m.min_el_deg, 10.0);
        assert_eq!(m.frame, Frame::Earth);
    }

    #[test]
    fn decode_missing_field_keeps_other_fields() {
        let pool = fixtures::pool_without_status_field("pop_ping_latency_ms");
        let full = telemetry(&fixtures::pool(), &fixtures::bytes("get_status.bin"))
            .unwrap()
            .0;
        let (t, problems) = telemetry(&pool, &fixtures::bytes("get_status.bin")).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("pop_ping_latency_ms"), "{problems:?}");
        assert_eq!(t.ping_ms, 0.0);
        assert_eq!(
            Telemetry {
                ping_ms: 0.0,
                ..full
            },
            t
        );
    }

    #[test]
    fn decode_empty_status_is_defaults() {
        let pool = fixtures::pool();
        let (t, problems) =
            telemetry(&pool, &response_with_empty(&pool, "dish_get_status")).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!((t.ping_ms, t.uptime_s, t.gps_sats), (0.0, 0, 0));
        assert!(t.software_version.is_empty() && !t.gps_valid);
    }

    #[test]
    fn decode_wrong_payload_is_api_changed() {
        let pool = fixtures::pool();
        match telemetry(&pool, &fixtures::bytes("obstruction_map.bin")) {
            Err(DishError::ApiChanged(m)) => assert!(m.contains("dish_get_status"), "{m}"),
            other => panic!("expected ApiChanged, got {other:?}"),
        }
    }

    #[test]
    fn decode_map_size_mismatch_is_api_changed() {
        let pool = fixtures::pool();
        let bytes = response_with_empty(&pool, "dish_get_obstruction_map");
        let mut resp = DynamicMessage::decode(
            pool.get_message_by_name(RESPONSE_MESSAGE).unwrap(),
            bytes.as_slice(),
        )
        .unwrap();
        let Value::Message(map) = resp
            .get_field_by_name_mut("dish_get_obstruction_map")
            .unwrap()
        else {
            panic!("not a message");
        };
        map.set_field_by_name("num_rows", Value::U32(2));
        map.set_field_by_name("num_cols", Value::U32(2));
        map.set_field_by_name("snr", Value::List(vec![Value::F32(1.0)]));
        match obstruction_map(&pool, &resp.encode_to_vec()) {
            Err(DishError::ApiChanged(m)) => assert!(m.contains("1 cells"), "{m}"),
            other => panic!("expected ApiChanged, got {other:?}"),
        }
    }
}
