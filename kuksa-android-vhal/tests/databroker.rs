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

//! vxvhal against a real Kuksa databroker: values published to VSS reach AAOS's gRPC VHAL API,
//! converted, through `GetValues` and the property stream.
//!
//! Needs a databroker: `scripts/databroker.sh` starts the pinned image and prints the address.
//! Run ignored tests explicitly with `KUKSA_ANDROID_VHAL_TEST_DATABROKER` set to a live broker.

use std::time::Duration;

use tokio_stream::StreamExt;
use tonic::transport::{Channel, Server};

use vxvhal::mapping::Mapping;
use vxvhal::pb::kuksa::{self, val_client::ValClient};
use vxvhal::pb::vhal::{
    self,
    vehicle_server_client::VehicleServerClient,
    vehicle_server_server::{VehicleServer, VehicleServerServer},
};
use vxvhal::server::Vhal;
use vxvhal::signals::Signals;

const SPEED: i32 = 0x1160_0207;
// These two tests publish different speed values to the same shared broker.
static SPEED_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn databroker() -> String {
    std::env::var("KUKSA_ANDROID_VHAL_TEST_DATABROKER")
        .expect("set KUKSA_ANDROID_VHAL_TEST_DATABROKER to a live broker")
}

async fn publish(kuksa: &mut ValClient<Channel>, path: &str, km_h: f32) {
    kuksa
        .publish_value(kuksa::PublishValueRequest {
            signal_id: Some(kuksa::SignalId {
                signal: Some(kuksa::signal_id::Signal::Path(path.into())),
            }),
            data_point: Some(kuksa::Datapoint {
                timestamp: None,
                value: Some(kuksa::Value {
                    typed_value: Some(kuksa::value::TypedValue::Float(km_h)),
                }),
            }),
        })
        .await
        .expect("publish to the databroker");
}

fn broker_proxy(
    listener: tokio::net::TcpListener,
    upstream: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut broker = tokio::net::TcpStream::connect(&upstream).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client, &mut broker).await;
        }
    })
}

#[tokio::test]
#[ignore = "requires KUKSA_ANDROID_VHAL_TEST_DATABROKER"]
async fn broker_disconnect_marks_stream_unavailable_and_recovers() {
    let _speed_test = SPEED_TEST_LOCK.lock().await;
    let addr = databroker();
    let upstream = addr
        .strip_prefix("http://")
        .expect("an HTTP broker address");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    let proxy = broker_proxy(listener, upstream.to_owned());
    let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
    let signals = Signals::new(&format!("http://{local}"), &mapping.properties).unwrap();
    let mut updates = signals.subscribe();
    let task = tokio::spawn(signals.run());
    let mut broker = ValClient::connect(addr.clone()).await.unwrap();

    async fn wait_for_status(
        updates: &mut tokio::sync::broadcast::Receiver<vhal::VehiclePropValues>,
        status: vhal::VehiclePropertyStatus,
    ) -> i64 {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let batch = updates.recv().await.unwrap();
                if let Some(value) = batch
                    .values
                    .iter()
                    .find(|value| value.prop == SPEED && value.status == status as i32)
                {
                    break value.timestamp;
                }
            }
        })
        .await
        .expect("expected property status did not arrive")
    }

    // Wait for the subscription before dropping its connection.
    publish(&mut broker, "Vehicle.Speed", 72.0).await;
    let before = wait_for_status(&mut updates, vhal::VehiclePropertyStatus::Available).await;
    proxy.abort();
    let _ = proxy.await;
    let unavailable = wait_for_status(
        &mut updates,
        vhal::VehiclePropertyStatus::NotAvailableGeneral,
    )
    .await;
    assert!(unavailable > before);

    let listener = tokio::net::TcpListener::bind(local).await.unwrap();
    let proxy = broker_proxy(listener, upstream.to_owned());
    publish(&mut broker, "Vehicle.Speed", 36.0).await;
    let recovered = wait_for_status(&mut updates, vhal::VehiclePropertyStatus::Available).await;
    assert!(recovered > unavailable);
    proxy.abort();
    task.abort();
}

