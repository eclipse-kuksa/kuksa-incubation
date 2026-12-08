# Vendored interfaces

The KUKSA protocol files are copied unmodified. The AOSP proto files retain their original
copyright and Apache-2.0 license notices, with two mechanical changes for incubation checks:
an `SPDX-License-Identifier: Apache-2.0` comment was prepended to each file, and trailing
newlines were normalized to a single final newline. No protocol definitions were changed.

| Directory | Source | Pin |
|---|---|---|
| `aosp/VehicleServer.proto` | `platform/hardware/interfaces`, `automotive/vehicle/aidl/impl/current/grpc/proto/` | `0162af698935100a590b7359581ac8b1b80693e5` (`android17-release`, fetched 2026-11-06) |
| `aosp/android/hardware/automotive/vehicle/` | `platform/hardware/interfaces`, `automotive/vehicle/aidl/impl/current/proto/android/hardware/automotive/vehicle/` | same commit |
| `kuksa/kuksa/val/v2/` | `eclipse-kuksa/kuksa-proto`, `kuksa/val/v2/` | `28bf76ae57085dad425eedd95bc7bd442e1314a7`, the `proto` submodule of `eclipse-kuksa/kuksa-databroker` tags `0.7.1` and `0.7.2` |

AAOS 26Q2 is API level 37, the Android 17 release; `android17-release` is the AOSP branch of that release.
The property IDs in `../mappings/default.yaml` come from `automotive/vehicle/aidl_property/android/hardware/automotive/vehicle/VehicleProperty.aidl`
at the same AOSP commit.

To update: fetch the same paths at the new pin, replace the files, update this table, and run the tests.

## Checking the AOSP pin

Run `python3 scripts/check-aosp-protos.py` to compare each vendored AOSP proto
with the recorded commit after applying only the two documented mechanical changes
to the fetched bytes. The command requires network access and exits nonzero if any
other difference is found or a file cannot be retrieved. To review upstream
changes without changing the pin, run
`python3 scripts/check-aosp-protos.py --ref refs/heads/android17-release`.
A diff requires review of the RPC and message changes before updating the pin.

The recorded Cuttlefish integration used AAOS 26Q2 build 16644040. The
following audit compares the default mapping with `VehicleProperty.aidl` at
the pinned AOSP commit. The first four properties are global and read-only;
the HVAC example is writable for the driver-seat area.

| Property | ID | AAOS unit | Change mode |
|---|---|---|---|
| `PERF_VEHICLE_SPEED` | `0x11600207` | m/s | continuous |
| `ENGINE_RPM` | `0x11600305` | rpm | continuous |
| `PERF_ODOMETER` | `0x11600204` | km | continuous |
| `GEAR_SELECTION` | `0x11400400` | enumerated gear | on change |
| `HVAC_TEMPERATURE_SET` | `0x15600503` | °C | on change |

The current mapping converts the Databroker's km/h speed to m/s and uses the
listed units for RPM and odometer. The speed stream and speed, RPM, and gear
reads were exercised in the recorded guest runs. The odometer has not been read
in AAOS. A driver-seat HVAC write and readback were exercised with a simulated
provider. The AOSP definitions do not establish an individual vehicle's actual
signal availability or sample-rate limits. Verify those and the mapping against
the target vehicle before deployment.
