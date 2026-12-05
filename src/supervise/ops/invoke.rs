//! Pick the carrier for one capability call.
//!
//! A service with an `impl_ref` is a launcher; everything else is a supervised
//! slot. One completion sink is passed to whichever carrier owns the call; the
//! external `tools/call` path chooses the projection by carrier before it calls,
//! and the flow engine passes `None` as the client so a step never carries the
//! caller's progress channel. Events travel beside both: a flow step supplies
//! an `EventSink`, the management face leaves it `None` and keeps its
//! control-channel progress projection.

use crate::kernel::contract::{EventSink, Instance, Invocation, ReplySink};
use crate::kernel::failure::Rejection;
use crate::kernel::failure::{Class, Failure, Retry};
use crate::kernel::registry::Service;
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::slot::SlotWire;
use crate::wire::control::channel::Reply;

/// What compose must do after `call` returns.
pub(crate) enum Outcome {
    /// The carrier owns the invocation; the completion sink will fire.
    Started,
    /// A slot-backed service has no slot (not installed as a running shape).
    NoRuntime,
    BuiltinFailed(Failure),
    SlotFailed(Failure),
    /// The carrier refused the invocation before accepting it.
    Rejected(Rejection),
}

pub(crate) fn call(
    host: &mut Supervisor,
    service: &Service,
    invocation: Invocation,
    client: Option<Reply>,
    events: Option<EventSink>,
    done: ReplySink,
) -> Outcome {
    if let Some(spec) = service.impl_ref.as_ref() {
        let mut instance = match host.launchers.launch(service.contract.clone(), spec) {
            Ok(instance) => instance,
            Err(error) => return Outcome::BuiltinFailed(error.into_failure()),
        };
        return match instance.call(invocation, events, done) {
            Ok(()) => Outcome::Started,
            Err(rejection) => Outcome::Rejected(rejection),
        };
    }

    let Some(slot) = host.slots.get_mut(&service.id) else {
        return Outcome::NoRuntime;
    };
    let handle = slot.handle();
    let mut instance = match Instance::new(
        service.contract.clone(),
        Box::new(SlotWire::new(handle, client)),
    ) {
        Ok(instance) => instance,
        Err(error) => {
            return Outcome::SlotFailed(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                error,
            ))
        }
    };
    match instance.call(invocation, events, done) {
        Ok(()) => Outcome::Started,
        Err(rejection) => Outcome::Rejected(rejection),
    }
}
