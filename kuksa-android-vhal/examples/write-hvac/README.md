# Write HVAC temperature

This example exercises the first VHAL write using a stub actuator provider and
Databroker 0.7.2. It does not need an Android guest. From the `kuksa-android-vhal` directory,
with the broker running and its VSS 6.0 model loaded, run:

```bash
export KUKSA_ANDROID_VHAL_TEST_DATABROKER=http://127.0.0.1:55556
cargo test --locked --test databroker hvac_write_reaches_provider_and_returns_on_property_stream -- --ignored --exact --nocapture
```

Expected result: one passing test. It checks that an actuator without a provider
returns `NOT_AVAILABLE`, then registers a stub provider. A 22.4 °C request is
rounded to 22 °C and reaches the provider. The provider publishes 22 °C, which
the test receives through the VHAL stream and reads back.

The [default mapping](../../mappings/default.yaml) describes a single driver-seat
demo zone with a 16–28 °C range and 1 °C steps. A vehicle integration must
configure its actual seats, temperature range, and actuator provider.
The [AAOS Cuttlefish notes](../../docs/aaos-cuttlefish.md) record a separate
CarService write and readback with a simulated provider.
