//! 重载与装配点的测试：重复 owner 被拒绝时，活的 service 与 slot 不受影响。
//!
//! 从 `daemon/tests.rs` 拆出来，保持那个文件在登记的 size baseline 内（#343 同款做法）。

use super::*;

fn two_owners(id: &str) -> Service {
    Service {
        impl_ref: Some(crate::kernel::contract::ImplRef {
            tag: "builtin".into(),
            binding: json!({}),
        }),
        ..service(id, &[])
    }
}

#[test]
fn a_reload_rejects_two_owners_and_leaves_the_live_service_and_slot_alone() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service("live", &[])]), receiver, None);

    let mut desired = BTreeMap::new();
    desired.insert("bad".to_string(), two_owners("bad"));
    let mut conflicting_live = two_owners("live");
    conflicting_live.version = "9.9.9".into();
    conflicting_live.contract = crate::kernel::registry::contract_for(
        "live",
        "9.9.9",
        conflicting_live.contract.surface().to_vec(),
        crate::kernel::registry::Carrier::Launcher,
        &crate::platform::limits::test_default(),
    );
    desired.insert("live".to_string(), conflicting_live);

    let (added, updated) = daemon.host.apply_definitions(desired);

    assert!(
        added.is_empty(),
        "a rejected new service must not be reported as added"
    );
    assert!(
        updated.is_empty(),
        "a rejected update must not be reported as updated"
    );
    assert!(daemon.host.registry.get("bad").is_none());
    assert!(
        !daemon.host.slots.contains_key("bad"),
        "a rejected new service must not leave a slot behind"
    );
    let live = daemon.host.registry.get("live").expect("live service");
    assert_eq!(
        live.version, "1.0.0",
        "a rejected update must not reach the registry"
    );
    assert_eq!(live.carrier(), Ok(crate::kernel::registry::Carrier::Slot));
    assert!(
        daemon.host.slots.contains_key("live"),
        "the live slot must survive a rejected update"
    );
}
