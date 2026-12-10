# strlnk-tui Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build `strlnk`, a Rust TUI that shows Starlink satellites passing over the user's dish on a street-level CRT-style map, with live dish telemetry and an estimated serving satellite.

**Architecture:** One binary crate at the repo root. Data sources (dish gRPC, CelesTrak orbits, OSM map) run on background threads and send updates over `std::sync::mpsc` channels to one `AppState`. The UI loop renders text with ratatui at 30 fps and the map as a Kitty-protocol image at 10 fps. Data sources sit behind traits so `--demo` swaps only the sources.

**Tech Stack:** Rust 2021, ratatui 0.29, crossterm 0.28, tiny-skia 0.11, flate2, base64, clap 4 (derive), tokio (current-thread runtime, dish thread only), tonic + tonic-reflection + prost-reflect + prost-types (one shared `prost` major version), sgp4 2.x, reqwest (blocking, rustls), quick-xml, serde/serde_json, directories.

**Spec:** `docs/specs/2026-11-02-strlnk-tui-design.md`. Reference implementation of the look: `spikes/demo/src/main.rs`, `spikes/demo/src/gfx.rs`.

## Global Constraints

- The tool sends only `get_status` and `dish_get_obstruction_map` to the dish (plus gRPC reflection). No other request may be constructible.
- Dish endpoint default: `192.168.100.1:9200`, gRPC, no TLS. Service `SpaceX.API.Device.Device`, method `Handle`.
- Message types come from gRPC reflection at runtime. No frozen `.proto` files.
- Read `num_rows`, `num_cols`, `max_theta_deg`, `map_reference_frame` from each map response. Do not hard-code them.
- Orbit data URL: `https://celestrak.org/NORAD/elements/gp.php?GROUP=STARLINK&FORMAT=json`. Never `FORMAT=tle`.
- At most one CelesTrak request per 2 h, whatever the outcome. HTTP 403 "not updated" = success, no new data, no retry.
- OSM: fetch once per position, cache on disk, no refetch while the cache exists. Show `© OpenStreetMap contributors` on screen.
- Minimum service elevation: 25°. Slot length: 15 s. Slot starts: seconds 12, 27, 42, 57 of each minute.
- Kitty protocol subset: `t=d`, `f=32`, `o=z`, base64 chunks ≤ 4096 bytes, `m=1` except last `m=0`, `q=2` on every command, `C=1`, `c=`/`r=` placement, `z=-1`, double-buffered IDs, `a=d,d=A` on resize, exit and panic.
- Map image: render width capped at 1100 px; image refresh ≤ 10 fps; text 30 fps.
- Look: demo A of the spike only (green palette, CRT post-process, boot screen). Satellites are single dots; the serving one differs only by color. Dish = small circle. Trajectories in teal `Rgb(70, 200, 220)`.
- Beam brightness follows estimator confidence. Runner-ups appear as one `ALT …` line in the telemetry panel.
- No test contacts the real dish, CelesTrak, or OSM.
- Pass timeline: next 6 min (360 s); bands `░` 25–40°, `▒` 40–55°, `▓` 55–70°, `█` > 70°.
- Polling: `get_status` 1 Hz, obstruction map 2 Hz. Dish reconnect backoff max 10 s.
- OMM cache older than 3 days: still used; the header shows its age.

## Review Focus

1. **Invalid coordinates** (`--lat 95`, `--lon 200`, swapped order with no flag names) → clear CLI error, exit code 2, no network access. Test in Task 1.
2. **Zero candidates above 25°** (empty or stale orbit data) → estimator returns `None`, UI shows `SEARCHING`, no division by zero in confidence. Test in Task 7.
3. **Dish drops and comes back** (reboot, possibly new firmware) → `NO DISH`, then reconnect with fresh reflection, then `CONNECTED`, without restarting the app. Test in Task 4 with a fake transport.
4. **Terminal resize while the map image is visible** → old images deleted, new image placed at the new rect, no stale image. Test in Task 10.
5. **OMM records the parser does not expect** (6-digit catalog numbers, missing optional fields, one malformed record) → skip the bad record, keep the rest. Test in Task 5.