fn get(prop: i32) -> vhal::VehiclePropValueRequests {
    vhal::VehiclePropValueRequests {
        requests: vec![vhal::VehiclePropValueRequest {
            request_id: 1,
            value: Some(vhal::VehiclePropValue {
                prop,
                area_id: 0,
                ..Default::default()
            }),
        }],
    }
}

#[tokio::test]
#[ignore = "requires KUKSA_ANDROID_VHAL_TEST_DATABROKER"]
async fn a_published_vss_speed_reaches_the_vhal_api_converted() {
    let _speed_test = SPEED_TEST_LOCK.lock().await;
    let addr = databroker();
    check_vhal(&addr, false).await;
    check_vhal(&addr, true).await;
}

async fn check_vhal(addr: &str, include_missing_path: bool) {
    let mut mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
    let missing_property = include_missing_path.then(|| {
        let property = mapping
            .properties
            .iter_mut()
            .find(|p| p.prop != SPEED)
            .unwrap();
        property.vss = "Vehicle.VxvhalTestMissingSignal".into();
        property.prop
    });
    let signals = Signals::new(addr, &mapping.properties).unwrap();
    tokio::spawn(signals.clone().run());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    tokio::spawn(
        Server::builder()
            .add_service(VehicleServerServer::new(Vhal::new(
                mapping.index(),
                signals,
            )))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener)),
    );
    let mut vhal = VehicleServerClient::connect(format!("http://{local}"))
        .await
        .unwrap();
    let mut kuksa = ValClient::connect(addr.to_owned()).await.unwrap();

    // Every mapped property is announced.
    let configs: Vec<_> = vhal
        .get_all_property_config(())
        .await
        .unwrap()
        .into_inner()
        .collect::<Result<Vec<_>, _>>()
        .await
        .unwrap();
    assert_eq!(configs.len(), mapping.properties.len());
    assert!(configs.iter().any(|c| c.prop == SPEED));

    // A value already in the databroker is read through GetValues: 72 km/h is 20 m/s.
    publish(&mut kuksa, "Vehicle.Speed", 72.0).await;
    let got = vhal.get_values(get(SPEED)).await.unwrap().into_inner();
    let r = &got.results[0];
    assert_eq!(r.status, vhal::StatusCode::Ok as i32, "{got:?}");
    let v = r.value.as_ref().unwrap();
    assert!((v.float_values[0] - 20.0).abs() < 1e-3, "{v:?}");

    // A later value arrives on the property stream: 36 km/h is 10 m/s.
    let mut stream = vhal
        .start_property_values_stream(())
        .await
        .unwrap()
        .into_inner();
    // Give the subscription a moment to be in place, then publish until the stream carries it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no update on the property stream within 10 s (missing path: {include_missing_path})"
        );
        publish(&mut kuksa, "Vehicle.Speed", 36.0).await;
        match tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
            Ok(Some(Ok(batch))) => {
                if let Some(v) = batch.values.iter().find(|v| v.prop == SPEED) {
                    // The broker can send the previous value when the subscription opens.
                    if (v.float_values[0] - 20.0).abs() < 1e-3 {
                        continue;
                    }
                    assert!((v.float_values[0] - 10.0).abs() < 1e-3, "{v:?}");
                    assert!(v.timestamp > 0);
                    break;
                }
            }
            Ok(other) => panic!("stream ended: {other:?}"),
            Err(_) => continue,
        }
    }

    if let Some(prop) = missing_property {
        let missing = vhal.get_values(get(prop)).await.unwrap().into_inner();
        assert_eq!(
            missing.results[0].status,
            vhal::StatusCode::NotAvailable as i32
        );
    }

    // An unmapped property is an invalid argument, and a read-only mapping refuses writes.
    let bad = vhal
        .get_values(get(0x1160_0999))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(bad.results[0].status, vhal::StatusCode::InvalidArg as i32);
    let mut set = get(SPEED);
    set.requests[0].value.as_mut().unwrap().float_values = vec![1.0];
    let denied = vhal.set_values(set).await.unwrap().into_inner();
    assert_eq!(
        denied.results[0].status,
        vhal::StatusCode::AccessDenied as i32
    );
}

