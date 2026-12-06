//! One place that turns a service definition into a slot.
//!
//! Every slot needs the same twelve knobs (contract, call timeout, wake,
//! stdio, raw hub, notifier, protocol flags...). They used to be copied by hand
//! at boot, rescan, install and staged install; a missed setter silently
//! disabled notifications or the call budget on one path (#229).

use std::sync::mpsc;
use std::sync::Arc;

use serde_json::Value;

use crate::kernel::registry::Service;
use crate::platform::config::Config;
use crate::platform::host::wake::Wake;
use crate::supervise::ops::slot::Slot;
use crate::wire::contract::rawhub::RawHub;
use crate::wire::contract::stdio::Target;

/// (service id, method, params) -> the UI bus. Kept as a callback so the
/// supervisor never names a face type.
pub(crate) type Notifier = Arc<dyn Fn(&str, &str, &Value) + Send + Sync>;

/// Builds slots from definitions. The supervisor owns one; every slot-creating
/// path (boot, rescan, install) goes through it.
pub(crate) struct SlotFactory {
    paths: Arc<crate::platform::paths::Paths>,
    limits: Arc<crate::platform::limits::Limits>,
    wake: Arc<Wake>,
    stdio: Target,
    raw_hub: Arc<RawHub>,
    notifier: Notifier,
    /// Where an inbound `svcd.call` goes (#618). One queue for the whole host,
    /// drained by the daemon; every slot gets a clone.
    bridge: mpsc::SyncSender<crate::supervise::ops::slot::BridgeCall>,
    /// The daemon's own listener, exported to host-managed core packages
    /// (ADR-0050). One value for the whole host, resolved at composition.
    self_bind: Option<String>,
}

impl SlotFactory {
    pub(crate) fn new(
        config: Arc<Config>,
        wake: Arc<Wake>,
        raw_hub: Arc<RawHub>,
        notifier: Notifier,
        bridge: mpsc::SyncSender<crate::supervise::ops::slot::BridgeCall>,
    ) -> Self {
        SlotFactory {
            paths: config.paths.clone(),
            limits: config.limits.clone(),
            wake,
            stdio: Target::threaded(),
            raw_hub,
            notifier,
            bridge,
            self_bind: Some(
                crate::manage::ops::mcp_guard::host_bind(config.settings.bind).to_string(),
            ),
        }
    }

    pub(crate) fn set_wake(&mut self, wake: Arc<Wake>) {
        self.wake = wake;
    }

    pub(crate) fn set_stdio(&mut self, stdio: Target) {
        self.stdio = stdio;
    }

    pub(crate) fn set_raw_hub(&mut self, raw_hub: Arc<RawHub>) {
        self.raw_hub = raw_hub;
    }

    #[cfg(test)]
    pub(crate) fn raw_hub(&self) -> Arc<RawHub> {
        self.raw_hub.clone()
    }

    /// A service without `exec` has no slot (builtin or future carriers). A
    /// tool-only package keeps `exec` for its one-shot calls but is never
    /// supervised (#624), so it gets no slot either.
    pub(crate) fn build(&self, service: &Service) -> Option<Slot> {
        let exec = service.exec.clone()?;
        if service.is_tool_only() {
            return None;
        }
        let mut slot = Slot::new(
            service.id.clone(),
            exec,
            service.lifecycle.clone(),
            service.restart,
            self.paths.clone(),
            self.limits.clone(),
        );
        slot.set_protocol(service.protocol);
        slot.set_capability_hooks(service.capability_hooks.clone());
        slot.set_plugin_dir(service.install_dir.as_ref().map(std::path::PathBuf::from));
        slot.set_self_bind(self.self_bind.clone());
        // 包（用户插件与宿主托管的 core 包）按协议说话，stdout 只允许协议帧；
        // services.d 里的 exec 脚本允许往 stdout 打日志（ADR-0050）。
        slot.set_protocol_only(service.install_dir.is_some());
        slot.set_remain_after_exit(service.remain_after_exit);
        slot.set_initial_state(service.state);
        slot.set_wake(self.wake.clone());
        slot.set_stdio(self.stdio.clone());
        slot.set_raw_hub(Some(self.raw_hub.clone()));
        slot.set_contract(service.contract.clone());
        slot.set_call_timeout(self.limits.default_timeout);
        // #618: only a plugin instance gets the bridge authorization; a core
        // service (package or definition) is operator code.
        if service.kind == crate::kernel::registry::Kind::Plugin {
            slot.enable_bridge();
        }
        slot.set_bridge(self.bridge.clone());
        let id = service.id.clone();
        let notify = self.notifier.clone();
        slot.set_notifier(Arc::new(move |method, params| notify(&id, method, params)));
        Some(slot)
    }
}