---

## File Structure

```
Cargo.toml
src/main.rs            CLI wiring, thread start-up, UI loop
src/cli.rs             Args (clap), validation
src/geo.rs             LatLon, local metres projection, ENU/az-el, slant range, sky plot xy, slot index
src/kitty.rs           Kitty encoder + ImagePresenter (ported from spike gfx.rs)
src/dish/mod.rs        DishSource trait, DishEvent, Telemetry, ObstructionMap
src/dish/request.rs    DishRequest allow-list enum
src/dish/grpc.rs       Reflection client, BytesCodec, GrpcDish (DishSource)
src/dish/decode.rs     DynamicMessage -> Telemetry / ObstructionMap
src/dish/fake.rs       FakeDish (demo)
src/capture.rs         `strlnk capture-fixtures <dir>`
src/obsmap.rs          Cell <-> az/el geometry, newly-lit diff
src/orbit/mod.rs       Orbits: propagate, SatView, tracks
src/orbit/omm.rs       OMM JSON parse (lenient)
src/orbit/fetch.rs     RefreshPolicy + CelesTrak cache
src/osm.rs             OSM fetch, cache, XML -> Ways
src/estimate.rs        Estimator
src/state.rs           AppState, slots, events, link state
src/ui/{mod,theme,crt,panels,timeline,map_braille,map_gfx}.rs
tests/fixtures/        dish descriptor set + responses, OMM sample, OSM sample, SGP4 reference
```

---

### Task 1: Crate scaffold, CLI, geometry

**Files:**
- Create: `Cargo.toml`, `src/main.rs`, `src/cli.rs`, `src/geo.rs`, `.gitignore` (`/target`)
- Test: unit tests in `src/cli.rs`, `src/geo.rs`

**Interfaces:**
- Produces:
  - `cli::Args { lat: f64, lon: f64, dish: String, braille: bool, demo: bool, command: Option<Command> }`, `cli::Command::CaptureFixtures { dir: PathBuf }`, `cli::parse_from<I>(it) -> Result<Args, clap::Error>`
  - `geo::LatLon { lat: f64, lon: f64 }`
  - `geo::to_local_m(origin: LatLon, p: LatLon) -> (f64, f64)` (east, north metres, equirectangular)
  - `geo::azel_from_enu(e: f64, n: f64, u: f64) -> (f64 /*az deg 0..360*/, f64 /*el deg*/)`
  - `geo::slant_km(el_deg: f64) -> f64` (altitude 550 km, Earth radius 6371 km)
  - `geo::sky_xy(az_deg: f64, el_deg: f64, radius: f64) -> (f64, f64)` (r = (90 − el)/90 · radius, x east, y north)
  - `geo::slot_index(unix_s: f64) -> i64` = `floor((unix_s − 12) / 15)`; `geo::slot_start(i: i64) -> f64`

- [ ] **Step 1:** Run `git init` at the repo root (only after the owner confirms in the handoff). Create the crate `strlnk` with the Tech Stack dependencies.
- [ ] **Step 2: Write failing tests**
  - `cli_rejects_lat_out_of_range`: `parse_from(["strlnk","--lat","95","--lon","16"])` is `Err`.
  - `cli_rejects_lon_out_of_range`: `--lon 200` is `Err`.
  - `cli_requires_lat_lon_unless_capture`: `["strlnk"]` is `Err`; `["strlnk","capture-fixtures","x"]` is `Ok`.
  - `cli_default_dish`: `args.dish == "192.168.100.1:9200"`.
  - `geo_azel_cardinal`: `azel_from_enu(0,1,0) == (0,0)`, `(1,0,0) -> (90,0)`, `(0,0,1) -> el 90` (±1e-9).
  - `geo_slant_zenith`: `slant_km(90.0) == 550.0` (±1e-6); `slant_km(25.0)` in `1000.0..1200.0`.
  - `geo_slot_boundaries`: `slot_index(12.0) == 0`, `slot_index(26.999) == 0`, `slot_index(27.0) == 1`, `slot_index(11.9) == -1`.
  - `geo_local_m`: 0.001° of latitude ≈ 110.5 m north (±0.5).
