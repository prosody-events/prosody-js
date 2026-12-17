//! The lease of the attempt's object for one handler callback.

use super::JsBatch;
use napi_derive::napi;
use prosody::batch::erased::ErasedLease;
use std::any::Any;

/// A lease on the attempt's object of one batch definition.
///
/// While the lease lives, a commit, the end of the attempt, and a second
/// lease of the same definition wait for it. Release it when the callback
/// that uses the object settles.
#[napi]
pub struct NativeLease {
    id: f64,
    lease: Option<ErasedLease>,
}

#[napi]
impl NativeLease {
    /// Wraps a lease on a JavaScript object.
    ///
    /// @param lease The lease that Prosody gave.
    /// @returns The lease, or `None` when its object is not a JavaScript
    ///   object.
    pub(crate) fn new(lease: ErasedLease) -> Option<Self> {
        let id = (lease.object() as &dyn Any).downcast_ref::<JsBatch>()?.id();
        Some(Self {
            id,
            lease: Some(lease),
        })
    }

    /// The ID that the JavaScript map keeps the object under.
    #[napi(getter)]
    pub fn id(&self) -> f64 {
        self.id
    }

    /// Ends the lease. A second call does nothing.
    #[napi]
    pub fn release(&mut self) {
        self.lease = None;
    }
}
