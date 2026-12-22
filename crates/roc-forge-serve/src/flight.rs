//! Native Apache Arrow Flight gRPC server (`tonic` + `arrow-flight`) driven by any `ServiceEngine`.
//!
//! Translates `GetFlightInfo`, `DoGet`, `DoPut`, and `DoAction` directly into pure-Roc
//! `FlightOp` / `FlightDirective` calls while keeping Arrow `RecordBatch` buffers in native
//! Rust memory and automatically enforcing CLS column drops (`identity.cls_drop`).

use std::pin::Pin;
use std::sync::Arc;

use arrow_array::RecordBatch;
use arrow_flight::decode::FlightRecordBatchStream;
use arrow_flight::encode::FlightDataEncoderBuilder;
use arrow_flight::flight_service_server::{FlightService, FlightServiceServer};
use arrow_flight::{
    Action, ActionType, Criteria, Empty, FlightData, FlightDescriptor, FlightEndpoint, FlightInfo,
    HandshakeRequest, HandshakeResponse, PollInfo, PutResult, SchemaResult, Ticket,
};
use futures_util::{Stream, StreamExt as _, TryStreamExt as _};
use tonic::{Request, Response, Status, Streaming};

use crate::engine::{ServiceEngine, build_record_batch_from_json};
use crate::server::RequestAuthHook;
use crate::spec::{FlightDirective, FlightOp, ServiceIdentity};

type BoxFlightStream<T> = Pin<Box<dyn Stream<Item = Result<T, Status>> + Send + 'static>>;

/// Tonic Arrow Flight service adapter for a pure-Roc `ServiceEngine`.
pub struct RocFlightService {
    engine: Arc<dyn ServiceEngine>,
    auth_hook: Arc<dyn RequestAuthHook>,
}

impl RocFlightService {
    pub fn new(engine: Arc<dyn ServiceEngine>, auth_hook: Arc<dyn RequestAuthHook>) -> Self {
        Self { engine, auth_hook }
    }

    pub fn into_server(self) -> FlightServiceServer<Self> {
        FlightServiceServer::new(self)
    }

    fn verify_metadata(&self, metadata: &tonic::metadata::MetadataMap, op: &str) -> Result<ServiceIdentity, Status> {
        let mut headers = std::collections::BTreeMap::new();
        for kv in metadata.iter() {
            if let tonic::metadata::KeyAndValueRef::Ascii(k, v) = kv
                && let Ok(val_str) = v.to_str()
            {
                headers.insert(k.as_str().to_ascii_lowercase(), val_str.to_owned());
            }
        }
        self.auth_hook
            .verify_request("POST", op, &headers)
            .map_err(|e| Status::unauthenticated(e.to_string()))
    }
}

#[tonic::async_trait]
impl FlightService for RocFlightService {
    type HandshakeStream = BoxFlightStream<HandshakeResponse>;
    type ListFlightsStream = BoxFlightStream<FlightInfo>;
    type DoGetStream = BoxFlightStream<FlightData>;
    type DoPutStream = BoxFlightStream<PutResult>;
    type DoActionStream = BoxFlightStream<arrow_flight::Result>;
    type ListActionsStream = BoxFlightStream<ActionType>;
    type DoExchangeStream = BoxFlightStream<FlightData>;

    async fn handshake(
        &self,
        _request: Request<Streaming<HandshakeRequest>>,
    ) -> Result<Response<Self::HandshakeStream>, Status> {
        Err(Status::unimplemented("Arrow Flight Handshake not required; pass bearer/signed metadata"))
    }

    async fn list_flights(
        &self,
        request: Request<Criteria>,
    ) -> Result<Response<Self::ListFlightsStream>, Status> {
        let _id = self.verify_metadata(request.metadata(), "/arrow.flight.protocol.FlightService/ListFlights")?;
        let datasets = self.engine.service_spec().flight.datasets;
        let items: Vec<Result<FlightInfo, Status>> = datasets
            .into_iter()
            .map(|ds| {
                let ticket = serde_json::json!({ "dataset": ds });
                Ok(FlightInfo::new()
                    .with_descriptor(FlightDescriptor::new_path(vec![ds]))
                    .with_endpoint(FlightEndpoint::new().with_ticket(Ticket::new(ticket.to_string().into_bytes()))))
            })
            .collect();
        Ok(Response::new(Box::pin(futures_util::stream::iter(items))))
    }