- [ ] **Step 3:** Run `cargo test` → the tests fail to compile or fail.
- [ ] **Step 4:** Implement. Range checks: lat in [-90, 90], lon in [-180, 180], via a clap `value_parser`. A range error exits with code 2 (clap default).
- [ ] **Step 5:** Run `cargo test` → PASS. Run `cargo clippy -- -D warnings` → clean.
- [ ] **Step 6:** Commit `feat: scaffold strlnk crate with CLI and geometry`.

### Task 2: Kitty encoder and image presenter

**Files:**
- Create: `src/kitty.rs` (port `encode`, `DELETE_ALL`, `supported`, `cell_px` and the double-buffer logic from `spikes/demo/src/gfx.rs`)
- Test: unit tests in `src/kitty.rs`

**Interfaces:**
- Produces:
  - `kitty::encode(rgba: &[u8], w: u32, h: u32, id: u32, cols: u16, rows: u16) -> Vec<u8>`
  - `kitty::DELETE_ALL: &str`
  - `kitty::supported() -> bool`, `kitty::cell_px() -> (f64, f64)`
  - `kitty::Presenter::new()`
  - `Presenter::show(&mut self, out: &mut impl Write, rect: Rect, rgba: &[u8], w: u32, h: u32) -> io::Result<()>`: moves the cursor to `rect`, sends the new ID, deletes the previous ID with `d=I`. If `rect` differs from the last rect, it first sends `DELETE_ALL`.
  - `Presenter::clear(&mut self, out) -> io::Result<()>`
  - `kitty::install_panic_hook()`

- [ ] **Step 1:** Port the spike test `encode_chunks_and_keys` unchanged.
- [ ] **Step 2:** Add the test `presenter_double_buffers`: two `show` calls with the same rect into a `Vec<u8>`. The second output contains `i=2` and `a=d,d=I,i=1`. A third call reuses `i=1` and deletes `i=2`.
- [ ] **Step 3:** Add the test `presenter_resize_clears_first` (Review Focus 4): a `show` with a different rect starts with `DELETE_ALL` before the new transmission.
- [ ] **Step 4:** Run `cargo test kitty` → FAIL. Implement. Run → PASS.
- [ ] **Step 5:** Mutation check: change the chunk size to 4196 and run again. The test must FAIL. Revert the change.
- [ ] **Step 6:** Commit `feat: kitty graphics encoder and presenter`.

### Task 3: Dish request allow-list, reflection client, fixture capture

**Files:**
- Create: `src/dish/mod.rs`, `src/dish/request.rs`, `src/dish/grpc.rs`, `src/capture.rs`
- Create (by running against the real dish): `tests/fixtures/dish/descriptors.bin`, `tests/fixtures/dish/get_status.bin`, `tests/fixtures/dish/obstruction_map.bin`

**Interfaces:**
- Produces:
  - `dish::request::DishRequest { GetStatus, GetObstructionMap }` with `fn request_field(self) -> &'static str` (`"get_status"`, `"dish_get_obstruction_map"`) and `fn response_field(self) -> &'static str` (`"dish_get_status"`, `"dish_get_obstruction_map"`). This is the only way to build a request.
  - `dish::grpc::fetch_descriptors(endpoint: &str) -> Result<prost_types::FileDescriptorSet, DishError>` (reflection, protocol `v1alpha`, walks dependencies via `file_by_filename`)
  - `dish::grpc::DishConn::connect(endpoint: &str) -> Result<DishConn, DishError>`
  - `DishConn::call_raw(&mut self, req: DishRequest) -> Result<Vec<u8>, DishError>` (raw `Response` bytes)
  - `DishConn::pool(&self) -> &prost_reflect::DescriptorPool`
  - `dish::DishError { Unreachable(String), Reflection(String), ApiChanged(String) }`

