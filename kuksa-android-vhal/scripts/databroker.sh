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

# Start a pinned Kuksa databroker for integration tests and print its address.
#   ./scripts/databroker.sh          start (refuses an existing container name)
#   ./scripts/databroker.sh stop     remove only a labeled test container
set -euo pipefail

image=${KUKSA_ANDROID_VHAL_TEST_DATABROKER_IMAGE-ghcr.io/eclipse-kuksa/kuksa-databroker@sha256:27a134f15e3caf79156c72434123babb26e9b80bd5423434c85061d074f74658}
name=vxvhal-test-databroker
port=${KUKSA_ANDROID_VHAL_TEST_PORT-55556}
label=io.vxedge.vxvhal.test-databroker
engine=${KUKSA_ANDROID_VHAL_TEST_CONTAINER_ENGINE-podman}
case "$engine" in
    podman|docker) ;;
    *) echo "Unsupported container engine: $engine (use podman or docker)" >&2; exit 2 ;;
esac

if [ "$engine" = docker ]; then
    container_exists() {
        local containers candidate
        containers=$(docker container ls --all --filter "name=$name" --format '{{.Names}}') || return 125
        while IFS= read -r candidate; do
            [ "$candidate" = "$name" ] && return 0
        done <<< "$containers"
        return 1
    }
else
    container_exists() { podman container exists "$name"; }
fi

exists=false
if container_exists; then
    exists=true
else
    code=$?
    if [ "$code" -ne 1 ]; then
        echo "Cannot check test container state with $engine" >&2
        exit "$code"
    fi
fi

if [ "$#" -eq 1 ] && [ "$1" = stop ]; then
    if [ "$exists" = true ]; then
        owner=$("$engine" inspect --format "{{ index .Config.Labels \"$label\" }}" "$name")
        if [ "$owner" != true ]; then
            echo "Refusing to remove unrelated container: $name" >&2
            exit 1
        fi
        "$engine" rm -f "$name" >/dev/null
    fi
    exit 0
fi
if [ "$#" -ne 0 ]; then
    echo "Usage: $0 [stop]" >&2
    exit 2
fi
if [ "$exists" = true ]; then
    echo "Container already exists; choose a free test environment: $name" >&2
    exit 1
fi
id=$("$engine" run -d --rm --label "$label=true" --name "$name" -p "127.0.0.1:$port:55555" "$image" --insecure)
# If startup fails, remove only the container created by this invocation.
cleanup() { "$engine" rm -f "$id" >/dev/null 2>&1 || true; }
trap cleanup EXIT
# Wait until it accepts connections, so a test can connect at once.
for _ in $(seq 60); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
        echo "http://127.0.0.1:$port"
        trap - EXIT
        exit 0
    fi
    sleep 0.5
done
echo "Databroker did not become ready on port $port" >&2
exit 1
