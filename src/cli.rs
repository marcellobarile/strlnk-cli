use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

const DEFAULT_DISH: &str = "192.168.100.1:9200";
/// `--demo` site: the centre of the OSM fixture's bounding box.
pub const DEMO_LAT: f64 = 25.997;
pub const DEMO_LON: f64 = -97.156;

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub lat: f64,
    pub lon: f64,
    pub dish: String,
    pub router: String,
    pub braille: bool,
    pub demo: bool,
    /// Write the demo map image to `<dir>/map.png` and exit, no TUI.
    pub png: Option<PathBuf>,
    pub command: Option<Command>,
}

#[derive(Debug, Clone, PartialEq, Subcommand)]
pub enum Command {
    /// Save the dish's reflection descriptors and raw responses as test fixtures.
    CaptureFixtures { dir: PathBuf },
}

/// Clap-facing shape: lat/lon are optional here so a subcommand or `--demo`
/// can skip them.
#[derive(Debug, Parser)]
#[command(name = "strlnk", version, about, subcommand_negates_reqs = true)]
struct RawArgs {
    /// Dish latitude in degrees, -90..=90.
    #[arg(long, required_unless_present_any = ["demo", "png"], allow_negative_numbers = true, value_parser = parse_lat)]
    lat: Option<f64>,
    /// Dish longitude in degrees, -180..=180.
    #[arg(long, required_unless_present_any = ["demo", "png"], allow_negative_numbers = true, value_parser = parse_lon)]
    lon: Option<f64>,
    /// Dish gRPC endpoint.
    #[arg(long, global = true, default_value = DEFAULT_DISH)]
    dish: String,
    /// Starlink router gRPC endpoint, read for the last app speed test.
    #[arg(long, default_value = crate::dish::router::DEFAULT_ROUTER)]
    router: String,
    /// Force the text-only (braille) map.
    #[arg(long)]
    braille: bool,
    /// Run with synthetic data and no network access.
    #[arg(long)]
    demo: bool,
    /// Render the demo map once into `<dir>/map.png` (implies `--demo`).
    #[arg(long, hide = true, value_name = "DIR")]
    png: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

/// Parses command-line arguments. lat/lon are required unless a subcommand
/// is given, in which case they default to 0, or `--demo`/`--png`, which
/// pin them to the demo site. Out-of-range coordinates are usage errors
/// (exit code 2 via `clap::Error::exit`).
pub fn parse_from<I, T>(it: I) -> Result<Args, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let mut raw = RawArgs::try_parse_from(it)?;
    let demo = raw.demo || raw.png.is_some();
    if demo {
        (raw.lat, raw.lon) = (Some(DEMO_LAT), Some(DEMO_LON));
    }
    Ok(Args {
        lat: raw.lat.unwrap_or(0.0),
        lon: raw.lon.unwrap_or(0.0),
        dish: raw.dish,
        router: raw.router,
        braille: raw.braille,
        demo,
        png: raw.png,
        command: raw.command,
    })
}

fn parse_lat(s: &str) -> Result<f64, String> {
    parse_in_range(s, 90.0)
}

fn parse_lon(s: &str) -> Result<f64, String> {
    parse_in_range(s, 180.0)
}

fn parse_in_range(s: &str, limit: f64) -> Result<f64, String> {
    let v: f64 = s.parse().map_err(|_| format!("`{s}` is not a number"))?;
    if (-limit..=limit).contains(&v) {
        Ok(v)
    } else {
        Err(format!("{v} is outside -{limit}..={limit}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_rejects_lat_out_of_range() {
        assert!(parse_from(["strlnk", "--lat", "95", "--lon", "16"]).is_err());
    }

    #[test]
    fn cli_rejects_lon_out_of_range() {
        assert!(parse_from(["strlnk", "--lat", "45", "--lon", "200"]).is_err());
    }

    #[test]
    fn cli_requires_lat_lon_unless_capture() {
        assert!(parse_from(["strlnk"]).is_err());
        let args = parse_from(["strlnk", "capture-fixtures", "x"]).unwrap();
        match args.command {
            Some(Command::CaptureFixtures { dir }) => assert_eq!(dir, PathBuf::from("x")),
            None => panic!("expected capture-fixtures command"),
        }
    }

    #[test]
    fn cli_dish_is_global() {
        for argv in [
            ["strlnk", "capture-fixtures", "x", "--dish", "h:1"],
            ["strlnk", "--dish", "h:1", "capture-fixtures", "x"],
        ] {
            let args = parse_from(argv).unwrap();
            assert_eq!(args.dish, "h:1", "{argv:?}");
            assert!(matches!(
                args.command,
                Some(Command::CaptureFixtures { .. })
            ));
        }
    }

    #[test]
    fn cli_rejects_coordinates_without_flag_names() {
        assert!(parse_from(["strlnk", "16", "45"]).is_err());
    }

    #[test]
    fn cli_rejects_non_finite_coordinates() {
        assert!(parse_from(["strlnk", "--lat", "NaN", "--lon", "16"]).is_err());
        assert!(parse_from(["strlnk", "--lat", "45", "--lon", "inf"]).is_err());
    }

    #[test]
    fn cli_accepts_negative_and_boundary_coordinates() {
        let args = parse_from(["strlnk", "--lat", "-33.9", "--lon", "-180"]).unwrap();
        assert_eq!((args.lat, args.lon), (-33.9, -180.0));
        let args = parse_from(["strlnk", "--lat", "90", "--lon", "180"]).unwrap();
        assert_eq!((args.lat, args.lon), (90.0, 180.0));
    }

    #[test]
    fn cli_range_error_is_usage_error() {
        let err = parse_from(["strlnk", "--lat", "95", "--lon", "16"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn cli_demo_pins_site() {
        for argv in [
            &["strlnk", "--demo"][..],
            &["strlnk", "--demo", "--lat", "1", "--lon", "2"],
        ] {
            let args = parse_from(argv).unwrap();
            assert!(args.demo && args.png.is_none(), "{argv:?}");
            assert_eq!((args.lat, args.lon), (25.997, -97.156), "{argv:?}");
        }
    }

    #[test]
    fn cli_png_implies_demo() {
        let args = parse_from(["strlnk", "--png", "out"]).unwrap();
        assert!(args.demo);
        assert_eq!(args.png, Some(PathBuf::from("out")));
        assert_eq!((args.lat, args.lon), (25.997, -97.156));
    }

    #[test]
    fn cli_requires_both_coordinates() {
        let err = parse_from(["strlnk", "--lat", "45"]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn cli_default_dish() {
        let args = parse_from(["strlnk", "--lat", "45", "--lon", "16"]).unwrap();
        assert_eq!(args.dish, "192.168.100.1:9200");
        assert_eq!((args.lat, args.lon), (45.0, 16.0));
        assert!(!args.braille && !args.demo && args.command.is_none());
        assert!(args.png.is_none());
    }
}