- [ ] **Step 1: Write failing tests**
  - `allow_list_is_exhaustive`: an exhaustive `match` over `DishRequest` maps exactly the two field pairs above. A new variant breaks compilation of the test.
  - `request_bytes_set_only_one_field`: build the request `DynamicMessage` from `descriptors.bin` for each variant. Exactly one field is set, and its name equals `request_field()`.
- [ ] **Step 2:** Implement `BytesCodec` (a tonic `Codec` with `Vec<u8>` encode and decode) and call `/SpaceX.API.Device.Device/Handle` with it. Build requests as `DynamicMessage` from the reflected pool: set the field named `request_field()` to an empty message, then encode.
- [ ] **Step 3:** Implement `strlnk capture-fixtures <dir>`. It writes `descriptors.bin` (encoded `FileDescriptorSet`) and the raw response bytes for both requests. It only uses `DishRequest`.
- [ ] **Step 4:** Run `cargo run -- capture-fixtures tests/fixtures/dish` on the dish LAN. Expected: three non-empty files. `obstruction_map.bin` is > 15 KB (15129 floats).
- [ ] **Step 5:** Run `cargo test dish` → PASS.
- [ ] **Step 6:** Commit `feat: read-only dish client and fixture capture`.

### Task 4: Dish decoding, obstruction geometry, dish thread

**Files:**
- Create: `src/dish/decode.rs`, `src/obsmap.rs`, `src/dish/fake.rs`
- Modify: `src/dish/mod.rs`, `src/dish/grpc.rs`

**Interfaces:**
- Consumes: `DishConn`, `DishRequest`, fixtures from Task 3.
- Produces:
  - `dish::Telemetry { ping_ms: f64, drop_rate: f64, down_bps: f64, up_bps: f64, fraction_obstructed: f64, uptime_s: u64, software_version: String, boresight_az: f64, boresight_el: f64, tilt_deg: f64, gps_valid: bool, gps_sats: u32 }`
  - `dish::ObstructionMap { rows: usize, cols: usize, snr: Vec<f32>, max_theta_deg: f64, min_el_deg: f64, frame: Frame }`, `dish::Frame { Earth, Ut, Unknown }`
  - `dish::decode::telemetry(pool: &DescriptorPool, resp: &[u8]) -> Result<Telemetry, DishError>` (a missing required field → `ApiChanged(name)`)
  - `dish::decode::obstruction_map(pool, resp) -> Result<ObstructionMap, DishError>`
  - `obsmap::cell_azel(m: &ObstructionMap, row: usize, col: usize, boresight_az: f64, tilt_deg: f64) -> Option<(f64, f64)>`: centre = `((cols − 1) / 2, (rows − 1) / 2)`, deg per cell = `max_theta_deg / ((cols − 1) / 2)`. Earth frame: north up. Ut frame: centre shifted by `tilt_deg` and rotated by `boresight_az`. Unknown frame → `None`.
  - `obsmap::lit_near(m: &ObstructionMap, az: f64, el: f64, radius_cells: usize) -> f32` (fraction of valid cells ≥ 0.5 in the neighbourhood)
  - `obsmap::newly_lit(prev: &ObstructionMap, cur: &ObstructionMap) -> Vec<(usize, usize)>` (from `< 0` to `≥ 0`)
  - `dish::DishEvent { Telemetry(Telemetry), Map(ObstructionMap, f64 /*unix ts*/), Link(LinkState) }`, `dish::LinkState { Connected, NoDish, ApiChanged(String) }`
  - `trait dish::DishSource: Send { fn run(self: Box<Self>, tx: Sender<DishEvent>); }`, implemented by `GrpcDish { endpoint }` and `FakeDish { seed: u64 }`
