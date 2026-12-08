# Read vehicle speed

This example exercises the Databroker-to-VHAL read and stream path without an
Android guest. From the `kuksa-android-vhal` directory, with a Databroker 0.7.2 running and its
VSS 6.0 model loaded, set its address and run the integration test:

```bash
export KUKSA_ANDROID_VHAL_TEST_DATABROKER=http://127.0.0.1:55556
cargo test --locked --test databroker a_published_vss_speed_reaches_the_vhal_api_converted -- --ignored --exact --nocapture
```

The test publishes `Vehicle.Speed` at 72 km/h and checks that the VHAL reads
20 m/s. It then publishes 36 km/h and checks the property stream for 10 m/s.
Expected result: one passing test. It also checks that a missing mapped signal
does not stop the other signals from streaming.

The default configuration is in [mappings/default.yaml](../../mappings/default.yaml).
To run this through Android CarService, follow the
[Cuttlefish walkthrough](../../docs/aaos-cuttlefish.md).
