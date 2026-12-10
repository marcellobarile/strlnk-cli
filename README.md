# strlnk

[![CI](https://github.com/marcellobarile/strlnk-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/marcellobarile/strlnk-cli/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/marcellobarile/strlnk-cli)](https://github.com/marcellobarile/strlnk-cli/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)

A terminal UI for a Starlink dish. It shows a street map around the dish,
the Starlink satellites above it, the dish's obstruction map, and a guess at
which satellite is serving the dish right now.

It reads from the dish over its local gRPC API. It never changes anything on
the dish. It also reads the last speed-test result from the Starlink router.

![strlnk in demo mode at the Starbase launch site](docs/assets/demo.png)

*`strlnk --demo` in Ghostty: synthetic dish data at the Starbase launch site.*

## Quick start

Try it without a dish:

```sh
cargo run --release -- --demo
```

With a dish, pass its position:

```sh
strlnk --lat <deg> --lon <deg>
```

## Install

- **Prebuilt binaries:** download the archive for macOS (Apple Silicon or
  Intel) or Linux x86_64 from the
  [releases page](https://github.com/marcellobarile/strlnk-cli/releases).
  Each archive has a `.sha256` file next to it.
- **From source** (Rust 1.88 or newer):

  ```sh
  cargo install --locked --git https://github.com/marcellobarile/strlnk-cli
  ```

## Requirements

- A Starlink dish reachable from this machine. The default address is
  `192.168.100.1:9200`.
- Optional: a Starlink router at `192.168.1.1:9000`, for the `LAST TEST`
  row. Without it the row shows `—`.
- A terminal of at least 160×45 cells. A smaller terminal shows a
  "too small" message instead of the UI.
- For the image map: a terminal that speaks the Kitty graphics protocol.
  strlnk detects Ghostty, Kitty and WezTerm from `TERM`, `TERM_PROGRAM` and
  `KITTY_WINDOW_ID`.
- In any other terminal, or with `--braille`, the map is drawn with braille
  characters instead.
- Network access to `api.openstreetmap.org` and `celestrak.org`, at least on
  the first run. Later runs work from the cache.

## Build

```sh
cargo build --release
```

The binary is `target/release/strlnk`.

## Usage

```sh
strlnk --lat 25.997 --lon -97.156
```

| Flag | Default | Meaning |
|---|---|---|
| `--lat <deg>` | required, except with `--demo`, `--png` or a subcommand | Dish latitude, -90 to 90. |
| `--lon <deg>` | required, except with `--demo`, `--png` or a subcommand | Dish longitude, -180 to 180. |
| `--dish <host:port>` | `192.168.100.1:9200` | Dish gRPC endpoint. |
| `--router <host:port>` | `192.168.1.1:9000` | Starlink router gRPC endpoint, for the last speed test. |
| `--braille` | off | Force the text-only (braille) map. |
| `--demo` | off | Synthetic dish data, no network access. |

Outside `--demo`, `--png` and subcommands, `--lat` and `--lon` are both
required, by name. An out-of-range or non-numeric value is a usage error
(exit code 2).

`--demo` ignores `--lat` and `--lon`. It uses a fixed site, the SpaceX
Starbase launch site (25.997, -97.156), with the bundled OSM and orbit
fixtures and a fake dish. The demo clock starts at 2026-12-10 00:00 UTC, the
reference instant of the orbit fixture.

To save fixtures from your own dish:

```sh
strlnk capture-fixtures <dir> [--dish <host:port>]
```

This writes `descriptors.bin`, `get_status.bin` and `obstruction_map.bin`
into `<dir>`. It sends each dish request once.

## Launcher

`scripts/strlnk-term.sh [strlnk args]` builds strlnk if needed and opens it in
a new window of the first installed terminal among Ghostty, Kitty and
WezTerm. The window uses a temporary configuration: your terminal theme,
palette, opacity and padding are not loaded, so the TUI keeps its own
colours. Your terminal settings do not change.

```sh
scripts/strlnk-term.sh --lat 25.997 --lon -97.156
```

`STRLNK_FONT_SIZE` (default 12), `STRLNK_COLS` (180) and `STRLNK_ROWS` (50)
set the font size and the window size in cells.

## Keys

| Key | Action |
|---|---|
| `q`, `Esc`, `Ctrl-C` | Quit |
| `+`, `=` | Zoom in |
| `-` | Zoom out |

## Speed

- `DOWN NOW` / `UP NOW` show the traffic that goes through the dish now, not
  the link capacity. `PEAK` is the highest value seen since strlnk started.
- `LAST TEST` shows the median download and upload rate of the last speed
  test that the Starlink app ran, and the UTC time strlnk first saw it.
  strlnk reads the result from the router every 30 s. It never starts a
  test. To refresh the value, run a speed test in the Starlink app.
- strlnk saves the last result in its cache directory (`speedtest.json`), so
  the value stays after a restart and after the router drops its copy.

## Read-only guarantee

strlnk sends the dish only three kinds of request:

- gRPC server reflection, to learn the dish's API;
- `get_status`;
- `dish_get_obstruction_map`.

In the TUI, the map is read twice a second and the status once a second.

strlnk sends the router only gRPC server reflection and
`get_speedtest_status`, every 30 s. It never sends `start_speedtest`.

This is enforced in code:

- `DishRequest` in `src/dish/request.rs` is the allow-list. It has three
  variants: `DishRequest::DISH` lists the two dish requests and
  `DishRequest::ROUTER` the router request. `encode_request` is the only
  place that builds request bytes.
  Each request sets one field, to an empty message.
- The test `allow_list_is_exhaustive` breaks if a variant is added.
- The test `request_bytes_set_only_one_field` checks the encoded bytes.
- The test `only_dish_module_talks_grpc` fails if any file outside
  `src/dish/` uses `Handle`, `tonic::client::Grpc` or `BytesCodec`.

strlnk never clears the obstruction map, reboots the dish, or changes any
setting.

## The serving-satellite estimate

The dish does not report which satellite it is using. strlnk guesses.

For each 15 s scheduling slot (slots start at seconds 12, 27, 42 and 57 of
each minute), every satellite at or above 25° elevation gets a score. The
score uses:

- how many sky cells near the satellite are already lit on the obstruction
  map;
- how far the satellite is from where the dish points;
- a penalty within 10° of the geostationary arc;
- a large bonus when a newly lit map cell in this slot lies within 3° of the
  satellite's track.

The header shows the best candidate and a percentage. The percentage is the
margin between the two best scores, where a lead of 0.5 points or more is
the top of the scale. It stops at 90% unless a newly lit map cell in this
slot matched the best candidate's track; a single candidate without such a
match also shows 90%. Above 90% therefore always means a new-cell match.
It says how clearly one candidate stands out. It is not the probability
that the guess is right.

Limits:

- It is an estimate. It can be wrong in many slots.
- Its accuracy is not measured. Measuring it would need a cleared
  obstruction map, and strlnk never clears it.
- On a dish that has been up for a while, many cells are already lit and
  new lit cells are rare, so the strongest signal is often missing.

## Data sources and attribution

- Street map: data © OpenStreetMap contributors, available under the Open
  Database License (ODbL). See <https://www.openstreetmap.org/copyright>.
  strlnk downloads one area around the site (±0.0064° latitude,
  ±0.0085° longitude) from the OSM API once per position, then reads it from
  the cache.
- Satellite orbits: CelesTrak GP data for the Starlink group, in OMM JSON
  format, from <https://celestrak.org/NORAD/elements/gp.php?GROUP=STARLINK&FORMAT=json>.
  CelesTrak asks clients not to download the same data more than once every
  2 hours. strlnk makes at most one request every 2 hours, whether it
  succeeds or fails, and records each attempt in the cache before sending it.
  A "not updated" reply keeps the cached data.

## Cache

Files live in the user cache directory, from the `directories` crate:

| OS | Path |
|---|---|
| macOS | `~/Library/Caches/strlnk` |
| Linux | `$XDG_CACHE_HOME/strlnk`, or `~/.cache/strlnk` |
| Windows | `%LOCALAPPDATA%\strlnk\cache` |

Contents:

- `starlink.json`: the last CelesTrak OMM data.
- `celestrak.json`: time of the last CelesTrak attempt and of the last write.
- `osm_<lat>_<lon>.xml`: the OSM area for one site, coordinates to 4
  decimals.

The 2-hour CelesTrak limit is kept in `celestrak.json`. Deleting it lets the
next run send a request at once, so do not delete it often.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Test fixtures are in `tests/fixtures/`:

- `dish/`: `descriptors.bin`, `get_status.bin`, `obstruction_map.bin`. These
  come from a real dish, captured with `capture-fixtures`. The device IDs in
  `get_status.bin` are replaced with zeros of the same length.
- `router/`: router descriptors and a `get_speedtest_status` response.
- `orbit/`: 250 Starlink OMM records from CelesTrak, chosen to be in view of
  the demo site around 2026-12-10 00:00 UTC, and reference az/el values for
  five of them, computed with Skyfield.
- `osm/`: an OSM extract around the demo site, reduced to roads, buildings
  and rail. `--demo` also uses it.

`--png <dir>` is a hidden flag. It renders the demo map once into
`<dir>/map.png` and exits, without starting the TUI.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in this work, as defined in the Apache-2.0 license,
is dual licensed as above, without any additional terms or conditions.

The OSM extract in `tests/fixtures/osm/`, which the binary embeds for
`--demo`, is © OpenStreetMap contributors, available under the Open
Database License (ODbL).
