# Changelog

All notable changes to this repo are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versioning follows
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.3.1] - 2026-12-12

### Fixed

- `GetAllPropertyConfig` sends one configuration per property with all its mapped areas.
  A property mapped to several areas was sent as several configurations with one area each,
  and AAOS kept only one of them, so the other areas could not be read or written.
  Its property-level access is `READ` when any area is read-only, as AOSP requires.
- A mapping whose rows for one property disagree on `type`, `change_mode`, sample rates or
  `config_array` is refused at startup. AAOS holds these once per property.

## [0.3.0] - 2026-12-08

### Changed

- **Breaking:** use `KUKSA_ANDROID_VHAL_*` environment variables throughout the server, tests and scripts. Existing
  deployments must update their configuration when upgrading. The container listens on
  loopback by default; set `KUKSA_ANDROID_VHAL_LISTEN` to the address AAOS dials.
- Mark Databroker and TLS/JWT integration tests as ignored unless explicitly selected, so a
  normal test run cannot report a skipped live test as passed.

### Fixed

- Refuse non-regular token paths, including FIFOs, and bound runtime shutdown when blocking work remains.
- Include token-file reads within the two-second Databroker call deadline.
- Give each SetValues request its own outcome, bound the time for starting writes,
  and share the limit of 16 concurrent actuation requests across calls.
- Replay unavailable properties to streams opened during an outage; return TRY_AGAIN
  for a conflicting read with the same source timestamp as a streamed value.
- Send stream and read timestamps from the bridge host clock instead of the Databroker source
  time, so quiet signals can recover after a bridge restart following a broker disconnect.
- Repeat unavailable reports for continuous properties during a broker outage, including startup.
- Give changed streamed values a newer timestamp when their Databroker source time is unchanged.
- Return `TRY_AGAIN` for a read older than an already streamed value.
- The local Databroker helper refuses to reuse an existing container and only removes a
  container bearing its test label. Start-failure cleanup is limited to the container it created.

## [0.2.0] - 2026-12-06

### Added

- Forward supported writable Vehicle HAL properties to Databroker actuation; provide an example
  mapping and simulated provider test for the driver's HVAC temperature setpoint.
- Support TLS with public or configured private CAs and JWT token files for the Databroker
  connection. Document token rotation and provide a secure connection example.
- Document an AAOS 26Q2 Cuttlefish HVAC write received by a simulated provider and read back
  through CarService with Databroker 0.7.2.
- Add an AOSP VehicleServer contract check, CLI JSON readiness event, shell completions, manual
  page, and native x86-64 and ARM64 release archive validation.

### Changed

- CLI diagnostics go to stderr; invalid usage exits with code 2 and server or host errors with
  code 3. The JSON event reports listener readiness, not Databroker connectivity.
- Test compatibility with Databroker 0.7.2; the existing 0.7.1 read-path CI check is retained.

### Fixed

- A missing VSS path no longer prevents valid configured paths from streaming.
- Texts call vxvhal a Vehicle HAL server and a Kuksa consumer, no longer an "Eclipse Kuksa provider", and drop the
  comparison with a production car. The README lists the security, subscription and sample-rate limits and which
  properties AAOS has read.
- README: AOSP ships `GRPCVehicleHardware` since the `android14-release` branch, not since Android 16; vxvhal is
  built and tested against `android17-release`.

## [0.1.1] - 2026-11-08

### Fixed

- vxvhal stops on SIGTERM. As a container's entrypoint it runs as PID 1, which gets no default action for
  SIGTERM, so a container stop waited out the runtime's timeout and then killed it. It now stops accepting
  calls and exits after at most 2 s, without waiting for CarService's property stream, which stays open for as
  long as the guest runs.

## [0.1.0] - 2026-11-08

First release: the read path from a Kuksa databroker to an AAOS 26Q2 guest's Vehicle HAL.

### Added

- A `VehicleServer` for AAOS's `GRPCVehicleHardware`, backed by a Kuksa databroker (`kuksa.val.v2`):
  property configs, `GetValues`, the property value stream, subscription bookkeeping and a health check.
  Read-only: `SetValues` answers `ACCESS_DENIED`.
- A YAML mapping of VSS path to AAOS property ID, area and unit conversion, with three properties
  (`PERF_VEHICLE_SPEED`, `ENGINE_RPM`, `PERF_ODOMETER`).
- An integration test against the Kuksa databroker 0.7.1 image that vxparts pins.
- `scripts/cuttlefish-vhal-proxy.sh`, a drop-in for Cuttlefish's host `vhal_proxy_server`, and
  `docs/aaos-cuttlefish.md`: AAOS 26Q2 on Cuttlefish read `PERF_VEHICLE_SPEED` and `ENGINE_RPM` from Kuksa
  through vxvhal, on request and over the property stream into CarService.
- Enum properties: a mapping row may give `values` (VSS value to AAOS value) and a `config_array`. The
  default mapping adds `GEAR_SELECTION` from `Vehicle.Powertrain.Transmission.SelectedGear` (neutral,
  reverse, park, drive), which AAOS's EVS app needs to start.
- Vendored, pinned interfaces: AOSP `android17-release` (AAOS 26Q2) and `kuksa-proto` from databroker 0.7.1.
- `Containerfile`: vxvhal as a container payload, a static musl binary on `scratch` with the default
  mapping, listening on `:9300` and reading the databroker at `127.0.0.1:55555`; the image the vxparts part
  `svc/signal/app/vxvhal` publishes.

[Unreleased]: https://github.com/vxedge/vxvhal/compare/v0.3.1...HEAD
[0.3.1]: https://github.com/vxedge/vxvhal/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/vxedge/vxvhal/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/vxedge/vxvhal/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/vxedge/vxvhal/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/vxedge/vxvhal/releases/tag/v0.1.0