    async fn get_flight_info(
        &self,
        request: Request<FlightDescriptor>,
    ) -> Result<Response<FlightInfo>, Status> {
        let identity = self.verify_metadata(
            request.metadata(),
            "/arrow.flight.protocol.FlightService/GetFlightInfo",
        )?;
        let desc = request.into_inner();
        let cmd = String::from_utf8_lossy(&desc.cmd).into_owned();
        let op = FlightOp::GetFlightInfo {
            path: desc.path.clone(),
            cmd,
        };
        let directive = self
            .engine
            .handle_flight(op, &identity)
            .await
            .map_err(|e| Status::internal(e.to_string()))?;

        match directive {
            FlightDirective::Info {
                dataset,
                ticket,
                total_records,
            } => {
                let info = FlightInfo::new()
                    .with_descriptor(FlightDescriptor::new_path(vec![dataset]))
                    .with_total_records(total_records)
                    .with_endpoint(
                        FlightEndpoint::new()
                            .with_ticket(Ticket::new(ticket.to_string().into_bytes())),
                    );
                Ok(Response::new(info))
            }
            FlightDirective::Error { code, message } => Err(map_flight_status(&code, message)),
            other => Err(Status::internal(format!(
                "unexpected FlightDirective for GetFlightInfo: {other:?}"
            ))),
        }
    }

    async fn poll_flight_info(
        &self,
        _request: Request<FlightDescriptor>,
    ) -> Result<Response<PollInfo>, Status> {
        Err(Status::unimplemented("PollFlightInfo is not implemented"))
    }

    async fn get_schema(
        &self,
        _request: Request<FlightDescriptor>,
    ) -> Result<Response<SchemaResult>, Status> {
        Err(Status::unimplemented("GetSchema is not implemented; call GetFlightInfo"))
    }

    async fn do_get(
        &self,
        request: Request<Ticket>,
    ) -> Result<Response<Self::DoGetStream>, Status> {
        let identity = self.verify_metadata(
            request.metadata(),
            "/arrow.flight.protocol.FlightService/DoGet",
        )?;
        let raw_ticket = request.into_inner().ticket;
        let ticket_json: serde_json::Value = serde_json::from_slice(&raw_ticket)
            .unwrap_or_else(|_| serde_json::json!({ "raw": String::from_utf8_lossy(&raw_ticket) }));

        let directive = self
            .engine
            .handle_flight(FlightOp::DoGet { ticket_json }, &identity)
            .await
            .map_err(|e| Status::internal(e.to_string()))?;

        let batch: RecordBatch = match directive {
            FlightDirective::BatchHandle(handle) => {
                let raw = self
                    .engine
                    .resources()
                    .batches
                    .get(handle)
                    .ok_or_else(|| Status::not_found(format!("Arrow batch handle {handle} not found")))?;
                project_cls_drop(&raw, &identity.cls_drop).map_err(Status::internal)?
            }
            FlightDirective::Records { schema, rows } => {
                build_record_batch_from_json(&schema, &rows, &identity.cls_drop)
                    .map_err(Status::internal)?
            }
            FlightDirective::Error { code, message } => {
                return Err(map_flight_status(&code, message));
            }
            other => {
                return Err(Status::internal(format!(
                    "unexpected FlightDirective for DoGet: {other:?}"
                )));
            }
        };

        let schema = batch.schema();
        let batch_stream = futures_util::stream::iter(vec![Ok(batch)]);
        let flight_data_stream = FlightDataEncoderBuilder::new()
            .with_schema(schema)
            .build(batch_stream)
            .map(|res| res.map_err(|e| Status::internal(format!("Arrow Flight encode error: {e}"))));

        Ok(Response::new(Box::pin(flight_data_stream)))
    }

