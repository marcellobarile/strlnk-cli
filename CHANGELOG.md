# Changelog

All notable changes to this project are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/).

## [1.0.0] - 2026-12-10

First public release.

### Added

- Terminal UI with a green-phosphor CRT look: street map around the dish,
  sky overlay with the Starlink satellites above it, pass timeline, event
  log, and live dish telemetry.
- Image map through the Kitty graphics protocol (Ghostty, Kitty, WezTerm),
  with a braille fallback for other terminals and `--braille`.
- Read-only dish client over the local gRPC API, with an allow-list of
  three requests enforced in code and tests.
- Serving-satellite estimate per 15 s scheduling slot, with alternates and
  a confidence margin.
- `LAST TEST` row from the Starlink router's last speed test, kept in the
  cache across restarts. `PEAK` rates on the download and upload graphs.
- `--demo` mode with bundled fixtures at the Starbase launch site, with no
  network access.
- `capture-fixtures` subcommand to save raw dish responses.
- `scripts/strlnk-term.sh` to open strlnk in Ghostty, Kitty or WezTerm
  with a temporary configuration.
- OSM and CelesTrak caching, with CelesTrak's 2-hour request limit.

[1.0.0]: https://github.com/marcellobarile/strlnk-cli/releases/tag/v1.0.0
