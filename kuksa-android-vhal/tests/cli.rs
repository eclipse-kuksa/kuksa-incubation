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

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_vxvhal"));
    for suffix in [
        "LISTEN",
        "DATABROKER",
        "DATABROKER_CA",
        "DATABROKER_TOKEN_FILE",
        "MAPPING",
    ] {
        command.env_remove(format!("KUKSA_ANDROID_VHAL_{suffix}"));
    }
    command
}

#[test]
fn configuration_precedence_is_cli_then_environment() {
    let canonical = cli()
        .env("KUKSA_ANDROID_VHAL_MAPPING", "/missing-canonical")
        .output()
        .unwrap();
    assert_eq!(canonical.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&canonical.stderr).contains("/missing-canonical"));

    let flag = cli()
        .env("KUKSA_ANDROID_VHAL_MAPPING", "/missing-canonical")
        .args(["--mapping", "/missing-cli"])
        .output()
        .unwrap();
    assert_eq!(flag.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&flag.stderr).contains("/missing-cli"));
}

#[test]
fn new_security_and_connection_environment_names_are_used() {
    let ca = cli()
        .env("KUKSA_ANDROID_VHAL_DATABROKER_CA", "/missing-ca")
        .output()
        .unwrap();
    assert_eq!(ca.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&ca.stderr).contains("cannot read Databroker CA"));

    let token = cli()
        .env("KUKSA_ANDROID_VHAL_DATABROKER_TOKEN_FILE", "/test-token")
        .output()
        .unwrap();
    assert_eq!(token.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&token.stderr).contains("require an https:// endpoint"));

    let listen = cli()
        .env("KUKSA_ANDROID_VHAL_LISTEN", "invalid-address")
        .output()
        .unwrap();
    assert_eq!(listen.status.code(), Some(2));

    let broker = cli()
        .env("KUKSA_ANDROID_VHAL_DATABROKER", "not-a-broker-url")
        .output()
        .unwrap();
    assert_eq!(broker.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&broker.stderr).contains("invalid databroker address"));
}

#[test]
fn version_help_and_usage_errors() {
    let version = cli().arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(
        String::from_utf8(version.stdout)
            .unwrap()
            .contains(env!("CARGO_PKG_VERSION"))
    );

    let help = cli().arg("--help").output().unwrap();
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(text.contains("--json"));
    assert!(text.contains("127.0.0.1:9300"));
    assert!(text.contains("completions"));
    assert!(text.contains("man"));

    let invalid = cli().arg("--not-an-option").output().unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    assert!(!invalid.stderr.is_empty());
}

#[test]
fn runtime_failure_is_reported_on_stderr_with_exit_code_three() {
    let output = cli()
        .args(["--json", "--mapping", "/nonexistent/vxvhal-mapping.yaml"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn generated_documentation_matches_cli() {
    let completion = cli().args(["completions", "bash"]).output().unwrap();
    assert!(completion.status.success());
    assert!(
        String::from_utf8(completion.stdout)
            .unwrap()
            .contains("--databroker")
    );
    let man = cli().arg("man").output().unwrap();
    assert!(man.status.success());
    assert!(
        String::from_utf8(man.stdout)
            .unwrap()
            .contains("KUKSA_ANDROID_VHAL")
    );
}

#[test]
fn json_readiness_reports_the_bound_address() {
    let mut child = cli()
        .args(["--json", "--listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["event"], "listening");
    let address: std::net::SocketAddr = value["listen"].as_str().unwrap().parse().unwrap();
    assert!(address.ip().is_loopback());
    assert_ne!(address.port(), 0);
}

#[test]
fn sigterm_stops_the_server_with_a_fifo_token_file() {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    assert!(
        Command::new("mkfifo")
            .arg(&token)
            .status()
            .unwrap()
            .success()
    );
    let mut child = cli()
        .args(["--json", "--listen", "127.0.0.1:0"])
        .args(["--databroker", "https://127.0.0.1:1"])
        .arg("--databroker-token-file")
        .arg(&token)
        .args([
            "--mapping",
            concat!(env!("CARGO_MANIFEST_DIR"), "/mappings/default.yaml"),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("listening"));
    // Let the subscription loop try the broker, which reads the token file.
    std::thread::sleep(std::time::Duration::from_secs(1));
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("vxvhal did not stop after SIGTERM");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert_eq!(status.code(), Some(0));
}
