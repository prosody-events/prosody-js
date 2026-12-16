//! Provides message processing and JavaScript interaction for the Prosody
//! consumer.
//!
//! This module defines the `JsHandler` struct, which bridges between Rust's
//! Prosody consumer and JavaScript event handlers. It enables asynchronous
//! message and timer processing through thread-safe function calls to
//! JavaScript.

use crate::context::NativeContext;
use crate::message::{ExciseMessage, Message};
use crate::timer::Timer;
use napi::bindgen_prelude::Promise;
use napi::threadsafe_function::ThreadsafeFunction;
use napi::{Error, Status};
use napi_derive::napi;
use opentelemetry::propagation::{TextMapCompositePropagator, TextMapPropagator};
use prosody::batch::erased::ErasedHandle;
use prosody::codec::BinaryPayload;
use prosody::consumer::DemandType;
use prosody::consumer::event_context::ErasedCategory;
use prosody::consumer::event_context::EventContext;
use prosody::consumer::message::ConsumerMessage;
use prosody::consumer::middleware::FallibleHandler;
use prosody::error::{ClassifyError, ErrorCategory};
use prosody::high_level::{ClientHandler, JsonBinaryCodecs};
use prosody::propagator::new_propagator;
use prosody::timers::{TimerType, Trigger};
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use tracing::{Instrument, Span, debug, error};
use tracing_opentelemetry::OpenTelemetrySpanExt;

/// Maximum number of queued handler function calls.
pub const HANDLE_QUEUE_SIZE: usize = 64;

/// The log text for a failed message or excise callback.
const RECORD_FAILURE: &str = "record handler error";

/// The log text for a failed timer callback.
const TIMER_FAILURE: &str = "timer handler error";

/// Type alias for message handler arguments.
#[napi]
pub type MessageHandlerArgs = (NativeContext, Message, HashMap<String, String>);

/// Type alias for excise handler arguments.
#[napi]
pub type ExciseHandlerArgs = (NativeContext, ExciseMessage, HashMap<String, String>);

/// Type alias for timer handler arguments.
#[napi]
pub type TimerHandlerArgs = (NativeContext, Timer, HashMap<String, String>);

/// Type alias for error classification arguments.
#[napi]
pub type IsPermanentArgs = (Error,);

/// The thread-safe form of an event callback. The callback resolves with the
/// response as JSON text.
#[napi]
pub type HandlerFunction<Args> =
    ThreadsafeFunction<Args, Promise<String>, Args, Status, true, false, HANDLE_QUEUE_SIZE>;

/// The thread-safe form of the `isPermanent` callback.
#[napi]
pub type IsPermanentFunction =
    ThreadsafeFunction<IsPermanentArgs, bool, IsPermanentArgs, Status, false>;

/// The handler callbacks that JavaScript passes to a subscription. napi
/// makes each one a thread-safe function when it reads the object.
#[napi(object, object_to_js = false)]
pub struct NativeHandler {
    /// Handles a message.
    pub on_message: HandlerFunction<MessageHandlerArgs>,

    /// Handles an excise record.
    pub on_excise: HandlerFunction<ExciseHandlerArgs>,

    /// Handles a timer that fires.
    pub on_timer: HandlerFunction<TimerHandlerArgs>,

    /// Returns true when the given error is permanent.
    pub is_permanent: IsPermanentFunction,
}

/// The JavaScript callbacks of a handler and the OpenTelemetry propagator
/// that carries the trace context to them.
struct JsHandlerInner {
    on_message: HandlerFunction<MessageHandlerArgs>,
    on_excise: HandlerFunction<ExciseHandlerArgs>,
    on_timer: HandlerFunction<TimerHandlerArgs>,
    classifier: Classifier,
    propagator: Arc<TextMapCompositePropagator>,
}

/// Classifies a JavaScript error as permanent or transient through the
/// handler's `isPermanent` callback. Handler and batch method failures share
/// it, so both follow one classification. Its queue is unbounded, so a busy
/// event loop never makes a permanent error transient. Failed attempts bound
/// the queued calls.
#[derive(Clone)]
pub struct Classifier(Arc<IsPermanentFunction>);

