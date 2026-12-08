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

//! The Kuksa side: current values on demand, and a stream of AAOS property updates.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::broadcast;
use tonic::Request;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};

use crate::mapping::{ChangeMode, Property};
use crate::pb::kuksa::{self, val_client::ValClient};
use crate::pb::vhal;

/// How long to wait before resubscribing after the databroker drops or refuses the stream.
const RESUBSCRIBE_AFTER: Duration = Duration::from_secs(1);
/// Bound individual broker calls without imposing a deadline on an established stream.
const RPC_TIMEOUT: Duration = Duration::from_secs(2);

async fn bounded_rpc<T>(
    call: impl std::future::Future<Output = Result<T, tonic::Status>>,
) -> Result<T, tonic::Status> {
    tokio::time::timeout(RPC_TIMEOUT, call)
        .await
        .map_err(|_| tonic::Status::deadline_exceeded("Databroker request timed out"))?
}

/// The databroker connection and the update fan-out shared by every gRPC call.
#[derive(Clone)]
pub struct Signals {
    client: ValClient<Channel>,
    token_file: Option<PathBuf>,
    by_path: Arc<HashMap<String, Vec<Property>>>,
    updates: broadcast::Sender<vhal::VehiclePropValues>,
    /// The last timestamp sent per (prop, area). Android's proxy drops a value whose timestamp
    /// is older than the last one it saw, and keeps that state when vxvhal restarts. Sent
    /// timestamps therefore come from this host's clock and only move forward; Databroker
    /// timestamps are used only to reject older values.
    last_ts: Arc<Mutex<HashMap<(i32, i32), TimestampState>>>,
}

#[derive(Default)]
struct TimestampState {
    source: Option<i64>,
    emitted: i64,
    unavailable: bool,
    /// The last value sent, before its timestamp was set.
    value: Option<vhal::VehiclePropValue>,
}

/// Where a Databroker datapoint came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// The subscription stream, which delivers values in order.
    Stream,
    /// A `GetValues` read, which can finish after a newer streamed value.
    Read,
}

/// Which properties an unavailability report covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    All,
    Continuous,
}

/// Whether the current broker outage has been reported for every property.
///
/// CarService drops a continuous-property event that arrives within about one subscription
/// period of the previous one, including an UNAVAILABLE event. Continuous properties therefore
/// hear about an outage again on every retry; on-change properties hear about it once.
#[derive(Debug, Default)]
struct Outage {
    reported: bool,
}

impl Outage {
    fn next_scope(&mut self) -> Scope {
        if std::mem::replace(&mut self.reported, true) {
            Scope::Continuous
        } else {
            Scope::All
        }
    }

    fn live(&mut self) {
        self.reported = false;
    }
}

/// Why a Databroker datapoint is not forwarded.
#[derive(Debug, PartialEq, Eq)]
enum Rejected {
    /// No value, a value that does not convert, or an unusable timestamp.
    Invalid,
    /// Older than a value already sent for the same property and area.
    Outdated,
}