- [ ] **Step 1: Write failing tests**
  - `decode_status_fixture`: `telemetry()` on `get_status.bin` → `software_version` non-empty, `ping_ms > 0`, `tilt_deg` in 0..90.
  - `decode_map_fixture`: `rows == 123`, `cols == 123`, `snr.len() == 15129`, `max_theta_deg == 80.0`, `frame == Earth`.
  - `decode_missing_field_is_api_changed`: decode a `Response` with an empty `dish_get_status` → `Err(ApiChanged(_))` that names the field.
  - `cell_azel_earth`: centre cell → el 90; top-centre edge cell (row 0, col 61) → az 0, el 10 (±0.1); right-centre edge (row 61, col 122) → az 90.
  - `newly_lit_detects_only_transitions`: `-1 → 1` is reported; `1 → 1` and `1 → -1` are not.
  - `grpc_dish_reconnects` (Review Focus 3): put the connect step behind `trait Transport` and inject a fake that fails 3 times, then succeeds. Events: `Link(NoDish)` and then `Link(Connected)`. Backoff values are 1, 2, 4 s, capped at 10 s, and the test checks them through an injected clock. Reflection runs again on reconnect.
  - `reflection_failure_is_fatal`: the transport connects, but reflection returns a protocol error (not a connection error) → `run` sends `Link(ApiChanged("reflection: …"))`, and `main` exits with an error that names the endpoint. A connection refusal is `NoDish` and is retried, not fatal.
- [ ] **Step 2:** Run → FAIL. Implement. `GrpcDish::run`: a current-thread tokio runtime polls status at 1 Hz and the map at 2 Hz, and sends events. On error it sends `Link(NoDish)` and reconnects with backoff. `FakeDish`: status random walk (ping ≈ 31 ms, down ≈ 175 Mb/s, up ≈ 18 Mb/s, as in the spike `step_tel`) and a map with a lit northern half plus rare new cells.
- [ ] **Step 3:** Run `cargo test` → PASS. Commit `feat: dish decoding, obstruction geometry, dish sources`.

### Task 5: OMM parsing and SGP4 propagation

**Files:**
- Create: `src/orbit/mod.rs`, `src/orbit/omm.rs`, `tests/fixtures/orbit/starlink_sample.json` (≥ 200 records, including at least one with a 6-digit `NORAD_CAT_ID`), `tests/fixtures/orbit/reference_azel.json`

**Interfaces:**
- Consumes: `geo::LatLon`, `geo::azel_from_enu`.
- Produces:
  - `orbit::omm::parse(json: &str) -> (Vec<Sat>, usize /*skipped*/)` where `Sat { norad_id: u32, name: String, consts: sgp4::Constants, epoch: f64 /*unix*/ }`
  - `orbit::Orbits::new(sats: Vec<Sat>, site: LatLon)`
  - `Orbits::views(&self, unix: f64) -> Vec<SatView>` where `SatView { norad_id: u32, name: String, az: f64, el: f64, range_km: f64 }` (all satellites with el > 0)
  - `Orbits::track(&self, norad_id: u32, from: f64, to: f64, step_s: f64) -> Vec<(f64 /*unix*/, f64 /*az*/, f64 /*el*/)>`
  - `Orbits::passes(&self, from: f64, horizon_s: f64) -> Vec<Pass>` where `Pass { norad_id, name, aos: f64, los: f64, max_el: f64, track: Vec<(f64, f64, f64)> }`; only passes above 25° that overlap `[from, from + horizon_s]`. Coarse pre-filter at a 30 s step, then a 5 s step for candidates.
- [ ] **Step 1:** Generate `reference_azel.json` once with a Python script (Skyfield, in a throwaway venv outside the repo). Use 5 satellites from the sample, at 3 instants, for site 25.997 N 97.156 W, altitude 0. Commit only the JSON and a comment naming the script's method.
- [ ] **Step 2: Write failing tests**
  - `parse_sample`: all records parse; the 6-digit ID is present.
  - `parse_skips_bad_record` (Review Focus 5): sample + one record with `"MEAN_MOTION": "x"` → skipped == 1, the others are kept.
  - `azel_matches_reference`: every reference az/el within 0.2°.
  - `passes_above_mask_only`: every `Pass.max_el ≥ 25`; every track point inside the window.
