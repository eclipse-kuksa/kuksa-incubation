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

//! The `VehicleServer` gRPC service that AAOS's `GRPCVehicleHardware` calls.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::{Stream, StreamExt};
use tonic::{Request, Response, Status};

use crate::mapping::{Access, Property, prop_configs};
use crate::pb::kuksa;
use crate::pb::vhal::{self, vehicle_server_server::VehicleServer};
use crate::signals::{SignalError, Signals};

/// How long one `SetValues` call may keep starting writes. AAOS answers `TRY_AGAIN` itself for a
/// request still pending after 30 s and CarService then retries it, so a call must finish well
/// before that: a write already sent ends within the 2 s broker deadline after this.
const SET_VALUES_BUDGET: Duration = Duration::from_secs(10);
/// Actuation requests in flight to the databroker, across every `SetValues` call.
const MAX_CONCURRENT_WRITES: usize = 16;

/// Sends an actuation request to the databroker.
#[tonic::async_trait]
pub trait Actuator: Send + Sync + 'static {
    async fn actuate(
        &self,
        property: &Property,
        value: kuksa::value::TypedValue,
    ) -> Result<(), tonic::Status>;
}

#[tonic::async_trait]
impl Actuator for Signals {
    async fn actuate(
        &self,
        property: &Property,
        value: kuksa::value::TypedValue,
    ) -> Result<(), tonic::Status> {
        Signals::actuate(self, property, value).await
    }
}

/// Aborts the task when dropped, so a cancelled `SetValues` call stops its writes.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

type Stream_<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send + 'static>>;

/// The Vehicle HAL service backed by [`Signals`].
#[derive(Clone)]
pub struct Vhal {
    properties: Arc<HashMap<(i32, i32), Property>>,
    signals: Signals,
    actuator: Arc<dyn Actuator>,
    writes: Arc<Semaphore>,
    /// What AAOS has subscribed to, for `Dump`. Updates go to every open stream regardless:
    /// AAOS's DefaultVehicleHal filters by its own subscriptions.
    subscribed: Arc<Mutex<HashSet<(i32, i32)>>>,
}

impl Vhal {
    pub fn new(properties: HashMap<(i32, i32), Property>, signals: Signals) -> Self {
        let actuator = Arc::new(signals.clone());
        Self::with_actuator(properties, signals, actuator)
    }