    async fn do_put(
        &self,
        request: Request<Streaming<FlightData>>,
    ) -> Result<Response<Self::DoPutStream>, Status> {
        let identity = self.verify_metadata(
            request.metadata(),
            "/arrow.flight.protocol.FlightService/DoPut",
        )?;
        let mut incoming = request.into_inner();
        let mut path = Vec::new();
        let mut buffered: Vec<FlightData> = Vec::new();
        while let Some(msg) = incoming.message().await? {
            if path.is_empty()
                && let Some(desc) = &msg.flight_descriptor
            {
                path.clone_from(&desc.path);
            }
            buffered.push(msg);
        }

        let mut batch_stream = FlightRecordBatchStream::new_from_flight_data(
            futures_util::stream::iter(buffered.into_iter().map(Ok)),
        );
        let mut acks: Vec<Result<PutResult, Status>> = Vec::new();
        while let Some(batch) = batch_stream
            .try_next()
            .await
            .map_err(|e| Status::invalid_argument(format!("DoPut IPC decode failed: {e}")))?
        {
            let handle = self.engine.resources().batches.insert(batch);
            let directive = self
                .engine
                .handle_flight(
                    FlightOp::DoPut {
                        path: path.clone(),
                        batch_handle: handle,
                    },
                    &identity,
                )
                .await
                .map_err(|e| Status::internal(e.to_string()))?;
            match directive {
                FlightDirective::PutAck(meta) => {
                    acks.push(Ok(PutResult {
                        app_metadata: meta.to_string().into_bytes().into(),
                    }));
                }
                FlightDirective::Error { code, message } => {
                    return Err(map_flight_status(&code, message));
                }
                _ => acks.push(Ok(PutResult::default())),
            }
        }
        Ok(Response::new(Box::pin(futures_util::stream::iter(acks))))
    }

    async fn do_action(
        &self,
        request: Request<Action>,
    ) -> Result<Response<Self::DoActionStream>, Status> {
        let identity = self.verify_metadata(
            request.metadata(),
            "/arrow.flight.protocol.FlightService/DoAction",
        )?;
        let action = request.into_inner();
        let body_json = serde_json::from_slice(&action.body).unwrap_or(serde_json::Value::Null);
        let directive = self
            .engine
            .handle_flight(
                FlightOp::DoAction {
                    action_type: action.r#type,
                    body_json,
                },
                &identity,
            )
            .await
            .map_err(|e| Status::internal(e.to_string()))?;
        match directive {
            FlightDirective::ActionResult(val) => {
                let res = arrow_flight::Result {
                    body: val.to_string().into_bytes().into(),
                };
                Ok(Response::new(Box::pin(futures_util::stream::iter(vec![Ok(res)]))))
            }
            FlightDirective::Error { code, message } => Err(map_flight_status(&code, message)),
            other => Err(Status::internal(format!(
                "unexpected FlightDirective for DoAction: {other:?}"
            ))),
        }
    }

    async fn list_actions(
        &self,
        request: Request<Empty>,
    ) -> Result<Response<Self::ListActionsStream>, Status> {
        let _id = self.verify_metadata(
            request.metadata(),
            "/arrow.flight.protocol.FlightService/ListActions",
        )?;
        let actions: Vec<Result<ActionType, Status>> = self
            .engine
            .service_spec()
            .flight
            .actions
            .into_iter()
            .map(|name| {
                Ok(ActionType {
                    r#type: name,
                    description: "Pure-Roc Arrow Flight action".to_owned(),
                })
            })
            .collect();
        Ok(Response::new(Box::pin(futures_util::stream::iter(actions))))
    }

    async fn do_exchange(
        &self,
        _request: Request<Streaming<FlightData>>,
    ) -> Result<Response<Self::DoExchangeStream>, Status> {
        Err(Status::unimplemented("DoExchange is not implemented"))
    }
}

fn project_cls_drop(batch: &RecordBatch, cls_drop: &[String]) -> Result<RecordBatch, String> {
    if cls_drop.is_empty() {
        return Ok(batch.clone());
    }
    let indices: Vec<usize> = batch
        .schema()
        .fields()
        .iter()
        .enumerate()
        .filter_map(|(idx, f)| {
            let dropped = cls_drop.iter().any(|d| d.eq_ignore_ascii_case(f.name()));
            (!dropped).then_some(idx)
        })
        .collect();
    batch
        .project(&indices)
        .map_err(|e| format!("CLS column drop projection failed: {e}"))
}

fn map_flight_status(code: &str, message: String) -> Status {
    match code.to_ascii_uppercase().as_str() {
        "NOT_FOUND" => Status::not_found(message),
        "PERMISSION_DENIED" => Status::permission_denied(message),
        "INVALID_ARGUMENT" => Status::invalid_argument(message),
        "UNAUTHENTICATED" => Status::unauthenticated(message),
        _ => Status::internal(message),
    }
}