#[tokio::test]
#[ignore = "requires KUKSA_ANDROID_VHAL_TEST_DATABROKER"]
async fn set_values_reports_an_unserved_actuator() {
    let addr = databroker();
    const FIXTURE_PROP: i32 = 1;
    let mapping = Mapping::parse(
        "properties:\n  - {name: ActuationFixture, prop: 1, vss: Vehicle.Cabin.HVAC.Station.Row1.Passenger.Temperature, type: float, access: read_write, change_mode: on_change}",
    )
    .unwrap();
    let signals = Signals::new(&addr, &mapping.properties).unwrap();
    let vhal = Vhal::new(mapping.index(), signals);
    let mut writes = get(FIXTURE_PROP);
    let mut valid = writes.requests[0].clone();
    valid.request_id = 2;
    valid.value.as_mut().unwrap().float_values = vec![22.0];
    writes.requests.push(valid);

    let response = vhal
        .set_values(tonic::Request::new(writes))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        response
            .results
            .iter()
            .map(|result| (result.request_id, result.status))
            .collect::<Vec<_>>(),
        [
            (1, vhal::StatusCode::InvalidArg as i32),
            (2, vhal::StatusCode::NotAvailable as i32)
        ]
    );
}

#[tokio::test]
#[ignore = "requires KUKSA_ANDROID_VHAL_TEST_DATABROKER"]
async fn hvac_write_reaches_provider_and_returns_on_property_stream() {
    let addr = databroker();
    const HVAC: i32 = 0x1560_0503;
    const DRIVER: i32 = 1;
    const PATH: &str = "Vehicle.Cabin.HVAC.Station.Row1.Driver.Temperature";

    let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
    let property = mapping.properties.iter().find(|p| p.prop == HVAC).unwrap();
    let config = property.config();
    assert_eq!(config.access, vhal::VehiclePropertyAccess::ReadWrite as i32);
    assert_eq!(config.area_configs[0].area_id, DRIVER);
    assert_eq!(config.area_configs[0].min_float_value, 16.0);
    assert_eq!(config.area_configs[0].max_float_value, 28.0);
    assert_eq!(config.config_array, [160, 280, 10, 608, 824, 18]);

    let signals = Signals::new(&addr, &mapping.properties).unwrap();
    let subscriber = tokio::spawn(signals.clone().run());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    let server = tokio::spawn(
        Server::builder()
            .add_service(VehicleServerServer::new(Vhal::new(
                mapping.index(),
                signals,
            )))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener)),
    );
    let mut vhal = VehicleServerClient::connect(format!("http://{local}"))
        .await
        .unwrap();
    let mut updates = vhal
        .start_property_values_stream(())
        .await
        .unwrap()
        .into_inner();

    let mut unavailable = get(HVAC);
    let unavailable_value = unavailable.requests[0].value.as_mut().unwrap();
    unavailable_value.area_id = DRIVER;
    unavailable_value.float_values = vec![22.0];
    let unavailable_result = vhal.set_values(unavailable).await.unwrap().into_inner();
    assert_eq!(
        unavailable_result.results[0].status,
        vhal::StatusCode::NotAvailable as i32
    );

    let mut out_of_range = get(HVAC);
    let value = out_of_range.requests[0].value.as_mut().unwrap();
    value.area_id = DRIVER;
    value.float_values = vec![32.0];
    let result = vhal.set_values(out_of_range).await.unwrap().into_inner();
    assert_eq!(
        result.results[0].status,
        vhal::StatusCode::InvalidArg as i32
    );

    let mut provider = ValClient::connect(addr).await.unwrap();
    let metadata = provider
        .list_metadata(kuksa::ListMetadataRequest {
            root: PATH.into(),
            filter: String::new(),
        })
        .await
        .unwrap()
        .into_inner();
    let signal_id = metadata
        .metadata
        .iter()
        .find(|item| item.path == PATH)
        .unwrap()
        .id;

    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    sender
        .send(kuksa::OpenProviderStreamRequest {
            action: Some(
                kuksa::open_provider_stream_request::Action::ProvideActuationRequest(
                    kuksa::ProvideActuationRequest {
                        actuator_identifiers: vec![kuksa::SignalId {
                            signal: Some(kuksa::signal_id::Signal::Path(PATH.into())),
                        }],
                    },
                ),
            ),
        })
        .await
        .unwrap();
    let mut provider_stream = provider
        .open_provider_stream(tokio_stream::wrappers::ReceiverStream::new(receiver))
        .await
        .unwrap()
        .into_inner();
    let ack = tokio::time::timeout(Duration::from_secs(5), provider_stream.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        ack.action,
        Some(kuksa::open_provider_stream_response::Action::ProvideActuationResponse(_))
    ));

    let mut request = get(HVAC);
    let value = request.requests[0].value.as_mut().unwrap();
    value.area_id = DRIVER;
    value.float_values = vec![22.4];
    let result = vhal.set_values(request).await.unwrap().into_inner();
    assert_eq!(result.results[0].status, vhal::StatusCode::Ok as i32);

    let message = tokio::time::timeout(Duration::from_secs(5), provider_stream.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Some(kuksa::open_provider_stream_response::Action::BatchActuateStreamRequest(batch)) =
        message.action
    else {
        panic!("expected actuation request");
    };
    let request = &batch.actuate_requests[0];
    assert_eq!(
        request.value.as_ref().unwrap().typed_value,
        Some(kuksa::value::TypedValue::Float(22.0))
    );
    let mut signal_intervals = std::collections::HashMap::new();
    signal_intervals.insert(signal_id, kuksa::SampleInterval::default());
    sender
        .send(kuksa::OpenProviderStreamRequest {
            action: Some(
                kuksa::open_provider_stream_request::Action::ProvideSignalRequest(
                    kuksa::ProvideSignalRequest {
                        signals_sample_intervals: signal_intervals,
                    },
                ),
            ),
        })
        .await
        .unwrap();
    let signal_ack = tokio::time::timeout(Duration::from_secs(5), provider_stream.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            signal_ack.action,
            Some(kuksa::open_provider_stream_response::Action::ProvideSignalResponse(_))
        ),
        "{signal_ack:?}"
    );
    let mut data_points = std::collections::HashMap::new();
    data_points.insert(
        signal_id,
        kuksa::Datapoint {
            timestamp: None,
            value: request.value.clone(),
        },
    );
    let batch = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            sender
                .send(kuksa::OpenProviderStreamRequest {
                    action: Some(
                        kuksa::open_provider_stream_request::Action::PublishValuesRequest(
                            kuksa::PublishValuesRequest {
                                request_id: 7,
                                data_points: data_points.clone(),
                            },
                        ),
                    ),
                })
                .await
                .unwrap();
            if let Ok(Some(Ok(batch))) =
                tokio::time::timeout(Duration::from_millis(200), updates.next()).await
                && batch
                    .values
                    .iter()
                    .any(|value| value.prop == HVAC && value.float_values == [22.0])
            {
                break batch;
            }
        }
    })
    .await
    .expect("provider value did not reach VHAL stream");
    let value = batch
        .values
        .iter()
        .find(|value| value.prop == HVAC)
        .unwrap();
    assert_eq!(value.area_id, DRIVER);
    let mut read = get(HVAC);
    read.requests[0].value.as_mut().unwrap().area_id = DRIVER;
    let readback = vhal.get_values(read).await.unwrap().into_inner();
    assert_eq!(readback.results[0].status, vhal::StatusCode::Ok as i32);
    assert_eq!(
        readback.results[0].value.as_ref().unwrap().float_values,
        [22.0]
    );
    subscriber.abort();
    server.abort();
}
