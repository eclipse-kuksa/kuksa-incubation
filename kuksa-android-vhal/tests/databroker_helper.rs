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

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn run_helper(args: &[&str], label: &str) -> (std::process::Output, String) {
    run_helper_with_env(args, label, true, &[])
}

fn run_helper_with_env(
    args: &[&str],
    label: &str,
    exists: bool,
    envs: &[(&str, &str)],
) -> (std::process::Output, String) {
    let tmp = tempfile::tempdir().unwrap();
    let podman = tmp.path().join("podman");
    let log = tmp.path().join("calls");
    fs::write(
        &podman,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$MOCK_LOG"
case "$1 $2" in
  'container exists') [ "$MOCK_EXISTS" = true ]; exit $? ;;
  'container ls') [ "$MOCK_FAIL" = true ] && exit 125; [ "$MOCK_EXISTS" = true ] && printf '%s\n' vxvhal-test-databroker; exit 0 ;;
  'inspect --format') printf '%s\n' "$MOCK_LABEL" ;;
  'rm -f') exit 0 ;;
  *) exit 3 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&podman, fs::Permissions::from_mode(0o755)).unwrap();
    fs::copy(&podman, tmp.path().join("docker")).unwrap();
    let mut command = Command::new("/bin/bash");
    command
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/databroker.sh"
        ))
        .args(args)
        .env("PATH", tmp.path())
        .env("MOCK_LOG", &log)
        .env("MOCK_EXISTS", exists.to_string())
        .env("MOCK_LABEL", label)
        .env_remove("KUKSA_ANDROID_VHAL_TEST_DATABROKER_IMAGE")
        .env_remove("KUKSA_ANDROID_VHAL_TEST_CONTAINER_ENGINE")
        .env_remove("KUKSA_ANDROID_VHAL_TEST_PORT");
    for (name, value) in envs {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    (output, fs::read_to_string(log).unwrap_or_default())
}

#[test]
fn image_and_port_use_only_new_names() {
    let (_, calls) = run_helper_with_env(&[], "", false, &[]);
    assert!(calls.contains("127.0.0.1:55556:55555"));

    let (_, calls) = run_helper_with_env(
        &[],
        "",
        false,
        &[
            ("KUKSA_ANDROID_VHAL_TEST_DATABROKER_IMAGE", "new-image"),
            ("KUKSA_ANDROID_VHAL_TEST_PORT", "2222"),
        ],
    );
    assert!(calls.contains("new-image --insecure"));
    assert!(calls.contains("127.0.0.1:2222:55555"));
}

#[test]
fn start_refuses_an_existing_container_without_removing_it() {
    let (output, calls) = run_helper(&[], "");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("already exists"));
    assert!(!calls.contains("rm -f"));
}

#[test]
fn stop_refuses_an_unlabelled_container() {
    let (output, calls) = run_helper(&["stop"], "");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Refusing"));
    assert!(!calls.contains("rm -f"));
}

#[test]
fn stop_removes_the_labelled_test_container() {
    let (output, calls) = run_helper(&["stop"], "true");
    assert!(output.status.success());
    assert!(calls.contains("rm -f vxvhal-test-databroker"));
}

#[test]
fn docker_refuses_unlabelled_container_and_removes_labelled_container() {
    let env = [("KUKSA_ANDROID_VHAL_TEST_CONTAINER_ENGINE", "docker")];
    let (output, calls) = run_helper_with_env(&["stop"], "", true, &env);
    assert!(!output.status.success());
    assert!(calls.contains("container ls"));
    assert!(!calls.contains("rm -f"));
    let (output, calls) = run_helper_with_env(&["stop"], "true", true, &env);
    assert!(output.status.success());
    assert!(calls.contains("rm -f vxvhal-test-databroker"));
}

#[test]
fn docker_rejects_existing_container_and_daemon_failure() {
    let docker = [("KUKSA_ANDROID_VHAL_TEST_CONTAINER_ENGINE", "docker")];
    let (output, calls) = run_helper_with_env(&[], "", true, &docker);
    assert!(!output.status.success());
    assert!(!calls.contains("run -d"));
    let failed = [
        ("KUKSA_ANDROID_VHAL_TEST_CONTAINER_ENGINE", "docker"),
        ("MOCK_FAIL", "true"),
    ];
    let (output, calls) = run_helper_with_env(&["stop"], "", false, &failed);
    assert!(!output.status.success());
    assert!(!calls.contains("rm -f"));
}
