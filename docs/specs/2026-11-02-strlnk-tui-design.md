> **What is this file.** Design spec for strlnk-tui.
> **Audience:** implementer and future maintainers.
> **Owner:** marcello.barile.
> **Companion files:** the implementation plan in `docs/plans/`. The approved look-and-feel spike in `spikes/demo/` (throwaway, simulated data).

# strlnk-tui

## Goal

`strlnk` is a terminal app that shows, in real time, the Starlink satellites that pass over the user's dish, and the dish's live link telemetry. It renders a street-level map around the dish with a sky overlay: satellites above the dish, their trajectories, and a beam to the satellite that most likely serves the dish. The look is retro sci-fi, like a green phosphor CRT. The owner wants a live, good-looking monitor for their own dish; it is a personal tool, not a product.

The look and the layout are fixed by the spike in `spikes/demo/` (demo A, "Mission Control"). The real tool replaces the simulated data with real data.

## Scope (locked)

Decisions made by the owner:

1. **Language and UI:** Rust with `ratatui` (owner asked for the most performant option).
2. **One view only:** demo A, "Mission Control", green phosphor. The radar scope view (demo B) is dropped.
3. **Map rendering:** a raster image drawn with `tiny-skia` and sent with the Kitty graphics protocol. Target terminal: Ghostty (the owner uses it for this tool; the default terminal on the machine is macOS Terminal, which has no graphics support).
4. **Map style:** line art from OpenStreetMap vector data (roads, buildings, rail). No raster map tiles.
5. **Dish position:** the user gives latitude and longitude at startup.
6. **Telemetry source:** only the local dish gRPC API.
7. **Serving satellite:** estimated, read-only. The tool never clears the dish obstruction map and never sends any write request to the dish. The owner refused the risk of clearing.
8. **Satellite markers:** every satellite is one small dot. The serving satellite has the same shape in a more vivid color. No rings, crosses, or other compound glyphs.
9. **Dish marker:** a small circle at the exact dish position.
10. **Trajectories:** subtle, in a hue different from the streets (teal over green), so they do not mix with the street lines.
11. **Pass timeline** replaces the regional map that the spike had first; the regional map was unreadable at panel size.
12. **Estimate on the map:** the beam's brightness follows the estimator confidence. Low confidence gives a faint beam; high confidence gives the spike's full glow. The header keeps the `EST` marker.
13. **Runner-up candidates:** one line in the telemetry panel, for example `ALT SL-1234 · SL-5678`. They get no special marker on the map.

## Non-goals

- Clearing the obstruction map, or a `--match` mode that clears it. A possible later addition, out of this scope.
- Any write request to the dish (reboot, stow, settings).
- Support for more than one dish.
- A mobile or moving dish (the position is fixed for one run).
- Map tiles, satellite imagery, or 3D terrain.
- Packaging for distribution (Homebrew, crates.io).

## Anti-goals

The tool fails even if it works technically when:

- It changes anything on the dish, or in the Starlink app's data.
- It shows the estimated serving satellite as certain. The estimate must always look like an estimate.
- Trajectories, beam, or markers mix with the street lines, or break into separate pieces (the problems that the spike iterations removed).
- It gets the user's IP blocked by CelesTrak or Overpass because of too many requests.

## Constraints and verified facts

### Dish API (verified on the owner's dish, firmware `2026.10.09.mr88722.2`, hardware `rev4_gopher_prod1`)

- Endpoint: `192.168.100.1:9200`, gRPC, no TLS, no auth. Service `SpaceX.API.Device.Device`, method `Handle`.
- The dish serves gRPC server reflection. The tool must load message types through reflection at startup (for example `tonic` + `prost-reflect`), not from frozen `.proto` files, because SpaceX changes the messages between firmware versions.
- `Request.get_status` returns `Response.dish_get_status`. Useful fields:
  - `pop_ping_latency_ms`, `downlink_throughput_bps`, `uplink_throughput_bps`
  - `obstruction_stats` (`time_obstructed`, `valid_s`, `patches_valid`, …)
  - `device_info.software_version`, `device_state.uptime_s`
  - `boresight_azimuth_deg`, `boresight_elevation_deg`, `alignment_stats.tilt_angle_deg`
  - `gps_stats` (`gps_valid`, `gps_sats`). **No position.**
