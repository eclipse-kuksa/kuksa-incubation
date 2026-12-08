# vxvhal with AAOS on Cuttlefish

Cuttlefish's auto guest already uses `GRPCVehicleHardware`: its Vehicle HAL dials a `VehicleServer` on the host,
`192.168.98.1:<port>` (port 9300 for the first instance), which `run_cvd` starts as the host binary
`vhal_proxy_server` when launched with `--enable_vhal_proxy_server=true`. Upstream, that server runs AOSP's
`FakeVehicleHardware`. `scripts/cuttlefish-vhal-proxy.sh` takes its place and runs vxvhal, so the guest reads
VSS signals from a Kuksa databroker. No Android image is rebuilt.

## Run, 2026-11-06

| Item | Value |
|---|---|
| AAOS | Cuttlefish `aosp_cf_x86_64_auto-userdebug`, build 16644040 from `aosp-android-latest-release`; in the guest: Android 17, API level 37 (AAOS 26Q2), `ro.build.id` `CP2A.260605.016` |
| Host tools | `cuttlefish-base` 1.57.13, the build's own host package |
| Launch | `launch_cvd --daemon --enable_vhal_proxy_server=true --start_webrtc=false --gpu_mode=guest_swiftshader --cpus=4 --memory_mb=6144` |
| vxvhal | 0.1.0 before its release, `mappings/default.yaml`, serving `192.168.98.1:9300` |
| Databroker | Kuksa 0.7.1, used for this historical run |

The guest's Vehicle HAL took its property configs from vxvhal: it refused subscriptions to properties vxvhal does
not map, such as `GEAR_SELECTION`. Values were published with the Kuksa CLI and read in the guest with
`cmd car_service get-property-value`:

| Published to Kuksa | Read in AAOS |
|---|---|
| `Vehicle.Speed` 72.0 | `PERF_VEHICLE_SPEED(0x11600207)` `AVAILABLE` 20.0 m/s |
| `Vehicle.Speed` 36.0 | `PERF_VEHICLE_SPEED(0x11600207)` `AVAILABLE` 10.0 m/s |
| `Vehicle.Powertrain.CombustionEngine.Speed` 2500 | `ENGINE_RPM(0x11600305)` `AVAILABLE` 2500.0 rpm |

### The property stream, second boot

CarService subscribed to `PERF_VEHICLE_SPEED` at 5 Hz (`dumpsys car_service --services CarPropertyService`).
Before any publish, its Vehicle HAL event log held no event. After `Vehicle.Speed` 54.0 and then 90.0 were
published to Kuksa, `dumpsys car_service --hal` showed `event count:2` with the last event
`PERF_VEHICLE_SPEED(0x11600207)` `AVAILABLE` 25.0 m/s: both updates reached CarService over the stream, not
through `GetValues`. This boot was launched from a fresh `cvd reset`, with the same build and flags.

### Limits of the 2026-11-06 run

- One host, one guest. `GetValues` and the property stream both reached CarService; `SetValues` is refused by
  design in 0.1.
- vxvhal serves the guest's Ethernet path only. The vsock address `run_cvd` also passes is logged and not served.
- The Cuttlefish network here is Cuttlefish's own bridge (`cvd-ebr`), not a vxedge slice.

## HVAC write, 2026-12-06

An AAOS guest set the driver-seat HVAC temperature through CarService, vxvhal and Databroker. A test provider
received the actuation and published the same value back as the current signal value.

| Item | Value |
|---|---|
| AAOS | Cuttlefish `aosp_cf_x86_64_auto-userdebug`, Android 17 (AAOS 26Q2), build `CP2A.260605.016`, build number `16644040` |
| Experiment | Local `hvac-write` package, run with vxedge 0.35.1; AAOS and the gateway connected through a vxedge slice |
| vxvhal | Container image built from commit `8384cd8`, with the driver HVAC example mapping |
| Databroker | Kuksa 0.7.2, image `ghcr.io/eclipse-kuksa/kuksa-databroker@sha256:27a134f15e3caf79156c72434123babb26e9b80bd5423434c85061d074f74658` |
| Provider | Test-only provider registered for `Vehicle.Cabin.HVAC.Station.Row1.Driver.Temperature`; it echoes actuation as the current value |

CarService exposed `HVAC_TEMPERATURE_SET` (`0x15600503`) as read/write for `ROW_1_LEFT` (`0x1`), with a
16–28 °C range. The following command succeeded:

```sh
adb shell cmd car_service set-property-value HVAC_TEMPERATURE_SET 0x1 22.0
```

The provider logged an actuation of `22.0`. After it published that value, the guest read it back:

```text
$ adb shell cmd car_service get-property-value HVAC_TEMPERATURE_SET 0x1
HalPropValue{Property ID: HVAC_TEMPERATURE_SET(0x15600503), Area ID: ROW_1_LEFT(0x1), ... SystemStatus: AVAILABLE(0x0), ... Value: 22.0 CELSIUS}
```

This checks one write and readback on one host and guest with a simulated provider. It does not validate other
properties, a physical HVAC actuator, failure handling, security configuration, or production readiness. The
provider's echo confirms the signal path; it does not model real actuator behavior.

## Incubation snapshot validation, 2026-12-07

The earlier incubation snapshot, based on vxvhal through PR #33 and before the later
listener and value-conversion changes, was built as OCI image
`localhost/kuksa-android-vhal-review:20261207`, image ID
`sha256:0eb110cf25a30122b0d728baf1d4376b0c4bd7983a4260e01adce01b5792e4f5`.
In a vxedge 0.35.1 experiment with the AAOS 26Q2 guest and the Databroker 0.7.2 image
listed above, CarService set driver-seat `HVAC_TEMPERATURE_SET` to 22.0 °C. A simulated
provider received 22.0 °C, published it, and CarService read back 22.0 °C as available.
The provider log was retained locally; the ADB command output was observed during the run
but was not saved as a separate log. This is a single simulated end-to-end test of the
earlier snapshot; it is not validation of the current code, a physical actuator, or production readiness.

## Host notes

- On Ubuntu 26.04, unprivileged user namespaces are restricted by AppArmor, and crosvm's sandbox fails with
  `unshare(CLONE_NEWNS) failed: Operation not permitted`. An AppArmor profile that grants `userns` to
  `/usr/lib/cuttlefish-common/bin/crosvm` alone fixes it, and the sandbox stays on.
- The Kuksa CLI 0.7.1 needs a terminal: run it with `podman run -t` under `script` when scripting.
