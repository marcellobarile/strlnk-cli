//! Geometry of the dish obstruction map: which sky direction each cell
//! covers, and how the map changes between two samples.
//!
//! The map is an azimuthal-equidistant sky plot. The centre cell is the
//! map pole and each cell step away from it is `deg_per_cell` degrees of
//! zenith angle; the edge of the inscribed disc is `max_theta_deg`.

use crate::dish::{Frame, ObstructionMap};

/// A valid cell at or above this SNR counts as clear sky.
const LIT_SNR: f32 = 0.5;

/// Centre of the grid as `(col, row)`.
fn centre(m: &ObstructionMap) -> (f64, f64) {
    ((m.cols as f64 - 1.0) / 2.0, (m.rows as f64 - 1.0) / 2.0)
}

fn deg_per_cell(m: &ObstructionMap) -> f64 {
    m.max_theta_deg / ((m.cols as f64 - 1.0) / 2.0)
}

/// Sky direction `(az, el)` in degrees of cell `(row, col)`. `Earth` maps
/// are north-up around the zenith. `Ut` maps are the dish face: up points
/// along `boresight_az` and the centre sits `tilt_deg` from the zenith
/// (a planar approximation). `None` for cells outside the map disc or
/// grid, and for `Unknown` frames.
pub fn cell_azel(
    m: &ObstructionMap,
    row: usize,
    col: usize,
    boresight_az: f64,
    tilt_deg: f64,
) -> Option<(f64, f64)> {
    if row >= m.rows || col >= m.cols {
        return None;
    }
    let (cx, cy) = centre(m);
    let step = deg_per_cell(m);
    // Offset from the map pole in degrees: x right, y up.
    let (x, y) = ((col as f64 - cx) * step, (cy - row as f64) * step);
    if x.hypot(y) > m.max_theta_deg + 1e-9 {
        return None;
    }
    let (east, north) = match m.frame {
        Frame::Earth => (x, y),
        Frame::Ut => {
            let (sin, cos) = boresight_az.to_radians().sin_cos();
            (
                x * cos + (y + tilt_deg) * sin,
                -x * sin + (y + tilt_deg) * cos,
            )
        }
        Frame::Unknown => return None,
    };
    let az = east.atan2(north).to_degrees().rem_euclid(360.0);
    Some((az, 90.0 - east.hypot(north)))
}

/// Fraction of valid cells within `radius_cells` (square neighbourhood) of
/// the cell that sees `(az, el)` whose SNR is at least 0.5. Only `Earth`
/// maps can be inverted without the dish attitude, so other frames, and
/// neighbourhoods with no valid cell, give 0.
pub fn lit_near(m: &ObstructionMap, az: f64, el: f64, radius_cells: usize) -> f32 {
    if m.frame != Frame::Earth || m.snr.len() != m.rows * m.cols {
        return 0.0;
    }
    let (cx, cy) = centre(m);
    let r = (90.0 - el) / deg_per_cell(m);
    let (sin, cos) = az.to_radians().sin_cos();
    let col = (cx + r * sin).round() as i64;
    let row = (cy - r * cos).round() as i64;
    let k = radius_cells as i64;
    let (mut valid, mut lit) = (0u32, 0u32);
    for rr in (row - k).max(0)..=(row + k).min(m.rows as i64 - 1) {
        for cc in (col - k).max(0)..=(col + k).min(m.cols as i64 - 1) {
            let snr = m.snr[rr as usize * m.cols + cc as usize];
            if snr >= 0.0 {
                valid += 1;
                lit += u32::from(snr >= LIT_SNR);
            }
        }
    }
    if valid == 0 {
        0.0
    } else {
        lit as f32 / valid as f32
    }
}

