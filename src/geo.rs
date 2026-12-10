const M_PER_DEG_LAT: f64 = 110_540.0;
const M_PER_DEG_LON_EQUATOR: f64 = 111_320.0;
const SLOT_LEN_S: f64 = 15.0;
const SLOT_OFFSET_S: f64 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatLon {
    pub lat: f64,
    pub lon: f64,
}

/// `25.99700N 97.15600W`: absolute degrees to 5 decimals with hemisphere
/// letters, so a negative latitude or longitude reads as S or W instead of
/// a signed number before N or E.
impl std::fmt::Display for LatLon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ns = if self.lat < 0.0 { 'S' } else { 'N' };
        let ew = if self.lon < 0.0 { 'W' } else { 'E' };
        write!(f, "{:.5}{ns} {:.5}{ew}", self.lat.abs(), self.lon.abs())
    }
}

/// Offset of `p` from `origin` in metres (east, north), equirectangular
/// around the origin latitude. Accurate enough at neighbourhood scale.
pub fn to_local_m(origin: LatLon, p: LatLon) -> (f64, f64) {
    let east = (p.lon - origin.lon) * M_PER_DEG_LON_EQUATOR * origin.lat.to_radians().cos();
    let north = (p.lat - origin.lat) * M_PER_DEG_LAT;
    (east, north)
}

/// Azimuth (degrees clockwise from north, in 0..360) and elevation
/// (degrees above the horizon) of a local east/north/up vector.
pub fn azel_from_enu(e: f64, n: f64, u: f64) -> (f64, f64) {
    let az = e.atan2(n).to_degrees().rem_euclid(360.0);
    let el = u.atan2(e.hypot(n)).to_degrees();
    (az, el)
}

/// Sky-plot position for az/el: zenith at the centre, horizon at `radius`,
/// x east, y north.
pub fn sky_xy(az_deg: f64, el_deg: f64, radius: f64) -> (f64, f64) {
    let r = (90.0 - el_deg) / 90.0 * radius;
    let a = az_deg.to_radians();
    (r * a.sin(), r * a.cos())
}

/// Index of the 15 s scheduling slot containing `unix_s`; slot 0 starts at
/// t = 12 s, so slots start at seconds 12, 27, 42, 57 of each minute.
pub fn slot_index(unix_s: f64) -> i64 {
    ((unix_s - SLOT_OFFSET_S) / SLOT_LEN_S).floor() as i64
}

/// Unix time in seconds at which slot `i` starts.
pub fn slot_start(i: i64) -> f64 {
    i as f64 * SLOT_LEN_S + SLOT_OFFSET_S
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn display_uses_hemisphere_letters_not_signs() {
        let p = |lat, lon| LatLon { lat, lon }.to_string();
        assert_eq!(p(25.997, -97.156), "25.99700N 97.15600W");
        assert_eq!(p(-33.8568, 151.2153), "33.85680S 151.21530E");
        assert_eq!(p(0.0, 0.0), "0.00000N 0.00000E");
    }

    #[test]
    fn geo_azel_cardinal() {
        let (az, el) = azel_from_enu(0.0, 1.0, 0.0);
        assert!(
            close(az, 0.0, 1e-9) && close(el, 0.0, 1e-9),
            "north: {az} {el}"
        );
        let (az, el) = azel_from_enu(1.0, 0.0, 0.0);
        assert!(
            close(az, 90.0, 1e-9) && close(el, 0.0, 1e-9),
            "east: {az} {el}"
        );
        let (_, el) = azel_from_enu(0.0, 0.0, 1.0);
        assert!(close(el, 90.0, 1e-9), "zenith: {el}");
    }

    #[test]
    fn geo_azel_wraps_to_0_360() {
        let (az, _) = azel_from_enu(-1.0, 0.0, 0.0);
        assert!(close(az, 270.0, 1e-9), "west: {az}");
    }

    #[test]
    fn geo_slot_boundaries() {
        assert_eq!(slot_index(12.0), 0);
        assert_eq!(slot_index(26.999), 0);
        assert_eq!(slot_index(27.0), 1);
        assert_eq!(slot_index(11.9), -1);
        assert_eq!(slot_start(1), 27.0);
    }

    #[test]
    fn geo_local_m() {
        let o = LatLon {
            lat: 45.0,
            lon: 16.0,
        };
        let (e, n) = to_local_m(
            o,
            LatLon {
                lat: 45.001,
                lon: 16.0,
            },
        );
        assert!(close(e, 0.0, 1e-9), "east: {e}");
        assert!(close(n, 110.5, 0.5), "north: {n}");
    }

    #[test]
    fn geo_sky_xy() {
        let (x, y) = sky_xy(0.0, 90.0, 10.0);
        assert!(close(x, 0.0, 1e-9) && close(y, 0.0, 1e-9));
        let (x, y) = sky_xy(90.0, 0.0, 10.0);
        assert!(close(x, 10.0, 1e-9) && close(y, 0.0, 1e-9));
        let (x, y) = sky_xy(0.0, 45.0, 10.0);
        assert!(close(x, 0.0, 1e-9) && close(y, 5.0, 1e-9));
    }
}