- `Request.dish_get_obstruction_map` returns `Response.dish_get_obstruction_map`:
  - `num_rows` = `num_cols` = 123, `snr` is row-major, `min_elevation_deg` = 10, `max_theta_deg` = 80, `map_reference_frame` = `FRAME_EARTH`.
  - `FRAME_EARTH`: north up, zenith at the centre; the centre-to-edge distance is `max_theta_deg` from zenith.
  - Cell values: `-1` = no data; valid cells are in `0.0..=1.0`; in practice almost all valid cells are exactly `1.0` (4638 of 4646 on the owner's dish).
  - Read `num_rows`, `num_cols`, `max_theta_deg` and `map_reference_frame` at runtime. Do not hard-code them.
- Measured on the owner's dish, without clearing: in 180 s of reads every 0.5 s, only 1 cell changed (from `-1` to lit). Lit cells never changed value. After 3 days of uptime, 39% of the sky circle was lit.
- The tool sends only `get_status` and `dish_get_obstruction_map`. Enforce this in code with an allow-list, and test it.

### Orbit data

- Source: CelesTrak GP data, OMM JSON: `https://celestrak.org/NORAD/elements/gp.php?GROUP=STARLINK&FORMAT=json`. Do not use `FORMAT=tle`: since 2026-07-11 it leaves out satellites with catalog numbers of 100000 or more.
- CelesTrak updates the data every 2 h and allows one download per update. A repeat download returns HTTP 403 "not updated since your last successful download". 50 HTTP errors in 2 h get the IP firewalled.
- Rules: cache the data on disk; refresh at most every 2 h; treat that 403 as "no new data" and do not retry; start from the cache when it exists.
- Propagation: SGP4 (for example the `sgp4` crate) from OMM elements.

### Map data

- OpenStreetMap ways with `highway`, `building` or `railway` tags around the dish. The spike used a box of about 1.4 × 1.4 km.
- Overpass API was overloaded during the spike; the main OSM API `api/0.6/map?bbox=…` worked. Fetch once, cache on disk per position, and do not fetch again while the cache exists.
- Show the attribution "© OpenStreetMap contributors" on screen (ODbL).

### Starlink behaviour used by the estimate (empirical, not documented by SpaceX)

- The network reassigns satellites in 15-second slots. Papers and LEOViz place slot starts at seconds 12, 27, 42 and 57 of each minute. Unverified by SpaceX. Beam switches can also happen inside a slot.
- The minimum elevation for service is 25°.
- In the northern hemisphere, Starlink avoids beams near the geostationary arc (the southern sky).

### Terminal

- Kitty graphics protocol. Use only this subset:
  - direct transmission (`t=d`), RGBA (`f=32`), zlib (`o=z`), base64 chunks of at most 4096 bytes (`m=1`, last chunk `m=0`);
  - `q=2` on every command, so no replies reach stdin;
  - `C=1`, so the cursor does not move;
  - placement sized in cells (`c=`, `r=`);
  - `z=-1`, so ratatui text (labels) draws over the image.
- Double-buffer the image IDs: show the new image, then delete the old one.
- Delete all images (`a=d,d=A`) on resize, on exit, and in a panic hook.
- The spike implements and tests all of this in `spikes/demo/src/gfx.rs`. Measured: about 8 ms to render and encode one frame of about 1100 px width, about 480 KB per frame.

## Architecture

```
            ┌──────────────┐   gRPC (read-only)   ┌───────────┐
            │  dish task   │◀────────────────────▶│   dish    │
            └──────┬───────┘                      └───────────┘
   status 1 Hz,    │
   map 2 Hz        ▼
┌───────────┐   ┌──────────────────────────────┐   ┌──────────────┐
│ orbit task│──▶│           App state           │◀──│  map loader  │
│ OMM+SGP4  │   │ telemetry, sat positions,     │   │ OSM → cache  │
└───────────┘   │ estimate, event log           │   └──────────────┘
                └──────────────┬───────────────┘
                               ▼
                 ┌─────────────────────────────┐
                 │ UI loop (30 fps text,        │
                 │ 10 fps map image)            │
                 └─────────────────────────────┘
```

Components:

1. **CLI** — `strlnk --lat <deg> --lon <deg> [--dish <host:port>] [--braille] [--demo]`.
   - `--braille` forces the text-only map.
   - `--demo` runs with no network access, for development and screenshots. *(Builder call, settled by the designer.)* It replaces only the data sources: a fake dish source that produces synthetic status and obstruction maps, and a bundled OMM fixture file. The real orbit service, estimator and renderer run unchanged. The data sources therefore sit behind traits at the source boundary.
2. **Dish client** — reflection-based gRPC client. Polls `get_status` at 1 Hz and `dish_get_obstruction_map` at 2 Hz. Keeps the previous map to detect newly lit cells. Reports a link state: `CONNECTED`, `NO DISH`, or `API CHANGED` (when an expected field is missing).
3. **Orbit service** — loads OMM JSON from cache or CelesTrak according to the rules above. Propagates every satellite at each tick. Gives each satellite its azimuth, elevation and range for the dish position, and the future track for the trajectory and the timeline.
4. **Estimator** — runs every slot. Candidates: satellites above 25°. Scores each candidate with:
   - the lit area of the obstruction map at the candidate's sky position (where the dish has served from before);
   - the angular distance to the dish boresight;
   - a penalty near the geostationary arc;
   - a strong boost when a newly lit cell lies on the candidate's track in the current slot (near-certain match).

   Output: best candidate, confidence (score margin between the first and second candidate, not an accuracy figure), and up to 3 runner-up candidates.
5. **Map loader** — OSM fetch and cache, conversion to local metres around the dish (equirectangular projection is enough at this scale).
6. **Renderer** —
   - Map image (`tiny-skia`): a static layer (streets, buildings) cached per size and zoom level; dynamic layers (25° ring, trajectories, beam, satellites, dish); a CRT post-process (scanlines, vignette).
   - Text panels (ratatui): header, dish telemetry, ping and download sparklines, pass timeline, event log, footer.
   - Sky overlay geometry as in the spike: the dish is the zenith at the map centre; radius ∝ (90° − elevation).
   - Braille fallback for terminals without graphics.
7. **Pass timeline** — the next 6 minutes, one row per satellite above 25°, elevation bands `░ ▒ ▓ █` (25–40°, 40–55°, 55–70°, >70°), 15-second slot marks, the estimated serving satellite first.

Screen content (from the spike, demo A):

- Header: name, UTC time, link state, `EST` marker.
- Map panel: streets, 25° ring, satellites as dots, trajectories, beam to the estimated satellite (brightness follows confidence), dish circle, labels, scale, OSM attribution.
- Telemetry panel: state, estimated satellite with confidence, runner-up line (`ALT …`), az/el, range, next slot countdown, ping, drop rate, down, up, obstruction, visible count, uptime.
- Sparklines: ping and download.
- Pass timeline.
- Event log: rise and set of satellites, estimate changes, link state changes, data refreshes.

## Testing

- **Development access** *(designer's call)*: the development machine is on the dish LAN (`192.168.100.1:9200` was reachable during design). The first slice captures fixtures from the real dish: the reflection descriptor set (`FileDescriptorSet`) and raw response bytes for `get_status` and `dish_get_obstruction_map`. The capture tool may call only reflection and the two allowed requests. A read-only Python probe that does this is in the session scratchpad and is not part of the repo; rewrite it in Rust.
- **Dish client:** an allow-list test that fails when any request other than `get_status` or `dish_get_obstruction_map` can be built or sent. Decoding tests against recorded responses (capture fixtures from the owner's dish once).
- **Obstruction map geometry:** cell ↔ (azimuth, elevation) conversion, including `max_theta_deg` and frame handling, with known cells.
- **Orbit:** SGP4 propagation against a known OMM record and a reference position (for example from CelesTrak or Skyfield); az/el for the dish position.
- **CelesTrak policy:** a refresh scheduler test: no request inside 2 h; 403 "not updated" counts as success with no new data; no retry loop.
- **Estimator:** synthetic scenarios: one candidate on a lit area beats one on an empty area; the GEO penalty; a newly lit cell on a track gives the top score; the confidence drops when two scores are close.
- **Kitty encoder:** keep the spike's test (chunk size, `m` flags, required keys) and its mutation check.
- **Renderer:** snapshot of the text layout at a fixed size; PNG dump of the map image (`--png`) for manual review.
- No test may contact the real dish, CelesTrak, or OSM. Network tests use fixtures.

## Error handling

| Failure | Response |
|---|---|
| Dish unreachable | Header shows `NO DISH`; telemetry panels show `—`; satellites, trajectories and timeline keep working; retry with backoff (max 10 s). |
| gRPC message changed (field missing) | `API CHANGED` with the missing field in the event log; keep the fields that still decode. |
| Reflection fails | Exit with a clear error that names the dish address and firmware if known. |
| No OMM cache and CelesTrak unreachable | Show the map and telemetry; satellite panels show "no orbit data"; retry after 2 h. |
| OMM cache older than 3 days | Use it, and show the data age in the header. |
| OSM fetch fails and no cache | Show the map panel with the sky overlay only; retry on next start. |
| Terminal without Kitty graphics | Braille map (spike fallback). |
| Terminal too small | One-line message with the minimum size. |
| Panic | The panic hook deletes images and restores the terminal. |

## Deliverable

- A Rust binary crate `strlnk` at the repo root, replacing the spike (keep `spikes/demo/` until the real tool reaches the same look, then delete it).
- README with usage, flags, the Ghostty requirement, data sources and attribution.
- Caches under the user cache directory (for example `~/Library/Caches/strlnk` on macOS).

## Left to the builder

- Crate choices (gRPC reflection client, SGP4 crate, HTTP client, async runtime or threads).
- Estimator weights and the threshold for "newly lit".
- Exact colours (keep the spike's palette as the base).
- Polling rates within the limits above.

## Open risks

1. The estimate can be wrong in many slots, and its accuracy cannot be measured without clearing the map.
2. Slot timing and the 25° minimum are empirical. A firmware or network change can shift them.
3. The dish API changes between firmware versions; reflection reduces this risk but does not remove it.
4. Kitty-protocol behaviour was verified only in Ghostty.
