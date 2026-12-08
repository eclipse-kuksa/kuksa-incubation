#!/usr/bin/env bash
# Copyright (c) 2026 Fouzi Djaafri
#
# See the NOTICE file(s) distributed with this work for additional
# information regarding copyright ownership.
#
# This program and the accompanying materials are made available under the
# terms of the Apache License 2.0 which is available at
# https://www.apache.org/licenses/LICENSE-2.0
#
# SPDX-License-Identifier: Apache-2.0

set -euo pipefail
if [[ $# != 2 ]]; then
  echo "Usage: $0 /path/to/databroker /path/to/vss.json" >&2
  exit 2
fi
broker=$(realpath "$1")
vss=$(realpath "$2")
cd "$(dirname "$0")/.."
fixture=$(mktemp -d /tmp/vxvhal-auth.XXXXXX)
chmod 700 "$fixture"
pid=
cleanup() {
  if [[ -n "$pid" ]]; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
  rm -rf -- "$fixture"
}
trap cleanup EXIT
umask 077
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=vxvhal-test-ca -keyout "$fixture/ca.key" -out "$fixture/ca.pem" 2>/dev/null
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=vxvhal-other-ca -keyout "$fixture/other-ca.key" -out "$fixture/other-ca.pem" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj /CN=localhost -keyout "$fixture/server.key" -out "$fixture/server.csr" 2>/dev/null
printf 'subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n' > "$fixture/server.ext"
openssl x509 -req -in "$fixture/server.csr" -CA "$fixture/ca.pem" -CAkey "$fixture/ca.key" -CAcreateserial -days 1 -extfile "$fixture/server.ext" -out "$fixture/server.pem" 2>/dev/null
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$fixture/jwt.key" 2>/dev/null
openssl pkey -in "$fixture/jwt.key" -pubout -out "$fixture/jwt.pub"
python3 - "$fixture" <<'PY'
import base64, json, subprocess, sys, time
from pathlib import Path
p=Path(sys.argv[1])
def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=")
for name, scope in (("read", "read"), ("provide", "provide"), ("actuate", "actuate")):
    now=int(time.time())
    claims=dict(iss="vxvhal-test", aud=["kuksa.val"], sub=name, iat=now, nbf=now-5, exp=now+3600, scope=scope)
    data=b".".join(b64(json.dumps(x).encode()) for x in ({"alg":"RS256","typ":"JWT"}, claims))
    sig=subprocess.check_output(["openssl","dgst","-sha256","-sign",str(p/"jwt.key")],input=data)
    (p/(name+".token")).write_bytes(data+b"."+b64(sig))
PY
port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
"$broker" --address 127.0.0.1 --port "$port" --tls-cert "$fixture/server.pem" --tls-private-key "$fixture/server.key" --jwt-public-key "$fixture/jwt.pub" --vss "$vss" > "$fixture/broker.log" 2>&1 &
pid=$!
ready=false
for attempt in {1..50}; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then ready=true; break; fi
  if ! kill -0 "$pid"; then cat "$fixture/broker.log"; exit 1; fi
  sleep 0.1
done
if [[ "$ready" != true ]]; then
  echo "Databroker did not become ready" >&2
  cat "$fixture/broker.log" >&2
  exit 1
fi
KUKSA_ANDROID_VHAL_TEST_SECURE_DATABROKER="https://127.0.0.1:$port" KUKSA_ANDROID_VHAL_TEST_AUTH_FIXTURE="$fixture" timeout 60s cargo test --locked --test databroker_auth -- --ignored --nocapture
