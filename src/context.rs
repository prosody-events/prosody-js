//! Provides a wrapper around `MessageContext` for use in Node.js bindings.
//!
//! This module defines the `Context` struct, which encapsulates a
//! `MessageContext` from the `prosody` crate and exposes its functionality to
//! Node.js through NAPI.
//!
//! The state vend, send, and excise methods allow `needless_pass_by_value`.
//! napi passes a JavaScript string by value and copies each lint attribute
//! onto its generated callback, where an `expect` would be unfulfilled.

use crate::batch::NativeLease;
use crate::client::EventMetadata;
use crate::state::{
    NativeJsonDequeState, NativeJsonMapState, NativeJsonValueState, NativeMessageDequeState,
    NativeMessageMapState, NativeMessageValueState, NativeSetState, batch_error, state_error,
    transient_error,
};
use chrono::{DateTime, Utc};
use napi::Error;
use napi_derive::napi;
use opentelemetry::propagation::{TextMapCompositePropagator, TextMapPropagator};
use opentelemetry::trace::FutureExt;
use prosody::batch::erased::ErasedHandle;
use prosody::codec::BinaryPayload;
use prosody::consumer::DemandType;
use prosody::consumer::event_context::BoxEventContext;
use prosody::timers::TimerType;
use prosody::timers::datetime::CompactDateTime;
use std::collections::HashMap;
use std::sync::Arc;

/// Why the handler runs: a normal delivery or a retry after a failure.
#[napi(string_enum = "lowercase")]
pub enum DemandKind {
    /// The first attempt at an event.
    Normal,
    /// An attempt after one or more failures.
    Failure,
}

/// The demand that started this handler invocation.
#[napi(object)]
pub struct NativeDemand {
    /// Whether the handler runs for a normal delivery or a retry.
    pub kind: DemandKind,
    /// The retry count: 0 for normal demand and 1 on the first retry. It is
    /// an estimate. Keep an exact attempt count in keyed state if needed.
    pub retry: u32,
}

/// Wrapper around `MessageContext` for use in Node.js bindings.
#[napi]
pub struct NativeContext {
    context: BoxEventContext<BinaryPayload>,
    demand: DemandType,
    propagator: Arc<TextMapCompositePropagator>,
    batches: Arc<[ErasedHandle]>,
}

#[napi]
impl NativeContext {
    /// Creates a new `NativeContext` instance.
    ///
    /// @param context The `BoxEventContext` to wrap.
    /// @param demand The demand that started this invocation.
    /// @param propagator The OpenTelemetry propagator to use for context
    ///   extraction.
    /// @param batches The handles of the subscription's batch definitions.
    pub fn new(
        context: BoxEventContext<BinaryPayload>,
        demand: DemandType,
        propagator: Arc<TextMapCompositePropagator>,
        batches: Arc<[ErasedHandle]>,
    ) -> Self {
        Self {
            context,
            demand,
            propagator,
            batches,
        }
    }

    /// The demand that started this handler invocation.
    ///
    /// @returns The demand kind and its retry count.
    #[napi(getter, writable = false)]
    pub fn demand(&self) -> NativeDemand {
        let kind = match self.demand {
            DemandType::Normal => DemandKind::Normal,
            DemandType::Failure { .. } => DemandKind::Failure,
        };
        NativeDemand {
            kind,
            retry: self.demand.retry(),
        }
    }

    /// Checks whether cancellation has been signaled.
    ///
    /// Cancellation includes message-level cancellation (e.g., timeout) and
    /// partition shutdown. During shutdown, cancellation is delayed until near
    /// the end of the shutdown timeout to allow in-flight work to complete.
    ///
    /// @returns True if cancellation was requested, otherwise false.
    #[napi(getter, writable = false)]
    pub fn should_cancel(&self) -> bool {
        self.context.should_cancel()
    }

