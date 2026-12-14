//! Batch objects that JavaScript defines.
//!
//! Each batch object stays in JavaScript. The JavaScript layer keeps it in a
//! map under a numeric ID, and Rust holds only that ID. Every method call goes
//! to the event loop through a thread-safe function, as a handler call does.
//! When Rust drops its last reference to an object, it queues a release of
//! the ID on the event loop.
//!
//! The `definition` module turns the definitions of a subscription into
//! Prosody definitions. The `lease` module gives a handler the attempt's
//! object for one callback.

mod definition;
mod lease;

pub use definition::{NativeBatches, definitions};
pub use lease::NativeLease;

use crate::handler::{Classifier, JsHandlerError};
use crate::number::whole;
use napi::Status;
use napi::bindgen_prelude::Promise;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;
use prosody::batch::CancelSignal;
use prosody::batch::erased::{BatchMethods, DynBatch, ErasedBatchError};
use prosody::consumer::event_context::ErasedCategory;
use std::any::Any;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::watch;
use tokio::{pin, select};

/// The boxed future of one batch method call, as [`DynBatch`] returns it.
type Step<'a, T = ()> = Pin<Box<dyn Future<Output = Result<T, ErasedBatchError>> + Send + 'a>>;

/// Arguments of a batch method call: the object ID, the method, the ID of the
/// object to merge, and the cancel signal of a flush or a pre-flush.
#[napi]
pub type BatchCallArgs = (f64, BatchStep, Option<f64>, Option<NativeCancel>);

/// Arguments of a call that names one batch object by its ID.
#[napi]
pub type BatchObjectArgs = (f64,);

/// The batch callbacks of a subscription. Each queue is unbounded, so a call
/// never fails because the event loop is busy. In-flight attempts bound the
/// calls. A release must never fail, or the JavaScript map keeps the object.
struct BatchBridge {
    call: ThreadsafeFunction<BatchCallArgs, Promise<()>, BatchCallArgs, Status, false>,
    size: ThreadsafeFunction<BatchObjectArgs, Promise<f64>, BatchObjectArgs, Status, false>,
    release: ThreadsafeFunction<BatchObjectArgs, (), BatchObjectArgs, Status, false>,
    classifier: Classifier,
}

/// A method of a batch object that Prosody calls.
#[derive(Clone, Copy)]
#[napi(string_enum = "camelCase")]
pub enum BatchStep {
    /// `flush(signal)`.
    Flush,
    /// `preFlush(signal)`.
    PreFlush,
    /// `merge(other)`.
    Merge,
    /// `postFlush()`.
    PostFlush,
    /// `abort()`.
    Abort,
}

/// The cancel signal of one flush or pre-flush call.
#[napi]
pub struct NativeCancel {
    fired: watch::Receiver<bool>,
}

/// A batch object in JavaScript, as Prosody sees it.
pub(crate) struct JsBatch {
    held: Arc<Held>,
    methods: BatchMethods,
}

/// The reference to one JavaScript object. Its drop releases the ID, so the
/// JavaScript map holds each object exactly as long as Rust references it.
struct Held {
    id: f64,
    bridge: Arc<BatchBridge>,
}

#[napi]
impl NativeCancel {
    /// Waits until the signal fires or the call ends.
    ///
    /// @returns True when the signal fired, false when the call ended first.
    #[napi]
    pub async fn cancelled(&self) -> bool {
        self.fired.clone().wait_for(|fired| *fired).await.is_ok()
    }
}

impl JsBatch {
    /// The ID that the JavaScript map keeps the object under.
    pub(crate) fn id(&self) -> f64 {
        self.held.id
    }

    /// A call that keeps its own reference to the object.
    fn owned(&self, step: BatchStep) -> Step<'static> {
        let held = Arc::clone(&self.held);
        Box::pin(async move { held.call(step, None, None).await })
    }
}

impl BatchBridge {
    /// Classifies the error of a JavaScript call by the handler
    /// classification.
    async fn settle<T>(&self, result: napi::Result<T>) -> Result<T, ErasedBatchError> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(method_error(self.classifier.classify(error).await)),
        }
    }
}

impl Held {
    /// Calls `step` on the object and waits for its promise.
    async fn call(
        &self,
        step: BatchStep,
        other: Option<f64>,
        cancel: Option<NativeCancel>,
    ) -> Result<(), ErasedBatchError> {
        let call = async {
            let promise = self
                .bridge
                .call
                .call_async((self.id, step, other, cancel))
                .await?;
            promise.await
        };
        self.bridge.settle(call.await).await
    }

    /// Calls `step` with a cancel signal. When `cancel` fires, the
    /// JavaScript signal aborts, and the call still runs to its end.
    async fn signalled(
        &self,
        step: BatchStep,
        cancel: CancelSignal<'_>,
    ) -> Result<(), ErasedBatchError> {
        let (fire, fired) = watch::channel(false);
        let call = self.call(step, None, Some(NativeCancel { fired }));
        pin!(call);
        select! {
            biased;
            result = &mut call => return result,
            () = cancel.on_cancel() => fire.send_replace(true),
        };
        call.await
    }
}

impl DynBatch for JsBatch {
    fn methods(&self) -> BatchMethods {
        self.methods
    }

    fn flush<'a>(&'a self, cancel: CancelSignal<'a>) -> Step<'a> {
        Box::pin(self.held.signalled(BatchStep::Flush, cancel))
    }

    fn pre_flush<'a>(&'a self, cancel: CancelSignal<'a>) -> Step<'a> {
        Box::pin(self.held.signalled(BatchStep::PreFlush, cancel))
    }

    fn size(&self) -> Step<'static, usize> {
        let held = Arc::clone(&self.held);
        Box::pin(async move {
            let size = async {
                let promise = held.bridge.size.call_async((held.id,)).await?;
                promise.await
            };
            let size = held.bridge.settle(size.await).await?;
            whole::<usize>(size, "size").map_err(|error| method_error(JsHandlerError::from(error)))
        })
    }

    fn merge<'a>(&'a self, other: &'a dyn DynBatch) -> Step<'a> {
        Box::pin(async move {
            let Some(other) = (other as &dyn Any).downcast_ref::<JsBatch>() else {
                let reason = "merge: the other object is not a JavaScript batch object";
                return Err(method_error(JsHandlerError::Js(reason.to_owned())));
            };
            self.held
                .call(BatchStep::Merge, Some(other.held.id), None)
                .await
        })
    }

    fn post_flush(&self) -> Step<'static> {
        self.owned(BatchStep::PostFlush)
    }

    fn abort(&self) -> Step<'static> {
        self.owned(BatchStep::Abort)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // The queue is unbounded, so the call fails only when the event loop
        // is gone, and the map goes with it.
        self.bridge
            .release
            .call((self.id,), ThreadsafeFunctionCallMode::NonBlocking);
    }
}

/// Wraps a failed batch method in the error that Prosody takes. The
/// category comes from the handler classification.
fn method_error(error: JsHandlerError) -> ErasedBatchError {
    ErasedBatchError::Method {
        category: ErasedCategory::from(&error),
        source: Box::new(error),
    }
}