/// Cells `(row, col)` that had no data in `prev` (SNR < 0) and have data in
/// `cur` (SNR >= 0). Empty when the two maps differ in size.
pub fn newly_lit(prev: &ObstructionMap, cur: &ObstructionMap) -> Vec<(usize, usize)> {
    if (prev.rows, prev.cols) != (cur.rows, cur.cols) || prev.snr.len() != cur.snr.len() {
        return Vec::new();
    }
    prev.snr
        .iter()
        .zip(&cur.snr)
        .enumerate()
        .filter(|(_, (p, c))| **p < 0.0 && **c >= 0.0)
        .map(|(i, _)| (i / cur.cols, i % cur.cols))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(frame: Frame, fill: f32) -> ObstructionMap {
        ObstructionMap {
            rows: 123,
            cols: 123,
            snr: vec![fill; 123 * 123],
            max_theta_deg: 80.0,
            min_el_deg: 10.0,
            frame,
        }
    }

    fn assert_azel(got: Option<(f64, f64)>, az: f64, el: f64) {
        let (gaz, gel) = got.expect("cell inside the disc");
        let daz = (gaz - az + 180.0).rem_euclid(360.0) - 180.0;
        assert!(
            daz.abs() <= 0.1 && (gel - el).abs() <= 0.1,
            "got ({gaz}, {gel}), want ({az}, {el})"
        );
    }

    #[test]
    fn cell_azel_earth() {
        let m = map(Frame::Earth, 1.0);
        assert!((cell_azel(&m, 61, 61, 0.0, 0.0).unwrap().1 - 90.0).abs() < 1e-9);
        assert_azel(cell_azel(&m, 0, 61, 0.0, 0.0), 0.0, 10.0);
        assert_azel(cell_azel(&m, 61, 122, 0.0, 0.0), 90.0, 10.0);
        assert_azel(cell_azel(&m, 122, 61, 0.0, 0.0), 180.0, 10.0);
        assert_azel(cell_azel(&m, 61, 0, 0.0, 0.0), 270.0, 10.0);
        assert_eq!(
            cell_azel(&m, 61, 61, 123.0, 45.0),
            cell_azel(&m, 61, 61, 0.0, 0.0)
        );
    }

    #[test]
    fn cell_azel_rejects_corners_and_unknown() {
        let m = map(Frame::Earth, 1.0);
        assert_eq!(cell_azel(&m, 0, 0, 0.0, 0.0), None);
        assert_eq!(cell_azel(&m, 123, 61, 0.0, 0.0), None);
        assert_eq!(cell_azel(&map(Frame::Unknown, 1.0), 61, 61, 0.0, 0.0), None);
    }

    #[test]
    fn cell_azel_ut_centre_is_boresight() {
        let m = map(Frame::Ut, 1.0);
        assert_azel(cell_azel(&m, 61, 61, 30.0, 19.4), 30.0, 70.6);
        // One step "up" the dish face moves further along the boresight.
        let step = 80.0 / 61.0;
        assert_azel(cell_azel(&m, 60, 61, 30.0, 19.4), 30.0, 70.6 - step);
    }

    #[test]
    fn lit_near_counts_valid_cells_only() {
        let mut m = map(Frame::Earth, -1.0);
        // Zenith neighbourhood (3x3): 2 lit, 1 dark, 6 no data.
        m.snr[61 * 123 + 61] = 1.0;
        m.snr[61 * 123 + 62] = 0.9;
        m.snr[60 * 123 + 61] = 0.1;
        assert!((lit_near(&m, 0.0, 90.0, 1) - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(lit_near(&m, 180.0, 20.0, 1), 0.0);
        m.frame = Frame::Ut;
        assert_eq!(lit_near(&m, 0.0, 90.0, 1), 0.0);
    }

    #[test]
    fn lit_near_finds_the_cell_for_azel() {
        let mut m = map(Frame::Earth, 0.0);
        m.snr[61] = 1.0; // row 0, col 61: az 0, el 10
        assert_eq!(lit_near(&m, 0.0, 10.0, 0), 1.0);
        assert_eq!(lit_near(&m, 90.0, 10.0, 0), 0.0);
    }

    #[test]
    fn newly_lit_detects_only_transitions() {
        let mut prev = map(Frame::Earth, -1.0);
        let mut cur = prev.clone();
        cur.snr[5] = 1.0; // -1 -> 1: reported
        prev.snr[6] = 1.0;
        cur.snr[6] = 1.0; // 1 -> 1: not reported
        prev.snr[7] = 1.0; // 1 -> -1: not reported
        cur.snr[123 + 2] = 0.0; // -1 -> 0: reported
        assert_eq!(newly_lit(&prev, &cur), vec![(0, 5), (1, 2)]);
        let mut small = cur.clone();
        small.rows = 1;
        small.snr.truncate(123);
        assert!(newly_lit(&prev, &small).is_empty());
    }
}