- [ ] **Step 3:** Run → FAIL. Implement: TEME → ECEF with GMST (`sgp4::iau_epoch_to_sidereal_time` or the equivalent), ECEF → ENU at the site, then `azel_from_enu`. Parse leniently: deserialize to `serde_json::Value` per record, then convert to `sgp4::Elements`, skipping failures.
- [ ] **Step 4:** Run → PASS. Benchmark one `views()` call over the full sample × 50 in a `#[ignore]` test, and record the time in the commit message.
- [ ] **Step 5:** Commit `feat: OMM parsing and SGP4 az/el`.

### Task 6: CelesTrak refresh policy and OSM loader

**Files:**
- Create: `src/orbit/fetch.rs`, `src/osm.rs`, `tests/fixtures/osm/sample.osm` (a small bbox extract, ≤ 200 KB)

**Interfaces:**
- Produces:
  - `orbit::fetch::RefreshPolicy { last_attempt: Option<f64> }`, `fn may_request(&self, now: f64) -> bool` (true only if no attempt in the last 7200 s), `fn record_attempt(&mut self, now: f64)`, persisted in `cache_dir/celestrak.json`
  - `orbit::fetch::Outcome { NewData(String), NotUpdated, Failed(String) }`, `fn classify(status: u16, body: &str) -> Outcome` (403 + body containing "not updated" → `NotUpdated`)
  - `orbit::fetch::load_or_refresh(cache_dir: &Path, now: f64, http: &dyn Http) -> (Option<String> /*json*/, Option<f64> /*data age s*/)`
  - `osm::Way { kind: WayKind, tier: u8, name: Option<String>, pts: Vec<(f64, f64)> /*local metres*/ }`, `WayKind { Road, Building, Rail }`, tiers as in spike `tier()`
  - `osm::load(cache_dir: &Path, site: LatLon, http: &dyn Http) -> Result<Vec<Way>, String>`. The bbox is ±0.0064° lat and ±0.0085° lon around the site. Cache file `osm_<lat:.4>_<lon:.4>.xml`. URL `https://api.openstreetmap.org/api/0.6/map?bbox=…`.
  - `trait Http { fn get(&self, url: &str) -> Result<(u16, String), String>; }`, with a reqwest implementation that sends `User-Agent: strlnk/<version>`
- [ ] **Step 1: Write failing tests** (all with a fake `Http` that counts calls)
  - `policy_one_request_per_two_hours`: `may_request` at t=0 → true. After `record_attempt(0)`: false at 7199, true at 7200.
  - `classify_403_not_updated`: `classify(403, "...not updated since your last successful download...") == NotUpdated`.
  - `refresh_failure_still_waits`: a failed request records the attempt, so the next call within 2 h makes 0 HTTP calls.
  - `cache_used_when_offline`: an existing cache + `may_request == false` → returns the cache, 0 calls, and the age.
  - `osm_cache_hit_no_fetch`: second `load` for the same site → 0 HTTP calls.
  - `osm_parse_sample`: the sample yields > 0 roads and > 0 buildings; named primary roads keep their names.
- [ ] **Step 2:** Run → FAIL. Implement. Use `directories::ProjectDirs::from("", "", "strlnk")` for the cache dir.
- [ ] **Step 3:** Run → PASS. Commit `feat: CelesTrak refresh policy and OSM loader`.

### Task 7: Estimator

**Files:**
- Create: `src/estimate.rs`

**Interfaces:**
- Consumes: `SatView`, `Orbits::track`, `ObstructionMap`, `obsmap::{cell_azel, lit_near}`, `Telemetry` (boresight, tilt), `geo::LatLon`.
- Produces:
  - `estimate::Inputs<'a> { views: &'a [SatView], map: Option<&'a ObstructionMap>, new_cells: &'a [(usize, usize, f64 /*unix*/)], boresight: (f64, f64), tilt_deg: f64, site: LatLon, orbits: &'a Orbits, slot: i64 }`
  - `estimate::Estimate { best: u32, confidence: f64 /*0..1*/, runners_up: Vec<u32> /*≤3*/ }`
  - `estimate::estimate(i: &Inputs) -> Option<Estimate>`
  - `estimate::geo_arc_distance(site: LatLon, az: f64, el: f64) -> f64` (degrees from the visible geostationary arc; sample the arc at 1° longitude steps)
