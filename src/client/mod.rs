use crate::client::config::{
    Configuration, ReadCacheOption, build_cassandra_config, build_consumer_builders,
    build_producer_config, read_cache_policy,
};
use crate::handler::JsHandler;
use crate::number::milliseconds;
use crate::published::{
    NativePublishedDeque, NativePublishedMap, NativePublishedSet, NativePublishedValue,
};
use crate::state::state_error;
use crate::subscription::JsSubscription;
use napi::bindgen_prelude::Promise;
use napi::{Error, Result};
use napi_derive::napi;
use opentelemetry::propagation::{TextMapCompositePropagator, TextMapPropagator};
use prosody::codec::BinaryPayload;
use prosody::high_level::HighLevelClientError;
use prosody::high_level::erased::{
    ErasedConsumerState, ErasedReaderBuildError, SharedHighLevelClient, new_erased,
};
use prosody::propagator::new_propagator;
use prosody::subsystem::SubsystemName;
use std::collections::HashMap;
use std::fmt::Display;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::select;
use tracing::debug;
use tracing::field::Empty;
use tracing::{Instrument, info_span};
use tracing_opentelemetry::OpenTelemetrySpanExt;

mod config;
mod transport;

use transport::native_outcome;
pub use transport::{
    ConsumerState, EventMetadata, NativeExciseRequest, NativeRequest, NativeSubsystemOutcome,
};

/// A native client wrapper for the Prosody high-level client.
/// Provides methods for sending messages, subscribing to topics, and managing
/// consumer state.
#[napi]
pub struct NativeClient {
    client: SharedHighLevelClient<JsHandler>,
    propagator: Arc<TextMapCompositePropagator>,
}

#[napi]
impl NativeClient {
    /// Creates a new `NativeClient` instance.
    ///
    /// @param config - The configuration for the client
    /// @throws Error if the client creation fails
    #[napi(factory, writable = false)]
    pub async fn create(config: Configuration) -> Result<Self> {
        let mut producer_config = build_producer_config(&config)?;
        let consumer_builders = build_consumer_builders(&config)?;
        let cassandra = build_cassandra_config(&config)?;

        let client = Box::pin(new_erased(
            config.mode.unwrap_or_default().into(),
            &mut producer_config,
            &consumer_builders,
            &cassandra,
        ))
        .await
        .map_err(|error| Error::from_reason(error.to_string()))?;

        Ok(NativeClient {
            client,
            propagator: Arc::new(new_propagator()),
        })
    }

    /// Gets the current state of the consumer.
    ///
    /// @returns The current state of the consumer
    /// @throws Error if the operation fails
    #[napi(writable = false)]
    pub async fn consumer_state(&self) -> Result<ConsumerState> {
        match self.client.consumer_state().await {
            ErasedConsumerState::Shutdown => Ok(ConsumerState::Shutdown),
            ErasedConsumerState::Unconfigured => Ok(ConsumerState::Unconfigured),
            ErasedConsumerState::ConfigurationFailed(error) => Err(Error::from_reason(format!(
                "consumer configuration failed: {error}"
            ))),
            ErasedConsumerState::Configured(_) => Ok(ConsumerState::Configured),
            ErasedConsumerState::Running { .. } => Ok(ConsumerState::Running),
        }
    }