/// Handles the interaction between Rust and JavaScript for message processing.
///
/// This struct manages thread-safe JavaScript function calls for processing
/// Kafka messages and timer events. It implements the `FallibleHandler` trait
/// to integrate with the Prosody consumer framework.
#[derive(Clone)]
pub struct JsHandler {
    inner: Arc<JsHandlerInner>,
    /// The handles of the subscription's batch definitions, in the order of
    /// the definitions. The handler context leases objects through them.
    batches: Arc<[ErasedHandle]>,
}

impl JsHandler {
    /// Creates a handler from the JavaScript callbacks.
    ///
    /// @param callbacks The callbacks of the subscription.
    /// @returns The handler, without its batch handles.
    pub fn new(callbacks: NativeHandler) -> Self {
        Self {
            inner: Arc::new(JsHandlerInner {
                on_message: callbacks.on_message,
                on_excise: callbacks.on_excise,
                on_timer: callbacks.on_timer,
                classifier: Classifier(Arc::new(callbacks.is_permanent)),
                propagator: Arc::new(new_propagator()),
            }),
            batches: Arc::from([]),
        }
    }

    /// The classifier of the handler's errors.
    pub fn classifier(&self) -> Classifier {
        self.inner.classifier.clone()
    }

    /// Gives the handler the handles of its subscription's batch definitions.
    /// Prosody makes the handles only in `subscribe_with`, and the
    /// definitions need the classifier first, so a new handler has none.
    ///
    /// @param batches The handles, in the order of the definitions.
    /// @returns The handler with the handles.
    pub fn with_batches(self, batches: Vec<ErasedHandle>) -> Self {
        Self {
            batches: batches.into(),
            ..self
        }
    }

    /// Calls one JavaScript event callback under the event span.
    ///
    /// @param context The event context to hand the callback.
    /// @param demand The demand that started this invocation.
    /// @param span The event span. The callback receives it as a carrier.
    /// @param failure The log text for a failed callback.
    /// @param call Calls the callback with the native context and the carrier.
    /// @returns The callback's result payload.
    /// @throws `JsHandlerError` if the callback rejects, classified by
    ///   `isPermanent`.
    async fn run_callback<C, F, Fut>(
        &self,
        context: C,
        demand: DemandType,
        span: Span,
        failure: &'static str,
        call: F,
    ) -> Result<BinaryPayload, JsHandlerError>
    where
        C: EventContext<Payload = BinaryPayload>,
        F: FnOnce(NativeContext, HashMap<String, String>) -> Fut,
        Fut: Future<Output = napi::Result<Promise<String>>>,
    {
        let native_context = NativeContext::new(
            context.boxed(),
            demand,
            Arc::clone(&self.inner.propagator),
            Arc::clone(&self.batches),
        );
        let mut carrier = HashMap::with_capacity(2);
        self.inner
            .propagator
            .inject_context(&span.context(), &mut carrier);

        match call(native_context, carrier).instrument(span).await?.await {
            Ok(output) => Ok(BinaryPayload::new(
                output.into_bytes(),
                None::<String>,
                None::<String>,
            )),
            Err(error) => {
                error!(error = %error, "{failure}");
                Err(self.inner.classifier.classify(error).await)
            }
        }
    }
}

impl Classifier {
    /// Classifies a JavaScript error by calling the `isPermanent` callback. An
    /// error that the callback cannot classify is transient.
    ///
    /// @param error The rejection of a JavaScript callback.
    /// @returns The classified error, with the JavaScript error message.
    pub async fn classify(&self, error: Error) -> JsHandlerError {
        let message = error
            .cause
            .as_ref()
            .map(|c| c.reason.clone())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| error.reason.clone());
        match self.0.call_async((error,)).await {
            Ok(true) => JsHandlerError::Permanent(message),
            Ok(false) | Err(_) => JsHandlerError::Js(message),
        }
    }
}

impl FallibleHandler for JsHandler {
    type Error = JsHandlerError;
    type Output = BinaryPayload;
    type Payload = BinaryPayload;