    fn with_actuator(
        properties: HashMap<(i32, i32), Property>,
        signals: Signals,
        actuator: Arc<dyn Actuator>,
    ) -> Self {
        Self {
            properties: Arc::new(properties),
            signals,
            actuator,
            writes: Arc::new(Semaphore::new(MAX_CONCURRENT_WRITES)),
            subscribed: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    fn property(&self, prop: i32, area: i32) -> Option<&Property> {
        self.properties.get(&(prop, area))
    }

    /// One write. `TRY_AGAIN` means it was not sent; `INTERNAL_ERROR` means it may have been
    /// applied; `OK` means the databroker accepted it, not that the actuator applied it.
    async fn set_value(
        &self,
        value: Option<vhal::VehiclePropValue>,
        deadline: Instant,
    ) -> vhal::StatusCode {
        let Some(value) = value else {
            return vhal::StatusCode::InvalidArg;
        };
        let Some(property) = self.property(value.prop, value.area_id).cloned() else {
            return vhal::StatusCode::InvalidArg;
        };
        if property.access != Access::ReadWrite {
            return vhal::StatusCode::AccessDenied;
        }
        let Some(converted) = property.to_actuation(&value) else {
            return vhal::StatusCode::InvalidArg;
        };
        let permit = match tokio::time::timeout_at(deadline, self.writes.clone().acquire_owned())
            .await
        {
            Ok(Ok(permit)) if Instant::now() < deadline => permit,
            _ => {
                tracing::warn!(property = %property.name, "SetValues budget spent; write not sent");
                return vhal::StatusCode::TryAgain;
            }
        };
        let actuator = self.actuator.clone();
        let name = property.name.clone();
        // A panic while writing fails only this request.
        let mut task = AbortOnDrop(tokio::spawn(async move {
            let _permit = permit;
            actuator.actuate(&property, converted).await
        }));
        match (&mut task.0).await {
            Ok(Ok(())) => vhal::StatusCode::Ok,
            Ok(Err(error)) => {
                tracing::warn!(%error, property = %name, "actuation request failed");
                actuation_status(error.code())
            }
            Err(error) => {
                tracing::error!(%error, property = %name, "actuation task failed; the write may have been applied");
                vhal::StatusCode::InternalError
            }
        }
    }
}
fn actuation_status(code: tonic::Code) -> vhal::StatusCode {
    match code {
        tonic::Code::Unavailable => vhal::StatusCode::NotAvailable,
        tonic::Code::InvalidArgument | tonic::Code::NotFound => vhal::StatusCode::InvalidArg,
        tonic::Code::PermissionDenied => vhal::StatusCode::AccessDenied,
        _ => vhal::StatusCode::InternalError,
    }
}

fn status(code: vhal::StatusCode) -> vhal::VehicleHalCallStatus {
    vhal::VehicleHalCallStatus {
        status_code: code as i32,
    }
}

#[tonic::async_trait]
impl VehicleServer for Vhal {
    type GetAllPropertyConfigStream = Stream_<vhal::VehiclePropConfig>;

    async fn get_all_property_config(
        &self,
        _: Request<()>,
    ) -> Result<Response<Self::GetAllPropertyConfigStream>, Status> {
        let configs = prop_configs(self.properties.values());
        Ok(Response::new(Box::pin(tokio_stream::iter(
            configs.into_iter().map(Ok),
        ))))
    }

    async fn set_values(
        &self,
        request: Request<vhal::VehiclePropValueRequests>,
    ) -> Result<Response<vhal::SetValueResults>, Status> {
        let requests = request.into_inner().requests;
        let deadline = Instant::now() + SET_VALUES_BUDGET;
        let ids: Vec<i64> = requests.iter().map(|r| r.request_id).collect();
        // Writes to one VSS path keep request order; different paths run concurrently.
        let mut groups: HashMap<Option<String>, Vec<_>> = HashMap::new();
        for (index, request) in requests.into_iter().enumerate() {
            let path = request
                .value
                .as_ref()
                .and_then(|value| self.property(value.prop, value.area_id))
                .map(|property| property.vss.clone());
            groups.entry(path).or_default().push((index, request.value));
        }
        // Dropping the set when the call is cancelled aborts its writes.
        let mut tasks = JoinSet::new();
        for group in groups.into_values() {
            let service = self.clone();
            tasks.spawn(async move {
                let mut done = Vec::with_capacity(group.len());
                for (index, value) in group {
                    done.push((index, service.set_value(value, deadline).await));
                }
                done
            });
        }
        let mut statuses = vec![None; ids.len()];
        while let Some(done) = tasks.join_next().await {
            match done {
                Ok(done) => {
                    for (index, status) in done {
                        statuses[index] = Some(status);
                    }
                }
                Err(error) => tracing::error!(%error, "SetValues group failed"),
            }
        }
        // Every request gets a result; one whose outcome is unknown may have been applied.
        let results = ids
            .into_iter()
            .zip(statuses)
            .map(|(request_id, status)| vhal::SetValueResult {
                request_id,
                status: status.unwrap_or(vhal::StatusCode::InternalError) as i32,
            })
            .collect();
        Ok(Response::new(vhal::SetValueResults { results }))
    }

    async fn get_values(
        &self,
        request: Request<vhal::VehiclePropValueRequests>,
    ) -> Result<Response<vhal::GetValueResults>, Status> {
        let mut results = Vec::new();
        for r in request.into_inner().requests {
            let Some(asked) = r.value else {
                results.push(result(r.request_id, vhal::StatusCode::InvalidArg, None));
                continue;
            };
            let Some(property) = self.property(asked.prop, asked.area_id) else {
                results.push(result(r.request_id, vhal::StatusCode::InvalidArg, None));
                continue;
            };
            results.push(match self.signals.get(property).await {
                Ok(Some(value)) => result(r.request_id, vhal::StatusCode::Ok, Some(value)),
                Ok(None) => result(r.request_id, vhal::StatusCode::NotAvailable, None),
                // A newer value was already streamed; the caller reads again.
                Err(SignalError::Outdated) => {
                    tracing::debug!(property = %property.name, "get raced a newer stream value");
                    result(r.request_id, vhal::StatusCode::TryAgain, None)
                }
                Err(e) => {
                    tracing::warn!(error = %e, property = %property.name, "get failed");
                    result(r.request_id, vhal::StatusCode::TryAgain, None)
                }
            });
        }
        Ok(Response::new(vhal::GetValueResults { results }))
    }

    async fn update_sample_rate(
        &self,
        request: Request<vhal::UpdateSampleRateRequest>,
    ) -> Result<Response<vhal::VehicleHalCallStatus>, Status> {
        let r = request.into_inner();
        // Updates are pushed as the databroker sends them; the rate is accepted, not enforced.
        Ok(Response::new(status(
            match self.property(r.prop, r.area_id) {
                Some(_) => vhal::StatusCode::Ok,
                None => vhal::StatusCode::InvalidArg,
            },
        )))
    }

    async fn check_health(
        &self,
        _: Request<()>,
    ) -> Result<Response<vhal::VehicleHalCallStatus>, Status> {
        Ok(Response::new(status(if self.signals.healthy().await {
            vhal::StatusCode::Ok
        } else {
            vhal::StatusCode::TryAgain
        })))
    }

    async fn dump(
        &self,
        _: Request<vhal::DumpOptions>,
    ) -> Result<Response<vhal::DumpResult>, Status> {
        let subscribed = self.subscribed.lock().expect("subscription lock").clone();
        let mut lines: Vec<String> = self
            .properties
            .values()
            .map(|p| {
                let sub = if subscribed.contains(&(p.prop, p.area)) {
                    " subscribed"
                } else {
                    ""
                };
                format!("{} {:#x} area {} <- {}{sub}", p.name, p.prop, p.area, p.vss)
            })
            .collect();
        lines.sort();
        Ok(Response::new(vhal::DumpResult {
            caller_should_dump_state: true,
            buffer: format!(
                "vxvhal {}\n{}\n",
                env!("CARGO_PKG_VERSION"),
                lines.join("\n")
            ),
            refresh_property_configs: false,
        }))
    }

    type StartPropertyValuesStreamStream = Stream_<vhal::VehiclePropValues>;

    async fn start_property_values_stream(
        &self,
        _: Request<()>,
    ) -> Result<Response<Self::StartPropertyValuesStreamStream>, Status> {
        // Properties already reported unavailable come first, for a stream opened mid-outage.
        let (unavailable, updates) = self.signals.open_stream();
        // A slow reader that falls behind skips the values it missed; the next ones still flow.
        let updates = BroadcastStream::new(updates).filter_map(|result| match result {
            Ok(values) => Some(Ok(values)),
            Err(error) => {
                tracing::warn!(%error, "property stream reader fell behind; updates were skipped");
                None
            }
        });
        let stream = tokio_stream::iter(unavailable.map(Ok)).chain(updates);
        Ok(Response::new(Box::pin(stream)))
    }

    async fn subscribe(
        &self,
        request: Request<vhal::SubscribeRequest>,
    ) -> Result<Response<vhal::VehicleHalCallStatus>, Status> {
        let Some(options) = request.into_inner().options else {
            return Ok(Response::new(status(vhal::StatusCode::InvalidArg)));
        };
        let areas = if options.area_ids.is_empty() {
            self.properties
                .keys()
                .filter_map(|(prop, area)| (*prop == options.prop_id).then_some(*area))
                .collect::<Vec<_>>()
        } else {
            options.area_ids
        };
        if areas.is_empty()
            || areas
                .iter()
                .any(|a| self.property(options.prop_id, *a).is_none())
        {
            return Ok(Response::new(status(vhal::StatusCode::InvalidArg)));
        }
        let mut subscribed = self.subscribed.lock().expect("subscription lock");
        subscribed.extend(areas.into_iter().map(|a| (options.prop_id, a)));
        Ok(Response::new(status(vhal::StatusCode::Ok)))
    }

    async fn unsubscribe(
        &self,
        request: Request<vhal::UnsubscribeRequest>,
    ) -> Result<Response<vhal::VehicleHalCallStatus>, Status> {
        let r = request.into_inner();
        self.subscribed
            .lock()
            .expect("subscription lock")
            .remove(&(r.prop_id, r.area_id));
        Ok(Response::new(status(vhal::StatusCode::Ok)))
    }

    async fn get_min_max_supported_values(
        &self,
        _: Request<vhal::GetMinMaxSupportedValuesRequest>,
    ) -> Result<Response<vhal::GetMinMaxSupportedValuesResult>, Status> {
        Err(Status::unimplemented(
            "no mapped property declares supported-value info",
        ))
    }

    async fn get_supported_values_lists(
        &self,
        _: Request<vhal::GetSupportedValuesListsRequest>,
    ) -> Result<Response<vhal::GetSupportedValuesListsResult>, Status> {
        Err(Status::unimplemented(
            "no mapped property declares supported-value info",
        ))
    }

    type StartSupportedValuesChangeStreamStream = Stream_<vhal::SupportedValuesChange>;

    async fn start_supported_values_change_stream(
        &self,
        _: Request<()>,
    ) -> Result<Response<Self::StartSupportedValuesChangeStreamStream>, Status> {
        // Nothing changes: an empty stream that stays open is what a caller expects.
        Ok(Response::new(Box::pin(tokio_stream::pending())))
    }
}

fn result(
    request_id: i64,
    code: vhal::StatusCode,
    value: Option<vhal::VehiclePropValue>,
) -> vhal::GetValueResult {
    vhal::GetValueResult {
        request_id,
        status: code as i32,
        value,
    }
}

#[cfg(test)]
mod actuation_tests {
    use super::{Actuator, Signals, Vhal, actuation_status, kuksa, vhal, vhal::StatusCode};
    use crate::mapping::{Mapping, Property};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tonic::Code;
    use vhal::vehicle_server_server::VehicleServer;

    type Reply = Pin<Box<dyn Future<Output = Result<(), tonic::Status>> + Send>>;
    type Replies = Box<dyn Fn(&str, f64) -> Reply + Send + Sync>;

    /// Records each write and how many run at once; `reply` decides what each one does.
    struct Fake {
        seen: Mutex<Vec<(String, f64)>>,
        running: AtomicUsize,
        peak: AtomicUsize,
        reply: Replies,
    }

    struct Running<'a>(&'a AtomicUsize);

    impl Drop for Running<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[tonic::async_trait]
    impl Actuator for Fake {
        async fn actuate(
            &self,
            property: &Property,
            value: kuksa::value::TypedValue,
        ) -> Result<(), tonic::Status> {
            let kuksa::value::TypedValue::Float(value) = value else {
                panic!("the test mapping writes floats");
            };
            let value = f64::from(value);
            self.seen
                .lock()
                .unwrap()
                .push((property.vss.clone(), value));
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            let _running = Running(&self.running);
            (self.reply)(&property.vss, value).await
        }
    }

    /// `props` writable float properties numbered from 1000, each mapped to the VSS path
    /// `vss(i)`.
    fn service(
        props: usize,
        vss: impl Fn(usize) -> String,
        reply: impl Fn(&str, f64) -> Reply + Send + Sync + 'static,
    ) -> (Vhal, Arc<Fake>) {
        let rows: String = (0..props)
            .map(|i| {
                format!(
                    "\n  - {{name: P{i}, prop: {}, area: 0, vss: {}, type: float, access: read_write, change_mode: on_change}}",
                    1000 + i,
                    vss(i)
                )
            })
            .collect();
        let mapping = Mapping::parse(&format!("properties:{rows}")).unwrap();
        let signals = Signals::new("http://127.0.0.1:55555", &mapping.properties).unwrap();
        let fake = Arc::new(Fake {
            seen: Mutex::default(),
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            reply: Box::new(reply),
        });
        let vhal = Vhal::with_actuator(mapping.index(), signals, fake.clone());
        (vhal, fake)
    }

    fn sleep(seconds: u64) -> Reply {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            Ok(())
        })
    }

    /// Requests numbered from 0, writing `value` to property `1000 + prop`.
    fn requests(writes: &[(usize, f32)]) -> tonic::Request<vhal::VehiclePropValueRequests> {
        tonic::Request::new(vhal::VehiclePropValueRequests {
            requests: writes
                .iter()
                .enumerate()
                .map(|(id, &(prop, value))| vhal::VehiclePropValueRequest {
                    request_id: id as i64,
                    value: Some(vhal::VehiclePropValue {
                        prop: 1000 + prop as i32,
                        float_values: vec![value],
                        ..Default::default()
                    }),
                })
                .collect(),
        })
    }

    async fn statuses(vhal: &Vhal, writes: &[(usize, f32)]) -> Vec<StatusCode> {
        let results = vhal
            .set_values(requests(writes))
            .await
            .unwrap()
            .into_inner();
        results
            .results
            .iter()
            .enumerate()
            .map(|(id, result)| {
                assert_eq!(result.request_id, id as i64, "results keep request order");
                StatusCode::try_from(result.status).unwrap()
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn properties_sharing_a_path_are_written_in_order_one_at_a_time() {
        let (vhal, fake) = service(2, |_| "Shared".into(), |_, _| sleep(1));
        let got = statuses(&vhal, &[(0, 1.0), (1, 2.0), (0, 3.0)]).await;
        assert_eq!(got, vec![StatusCode::Ok; 3]);
        let values: Vec<_> = fake.seen.lock().unwrap().iter().map(|(_, v)| *v).collect();
        assert_eq!(values, vec![1.0, 2.0, 3.0]);
        assert_eq!(fake.peak.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn independent_paths_share_one_limit_across_calls() {
        let (vhal, fake) = service(24, |i| format!("S{i}"), |_, _| sleep(1));
        let first: Vec<_> = (0..20).map(|i| (i, 1.0)).collect();
        let second: Vec<_> = (4..24).map(|i| (i, 2.0)).collect();
        let (a, b) = tokio::join!(statuses(&vhal, &first), statuses(&vhal, &second));
        assert_eq!(a, vec![StatusCode::Ok; 20]);
        assert_eq!(b, vec![StatusCode::Ok; 20]);
        assert_eq!(fake.peak.load(Ordering::SeqCst), 16);
    }

    #[tokio::test]
    async fn a_panicking_write_fails_only_its_own_request() {
        let (vhal, fake) = service(
            2,
            |i| format!("S{i}"),
            |_, value| {
                if value == 2.0 {
                    panic!("actuator bug");
                }
                Box::pin(async { Ok(()) })
            },
        );
        let got = statuses(&vhal, &[(0, 1.0), (0, 2.0), (0, 3.0), (1, 1.0)]).await;
        assert_eq!(
            got,
            vec![
                StatusCode::Ok,
                StatusCode::InternalError,
                StatusCode::Ok,
                StatusCode::Ok
            ]
        );
        assert_eq!(fake.seen.lock().unwrap().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn writes_not_started_within_the_budget_are_not_sent() {
        // Each write times out at the broker deadline, so its outcome is unknown.
        let (vhal, fake) = service(
            1,
            |_| "S0".into(),
            |_, _| {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Err(tonic::Status::deadline_exceeded(
                        "Databroker request timed out",
                    ))
                })
            },
        );
        let start = tokio::time::Instant::now();
        let writes: Vec<_> = (0..8).map(|i| (0, i as f32)).collect();
        let got = statuses(&vhal, &writes).await;
        let mut expected = vec![StatusCode::InternalError; 5];
        expected.extend([StatusCode::TryAgain; 3]);
        assert_eq!(got, expected);
        assert_eq!(fake.seen.lock().unwrap().len(), 5);
        assert!(start.elapsed() <= Duration::from_secs(12));
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_call_stops_its_writes() {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = dropped.clone();
        let (vhal, fake) = service(
            1,
            |_| "S0".into(),
            move |_, _| {
                struct Flag(Arc<AtomicBool>);
                impl Drop for Flag {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let flag = Flag(flag.clone());
                Box::pin(async move {
                    let _flag = flag;
                    std::future::pending().await
                })
            },
        );
        let call = tokio::spawn(async move { statuses(&vhal, &[(0, 1.0), (0, 2.0)]).await });
        while fake.seen.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            dropped.load(Ordering::SeqCst),
            "the write in flight is aborted"
        );
        assert_eq!(fake.seen.lock().unwrap().len(), 1, "no new write starts");
        assert_eq!(fake.running.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn databroker_errors_map_to_vhal_statuses() {
        for (grpc, vhal) in [
            (Code::Unavailable, StatusCode::NotAvailable),
            (Code::InvalidArgument, StatusCode::InvalidArg),
            (Code::NotFound, StatusCode::InvalidArg),
            (Code::PermissionDenied, StatusCode::AccessDenied),
            (Code::DeadlineExceeded, StatusCode::InternalError),
            (Code::Unauthenticated, StatusCode::InternalError),
        ] {
            assert_eq!(actuation_status(grpc), vhal);
        }
    }
}

#[cfg(test)]
mod subscription_tests {
    use super::{Signals, Vhal, vhal, vhal::vehicle_server_server::VehicleServer};
    use crate::mapping::Mapping;
    use tokio_stream::StreamExt;

    #[tokio::test]
    async fn areas_of_one_property_are_sent_as_one_config() {
        let mapping = Mapping::parse(
            "properties:\n  - {name: Left, prop: 123, area: 1, vss: A, type: float, change_mode: on_change}\n  - {name: Right, prop: 123, area: 2, vss: B, type: float, change_mode: on_change}",
        )
        .unwrap();
        let signals = Signals::new("http://127.0.0.1:55555", &mapping.properties).unwrap();
        let service = Vhal::new(mapping.index(), signals);
        let configs: Vec<_> = service
            .get_all_property_config(tonic::Request::new(()))
            .await
            .unwrap()
            .into_inner()
            .collect()
            .await;
        assert_eq!(configs.len(), 1);
        let areas = &configs[0].as_ref().unwrap().area_configs;
        assert_eq!(areas.iter().map(|a| a.area_id).collect::<Vec<_>>(), [1, 2]);
    }

    #[tokio::test]
    async fn empty_areas_subscribe_to_all_mapped_areas() {
        let mapping = Mapping::parse(
            "properties:\n  - {name: Left, prop: 123, area: 1, vss: A, type: float, change_mode: on_change}\n  - {name: Right, prop: 123, area: 2, vss: B, type: float, change_mode: on_change}",
        )
        .unwrap();
        let signals = Signals::new("http://127.0.0.1:55555", &mapping.properties).unwrap();
        let service = Vhal::new(mapping.index(), signals);
        let request = vhal::SubscribeRequest {
            options: Some(vhal::SubscribeOptions {
                prop_id: 123,
                ..Default::default()
            }),
        };
        let result = service
            .subscribe(tonic::Request::new(request))
            .await
            .unwrap();
        assert_eq!(result.into_inner().status_code, vhal::StatusCode::Ok as i32);
        let unknown = vhal::SubscribeRequest {
            options: Some(vhal::SubscribeOptions {
                prop_id: 999,
                ..Default::default()
            }),
        };
        let result = service
            .subscribe(tonic::Request::new(unknown))
            .await
            .unwrap();
        assert_eq!(
            result.into_inner().status_code,
            vhal::StatusCode::InvalidArg as i32
        );
        let subscriptions = service.subscribed.lock().unwrap();
        assert!(subscriptions.contains(&(123, 1)));
        assert!(subscriptions.contains(&(123, 2)));
        assert_eq!(subscriptions.len(), 2);
    }
}
