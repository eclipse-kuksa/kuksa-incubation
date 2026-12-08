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

//! Live read, subscription, and actuation checks against a TLS- and JWT-enabled Databroker.

use std::path::PathBuf;
use std::time::Duration;

use tonic::transport::{Certificate, ClientTlsConfig, Endpoint};
use vxvhal::mapping::Mapping;
use vxvhal::pb::kuksa::{self, val_client::ValClient};
use vxvhal::signals::{SignalError, Signals};

#[tokio::test]
#[ignore = "requires a TLS/JWT test broker and fixtures"]
async fn authenticated_reads_streams_and_actuation_use_the_current_token() {
    let addr = std::env::var("KUKSA_ANDROID_VHAL_TEST_SECURE_DATABROKER")
        .expect("set KUKSA_ANDROID_VHAL_TEST_SECURE_DATABROKER to a TLS/JWT test broker");
    let fixture = PathBuf::from(
        std::env::var_os("KUKSA_ANDROID_VHAL_TEST_AUTH_FIXTURE")
            .expect("set KUKSA_ANDROID_VHAL_TEST_AUTH_FIXTURE"),
    );
    let ca = std::fs::read(fixture.join("ca.pem")).unwrap();
    let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
    let speed = mapping
        .properties
        .iter()
        .find(|p| p.vss == "Vehicle.Speed")
        .unwrap();
    let token_file = fixture.join("active-test.token");
    let valid = std::fs::read_to_string(fixture.join("read.token")).unwrap();

    let anonymous =
        Signals::with_credentials(&addr, &mapping.properties, Some(ca.clone()), None).unwrap();
    assert!(matches!(
        anonymous.get(speed).await,
        Err(SignalError::Call(status)) if status.code() == tonic::Code::Unauthenticated
    ));

    let untrusted = Signals::with_credentials(
        &addr,
        &mapping.properties,
        Some(std::fs::read(fixture.join("other-ca.pem")).unwrap()),
        None,
    )
    .unwrap();
    assert!(matches!(
        untrusted.get(speed).await,
        Err(SignalError::Call(status)) if status.code() == tonic::Code::Unavailable
    ));

    std::fs::write(&token_file, "invalid-token").unwrap();
    let signals = Signals::with_credentials(
        &addr,
        &mapping.properties,
        Some(ca.clone()),
        Some(token_file.clone()),
    )
    .unwrap();
    assert!(matches!(
        signals.get(speed).await,
        Err(SignalError::Call(status)) if status.code() == tonic::Code::Unauthenticated
    ));
    std::fs::write(&token_file, &valid).unwrap();
    signals
        .get(speed)
        .await
        .expect("read with the replacement token");
    assert!(signals.healthy().await);
    let mut updates = signals.subscribe();
    let subscriber = tokio::spawn(signals.clone().run());

    let channel = Endpoint::from_shared(addr)
        .unwrap()
        .tls_config(ClientTlsConfig::new().ca_certificate(Certificate::from_pem(ca)))
        .unwrap()
        .connect()
        .await
        .unwrap();
    let producer = std::fs::read_to_string(fixture.join("provide.token")).unwrap();
    let mut producer_client = ValClient::new(channel);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no authenticated stream update"
        );
        let mut request = tonic::Request::new(kuksa::PublishValueRequest {
            signal_id: Some(kuksa::SignalId {
                signal: Some(kuksa::signal_id::Signal::Path("Vehicle.Speed".into())),
            }),
            data_point: Some(kuksa::Datapoint {
                timestamp: None,
                value: Some(kuksa::Value {
                    typed_value: Some(kuksa::value::TypedValue::Float(72.0)),
                }),
            }),
        });
        request.metadata_mut().insert(
            "authorization",
            format!("Bearer {}", producer.trim()).parse().unwrap(),
        );
        producer_client.publish_value(request).await.unwrap();
        if let Ok(Ok(batch)) =
            tokio::time::timeout(Duration::from_millis(200), updates.recv()).await
        {
            assert!(
                batch
                    .values
                    .iter()
                    .any(|value| value.float_values == [20.0])
            );
            break;
        }
    }

    let current = signals.get(speed).await.unwrap().unwrap();
    assert!((current.float_values[0] - 20.0).abs() < 1e-3);
    std::fs::write(&token_file, "invalid-token").unwrap();
    assert!(matches!(
        signals.get(speed).await,
        Err(SignalError::Call(status)) if status.code() == tonic::Code::Unauthenticated
    ));
    std::fs::write(&token_file, valid).unwrap();
    assert!(signals.get(speed).await.unwrap().is_some());
    subscriber.abort();

    let hvac = mapping
        .properties
        .iter()
        .find(|property| property.name == "HVAC_TEMPERATURE_SET")
        .unwrap();
    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    sender
        .send(kuksa::OpenProviderStreamRequest {
            action: Some(
                kuksa::open_provider_stream_request::Action::ProvideActuationRequest(
                    kuksa::ProvideActuationRequest {
                        actuator_identifiers: vec![kuksa::SignalId {
                            signal: Some(kuksa::signal_id::Signal::Path(hvac.vss.clone())),
                        }],
                    },
                ),
            ),
        })
        .await
        .unwrap();
    let mut request = tonic::Request::new(tokio_stream::wrappers::ReceiverStream::new(receiver));
    request.metadata_mut().insert(
        "authorization",
        format!("Bearer {}", producer.trim()).parse().unwrap(),
    );
    let mut provider = producer_client
        .open_provider_stream(request)
        .await
        .unwrap()
        .into_inner();
    let response = tokio::time::timeout(Duration::from_secs(5), provider.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        response.action,
        Some(kuksa::open_provider_stream_response::Action::ProvideActuationResponse(_))
    ));

    let denied = signals
        .actuate(hvac, kuksa::value::TypedValue::Float(22.0))
        .await
        .unwrap_err();
    assert_eq!(denied.code(), tonic::Code::PermissionDenied);
    assert!(
        tokio::time::timeout(Duration::from_millis(250), provider.message())
            .await
            .is_err()
    );

    std::fs::write(
        &token_file,
        std::fs::read(fixture.join("actuate.token")).unwrap(),
    )
    .unwrap();
    signals
        .actuate(hvac, kuksa::value::TypedValue::Float(22.0))
        .await
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), provider.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Some(kuksa::open_provider_stream_response::Action::BatchActuateStreamRequest(batch)) =
        response.action
    else {
        panic!("expected an actuation request");
    };
    assert_eq!(
        batch.actuate_requests[0]
            .value
            .as_ref()
            .unwrap()
            .typed_value,
        Some(kuksa::value::TypedValue::Float(22.0))
    );
    std::fs::remove_file(token_file).unwrap();
}
