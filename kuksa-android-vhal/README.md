# KUKSA Android VHAL bridge

A server for Android Automotive's gRPC Vehicle HAL, backed by
[COVESA VSS](https://github.com/COVESA/vehicle_signal_specification) signals in an
[Eclipse KUKSA](https://github.com/eclipse-kuksa) Databroker. It reads VSS signals and forwards
supported writable properties as actuation requests. A separate provider serves the actuator and
publishes its current value.

This component is based on the vxvhal
[v0.3.1 release](https://github.com/vxedge/vxvhal/releases/tag/v0.3.1), commit
[`462adb05a1b736b3b4e25b9efecc8c76975eb48d`](https://github.com/vxedge/vxvhal/commit/462adb05a1b736b3b4e25b9efecc8c76975eb48d).
The current Rust crate and executable retain the upstream name `vxvhal`. This is a
prototype, not a production-ready Vehicle HAL. See `NOTICE` and
`proto/PROVENANCE.md` for attribution and vendored interface pins.

### Maintaining the snapshot

Changes to the upstream vxvhal project should be reviewed against this recorded
baseline and selectively applied here, preserving KUKSA-specific documentation,
headers, and configuration. Record the upstream commit for each update and rerun
the component and incubation checks; the two repositories do not sync automatically.

```
AAOS guest                         vxvhal                          Kuksa databroker
CarService -> DefaultVehicleHal    VehicleServer (gRPC)            kuksa.val.v2
           -> GRPCVehicleHardware ─────────────────> mapping ─────> VSS signals <── zone ECUs, CAN, ...
```

AOSP ships `GRPCVehicleHardware` (since the `android14-release` branch), a Vehicle HAL that forwards every
call to a `VehicleServer` on another machine or VM. vxvhal is that server, built and tested against
`android17-release`. It reads values from a Kuksa databroker, converts each one
through a mapping table (VSS path to AAOS property ID, area and unit), and streams updates as the databroker
sends them.

## Status

| Call | Behavior |
|---|---|
| `GetAllPropertyConfig` | One configuration per mapped property, listing all its mapped areas with their access and range. Rows for the same property must share `type`, `change_mode`, sample rates and `config_array` |
| `GetValues` | Reads the databroker now and converts; `NOT_AVAILABLE` until the signal has a value, `TRY_AGAIN` if a newer value was already streamed |
| `StartPropertyValuesStream` | Converts databroker updates, with timestamps that only move forward; a slow reader may miss updates |
| `Subscribe`, `Unsubscribe`, `UpdateSampleRate` | Accepted and recorded; updates are pushed as they arrive, the rate is not enforced |
| `CheckHealth` | `OK` when the databroker answers |
| `SetValues` | Forwards writable mappings through Databroker `Actuate`; read-only mappings return `ACCESS_DENIED`. Within a batch, writes to the same VSS signal are sent in order and independent signals run concurrently, up to 16 writes in flight across all calls. |
| Supported-value calls | Not used: no mapped property declares supported-value info |

The default mapping (`mappings/default.yaml`) carries five properties: `PERF_VEHICLE_SPEED` from
`Vehicle.Speed` (km/h to m/s), `ENGINE_RPM` from `Vehicle.Powertrain.CombustionEngine.Speed`, and
`PERF_ODOMETER` from `Vehicle.TraveledDistance`, and `GEAR_SELECTION` from
`Vehicle.Powertrain.Transmission.SelectedGear`, an enum mapped through the row's `values` table, and
`HVAC_TEMPERATURE_SET` from the driver's VSS HVAC temperature actuator.

Actuation development targets Databroker 0.7.2. The default mapping includes a single-seat HVAC temperature demo with a 16–28 °C range and 1 °C steps. The range and seat coverage describe the demo and must be adapted to the vehicle. Requests outside the configured range return `INVALID_ARG`; in-range requests are rounded to the configured step. A writable mapping uses `access: read_write` and must
refer to a VSS actuator served by a provider. For numeric mappings, the write uses
`(AAOS value - offset) / scale`. Enum mappings reverse the `values` table, which must be
one-to-one. Set `write_type` when the actuator's scalar type differs from the AAOS type.
The `type` and `write_type` fields accept `float`, `int32`, or `int64` for their respective type settings.

`SetValues` reports whether Databroker accepted the request. When no provider serves the
actuator, it returns `NOT_AVAILABLE`. The property stream reflects values the provider
publishes. Each request gets its own result:

| Status | Meaning |
|---|---|
| `OK` | Databroker accepted the request; the actuator may not have applied it yet |
| `TRY_AGAIN` | Not sent, because the call's 10 s budget was spent; safe to retry |
| `INTERNAL_ERROR` | Outcome unknown, for example a broker timeout: the write may have been applied |
| `INVALID_ARG`, `ACCESS_DENIED` | Rejected by vxvhal or Databroker |
| `NOT_AVAILABLE` | No provider serves the actuator, or the broker could not be reached; after a transport failure the write may have reached the broker |

A call starts no new write after 10 s, so it ends well before AAOS's 30 s request timeout, after
which CarService would retry a write that may still be in flight. Confirm the outcome from the
property stream.

## Limits

- The VehicleServer listener has no TLS or authentication and defaults to `127.0.0.1:9300`,
  in the container image too. Expose it only on an isolated network. Any client that can reach it can request writes using
  the bridge’s Databroker permissions, including those granted by an actuation-capable token.
- The pinned AOSP gRPC proxy translates server timestamps to guest elapsed time and uses
  them to reject out-of-order updates; it keeps that state when vxvhal restarts. The bridge
  rejects older Databroker timestamps per property and area, and sends timestamps from its own
  host clock that only move forward within one run. After a restart they continue from the
  host clock, which avoids the proxy dropping values as outdated as long as that clock has not
  moved backwards. A broker whose clock moves backwards can have updates rejected until it
  catches up, and a host clock set backwards across a vxvhal restart can have values dropped
  by the proxy until it catches up. A quiet signal can still be stale, and direct clients must
  not interpret these server timestamps as Android elapsed time or as the Databroker source
  time. Production use needs a guest-aware freshness strategy.
- Broker request deadlines and HTTP/2 keepalive bound some failures. While the Databroker
  subscription is down, including when vxvhal starts without a reachable broker, every mapped
  property is reported unavailable once, and a property stream that opens during the outage
  first receives every property still unavailable. Continuous properties are reported again
  after each failed retry, at least a second apart (the retry delay plus the time the attempt
  takes), because CarService drops a continuous event that arrives within about 0.95 of the
  subscribed period after the previous one; each continuous subscriber receives these repeated
  events. An otherwise healthy but silent signal has no freshness timeout.
- On the stream, a changed value that carries the same Databroker source time as the previous
  one is sent with a newer timestamp. A `GetValues` read never moves the timestamp that way:
  a read that differs from the value already sent with the same source time returns
  `TRY_AGAIN`.
- A slow property-stream reader can fall behind the bounded broadcast buffer. Missed updates
  are skipped and logged; the stream does not replay them.
- At most 16 actuation requests are in flight across all `SetValues` calls. Separate calls are
  not serialized against each other, including writes to the same signal. A broker timeout or a
  failed write task does not establish whether an actuator received or executed a command; it
  returns `INTERNAL_ERROR`. A transport failure returns `NOT_AVAILABLE` even when the request
  may already have reached the broker. When AAOS cancels a call, no further writes start and
  writes in flight are abandoned with an unknown outcome.
- Missing VSS paths are logged and omitted from the subscription. Reads of those properties
  return `NOT_AVAILABLE`, and available properties continue streaming. Paths are checked again
  whenever vxvhal resubscribes.
- Sample rates are not enforced, including for the three properties declared continuous.
- Non-finite or out-of-range values, and 64-bit integers too large for exact floating-point
  conversion, are rejected. A previously reported value may remain available.

## What it is not

- Not a vendor Vehicle HAL, and not tested with CTS or VTS.
- Run against one AAOS guest so far: Cuttlefish with AAOS 26Q2 (Android 17, API 37). Speed and
  engine speed reached CarService on request, and speed over the property stream (`docs/aaos-cuttlefish.md`). Gear
  was read on request in the
  [vehicle gate](https://github.com/vxedge/vxperiments/tree/main/results/aaos-gate-2026-11-08). The odometer has not
  been read in AAOS. Nothing was timed.
- The live integration test passed against Databroker 0.7.1 and 0.7.2 with VSS 6.0.
  The local test helper defaults to 0.7.2, pinned by image digest. The upstream vxvhal CI tests both releases.
- The mapping is hand-written. COVESA's AASIG binding and its `vspec2aaproperties` generator are the source of
  the pairs, but COVESA describes that mapping as needing an update, and it is one-way.

The [OEM integration validation gate](docs/oem-validation.md) describes the evidence
an integrator should collect before an OEM deployment.

## Quickstart

From the `kuksa-android-vhal` directory, install Rust through rustup, `protoc`,
and Podman or Docker. The pinned Rust toolchain is selected automatically there. The quickstart
uses Databroker 0.7.2 and its VSS model in the published image.

The helper uses Podman by default. To use Docker, export
`KUKSA_ANDROID_VHAL_TEST_CONTAINER_ENGINE=docker` before starting and stopping the helper.

First confirm that the container name `vxvhal-test-databroker` is available.
From the `kuksa-android-vhal` directory, start a broker on loopback port 55556 and run both
examples:

```bash
(
  set -e
  export KUKSA_ANDROID_VHAL_TEST_DATABROKER_IMAGE=ghcr.io/eclipse-kuksa/kuksa-databroker@sha256:27a134f15e3caf79156c72434123babb26e9b80bd5423434c85061d074f74658
  endpoint=$(scripts/databroker.sh)
  trap 'scripts/databroker.sh stop' EXIT
  KUKSA_ANDROID_VHAL_TEST_DATABROKER="$endpoint" cargo test --locked --test databroker -- --ignored --nocapture
)
```

All four integration tests should pass. If port 55556 is in use, set
`KUKSA_ANDROID_VHAL_TEST_PORT` before starting the broker. The block removes the test
container when it exits. The broker has authorization disabled for this local
test; the connection is bound to loopback.

- [Read vehicle speed](examples/read-speed/README.md) checks conversion from
  72 km/h to 20 m/s and a later stream update.
- [Write HVAC temperature](examples/write-hvac/README.md) uses a stub provider
  and checks the actuation and return update.
- [Connect to a secured Databroker](examples/secure-databroker/README.md)
  shows TLS and JWT configuration and the local authentication test.
- [AAOS Cuttlefish](docs/aaos-cuttlefish.md) records reads and a simulated HVAC write
  and readback through CarService.

`mappings/` holds the VSS-to-AAOS configuration used by the server.
`examples/` documents scenarios using that configuration. `tests/`
contains the executable checks invoked by the examples.

## Run the server

With a Databroker on the host at port 55555:

```bash
cargo run --locked --release -- --databroker http://127.0.0.1:55555 --mapping mappings/default.yaml --listen 127.0.0.1:9300
```

For an AAOS guest, bind to an address the guest can reach. The
[Cuttlefish walkthrough](docs/aaos-cuttlefish.md) covers the proxy setup.

`vxvhal --help` lists options and defaults; `vxvhal --version` prints the version.
Use `KUKSA_ANDROID_VHAL_*` environment variables for configuration. Command-line
flags take precedence over environment variables and built-in defaults.
With `--json`, the server emits one JSON object on stdout after its listener is
bound, for example `{"event":"listening","listen":"127.0.0.1:9300"}`. This
reports listener readiness, not Databroker connectivity. Diagnostics go to stderr.
Exit codes are 0 for success, 2 for invalid command-line usage, and 3 for a
server or host failure. Code 1 is reserved for a failed check; the server has no
check command.

Generate shell completions with `vxvhal completions bash` (also `elvish`,
`fish`, `powershell`, and `zsh`) and the roff manual with `vxvhal man`. Upstream vxvhal release
archives include these files, the default mapping, license, and notice. From this
component directory, `bash scripts/package-release.sh BINARY TARGET OUTPUT_DIR`
builds the same archive from an already-built executable.

### Build the container payload

On Linux x86-64, install the `x86_64-unknown-linux-musl` Rust target, `protoc`,
and a musl C compiler, then run:

```bash
rustup target add x86_64-unknown-linux-musl
CC_x86_64_unknown_linux_musl=musl-gcc cargo build --locked --release --target x86_64-unknown-linux-musl --target-dir target
podman build --tag vxvhal --file Containerfile .
```

On a Linux ARM64 host, use `aarch64-unknown-linux-musl` as the Rust target and pass
`--build-arg TARGET=aarch64-unknown-linux-musl` to `podman build`. Upstream vxvhal CI
builds and smoke-tests each architecture on its matching host; it does not publish an image manifest.

The container includes the default mapping and listens on loopback inside its network
namespace. Set `KUKSA_ANDROID_VHAL_LISTEN=0.0.0.0:9300` explicitly when a guest must
reach it, and restrict access to that network. Its Databroker URL defaults to
`http://127.0.0.1:55555` inside the container's network namespace. Share a
network namespace with the broker or set `KUKSA_ANDROID_VHAL_DATABROKER` to a reachable URL.
The container runs as UID and GID 65532. Any mounted mapping, CA certificate, or token file
must be readable by that identity; protect token files from other users as appropriate.
The token file must be a regular file (a symlink to one is fine): vxvhal refuses a FIFO or
device, whose read could block without end.

### Connect to a TLS-enabled Databroker

Use an HTTPS URL whose hostname or IP matches the broker certificate. For a private
CA, pass its PEM certificate. For a publicly trusted broker, the client uses the
bundled WebPKI roots when no CA file is supplied.

```bash
cargo run --locked --release -- \
  --databroker https://broker.example.com:55555 \
  --databroker-ca /path/to/ca.pem \
  --databroker-token-file /path/to/read.token
```

Give the JWT read access to the mapped VSS signals and actuation permission only when writes
are needed. The local TLS/JWT integration test covers authenticated reads, streams, and simulated
actuation, including rejection when the token lacks actuation permission. Use a file readable by the
vxvhal process and rotate it by atomically replacing it. Each new Databroker RPC
reads the current file. A running subscription uses the credentials from when it
opened and picks up the new token when it reconnects. TLS and the token apply to
the Databroker connection. See [Limits](#limits) for the AAOS-facing listener.

## Test

```
cargo test                                   # unit tests; live broker tests are ignored
export KUKSA_ANDROID_VHAL_TEST_DATABROKER=$(scripts/databroker.sh)
cargo test --test databroker -- --ignored    # against the pinned KUKSA Databroker 0.7.2
scripts/databroker.sh stop
```

The integration tests cover the speed read and stream, a missing mapping, and
the HVAC actuator and provider round trip. See [Quickstart](#quickstart) for
Databroker 0.7.2.

To test TLS and JWT against a native Databroker 0.7.2 release binary and its
release-matched VSS file, run the following with OpenSSL and Python 3 available:

```bash
scripts/test-databroker-auth.sh /path/to/databroker /path/to/vss_release_6.0.json
```

The script generates disposable credentials, starts the broker on a temporary
loopback port, and cleans up the broker and credentials after the test.

## Interfaces

Both APIs are vendored and pinned (`proto/PROVENANCE.md`): AOSP's `VehicleServer.proto` and Vehicle
HAL types from `android17-release` (AAOS 26Q2, API level 37), and Kuksa's `kuksa.val.v2` from the shared proto pin used by Databroker 0.7.1 and 0.7.2. AOSP files retain their original notices, with SPDX comments and normalized final newlines.

## Licence

Apache-2.0. See `LICENSE` and `NOTICE`.