- Score per candidate (el ≥ 25), weights are the builder's call:
  - `+ lit_near(map, az, el, 2)`
  - `− angular distance to boresight / 90`
  - `− penalty if geo_arc_distance < 10°`
  - `+ large boost` if any new cell in this slot lies within 3° of the candidate's track at that cell's timestamp
- Confidence = `((s1 − s2) / max(|s1|, 1e-6)).clamp(0, 1)`; with one candidate → 1.0.
- [ ] **Step 1: Write failing tests**
  - `no_candidates_returns_none` (Review Focus 2): views all below 25° → `None`; empty views → `None`.
  - `lit_area_wins`: two otherwise equal candidates; the one on lit cells is `best`.
  - `geo_arc_penalised`: a candidate due south at 40° el loses to an equal one due north.
  - `new_cell_boost_dominates`: a new cell on candidate B's track makes B best even when A has a better lit score.
  - `confidence_low_when_close`: two near-equal scores → confidence < 0.2; one candidate → 1.0.
  - `runners_up_max_three_sorted`: 6 candidates → 3 runner-ups, best excluded, in descending score order.
- [ ] **Step 2:** Run → FAIL. Implement. Run → PASS. Commit `feat: serving-satellite estimator`.

### Task 8: App state, slots, events

**Files:**
- Create: `src/state.rs`

**Interfaces:**
- Consumes: `DishEvent`, `Telemetry`, `ObstructionMap`, `Orbits`, `estimate`, `geo::slot_index`.
- Produces:
  - `state::AppState::new(site: LatLon, ways: Vec<osm::Way>, orbits: Option<Orbits>, orbit_age_s: Option<f64>)`
  - `AppState::on_dish(&mut self, ev: DishEvent)`
  - `AppState::tick(&mut self, unix: f64)`: refreshes views every tick, passes every 30 s, and the estimate once per new slot
  - Read fields for the UI: `link: LinkState`, `telemetry: Option<Telemetry>`, `ping_hist: VecDeque<u64>`, `down_hist: VecDeque<u64>` (240 samples), `views: Vec<SatView>`, `passes: Vec<Pass>`, `estimate: Option<Estimate>`, `events: VecDeque<String>` (40 max, newest first, `HH:MM:SS` UTC prefix), `half_m: f64` (default 420, zoom ×0.8 / ×1.25, range 80..720), `orbit_age_s`
- Events: `AOS <name> AZ<az:03>`, `LOS <name>`, `EST <old> > <new> (<conf>%)`, link state changes, `TLE refreshed` / `TLE cache <age>`.
- [ ] **Step 1: Write failing tests**
  - `estimate_runs_once_per_slot`: ticks at unix 12.0, 20.0, 26.9 → one estimate; 27.0 → second.
  - `new_cells_collected_per_slot`: two maps with a `-1 → 1` transition inside the slot are passed to the estimator, then cleared on the next slot.
  - `aos_los_events`: a view crossing 25° up and down creates one `AOS` and one `LOS`.
  - `link_events`: `Link(NoDish)` then `Link(Connected)` → two events, and `telemetry` is cleared on `NoDish`.
- [ ] **Step 2:** Run → FAIL. Implement. Run → PASS. Commit `feat: app state and slot logic`.

### Task 9: Text UI (panels, timeline, CRT, braille map)

**Files:**
- Create: `src/ui/mod.rs`, `src/ui/theme.rs`, `src/ui/crt.rs`, `src/ui/panels.rs`, `src/ui/timeline.rs`, `src/ui/map_braille.rs`
- Port from: `spikes/demo/src/main.rs` (`GREEN`, `crt`, `header`, `footer`, `tel_lines`, `spark`, `pass_timeline`, `render_boot`, `map_canvas`, `square_bounds`, `CELL_ASPECT`)

**Interfaces:**
- Consumes: `AppState`.
- Produces:
  - `ui::render(f: &mut Frame, s: &AppState, ui: &UiState) -> Option<Rect>` (returns the inner map rect)
  - `ui::UiState { gfx: bool, since_start: f64, rng: u64 }`
