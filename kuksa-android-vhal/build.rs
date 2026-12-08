// Copyright (c) 2026 Fouzi Djaafri
//
// See the NOTICE file(s) distributed with this work for additional
// information regarding copyright ownership.
//
// This program and the accompanying materials are made available under the
// terms of the Apache License 2.0 which is available at
// https://www.apache.org/licenses/LICENSE-2.0
//
// SPDX-License-Identifier: Apache-2.0

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Android's gRPC Vehicle HAL: vxvhal is the server, the client is for tests.
    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_protos(&["proto/aosp/VehicleServer.proto"], &["proto/aosp"])?;
    // Eclipse Kuksa databroker API v2: vxvhal is a client.
    tonic_prost_build::configure()
        .build_server(false)
        .build_client(true)
        .compile_protos(&["proto/kuksa/kuksa/val/v2/val.proto"], &["proto/kuksa"])?;
    println!("cargo:rerun-if-changed=proto");
    Ok(())
}