    /// Waits for a cancellation signal.
    ///
    /// Cancellation includes message-level cancellation (e.g., timeout) and
    /// partition shutdown. During shutdown, cancellation is delayed until near
    /// the end of the shutdown timeout to allow in-flight work to complete.
    ///
    /// @returns A promise that resolves when cancellation is signaled.
    #[napi(writable = false)]
    pub async fn on_cancel(&self) {
        self.context.on_cancel().await;
    }

    /// Schedule a timer at the given time.
    ///
    /// @param time - The UTC timestamp to schedule.
    /// @param otelContext - The OpenTelemetry context for tracing
    /// @throws Error if time conversion or scheduling fails.
    #[napi(writable = false)]
    pub async fn schedule(
        &self,
        time: DateTime<Utc>,
        otel_context: HashMap<String, String>,
    ) -> napi::Result<()> {
        let context = self.propagator.extract(&otel_context);

        let time = CompactDateTime::try_from(time)
            .map_err(|error| Error::from_reason(error.to_string()))?;

        self.context
            .schedule(time, TimerType::Application)
            .with_context(context)
            .await
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    /// Clear existing timers and schedule a new one at the given time.
    ///
    /// @param time - The UTC timestamp to schedule.
    /// @param otelContext - The OpenTelemetry context for tracing
    /// @throws Error if time conversion or scheduling fails.
    #[napi(writable = false)]
    pub async fn clear_and_schedule(
        &self,
        time: DateTime<Utc>,
        otel_context: HashMap<String, String>,
    ) -> napi::Result<()> {
        let context = self.propagator.extract(&otel_context);

        let time = CompactDateTime::try_from(time)
            .map_err(|error| Error::from_reason(error.to_string()))?;

        self.context
            .clear_and_schedule(time, TimerType::Application)
            .with_context(context)
            .await
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    /// Unschedules the timer for the specified time.
    /// @param time - The time to unschedule.
    /// @param otelContext - The OpenTelemetry context for tracing
    /// @throws Error if unscheduling fails.
    #[napi(writable = false)]
    pub async fn unschedule(
        &self,
        time: DateTime<Utc>,
        otel_context: HashMap<String, String>,
    ) -> napi::Result<()> {
        let context = self.propagator.extract(&otel_context);

        let time = CompactDateTime::try_from(time)
            .map_err(|error| Error::from_reason(error.to_string()))?;

        self.context
            .unschedule(time, TimerType::Application)
            .with_context(context)
            .await
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    /// Clears all scheduled timers.
    /// @param otelContext - The OpenTelemetry context for tracing
    /// @throws Error if clearing schedules fails.
    #[napi(writable = false)]
    pub async fn clear_scheduled(&self, otel_context: HashMap<String, String>) -> napi::Result<()> {
        let context = self.propagator.extract(&otel_context);

        self.context
            .clear_scheduled(TimerType::Application)
            .with_context(context)
            .await
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    /// Retrieves all scheduled times.
    /// @param otelContext - The OpenTelemetry context for tracing
    /// @returns An array of scheduled times as Date objects.
    /// @throws Error if retrieval fails.
    #[napi(writable = false)]
    pub async fn scheduled(
        &self,
        otel_context: HashMap<String, String>,
    ) -> napi::Result<Vec<DateTime<Utc>>> {
        let context = self.propagator.extract(&otel_context);

        self.context
            .scheduled(TimerType::Application)
            .with_context(context)
            .await
            .map(|times| times.into_iter().map(DateTime::<Utc>::from).collect())
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    /// Leases the attempt's object of a batch definition.
    ///
    /// @param index - The position of the definition in the subscription.
    /// @param otelContext - The OpenTelemetry context for tracing.
    /// @returns The lease. Release it when the callback settles.
    /// @throws Error with a category if Prosody refuses the lease or the
    ///   factory fails.
    #[napi(writable = false)]
    pub async fn batch(
        &self,
        index: u32,
        otel_context: HashMap<String, String>,
    ) -> napi::Result<NativeLease> {
        let Some(handle) = self.batches.get(index as usize) else {
            return Err(transient_error(format!("no batch definition {index}")));
        };
        let lease = self
            .context
            .batch(handle)
            .with_context(self.propagator.extract(&otel_context))
            .await
            .map_err(|error| batch_error(&error))?;
        NativeLease::new(lease).ok_or_else(|| {
            transient_error("the batch object is not a JavaScript object".to_owned())
        })
    }

    /// Holds a record until the next commit or the end of the attempt.
    ///
    /// @param topic - The topic of the record.
    /// @param key - The key of the record.
    /// @param payload - The payload as JSON text.
    /// @param metadata - The event metadata read off the payload object.
    /// @throws Error with a category if Prosody refuses the record.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn send(
        &self,
        topic: String,
        key: String,
        payload: String,
        metadata: EventMetadata,
    ) -> napi::Result<()> {
        let payload =
            BinaryPayload::new(payload.into_bytes(), metadata.event_id, metadata.event_type);
        self.context
            .send(topic.as_str().into(), &key, payload)
            .map_err(|error| state_error(&error))
    }

    /// Holds an excise record until the next commit or the end of the
    /// attempt.
    ///
    /// @param topic - The topic of the record.
    /// @param key - The key to excise.
    /// @throws Error with a category if Prosody refuses the record.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn excise(&self, topic: String, key: String) -> napi::Result<()> {
        self.context
            .excise(topic.as_str().into(), &key)
            .map_err(|error| state_error(&error))
    }

    /// Makes the work of the attempt so far durable: the held records, the
    /// batch objects, and the keyed state.
    ///
    /// @param otelContext - The OpenTelemetry context for tracing.
    /// @throws Error with a category if a step fails.
    #[napi(writable = false)]
    pub async fn commit(&self, otel_context: HashMap<String, String>) -> napi::Result<()> {
        self.context
            .commit()
            .with_context(self.propagator.extract(&otel_context))
            .await
            .map_err(|error| state_error(&error))
    }

    /// Vends the state handle for the named JSON value collection.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn value_state(&self, name: String) -> napi::Result<NativeJsonValueState> {
        let handle = self
            .context
            .value_state(&name)
            .map_err(|e| state_error(&e))?;
        Ok(NativeJsonValueState {
            state: handle,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Vends the state handle for the named JSON map collection.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn map_state(&self, name: String) -> napi::Result<NativeJsonMapState> {
        let handle = self.context.map_state(&name).map_err(|e| state_error(&e))?;
        Ok(NativeJsonMapState {
            state: handle,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Vends the state handle for the named set collection.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn set_state(&self, name: String) -> napi::Result<NativeSetState> {
        let handle = self.context.set_state(&name).map_err(|e| state_error(&e))?;
        Ok(NativeSetState {
            state: handle,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Vends the state handle for the named JSON deque collection.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn deque_state(&self, name: String) -> napi::Result<NativeJsonDequeState> {
        let handle = self
            .context
            .deque_state(&name)
            .map_err(|e| state_error(&e))?;
        Ok(NativeJsonDequeState {
            state: handle,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Vends the state handle for the named Kafka-message value collection.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn message_value_state(&self, name: String) -> napi::Result<NativeMessageValueState> {
        let handle = self
            .context
            .message_value_state(&name)
            .map_err(|e| state_error(&e))?;
        Ok(NativeMessageValueState {
            state: handle,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Vends the state handle for the named Kafka-message map collection.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn message_map_state(&self, name: String) -> napi::Result<NativeMessageMapState> {
        let handle = self
            .context
            .message_map_state(&name)
            .map_err(|e| state_error(&e))?;
        Ok(NativeMessageMapState {
            state: handle,
            propagator: Arc::clone(&self.propagator),
        })
    }

    /// Vends the state handle for the named Kafka-message deque collection.
    #[napi(writable = false)]
    #[allow(clippy::needless_pass_by_value)]
    pub fn message_deque_state(&self, name: String) -> napi::Result<NativeMessageDequeState> {
        let handle = self
            .context
            .message_deque_state(&name)
            .map_err(|e| state_error(&e))?;
        Ok(NativeMessageDequeState {
            state: handle,
            propagator: Arc::clone(&self.propagator),
        })
    }
}