- Layout: as spike `render_a`. The telemetry panel grows to fit `ALT …`, the `EST` confidence, and the data age.
- [ ] **Step 1: Write failing snapshot tests** with `TestBackend` at 180×50:
  - `snapshot_connected`: contains `CONNECTED`, `EST`, `ALT `, `PASS TIMELINE`, `© OpenStreetMap contributors`.
  - `snapshot_no_dish`: contains `NO DISH`; telemetry values show `—`; the timeline still has rows.
  - `snapshot_searching`: `estimate = None` → `SEARCHING`.
  - `snapshot_no_orbit_data`: `orbits = None` → map and telemetry render; the satellite panels show `no orbit data`.
  - `snapshot_no_osm`: `ways` empty (OSM failed, no cache) → the map panel renders the sky overlay; no panic.
  - `snapshot_stale_orbit_age`: `orbit_age_s = 4 days` → the header shows `TLE 4d`.
  - `snapshot_small_terminal`: 80×20 → one line naming the minimum size `160×45`.
  - `timeline_bands`: elevations 30, 50, 60, 80 → `░`, `▒`, `▓`, `█`.
- [ ] **Step 2:** Run → FAIL. Port and adapt. Run → PASS. Commit `feat: text UI and braille map`.

### Task 10: Image map, main loop, demo mode

**Files:**
- Create: `src/ui/map_gfx.rs` (port `MapGfx` from `spikes/demo/src/gfx.rs` minus the encoder)
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `kitty::Presenter`, `AppState`, `ui::render`, `DishSource` implementations, `orbit::fetch::load_or_refresh`, `osm::load`.
- Produces: `map_gfx::MapGfx::render(&mut self, s: &AppState, cols: u16, rows: u16, cell: (f64, f64)) -> &tiny_skia::Pixmap`; `--png <dir>` hidden flag that writes `map.png`.
- Beam: glow stroke alpha = `235 · (0.25 + 0.75 · confidence)`.
- Main loop: start the dish thread (`GrpcDish`, or `FakeDish` with `--demo`), load OSM and orbits (`--demo` uses `tests/fixtures/orbit/starlink_sample.json` and `tests/fixtures/osm/sample.osm` through `include_str!`), install the panic hook, render text at 30 fps, call `Presenter::show` at most every 100 ms, and call `Presenter::clear` on exit. Keys: `q`/`Esc` quit, `+`/`-` zoom.
- [ ] **Step 1: Write failing tests**
  - `beam_alpha_follows_confidence`: confidence 0 → alpha 58; confidence 1 → 235.
  - `render_png_nonblank`: `MapGfx::render` on the demo state → the pixmap has > 1% pixels brighter than the background.
  - `resize_triggers_clear` (Review Focus 4): two render passes with different map rects → presenter output contains `DELETE_ALL` before the second image.
- [ ] **Step 2:** Run → FAIL. Implement. Run → PASS.
- [ ] **Step 3:** Run `cargo run --release -- --demo --png /tmp/strlnk` and open `map.png`. Expected: streets, teal trajectories, beam, dots, dish circle.
- [ ] **Step 4:** Ask the owner to run `cargo run --release -- --lat 25.997 --lon -97.156` in Ghostty and confirm the checklist: no flicker, labels over the map, no stray characters on key presses, nothing left after `q`, live ping matches the Starlink app.
- [ ] **Step 5:** Commit `feat: image map, main loop, demo mode`.

### Task 11: README and spike removal

**Files:**
- Create: `README.md`
- Delete: `spikes/demo/` (only after the owner confirms in Task 10 Step 4 that the look matches)

- [ ] **Step 1:** Write the README: usage, flags, Ghostty requirement and `--braille` fallback, read-only guarantee, data sources and attribution (OSM ODbL, CelesTrak), cache location, estimate limits.
- [ ] **Step 2:** Delete `spikes/demo/`. Run `cargo build --release && cargo test && cargo clippy -- -D warnings` → all clean.
- [ ] **Step 3:** Commit `docs: README; remove look-and-feel spike`.
