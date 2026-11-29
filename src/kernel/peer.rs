//! 通道对端：调用方的话要说进它的 stdio 通道。
//!
//! 通知型插件用 JSON-RPC 走这条通道，protocol 3 的插件把原始传输放在上面。
//! 通道跟着进程走，进程退出通道就没了（见 GLOSSARY「通道对端」）。定义加载、
//! manifest 校验与运行期判定都从这里读同一个结论，避免几处各自解释「什么是通道对端」。
//!
//! 住在 `kernel/` 而不是 `supervise/`：manage 的 manifest 校验与 supervise 的
//! 定义加载都要判它，和 `script.rs` / `layout.rs` 一样是两层共用的定义。

use crate::kernel::registry::Ready;
use crate::wire::contract::RAW_PROTOCOL;

/// 调用方是否依赖这个服务的 stdio 通道活着。`ready: port` 不建通道（宿主只探
/// 端口），所以它不是通道对端——即使 protocol 3 也不：端口就绪与 raw 传输不能
/// 同时成立（#337）。
pub(crate) fn is_channel_peer(ready: Ready, protocol: u32) -> bool {
    match ready {
        Ready::Port(_) => false,
        Ready::Notify => true,
        Ready::Exec => protocol == RAW_PROTOCOL,
    }
}

/// Why `remain_after_exit` conflicts with this service shape, if it does.
///
/// Core definitions and plugin manifests load through different modules, but
/// the two rejected pairings are the same: a channel peer loses its callers
/// when the process exits, and `lifecycle.started` has no ready instance left
/// to gate. Keeping the rule (and its wording) here means the two loaders
/// cannot drift apart; `started` is "the definition declares lifecycle.started".
pub(crate) fn one_shot_conflict(
    ready: Ready,
    protocol: u32,
    started: bool,
) -> Option<&'static str> {
    if is_channel_peer(ready, protocol) {
        return Some(
            "remain_after_exit is incompatible with a channel peer: exec.ready=notify (or omitted, \
             which defaults to notify) and protocol 3 keep callers on the stdio channel, which ends \
             when the process exits; use exec.ready=exec or port for a one-shot service",
        );
    }
    if started {
        return Some(
            "remain_after_exit is incompatible with lifecycle.started: a one-shot exits right \
             after spawn, so there is no ready instance left for the started action to gate",
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{is_channel_peer, one_shot_conflict};
    use crate::kernel::registry::Ready;
    use crate::wire::contract::RAW_PROTOCOL;

    #[test]
    fn notify_ready_and_raw_transport_services_are_channel_peers() {
        assert!(is_channel_peer(Ready::Notify, 1));
        assert!(is_channel_peer(Ready::Notify, 2));
        assert!(is_channel_peer(Ready::Exec, RAW_PROTOCOL));
    }

    #[test]
    fn fire_and_forget_services_own_no_channel() {
        assert!(!is_channel_peer(Ready::Exec, 1));
        assert!(!is_channel_peer(Ready::Exec, 2));
    }

    #[test]
    fn a_port_ready_service_owns_no_channel_either() {
        // Readiness is a connection, not a message: nothing speaks on stdio, so
        // a port-ready service is not a channel peer even at protocol 3 (#337).
        let addr = "127.0.0.1:7000".parse().expect("addr");
        assert!(!is_channel_peer(Ready::Port(addr), 1));
        assert!(!is_channel_peer(Ready::Port(addr), 2));
        assert!(!is_channel_peer(Ready::Port(addr), RAW_PROTOCOL));
        assert!(one_shot_conflict(Ready::Port(addr), RAW_PROTOCOL, false).is_none());
    }

    #[test]
    fn one_shot_conflicts_are_one_shared_rule_for_core_and_plugins() {
        // Core definitions and plugin manifests read this one function, so the
        // two loaders cannot grow different reasons for the same rejection.
        let channel = one_shot_conflict(Ready::Notify, 1, false).expect("channel peer");
        assert!(channel.contains("channel peer"), "{channel}");
        assert!(channel.contains("notify"), "{channel}");

        let raw = one_shot_conflict(Ready::Exec, RAW_PROTOCOL, false).expect("raw peer");
        assert!(raw.contains("protocol 3"), "{raw}");

        let started = one_shot_conflict(Ready::Exec, 1, true).expect("started");
        assert!(started.contains("lifecycle.started"), "{started}");

        assert!(one_shot_conflict(Ready::Exec, 1, false).is_none());
    }
}
