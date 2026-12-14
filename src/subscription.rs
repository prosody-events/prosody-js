//! The subscription object that JavaScript passes: the handler callbacks and
//! the batch definitions.

use crate::batch::{NativeBatches, definitions};
use crate::handler::{JsHandler, NativeHandler};
use napi::Error;
use napi::bindgen_prelude::{FromNapiValue, Object};
use napi::sys::{napi_env, napi_value};
use prosody::batch::erased::ErasedDefinition;

/// A handler and the batch definitions that it registers.
pub struct JsSubscription {
    /// The handler, without its batch handles yet.
    pub handler: JsHandler,
    /// The batch definitions, in the order that the handler names them.
    pub definitions: Vec<ErasedDefinition>,
}

impl FromNapiValue for JsSubscription {
    // SAFETY: `Object::from_raw` wraps the value, and every property read goes
    // through napi's checked conversions, which reject a value of the wrong
    // type. The N-API runtime guarantees that `env` and `napi_val` are valid
    // for this call. Each JavaScript function becomes a thread-safe function
    // before the call returns, so no borrowed value outlives it.
    #[expect(
        unsafe_code,
        reason = "napi declares FromNapiValue::from_napi_value as an unsafe fn"
    )]
    unsafe fn from_napi_value(env: napi_env, napi_val: napi_value) -> napi::Result<Self> {
        let obj = Object::from_raw(env, napi_val);
        let missing = |name: &str| Error::from_reason(format!("{name} property missing"));

        let native_handler = NativeHandler {
            on_message: obj.get("onMessage")?.ok_or_else(|| missing("onMessage"))?,
            on_excise: obj.get("onExcise")?.ok_or_else(|| missing("onExcise"))?,
            on_timer: obj.get("onTimer")?.ok_or_else(|| missing("onTimer"))?,
            is_permanent: obj
                .get("isPermanent")?
                .ok_or_else(|| missing("isPermanent"))?,
        };
        let handler = JsHandler::new(&native_handler)?;

        let batches: NativeBatches = obj.get("batches")?.ok_or_else(|| missing("batches"))?;
        let definitions = definitions(batches, handler.classifier())?;

        Ok(Self {
            handler,
            definitions,
        })
    }
}