    /// Processes a message by calling the JavaScript callback.
    ///
    /// Converts the Prosody message into JavaScript-compatible types,
    /// injects OpenTelemetry context for distributed tracing, and calls
    /// the JavaScript `onMessage` function asynchronously.
    ///
    /// @param context The event context providing shutdown signaling and other
    ///   utilities.
    /// @param message The consumer message to process.
    /// @param `demand` Whether this is normal processing or failure
    /// retry. @throws Returns a `JsHandlerError` if the JavaScript callback
    /// execution fails or if error categorization fails.
    async fn on_message<C>(
        &self,
        context: C,
        message: ConsumerMessage<Self::Payload>,
        demand: DemandType,
    ) -> Result<Self::Output, Self::Error>
    where
        C: EventContext<Payload = Self::Payload>,
    {
        debug!("processing message");
        let result = self
            .run_callback(
                context,
                demand,
                message.span(),
                RECORD_FAILURE,
                |context, carrier| {
                    self.inner
                        .on_message
                        .call_async(Ok((context, Message::new(message), carrier)))
                },
            )
            .await;
        if result.is_ok() {
            debug!("message processed successfully");
        }
        result
    }

    async fn on_excise<C>(
        &self,
        context: C,
        message: ConsumerMessage<()>,
        demand: DemandType,
    ) -> Result<Self::Output, Self::Error>
    where
        C: EventContext<Payload = Self::Payload>,
    {
        self.run_callback(
            context,
            demand,
            message.span(),
            RECORD_FAILURE,
            |context, carrier| {
                self.inner.on_excise.call_async(Ok((
                    context,
                    ExciseMessage::from(message),
                    carrier,
                )))
            },
        )
        .await
    }

    /// Processes a timer trigger by calling the JavaScript callback.
    ///
    /// Converts the Prosody timer trigger into JavaScript-compatible types,
    /// injects OpenTelemetry context for distributed tracing, and calls
    /// the JavaScript `onTimer` function asynchronously.
    ///
    /// @param context The event context providing shutdown signaling and other
    ///   utilities.
    /// @param trigger The timer trigger to process.
    /// @param `demand` Whether this is normal processing or failure
    /// retry. @throws Returns a `JsHandlerError` if the JavaScript callback
    /// execution fails or if error categorization fails.
    async fn on_timer<C>(
        &self,
        context: C,
        trigger: Trigger,
        demand: DemandType,
    ) -> Result<Self::Output, Self::Error>
    where
        C: EventContext<Payload = Self::Payload>,
    {
        // Only process application timers; internal timers are handled by
        // middleware
        if trigger.timer_type != TimerType::Application {
            return Ok(BinaryPayload::new(
                b"null".to_vec(),
                None::<String>,
                None::<String>,
            ));
        }

        debug!("processing timer");
        let result = self
            .run_callback(
                context,
                demand,
                trigger.span(),
                TIMER_FAILURE,
                |context, carrier| {
                    self.inner
                        .on_timer
                        .call_async(Ok((context, Timer::from(trigger), carrier)))
                },
            )
            .await;
        if result.is_ok() {
            debug!("timer processed successfully");
        }
        result
    }

    /// Shuts down the handler.
    ///
    /// This is a no-op for the JavaScript handler since resources are managed
    /// by the JavaScript runtime through garbage collection.
    async fn shutdown(self) {
        // No cleanup required - JavaScript handles resource cleanup via GC
    }
}

impl ClientHandler for JsHandler {
    type Codecs = JsonBinaryCodecs;
}

/// Represents errors that can occur during JavaScript handler execution.
///
/// This enum distinguishes between transient errors (which may be retried)
/// and permanent errors (which should not be retried) to support Prosody's
/// error handling and retry logic.
#[derive(Debug, thiserror::Error)]
pub enum JsHandlerError {
    /// A transient error from the JavaScript handler (eligible for retry).
    #[error("{0}")]
    Js(String),

    /// A permanent error from the JavaScript handler (not retried).
    #[error("{0}")]
    Permanent(String),
}

impl From<napi::Error> for JsHandlerError {
    fn from(e: napi::Error) -> Self {
        JsHandlerError::Js(e.reason.clone())
    }
}

impl ClassifyError for JsHandlerError {
    /// Classifies the error as transient or permanent for Prosody's retry
    /// logic.
    fn classify_error(&self) -> ErrorCategory {
        match self {
            JsHandlerError::Js(_) => ErrorCategory::Transient,
            JsHandlerError::Permanent(_) => ErrorCategory::Permanent,
        }
    }
}

impl From<&JsHandlerError> for ErasedCategory {
    fn from(error: &JsHandlerError) -> Self {
        match error {
            JsHandlerError::Js(_) => ErasedCategory::Transient,
            JsHandlerError::Permanent(_) => ErasedCategory::Permanent,
        }
    }
}