/// Why the databroker could not answer.
#[derive(Debug, thiserror::Error)]
pub enum SignalError {
    #[error("invalid databroker address {0}")]
    Address(String),
    #[error("Databroker CA and token options require an https:// endpoint")]
    InsecureCredentials,
    #[error("cannot configure Databroker TLS: {0}")]
    Tls(#[from] tonic::transport::Error),
    #[error("databroker call failed: {0}")]
    Call(#[from] tonic::Status),
    #[error("Databroker value is older than one already sent; read it again")]
    Outdated,
}

impl Signals {
    /// Connects lazily: vxvhal serves (reporting values not available) while the databroker is
    /// still starting, and picks it up when it answers.
    pub fn new(databroker: &str, properties: &[Property]) -> Result<Self, SignalError> {
        Self::with_credentials(databroker, properties, None, None)
    }

    /// Configure upstream TLS and a rotating bearer token file.
    pub fn with_credentials(
        databroker: &str,
        properties: &[Property],
        ca_pem: Option<Vec<u8>>,
        token_file: Option<PathBuf>,
    ) -> Result<Self, SignalError> {
        let mut endpoint = Endpoint::from_shared(databroker.to_string())
            .map_err(|_| SignalError::Address(databroker.to_string()))?
            .connect_timeout(Duration::from_secs(2))
            .http2_keep_alive_interval(Duration::from_secs(30))
            .keep_alive_timeout(Duration::from_secs(10))
            .keep_alive_while_idle(true);
        match endpoint.uri().scheme_str() {
            Some("https") => {
                let tls = match ca_pem {
                    Some(pem) => ClientTlsConfig::new().ca_certificate(Certificate::from_pem(pem)),
                    None => ClientTlsConfig::new().with_webpki_roots(),
                };
                endpoint = endpoint.tls_config(tls)?;
            }
            Some("http") if ca_pem.is_some() || token_file.is_some() => {
                return Err(SignalError::InsecureCredentials);
            }
            Some("http") => {}
            _ => return Err(SignalError::Address(databroker.to_string())),
        }
        let channel = endpoint.connect_lazy();
        let mut by_path: HashMap<String, Vec<Property>> = HashMap::new();
        for p in properties {
            by_path.entry(p.vss.clone()).or_default().push(p.clone());
        }
        let (updates, _) = broadcast::channel(1024);
        Ok(Self {
            client: ValClient::new(channel),
            token_file,
            by_path: Arc::new(by_path),
            updates,
            last_ts: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    async fn request<T>(&self, message: T) -> Result<Request<T>, tonic::Status> {
        let mut request = Request::new(message);
        if let Some(path) = &self.token_file {
            // A read from a FIFO or device can block a worker thread that cancelling the call
            // does not stop, and that holds up shutdown. Only read regular files.
            let metadata = tokio::fs::metadata(path).await.map_err(|error| {
                tonic::Status::unauthenticated(format!(
                    "cannot read Databroker token file: {error}"
                ))
            })?;
            if !metadata.is_file() {
                return Err(tonic::Status::unauthenticated(
                    "Databroker token file is not a regular file",
                ));
            }
            let token = tokio::fs::read_to_string(path).await.map_err(|error| {
                tonic::Status::unauthenticated(format!(
                    "cannot read Databroker token file: {error}"
                ))
            })?;
            let token = token.trim();
            if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_whitespace()) {
                return Err(tonic::Status::unauthenticated(
                    "invalid Databroker token file",
                ));
            }
            let mut value: tonic::metadata::MetadataValue<_> = format!("Bearer {token}")
                .parse()
                .map_err(|_| tonic::Status::unauthenticated("invalid Databroker token file"))?;
            value.set_sensitive(true);
            request.metadata_mut().insert("authorization", value);
        }
        Ok(request)
    }

    /// Updates for every mapped property, as they arrive from the databroker.
    pub fn subscribe(&self) -> broadcast::Receiver<vhal::VehiclePropValues> {
        self.updates.subscribe()
    }

    /// Updates for a new AAOS stream: first the properties last reported unavailable, then every
    /// later update. An outage is reported once to on-change properties, so a stream that opens
    /// after that report, such as the proxy connecting to a vxvhal that started without a
    /// broker, would otherwise keep showing their last values.
    pub fn open_stream(
        &self,
    ) -> (
        Option<vhal::VehiclePropValues>,
        broadcast::Receiver<vhal::VehiclePropValues>,
    ) {
        // Subscribe first: a value published after the snapshot then follows it on the stream,
        // and a value published before it has already cleared the property from the snapshot.
        let updates = self.updates.subscribe();
        (self.still_unavailable(), updates)
    }

    /// Every mapped property whose last report was unavailable, with that report's timestamp,
    /// so a later value still carries a newer one.
    fn still_unavailable(&self) -> Option<vhal::VehiclePropValues> {
        let last = self.last_ts.lock().expect("timestamp map lock");
        let values: Vec<_> = self
            .by_path
            .values()
            .flatten()
            .filter_map(|property| {
                let state = last.get(&(property.prop, property.area))?;
                state.unavailable.then(|| vhal::VehiclePropValue {
                    prop: property.prop,
                    area_id: property.area,
                    timestamp: state.emitted,
                    status: vhal::VehiclePropertyStatus::NotAvailableGeneral as i32,
                    ..Default::default()
                })
            })
            .collect();
        (!values.is_empty()).then_some(vhal::VehiclePropValues { values })
    }

    /// The current value of `property`, read from the databroker now. `Ok(None)` when the
    /// signal is absent, has no value yet, or has a value that does not convert.
    /// [`SignalError::Outdated`] when a newer value was already sent, so the caller can retry.
    pub async fn get(
        &self,
        property: &Property,
    ) -> Result<Option<vhal::VehiclePropValue>, SignalError> {
        let request = kuksa::GetValuesRequest {
            signal_ids: vec![kuksa::SignalId {
                signal: Some(kuksa::signal_id::Signal::Path(property.vss.clone())),
            }],
        };
        let response =
            // The deadline covers reading the token file as well as the call.
            match bounded_rpc(async {
                self.client
                    .clone()
                    .get_values(self.request(request).await?)
                    .await
            })
            .await
            {
                Ok(response) => response.into_inner(),
                Err(status) if status.code() == tonic::Code::NotFound => return Ok(None),
                Err(status) => return Err(status.into()),
            };
        self.current(property, response.data_points.first())
    }

    fn current(
        &self,
        property: &Property,
        dp: Option<&kuksa::Datapoint>,
    ) -> Result<Option<vhal::VehiclePropValue>, SignalError> {
        match dp.map(|dp| self.to_value(property, dp, Origin::Read)) {
            Some(Ok(value)) => Ok(Some(value)),
            None | Some(Err(Rejected::Invalid)) => Ok(None),
            Some(Err(Rejected::Outdated)) => Err(SignalError::Outdated),
        }
    }

    /// Forward a request to the actuator provider. Only broker updates feed the AAOS stream.
    pub async fn actuate(
        &self,
        property: &Property,
        value: kuksa::value::TypedValue,
    ) -> Result<(), tonic::Status> {
        let request = kuksa::ActuateRequest {
            signal_id: Some(kuksa::SignalId {
                signal: Some(kuksa::signal_id::Signal::Path(property.vss.clone())),
            }),
            value: Some(kuksa::Value {
                typed_value: Some(value),
            }),
        };
        // The deadline covers reading the token file, so a write ends within it once started.
        bounded_rpc(async {
            self.client
                .clone()
                .actuate(self.request(request).await?)
                .await
        })
        .await?;
        Ok(())
    }

    /// Whether the databroker answers.
    pub async fn healthy(&self) -> bool {
        bounded_rpc(async {
            self.client
                .clone()
                .get_server_info(self.request(kuksa::GetServerInfoRequest {}).await?)
                .await
        })
        .await
        .is_ok()
    }

    /// Follows the databroker until the process ends, resubscribing after any failure.
    pub async fn run(self) {
        let mut missing = HashSet::new();
        // Starts unreported, so a vxvhal started without a reachable broker reports it too.
        let mut outage = Outage::default();
        loop {
            let paths = match self.available_paths(&mut missing).await {
                Ok(paths) if !paths.is_empty() => paths,
                Ok(_) => {
                    self.publish_unavailable(outage.next_scope());
                    tokio::time::sleep(RESUBSCRIBE_AFTER).await;
                    continue;
                }
                Err(status) => {
                    tracing::warn!(%status, "cannot check databroker metadata");
                    self.publish_unavailable(outage.next_scope());
                    tokio::time::sleep(RESUBSCRIBE_AFTER).await;
                    continue;
                }
            };
            let request = kuksa::SubscribeRequest {
                signal_paths: paths.clone(),
                buffer_size: 0,
                filter: None,
            };
            let subscription = async {
                self.client
                    .clone()
                    .subscribe(self.request(request).await?)
                    .await
            };
            match bounded_rpc(subscription).await {
                Ok(response) => {
                    tracing::info!(signals = paths.len(), "subscribed to the databroker");
                    outage.live();
                    let mut stream = response.into_inner();
                    loop {
                        match stream.message().await {
                            Ok(Some(update)) => self.publish(update),
                            Ok(None) => {
                                tracing::warn!("databroker ended the subscription");
                                break;
                            }
                            Err(status) => {
                                tracing::warn!(%status, "databroker subscription failed");
                                break;
                            }
                        }
                    }
                }
                Err(status) => {
                    tracing::warn!(%status, ?paths, "cannot subscribe to the databroker")
                }
            }
            // The last published values are no longer backed by a live subscription.
            self.publish_unavailable(outage.next_scope());
            tokio::time::sleep(RESUBSCRIBE_AFTER).await;
        }
    }

    async fn available_paths<'a>(
        &'a self,
        missing: &mut HashSet<&'a str>,
    ) -> Result<Vec<String>, tonic::Status> {
        let mut client = self.client.clone();
        let mut paths = Vec::new();
        for path in self.by_path.keys() {
            let response = bounded_rpc(async {
                client
                    .list_metadata(
                        self.request(kuksa::ListMetadataRequest {
                            root: path.clone(),
                            filter: String::new(),
                        })
                        .await?,
                    )
                    .await
            })
            .await;
            let exists = match response {
                Ok(response) => response
                    .into_inner()
                    .metadata
                    .iter()
                    .any(|m| m.path == *path),
                Err(status) if status.code() == tonic::Code::NotFound => false,
                Err(status) => return Err(status),
            };
            if exists {
                missing.remove(path.as_str());
                paths.push(path.clone());
            } else if missing.insert(path.as_str()) {
                tracing::warn!(%path, "mapped VSS path is absent from the databroker");
            }
        }
        Ok(paths)
    }

    fn publish(&self, update: kuksa::SubscribeResponse) {
        let mut values = Vec::new();
        for (path, dp) in &update.entries {
            for property in self.by_path.get(path).into_iter().flatten() {
                if let Ok(v) = self.to_value(property, dp, Origin::Stream) {
                    values.push(v);
                }
            }
        }
        if !values.is_empty() {
            // No receiver means no AAOS stream is open yet; nothing is lost that `get` cannot read.
            let _ = self.updates.send(vhal::VehiclePropValues { values });
        }
    }

    fn publish_unavailable(&self, scope: Scope) {
        let values: Vec<_> = self
            .by_path
            .values()
            .flatten()
            .filter(|property| {
                scope == Scope::All || property.change_mode == ChangeMode::Continuous
            })
            .map(|property| vhal::VehiclePropValue {
                prop: property.prop,
                area_id: property.area,
                timestamp: self.unavailable_timestamp(property),
                status: vhal::VehiclePropertyStatus::NotAvailableGeneral as i32,
                ..Default::default()
            })
            .collect();
        if !values.is_empty() {
            let _ = self.updates.send(vhal::VehiclePropValues { values });
        }
    }

    fn to_value(
        &self,
        property: &Property,
        dp: &kuksa::Datapoint,
        origin: Origin,
    ) -> Result<vhal::VehiclePropValue, Rejected> {
        let typed = dp
            .value
            .as_ref()
            .and_then(|value| value.typed_value.as_ref())
            .ok_or(Rejected::Invalid)?;
        // Invalid values must not advance the ordering state.
        let mut value = property.convert(typed, 0).ok_or(Rejected::Invalid)?;
        value.timestamp = self.value_timestamp(property, dp.timestamp.as_ref(), origin, &value)?;
        Ok(value)
    }

    fn value_timestamp(
        &self,
        property: &Property,
        ts: Option<&prost_types::Timestamp>,
        origin: Origin,
        value: &vhal::VehiclePropValue,
    ) -> Result<i64, Rejected> {
        let source = match ts {
            Some(t) if (0..1_000_000_000).contains(&t.nanos) => Some(
                t.seconds
                    .checked_mul(1_000_000_000)
                    .and_then(|ns| ns.checked_add(i64::from(t.nanos)))
                    .ok_or(Rejected::Invalid)?,
            ),
            Some(_) => return Err(Rejected::Invalid),
            None => None,
        };
        let mut last = self.last_ts.lock().expect("timestamp map lock");
        let state = last.entry((property.prop, property.area)).or_default();
        if let (Some(source), Some(previous)) = (source, state.source) {
            if source < previous {
                return Err(Rejected::Outdated);
            }
            // The stream delivers in order, so a changed value with the same source time is newer;
            // the proxy and CarService would drop it if it reused the previous timestamp. A read
            // can finish after a newer streamed value, so a read that differs from the value
            // already sent is not trusted: the caller reads again.
            let changed = state.value.as_ref() != Some(value);
            if source == previous && !state.unavailable {
                match (changed, origin) {
                    (false, _) => return Ok(state.emitted),
                    (true, Origin::Read) => return Err(Rejected::Outdated),
                    (true, Origin::Stream) => {}
                }
            }
        }
        let next = state.emitted.checked_add(1).ok_or(Rejected::Invalid)?;
        // The proxy keeps the highest timestamp across vxvhal restarts, so use this host's clock
        // rather than the Databroker source timestamp, which can be older than a value sent
        // before the restart.
        state.emitted = now_ns().max(next);
        if source.is_some() {
            state.source = source;
        }
        state.unavailable = false;
        state.value = Some(value.clone());
        Ok(state.emitted)
    }

    fn unavailable_timestamp(&self, property: &Property) -> i64 {
        let mut last = self.last_ts.lock().expect("timestamp map lock");
        let state = last.entry((property.prop, property.area)).or_default();
        state.emitted = now_ns().max(state.emitted.saturating_add(1));
        state.unavailable = true;
        state.emitted
    }
}

fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod timeout_tests {
    use super::{Origin, Outage, Rejected, Scope, SignalError, Signals};
    use crate::mapping::{ChangeMode, Mapping, Property};
    use crate::pb::kuksa::{Datapoint, Value, value::TypedValue};
    use crate::pb::vhal;

    #[test]
    fn an_outage_reaches_every_property_once_then_repeats_for_continuous_ones() {
        let mut outage = Outage::default();
        assert_eq!(outage.next_scope(), Scope::All);
        assert_eq!(outage.next_scope(), Scope::Continuous);
        assert_eq!(outage.next_scope(), Scope::Continuous);
        outage.live();
        assert_eq!(outage.next_scope(), Scope::All);
    }

    #[tokio::test]
    async fn an_unreachable_broker_is_reported_until_continuous_clients_can_see_it() {
        let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
        // Nothing listens on port 1, so every attempt fails at once.
        let signals = Signals::new("http://127.0.0.1:1", &mapping.properties).unwrap();
        let mut updates = signals.subscribe();
        let task = tokio::spawn(signals.run());
        let mut next = async || {
            tokio::time::timeout(std::time::Duration::from_secs(5), updates.recv())
                .await
                .expect("no unavailability report")
                .unwrap()
                .values
        };
        let unavailable = vhal::VehiclePropertyStatus::NotAvailableGeneral as i32;
        let first = next().await;
        assert_eq!(first.len(), mapping.properties.len());
        assert!(first.iter().all(|v| v.status == unavailable));
        let repeated = next().await;
        let continuous = |prop| {
            mapping
                .properties
                .iter()
                .any(|p| p.prop == prop && p.change_mode == ChangeMode::Continuous)
        };
        assert_eq!(
            repeated.len(),
            mapping
                .properties
                .iter()
                .filter(|p| p.change_mode == ChangeMode::Continuous)
                .count()
        );
        assert!(
            repeated
                .iter()
                .all(|v| v.status == unavailable && continuous(v.prop))
        );
        for value in &repeated {
            let earlier = first.iter().find(|v| v.prop == value.prop).unwrap();
            assert!(value.timestamp > earlier.timestamp);
        }
        task.abort();
    }

    #[tokio::test]
    async fn a_changed_streamed_value_with_the_same_source_time_is_newer() {
        let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
        let property = speed(&mapping);
        let signals = Signals::new("http://127.0.0.1:55555", &mapping.properties).unwrap();
        let first = signals
            .to_value(
                property,
                &point(100, TypedValue::Float(36.0)),
                Origin::Stream,
            )
            .unwrap();
        let same = signals
            .to_value(
                property,
                &point(100, TypedValue::Float(36.0)),
                Origin::Stream,
            )
            .unwrap();
        assert_eq!(same.timestamp, first.timestamp);
        let changed = signals
            .to_value(
                property,
                &point(100, TypedValue::Float(72.0)),
                Origin::Stream,
            )
            .unwrap();
        assert!(changed.timestamp > first.timestamp);
        // A slow read of the earlier value must not be sent with the streamed value's timestamp.
        assert_eq!(
            signals.to_value(property, &point(100, TypedValue::Float(36.0)), Origin::Read),
            Err(Rejected::Outdated)
        );
        // A read of the streamed value is the same update.
        let read = signals
            .to_value(property, &point(100, TypedValue::Float(72.0)), Origin::Read)
            .unwrap();
        assert_eq!(read.timestamp, changed.timestamp);
    }

    #[tokio::test]
    async fn a_stream_opened_during_an_outage_hears_about_it() {
        let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
        let property = speed(&mapping);
        let signals = Signals::new("http://127.0.0.1:1", &mapping.properties).unwrap();
        let (snapshot, _) = signals.open_stream();
        assert!(snapshot.is_none(), "nothing to replay before any outage");
        // The first report reaches every property, but no stream is open to receive it.
        signals.publish_unavailable(Scope::All);
        let (snapshot, mut updates) = signals.open_stream();
        let snapshot = snapshot.expect("the outage is replayed").values;
        assert_eq!(snapshot.len(), mapping.properties.len());
        let unavailable = vhal::VehiclePropertyStatus::NotAvailableGeneral as i32;
        assert!(snapshot.iter().all(|v| v.status == unavailable));
        // Replaying does not move timestamps, so the next value is still newer.
        let replayed = snapshot.iter().find(|v| v.prop == property.prop).unwrap();
        let value = signals
            .to_value(
                property,
                &point(100, TypedValue::Float(36.0)),
                Origin::Stream,
            )
            .unwrap();
        assert!(value.timestamp > replayed.timestamp);
        assert!(updates.try_recv().is_err(), "the snapshot is not broadcast");
        // A recovered property is no longer replayed.
        let (snapshot, _) = signals.open_stream();
        let snapshot = snapshot.unwrap().values;
        assert_eq!(snapshot.len(), mapping.properties.len() - 1);
        assert!(snapshot.iter().all(|v| v.prop != property.prop));
    }

    fn speed(mapping: &Mapping) -> &Property {
        mapping
            .properties
            .iter()
            .find(|p| p.vss == "Vehicle.Speed")
            .unwrap()
    }

    fn point(seconds: i64, value: TypedValue) -> Datapoint {
        Datapoint {
            timestamp: Some(prost_types::Timestamp { seconds, nanos: 0 }),
            value: Some(Value {
                typed_value: Some(value),
            }),
        }
    }

    #[tokio::test]
    async fn timestamps_reject_old_values_and_recover_after_disconnect() {
        let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
        let property = speed(&mapping);
        let signals = Signals::new("http://127.0.0.1:55555", &mapping.properties).unwrap();
        let first = signals
            .to_value(
                property,
                &point(100, TypedValue::Float(36.0)),
                Origin::Stream,
            )
            .unwrap();
        let duplicate = signals
            .to_value(
                property,
                &point(100, TypedValue::Float(36.0)),
                Origin::Stream,
            )
            .unwrap();
        assert_eq!(first.timestamp, duplicate.timestamp);
        assert_eq!(
            signals.to_value(
                property,
                &point(99, TypedValue::Float(72.0)),
                Origin::Stream
            ),
            Err(Rejected::Outdated)
        );
        // An invalid value with a newer timestamp cannot suppress a valid update.
        assert_eq!(
            signals.to_value(
                property,
                &point(200, TypedValue::String("invalid".into())),
                Origin::Stream
            ),
            Err(Rejected::Invalid)
        );
        let newer = signals
            .to_value(
                property,
                &point(101, TypedValue::Float(72.0)),
                Origin::Stream,
            )
            .unwrap();
        assert!(newer.timestamp > first.timestamp);
        let unavailable = signals.unavailable_timestamp(property);
        assert!(unavailable > newer.timestamp);
        let recovered = signals
            .to_value(
                property,
                &point(101, TypedValue::Float(72.0)),
                Origin::Stream,
            )
            .unwrap();
        assert!(recovered.timestamp > unavailable);
        assert_eq!(
            signals.to_value(
                property,
                &point(100, TypedValue::Float(36.0)),
                Origin::Stream
            ),
            Err(Rejected::Outdated)
        );
    }

    #[tokio::test]
    async fn restarted_bridge_does_not_send_timestamps_the_proxy_has_passed() {
        let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
        let property = speed(&mapping);
        let before = Signals::new("http://127.0.0.1:55555", &mapping.properties).unwrap();
        // A quiet signal keeps its old Databroker source timestamp across a disconnect.
        before
            .to_value(
                property,
                &point(100, TypedValue::Float(36.0)),
                Origin::Stream,
            )
            .unwrap();
        let unavailable = before.unavailable_timestamp(property);
        // A restarted vxvhal has no ordering state, but the proxy remembers `unavailable` and
        // drops anything older.
        let after = Signals::new("http://127.0.0.1:55555", &mapping.properties).unwrap();
        let replayed = after
            .to_value(
                property,
                &point(100, TypedValue::Float(36.0)),
                Origin::Stream,
            )
            .unwrap();
        assert!(replayed.timestamp >= unavailable);
    }

    #[tokio::test]
    async fn an_outdated_read_asks_the_caller_to_retry() {
        let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
        let property = speed(&mapping);
        let signals = Signals::new("http://127.0.0.1:55555", &mapping.properties).unwrap();
        // The stream has already sent a newer value when a slower read returns.
        signals
            .to_value(
                property,
                &point(101, TypedValue::Float(72.0)),
                Origin::Stream,
            )
            .unwrap();
        assert!(matches!(
            signals.current(property, Some(&point(100, TypedValue::Float(36.0)))),
            Err(SignalError::Outdated)
        ));
        assert!(matches!(signals.current(property, None), Ok(None)));
        assert!(matches!(
            signals.current(property, Some(&point(102, TypedValue::String("x".into())))),
            Ok(None)
        ));
    }

    #[tokio::test]
    async fn a_token_path_that_is_not_a_regular_file_is_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        // Reading a FIFO with no writer would block until one opens it.
        let made = std::process::Command::new("mkfifo")
            .arg(&token)
            .status()
            .unwrap();
        assert!(made.success());
        let mapping = Mapping::parse(include_str!("../mappings/default.yaml")).unwrap();
        let signals = Signals::with_credentials(
            "https://127.0.0.1:1",
            &mapping.properties,
            None,
            Some(token.clone()),
        )
        .unwrap();
        let property = speed(&mapping);
        let started = std::time::Instant::now();
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            signals.actuate(property, TypedValue::Float(1.0)),
        )
        .await
        .expect("the write should not wait for the FIFO")
        .unwrap_err();
        assert_eq!(error.code(), tonic::Code::Unauthenticated);
        assert!(error.message().contains("not a regular file"));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(4), signals.get(property))
                .await
                .expect("the read should not wait for the FIFO")
                .is_err()
        );
    }

    #[tokio::test]
    async fn health_check_returns_when_broker_stalls() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (_connection, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let signals = Signals::new(&format!("http://{address}"), &[]).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(4), signals.healthy())
            .await
            .expect("health check should have a deadline");
        assert!(!result);
        server.abort();
    }
}
