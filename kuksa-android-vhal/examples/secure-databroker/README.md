# Connect to a secured Databroker

This example connects vxvhal to a Databroker using TLS and a JWT. TLS and the
token protect the **Databroker connection**; they do not secure the separate
AAOS-facing VehicleServer listener. Deploy that listener only within an
appropriate trusted network boundary.

## Prerequisites

- A running Databroker configured for TLS and JWT authorization, and a VSS
  model containing the signals used by the selected mapping.
- The broker's CA certificate in PEM format and a short-lived JWT file with
  permissions for the mapped signals. Obtain them from the broker operator;
  do not commit credentials or private keys to a repository.
- The broker address, whose hostname or IP appears in its server certificate.

## Run vxvhal

From the `kuksa-android-vhal` directory, replace the placeholders with your own values:

```sh
cargo run --locked --release -- \
  --listen 127.0.0.1:9300 \
  --databroker https://broker.example.com:55555 \
  --databroker-ca /path/to/broker-ca.pem \
  --databroker-token-file /path/to/read.token \
  --mapping mappings/default.yaml
```

For a publicly trusted certificate, omit `--databroker-ca` to use the bundled
WebPKI roots. `127.0.0.1` limits the VehicleServer listener to the local host;
an AAOS guest on another network endpoint needs an appropriate reachable address
and network access controls. Select permissions to match the intended mapped
reads and writes and the Databroker's authorization policy.

For token rotation, atomically replace the token file with a readable file at
the same path. New Databroker RPCs read the current token; an existing stream
uses the token from when it was opened until it reconnects. Protect the file
with appropriate permissions.

## Check with local test credentials

The repository includes a separate integration test that creates a temporary
test CA, broker certificate, and JWTs, starts a local TLS-enabled Databroker,
and removes the temporary fixture on exit. It tests authenticated reads and
stream updates, missing and invalid tokens, an untrusted CA, and token
replacement, and permitted and denied simulated actuation. It requires `openssl`, `python3`, a compatible Databroker binary,
and a VSS JSON model:

```sh
scripts/test-databroker-auth.sh /path/to/databroker /path/to/vss.json
```

These generated credentials are for the local test only. The test does not
establish production security, validate physical actuators, or test the
AAOS-facing listener's transport security.
