//! The batch definitions of a subscription and the factory of each one.

use super::{BatchBridge, BatchCallArgs, BatchObjectArgs, Held, JsBatch, Step, method_error};
use crate::handler::Classifier;
use crate::number::{milliseconds, whole};
use napi::bindgen_prelude::{Function, Promise};
use napi::threadsafe_function::ThreadsafeFunction;
use napi::{Error, Result, Status};
use napi_derive::napi;
use prosody::batch::erased::{BatchMethods, DynBatch, DynFactory, ErasedDefinition};
use std::sync::Arc;

/// The bit of each method in a method mask. `lib/batch.js` builds the mask
/// with the same bits.
const METHOD_BITS: [(u32, BatchMethods); 6] = [
    (1, BatchMethods::FLUSH),
    (1 << 1, BatchMethods::PRE_FLUSH),
    (1 << 2, BatchMethods::MERGE),
    (1 << 3, BatchMethods::SIZE),
    (1 << 4, BatchMethods::POST_FLUSH),
    (1 << 5, BatchMethods::ABORT),
];

/// The batch definitions of a subscription and the callbacks that reach
/// their objects.
#[napi(object)]
pub struct NativeBatches<'a> {
    /// The definitions, in the order that the handler context names them.
    pub definitions: Vec<NativeBatchDefinition<'a>>,
    /// Calls a method of an object and resolves when the method settles.
    pub call: Function<'a, BatchCallArgs, Promise<()>>,
    /// Reads the size of an object.
    pub size: Function<'a, BatchObjectArgs, Promise<f64>>,
    /// Releases an object that Rust no longer references.
    pub release: Function<'a, BatchObjectArgs, ()>,
}

/// One batch definition.
#[napi(object)]
pub struct NativeBatchDefinition<'a> {
    /// The name in errors, logs, and spans.
    pub name: String,
    /// Makes one object and resolves with its ID and methods.
    pub make: Function<'a, (), Promise<NativeMade>>,
    /// The method mask of a class factory. A function factory has none.
    pub class_methods: Option<u32>,
    /// The option keys that the user gave, with Prosody's names.
    pub keys: Vec<String>,
    /// The longest time in milliseconds that a group waits for members.
    pub max_wait_ms: Option<f64>,
    /// The size at which an object flushes.
    pub max_size: Option<f64>,
    /// The number of messages at which an object flushes.
    pub max_messages: Option<f64>,
}

/// An object that a factory made.
#[napi(object)]
pub struct NativeMade {
    /// The ID that the JavaScript map keeps the object under.
    pub id: f64,
    /// The method mask of the object.
    pub methods: u32,
}

/// The factory of one definition. It calls the JavaScript factory on the
/// event loop.
struct JsFactory {
    make: Arc<ThreadsafeFunction<(), Promise<NativeMade>, (), Status, false>>,
    bridge: Arc<BatchBridge>,
}

impl DynFactory for JsFactory {
    fn make(&self) -> Step<'static, Box<dyn DynBatch>> {
        let (factory, bridge) = (Arc::clone(&self.make), Arc::clone(&self.bridge));
        Box::pin(async move {
            let result = async { factory.call_async(()).await?.await };
            let made = match result.await {
                Ok(made) => made,
                Err(error) => return Err(method_error(bridge.classifier.classify(error).await)),
            };
            let held = Held {
                id: made.id,
                bridge,
            };
            let object = JsBatch {
                held: Arc::new(held),
                methods: methods(made.methods),
            };
            Ok(Box::new(object) as Box<dyn DynBatch>)
        })
    }
}

/// Converts the batch definitions of a subscription.
///
/// @param batches The definitions and their callbacks.
/// @param classifier Classifies a failed batch method.
/// @returns The definitions that Prosody registers.
/// @throws Error if a number does not convert or Prosody rejects a
///   definition.
pub fn definitions(
    batches: NativeBatches,
    classifier: Classifier,
) -> Result<Vec<ErasedDefinition>> {
    let bridge = Arc::new(BatchBridge {
        call: batches.call.build_threadsafe_function().build()?,
        size: batches.size.build_threadsafe_function().build()?,
        release: batches.release.build_threadsafe_function().build()?,
        classifier,
    });

    batches
        .definitions
        .into_iter()
        .map(|definition| {
            let factory = JsFactory {
                make: Arc::new(definition.make.build_threadsafe_function().build()?),
                bridge: Arc::clone(&bridge),
            };
            ErasedDefinition::new(
                &definition.name,
                Box::new(factory),
                definition.class_methods.map(methods),
                &definition.keys,
                definition
                    .max_wait_ms
                    .map(|value| milliseconds(value, "maxWaitMs"))
                    .transpose()?,
                definition
                    .max_size
                    .map(|value| whole(value, "maxSize"))
                    .transpose()?,
                definition
                    .max_messages
                    .map(|value| whole(value, "maxMessages"))
                    .transpose()?,
            )
            .map_err(|error| Error::from_reason(error.to_string()))
        })
        .collect()
}

/// Converts a method mask into a method set.
fn methods(mask: u32) -> BatchMethods {
    METHOD_BITS
        .into_iter()
        .filter(|(bit, _)| mask & bit != 0)
        .fold(BatchMethods::default(), |set, (_, method)| set | method)
}