    /// Builds a read-only view of a published value collection.
    #[napi(writable = false)]
    pub async fn published_value(
        &self,
        subsystem: String,
        name: String,
        read_cache: Option<ReadCacheOption>,
    ) -> Result<NativePublishedValue> {
        let policy = read_cache_policy(read_cache.as_ref(), "readCache")?;
        let inner = self
            .client
            .value_state(subsystem, name, policy)
            .await
            .map_err(open_error)?;
        Ok(NativePublishedValue {
            inner,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Builds a read-only view of a published map collection.
    #[napi(writable = false)]
    pub async fn published_map(
        &self,
        subsystem: String,
        name: String,
        read_cache: Option<ReadCacheOption>,
    ) -> Result<NativePublishedMap> {
        let policy = read_cache_policy(read_cache.as_ref(), "readCache")?;
        let inner = self
            .client
            .map_state(subsystem, name, policy)
            .await
            .map_err(open_error)?;
        Ok(NativePublishedMap {
            inner,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Builds a read-only view of a published set collection.
    #[napi(writable = false)]
    pub async fn published_set(
        &self,
        subsystem: String,
        name: String,
        read_cache: Option<ReadCacheOption>,
    ) -> Result<NativePublishedSet> {
        let policy = read_cache_policy(read_cache.as_ref(), "readCache")?;
        let inner = self
            .client
            .set_state(subsystem, name, policy)
            .await
            .map_err(open_error)?;
        Ok(NativePublishedSet {
            inner,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Builds a read-only view of a published deque collection.
    #[napi(writable = false)]
    pub async fn published_deque(
        &self,
        subsystem: String,
        name: String,
        read_cache: Option<ReadCacheOption>,
    ) -> Result<NativePublishedDeque> {
        let policy = read_cache_policy(read_cache.as_ref(), "readCache")?;
        let inner = self
            .client
            .deque_state(subsystem, name, policy)
            .await
            .map_err(open_error)?;
        Ok(NativePublishedDeque {
            inner,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Sends a message to a specified topic.
    ///
    /// The payload crosses as its JSON text and is forwarded to Kafka verbatim;
    /// Rust never parses it. The caller supplies the event metadata, read off
    /// the payload object before it was serialized, so the boundary costs no
    /// JSON re-parse.
    ///
    /// @param topic - The topic to send the message to
    /// @param key - The key of the message
    /// @param payload - The payload as JSON text
    /// @param metadata - The event metadata read off the payload object
    /// @param otelContext - The OpenTelemetry context for tracing
    /// @param maybeAbort - Optional promise that resolves when the operation
    ///   should be aborted
    /// @returns A promise that resolves when the message has been sent
    /// @throws Error if the send operation fails or is aborted
    #[napi(writable = false)]
    pub async fn send(
        &self,
        topic: String,
        key: String,
        payload: String,
        metadata: EventMetadata,
        otel_context: HashMap<String, String>,
        maybe_abort: Option<Promise<()>>,
    ) -> Result<()> {
        let context = self.client.propagator().extract(&otel_context);
        let span = info_span!("javascript-send", %topic, %key, aborted = Empty);
        if let Err(err) = span.set_parent(context) {
            debug!("failed to set parent span: {err:#}");
        }

        let payload =
            BinaryPayload::new(payload.into_bytes(), metadata.event_id, metadata.event_type);

        let send_future = async {
            self.client
                .send(topic.as_str().into(), key, payload)
                .instrument(span.clone())
                .await
                .map_err(|error| Error::from_reason(error.to_string()))
        };

        let Some(on_abort) = maybe_abort else {
            let result = send_future.await;
            span.record("aborted", false);
            return result;
        };

        select! {
            result = on_abort.into_future() => {
                span.record("aborted", true);
                result
            }

            result = send_future => {
                span.record("aborted", false);
                result
            }
        }
    }

    /// Sends an excise record to a specified topic.
    #[napi(writable = false)]
    pub async fn excise(
        &self,
        topic: String,
        key: String,
        otel_context: HashMap<String, String>,
        maybe_abort: Option<Promise<()>>,
    ) -> Result<()> {
        let context = self.client.propagator().extract(&otel_context);
        let span = info_span!("javascript-excise", %topic, %key, aborted = Empty);
        if let Err(err) = span.set_parent(context) {
            debug!("failed to set parent span: {err:#}");
        }

        let excise_future = async {
            self.client
                .excise(topic.as_str().into(), key)
                .instrument(span.clone())
                .await
                .map_err(|error| Error::from_reason(error.to_string()))
        };

        let Some(on_abort) = maybe_abort else {
            let result = excise_future.await;
            span.record("aborted", false);
            return result;
        };

        select! {
            result = on_abort.into_future() => {
                span.record("aborted", true);
                result
            }
            result = excise_future => {
                span.record("aborted", false);
                result
            }
        }
    }

    /// Sends one request and returns one outcome per subsystem.
    #[napi(writable = false)]
    pub async fn request(
        &self,
        request: NativeRequest,
        otel_context: HashMap<String, String>,
        maybe_abort: Option<Promise<()>>,
    ) -> Result<Vec<NativeSubsystemOutcome>> {
        let (subsystems, timeout) = request_parameters(request.subsystems, request.timeout_ms)?;
        let context = self.client.propagator().extract(&otel_context);
        let span = info_span!("javascript-request", topic = %request.topic, key = %request.key, aborted = Empty);
        if let Err(error) = span.set_parent(context) {
            debug!("failed to set parent span: {error:#}");
        }
        let payload = BinaryPayload::new(
            request.payload.into_bytes(),
            request.metadata.event_id,
            request.metadata.event_type,
        );
        let request_span = span.clone();
        let request_future = async {
            let results = self
                .client
                .request(
                    Vec::new(),
                    request.topic.as_str().into(),
                    request.key,
                    payload,
                    subsystems,
                    timeout,
                )
                .instrument(request_span)
                .await
                .map_err(|error| Error::from_reason(error.to_string()))?;
            Ok(results
                .into_iter()
                .map(|(subsystem, result)| NativeSubsystemOutcome {
                    subsystem: subsystem.to_string(),
                    outcome: native_outcome(result),
                })
                .collect())
        };
        await_request(request_future, maybe_abort, span).await
    }

    /// Sends one excise request and returns one outcome per subsystem.
    #[napi(writable = false)]
    pub async fn request_excise(
        &self,
        request: NativeExciseRequest,
        otel_context: HashMap<String, String>,
        maybe_abort: Option<Promise<()>>,
    ) -> Result<Vec<NativeSubsystemOutcome>> {
        let (subsystems, timeout) = request_parameters(request.subsystems, request.timeout_ms)?;
        let context = self.client.propagator().extract(&otel_context);
        let span = info_span!("javascript-request-excise", topic = %request.topic, key = %request.key, aborted = Empty);
        if let Err(error) = span.set_parent(context) {
            debug!("failed to set parent span: {error:#}");
        }
        let request_span = span.clone();
        let request_future = async {
            let results = self
                .client
                .request_excise(
                    Vec::new(),
                    request.topic.as_str().into(),
                    request.key,
                    subsystems,
                    timeout,
                )
                .instrument(request_span)
                .await
                .map_err(|error| Error::from_reason(error.to_string()))?;
            Ok(results
                .into_iter()
                .map(|(subsystem, result)| NativeSubsystemOutcome {
                    subsystem: subsystem.to_string(),
                    outcome: native_outcome(result),
                })
                .collect())
        };
        await_request(request_future, maybe_abort, span).await
    }

    /// Subscribes to receive messages using the provided event handler.
    ///
    /// @param eventHandler - The event handler to process received messages and
    /// timers, and the batch definitions it registers.
    /// @returns A promise that resolves when the subscription is established.
    /// @throws Error if a batch definition is invalid or the subscription
    /// fails.
    #[napi(
        writable = false,
        ts_args_type = "eventHandler: { onMessage: (err: null | Error, args: [NativeContext, \
                        Message, Record<string, string>]) => Promise<string>; onExcise: (err: \
                        null | Error, args: [NativeContext, ExciseMessage, Record<string, \
                        string>]) => Promise<string>; onTimer: (err: null | Error, args: \
                        [NativeContext, Timer, Record<string, string>]) => Promise<string>; \
                        isPermanent: (args: [Error]) => boolean; batches: NativeBatches }"
    )]
    pub async fn subscribe(&self, event_handler: JsSubscription) -> Result<()> {
        let JsSubscription {
            handler,
            definitions,
        } = event_handler;
        self.client
            .subscribe_with(definitions, move |handles| handler.with_batches(handles))
            .await
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    /// Gets the number of partitions assigned to the consumer.
    ///
    /// @returns The number of assigned partitions, or 0 if the consumer is not
    /// in the Running state @throws Error if the operation fails
    #[napi(writable = false)]
    pub async fn assigned_partition_count(&self) -> Result<u32> {
        Ok(self.client.assigned_partition_count().await)
    }

    /// Checks if the consumer is stalled.
    ///
    /// @returns Whether the consumer is stalled, or false if the consumer is
    /// not in the Running state @throws Error if the operation fails
    #[napi(writable = false)]
    pub async fn is_stalled(&self) -> Result<bool> {
        Ok(self.client.is_stalled().await)
    }

    /// Unsubscribes from receiving messages and shuts down the consumer.
    ///
    /// @returns A promise that resolves when the unsubscribe operation is
    /// complete @throws Error if the unsubscribe operation fails
    #[napi(writable = false)]
    pub async fn unsubscribe(&self) -> Result<()> {
        self.client
            .unsubscribe()
            .await
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    /// Shuts down the client and all its services.
    ///
    /// @returns A promise that resolves when shutdown is complete
    /// @throws Error if shutdown fails
    #[napi(writable = false)]
    pub async fn shutdown(&self) -> Result<()> {
        self.client
            .clone()
            .shutdown()
            .await
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    /// Gets the source system identifier configured for the client.
    ///
    /// @returns The source system identifier
    #[napi(getter, writable = false)]
    pub fn source_system(&self) -> &str {
        self.client.source_system()
    }
}

/// Converts a failure to open a published reader into a napi error.
///
/// A state reader error keeps the category that Prosody gives it. Any other
/// failure stays an untyped error.
///
/// @param error The failure to open the reader.
/// @returns The napi error.
fn open_error<E>(error: ErasedReaderBuildError<E>) -> Error
where
    ErasedReaderBuildError<E>: Display,
{
    match error {
        ErasedReaderBuildError::Client(HighLevelClientError::StateReader(error)) => {
            state_error(&error.into())
        }
        error => Error::from_reason(error.to_string()),
    }
}

fn request_parameters(
    subsystems: Vec<String>,
    timeout_ms: f64,
) -> Result<(Vec<SubsystemName>, Duration)> {
    let subsystems = subsystems
        .into_iter()
        .map(|name| {
            SubsystemName::try_new(name).map_err(|error| Error::from_reason(error.to_string()))
        })
        .collect::<Result<Vec<_>>>()?;
    let timeout = milliseconds(timeout_ms, "timeoutMs")?;
    Ok((subsystems, timeout))
}

async fn await_request<T, F>(
    request: F,
    maybe_abort: Option<Promise<()>>,
    span: tracing::Span,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let Some(on_abort) = maybe_abort else {
        let result = request.await;
        span.record("aborted", false);
        return result;
    };
    select! {
        result = on_abort.into_future() => {
            span.record("aborted", true);
            match result {
                Err(error) => Err(error),
                Ok(()) => Err(Error::from_reason("abort signal resolved without aborting")),
            }
        }
        result = request => {
            span.record("aborted", false);
            result
        }
    }
}
