#![cfg(test)]

use super::*;
use crate::platform::profile::DeploymentProfile;
use crate::platform::resources::{BudgetSource, MIN_BUDGET};
use crate::platform::settings::Settings;

const KIB: u64 = 1024;
const GIB: u64 = 1024 * MIB;

fn derive_for(budget: u64, workload: Option<Workload>, settings: Settings) -> Derived {
    let settings = Settings {
        mem_budget_bytes: Some(budget),
        workload,
        ..settings
    };
    derive_with(&settings, &ResourceProfile::default())
}

/// A percentage is resolved from the probe, so what the ceiling tightens is
/// the resolved number — and the report still names the key the operator wrote.
///
/// ADR-0066：64 GiB 的机器自动落到 server，上限是「可用内存 − 50%」，所以
/// 90% 被夹到 32 GiB，记的是 `memory-limit` 而不是编译期 `build-cap`。
#[test]
fn a_capped_percentage_is_reported_under_the_key_it_was_written_as() {
    let settings = Settings {
        mem_budget_percent: Some(90),
        ..Settings::default()
    };
    let profile = ResourceProfile {
        available_memory: Some(64 * GIB),
        ..ResourceProfile::default()
    };

    let derived = derive_with(&settings, &profile);

    assert_eq!(derived.deployment.profile, DeploymentProfile::Server);
    assert_eq!(derived.report.budget.raw, 32 * GIB);
    assert_eq!(derived.report.budget.source, BudgetSource::Configured);
    let note = derived
        .report
        .notes
        .iter()
        .find(|note| note.key == "mem_budget_percent")
        .expect("a memory-limit row for the percentage");
    assert_eq!(note.configured, 90);
    assert_eq!(note.effective, 32 * GIB);
    assert_eq!(note.reason, OverrideReason::MemoryLimit);
}
/// A shape's reference budget, clipped to what this build may spend. A
/// `mem_low` binary cannot express the streaming shape's 2 GiB reference,
/// so its tests compare against the budget the binary really gets.
fn reference_budget(workload: Workload) -> u64 {
    workload.reference_budget().min(BUDGET_CAP)
}

fn at_reference(workload: Workload) -> Derived {
    derive_for(
        reference_budget(workload),
        Some(workload),
        Settings::default(),
    )
}

fn note<'a>(report: &'a ResourceReport, key: &str) -> Option<&'a Override> {
    report.notes.iter().find(|note| note.key == key)
}

#[test]
fn every_shape_fits_its_reference_budget() {
    for workload in Workload::ALL {
        let budget = reference_budget(workload);
        let derived = at_reference(workload);
        assert_eq!(
            derived.report.refusal,
            None,
            "{} refuses at its reference budget",
            workload.as_str()
        );
        assert!(
            derived.limits.worst_case_bytes() <= budget,
            "{}: worst case {} > budget {}",
            workload.as_str(),
            derived.limits.worst_case_bytes(),
            budget
        );
        assert!(
            derived.report.notes.is_empty(),
            "{} rewrites its own defaults: {:?}",
            workload.as_str(),
            derived.report.notes
        );
    }
}

#[test]
fn every_shape_fits_the_floor_budget() {
    // The smallest budget any process may plan for must still produce a
    // runnable configuration for every shape.
    for workload in Workload::ALL {
        let derived = derive_for(MIN_BUDGET, Some(workload), Settings::default());
        assert_eq!(derived.report.refusal, None, "{}", workload.as_str());
        assert!(derived.limits.worst_case_bytes() <= MIN_BUDGET);
        assert!(derived.limits.max_connections >= 1);
    }
}

#[test]
fn the_edge_shapes_never_collapse_into_one_result() {
    // The old absolute table was flattened by the invariant: after the
    // same shrink, the three levels looked alike. Connections are now solved
    // against the budget instead of being a share of it, so the axis is the
    // resident body: the smaller the body, the more slots the same budget
    // holds. The shapes stay pairwise distinct and tiny always leads.
    // 三列形状表只剩 edge 用（ADR-0066）：128 MiB 是 BUDGET_CAP 的下沿，
    // 两个预算都落在 edge 阈值以内。
    for budget in [64 * MIB, 128 * MIB] {
        let tiny = derive_for(budget, Some(Workload::Tiny), Settings::default());
        let interactive = derive_for(budget, Some(Workload::Interactive), Settings::default());
        let streaming = derive_for(budget, Some(Workload::Streaming), Settings::default());

        assert!(
            tiny.limits.max_connections > interactive.limits.max_connections,
            "tiny/interactive at {budget}"
        );
        assert!(
            tiny.limits.max_connections > streaming.limits.max_connections,
            "tiny/streaming at {budget}"
        );
        for (left, right) in [
            (&tiny, &interactive),
            (&tiny, &streaming),
            (&interactive, &streaming),
        ] {
            assert!(
                left.limits.max_connections != right.limits.max_connections
                    || left.limits.max_complete_body != right.limits.max_complete_body,
                "two shapes collapse at {budget}"
            );
        }
        assert!(
            streaming.limits.max_complete_body <= interactive.limits.max_complete_body,
            "streaming spends the budget on connections instead of a big body"
        );
    }
}

/// 容量模式验收口径的一半：固定预算下，并发只由每连接预留和 4096 天花板
/// 决定，不再由形状份额决定（ADR-0066 §2）。
/// 低内存构建（128 MiB 上限）落不到 pc/server，容量模式无从验证。
#[cfg(not(mem_low))]
#[test]
fn capacity_mode_fills_a_fixed_budget_with_connections() {
    let mut previous = 0;
    for budget in [256 * MIB, 512 * MIB, GIB, 2 * GIB, 4 * GIB, 8 * GIB] {
        let derived = derive_for(budget, Some(Workload::Interactive), Settings::default());
        assert_eq!(derived.report.refusal, None, "{budget}");
        assert!(
            derived.limits.worst_case_bytes() <= budget.min(BUDGET_CAP),
            "at {budget}: worst case {}",
            derived.limits.worst_case_bytes()
        );
        // 每连接预留贴住 80 KiB 地板：body = 地板 − stream_buffer。
        assert_eq!(
            derived.limits.per_connection_bytes(),
            crate::platform::limits::CONNECTION_RESIDENT_BYTES,
            "at {budget}"
        );
        assert!(
            derived.limits.max_connections >= previous,
            "at {budget}: {} connections, fewer than the smaller budget",
            derived.limits.max_connections
        );
        previous = derived.limits.max_connections;
    }
    // 512 MiB 预算已经足够触到协议天花板：每连接约 88 KiB。
    let interactive = derive_for(512 * MIB, Some(Workload::Interactive), Settings::default());
    assert_eq!(
        interactive.limits.max_connections,
        crate::platform::limits::MAX_CONNECTIONS_CEILING
    );
    // 同一预算下长流模式的每连接预留更大，所以连接数只会更少。
    let streaming = derive_for(512 * MIB, Some(Workload::Streaming), Settings::default());
    assert_eq!(
        streaming.limits.max_connections,
        crate::platform::limits::MAX_CONNECTIONS_CEILING
    );
    assert!(
        derive_for(256 * MIB, Some(Workload::Streaming), Settings::default())
            .limits
            .max_connections
            <= derive_for(256 * MIB, Some(Workload::Interactive), Settings::default())
                .limits
                .max_connections
    );
}

/// `workload` 的覆盖说明记的是形状序号，日志里要换成名字，否则运维看到的是
/// `workload: 0 -> 1`。
#[cfg(not(mem_low))]
#[test]
fn the_workload_override_is_rendered_as_names() {
    let derived = derive_for(GIB, Some(Workload::Tiny), Settings::default());
    let lines = describe_snapshot(&derived.report.to_json());
    assert!(
        lines
            .iter()
            .any(|line| line == "override: workload: tiny -> interactive (workload-mode)"),
        "{lines:?}"
    );
}

/// pc/server 上 `workload` 只是模式（ADR-0066 §3）：`tiny` 按 `interactive`
/// 派生并记一条覆盖说明，`streaming` 只换每连接预留与 idle，不换预算份额。
/// 低内存构建（128 MiB 上限）落不到 pc/server，容量模式无从验证。
#[cfg(not(mem_low))]
#[test]
fn pc_and_server_fold_the_shape_into_a_mode() {
    for budget in [256 * MIB, 512 * MIB, GIB, 2 * GIB] {
        let tiny = derive_for(budget, Some(Workload::Tiny), Settings::default());
        let interactive = derive_for(budget, Some(Workload::Interactive), Settings::default());
        let streaming = derive_for(budget, Some(Workload::Streaming), Settings::default());

        assert_eq!(
            tiny.limits.max_connections, interactive.limits.max_connections,
            "tiny is not a third mode at {budget}"
        );
        assert_eq!(
            tiny.limits.max_complete_body, interactive.limits.max_complete_body,
            "tiny is not a third mode at {budget}"
        );
        assert_eq!(
            tiny.report.workload,
            Workload::Interactive,
            "the report names the mode in force"
        );
        assert_eq!(
            note(&tiny.report, "workload").map(|note| note.reason),
            Some(OverrideReason::WorkloadMode),
            "the rewrite is recorded at {budget}"
        );
        assert_eq!(note(&interactive.report, "workload"), None);

        assert_eq!(interactive.limits.stream_buffer, 8 * 1024);
        assert_eq!(streaming.limits.stream_buffer, 16 * 1024);
        assert_eq!(interactive.limits.max_complete_body, 72 * 1024);
        assert_eq!(streaming.limits.max_complete_body, 64 * 1024);
        assert_eq!(
            interactive.limits.idle_timeout,
            std::time::Duration::from_secs(60)
        );
        assert_eq!(
            streaming.limits.idle_timeout,
            std::time::Duration::from_secs(120)
        );
    }
}

#[test]
fn the_edge_table_stays_close_to_the_historical_table() {
    // The three-level table is now a calibration anchor, not a constant, and it
    // only serves edge (ADR-0066): the historical anchors are comparable at the
    // tiny shape's reference budget. pc/server derive fixed capacity values
    // instead, which `capacity_mode_fills_a_fixed_budget_with_connections`
    // covers.
    let historical: &[(&str, u64)] = &[
        ("max_body_bytes", 8 * MIB),
        ("max_json_body_bytes", 64 * KIB),
        ("max_complete_body_bytes", 128 * KIB),
        // Connections are not on this list: they are solved against the
        // budget now (Limits::fitting_concurrency), so there is no historical
        // anchor to stay close to. The budget bound below is the anchor.
        // max_streams is solved from the connection count now, so it has no
        // historical anchor either.
        ("ws_raw_queue", 16),
    ];
    let derived = at_reference(Workload::Tiny);
    for (key, expected) in historical {
        let value = match *key {
            "max_body_bytes" => derived.limits.max_body,
            "max_json_body_bytes" => derived.limits.max_json_body,
            "max_complete_body_bytes" => derived.limits.max_complete_body,
            "ws_raw_queue" => derived.limits.ws_raw_queue as u64,
            other => panic!("no accessor for {other}"),
        };
        let ratio = value as f64 / *expected as f64;
        assert!(
            (0.25..=4.0).contains(&ratio),
            "{key} for tiny: derived {value} vs historical {expected} (ratio {ratio:.2})"
        );
    }
}

#[test]
fn the_boundary_matrix_holds_for_every_shape() {
    // {shape} x {in band, below floor, above upper bound}, at the shape's
    // own reference budget. The fourth column, "over budget", is
    // `every_shape_refuses_when_the_fixed_terms_alone_do_not_fit` below.
    for workload in Workload::ALL {
        let budget = reference_budget(workload);

        let in_band = derive_for(
            budget,
            Some(workload),
            Settings {
                max_connections: Some(8),
                ..Settings::default()
            },
        );
        assert_eq!(in_band.limits.max_connections, 8, "{}", workload.as_str());
        assert!(
            in_band.report.notes.is_empty(),
            "{}: {:?}",
            workload.as_str(),
            in_band.report.notes
        );

        let below = derive_for(
            budget,
            Some(workload),
            Settings {
                max_streams: Some(0),
                ..Settings::default()
            },
        );
        assert_eq!(below.limits.max_streams, 1, "{}", workload.as_str());
        assert_eq!(
            note(&below.report, "max_streams").map(|note| note.reason),
            Some(OverrideReason::BelowFloor),
            "{}",
            workload.as_str()
        );

        let above = derive_for(
            budget,
            Some(workload),
            Settings {
                max_connections: Some(usize::MAX),
                ..Settings::default()
            },
        );
        // Above the ceiling the value is clamped to it, then the invariant
        // shrinks it to what the budget holds; it no longer falls back to the
        // shape's solved count, which is not an upper bound any more.
        assert!(
            above.limits.max_connections <= crate::platform::limits::MAX_CONNECTIONS_CEILING,
            "{}",
            workload.as_str()
        );
        assert_eq!(
            note(&above.report, "max_connections").map(|note| note.reason),
            Some(OverrideReason::AboveUpperBound),
            "{}",
            workload.as_str()
        );

        for derived in [in_band, below, above] {
            assert_eq!(derived.report.refusal, None, "{}", workload.as_str());
            assert!(
                derived.limits.worst_case_bytes() <= budget,
                "{}",
                workload.as_str()
            );
        }
    }
}

#[test]
fn every_shape_refuses_when_the_fixed_terms_alone_do_not_fit() {
    // 16 MiB frames at the floor budget: the queue term alone is larger
    // than the budget, and it is not a term the shrink order may touch, so
    // every shape has to refuse rather than run until the OOM killer.
    for workload in Workload::ALL {
        let derived = derive_for(
            MIN_BUDGET,
            Some(workload),
            Settings {
                ws_raw_max_bytes: Some(16 * MIB as usize),
                ws_raw_queue: Some(4),
                ..Settings::default()
            },
        );
        let reason = derived
            .report
            .refusal
            .unwrap_or_else(|| panic!("{} must refuse", workload.as_str()));
        assert!(reason.contains("does not fit"), "{reason}");
        assert!(reason.contains("queued frames"), "{reason}");
    }
}

/// 低内存构建（128 MiB 上限）落不到 pc/server，容量模式无从验证。
#[cfg(not(mem_low))]
#[test]
fn cores_choose_the_thread_pool_not_the_mode() {
    // 核数曾经决定形状（单核 → tiny）。pc/server 上形状只剩两种模式，模式
    // 由预算推导（ADR-0066 §3），核数改为直接决定 HTTP 工作线程池。
    let settings = Settings::default();
    let profile = ResourceProfile {
        available_memory: Some(16 * GIB),
        cpus: Some(1),
        ..ResourceProfile::default()
    };
    let derived = derive_with(&settings, &profile);

    assert_eq!(derived.report.budget.quantized, BUDGET_CAP.min(4 * GIB));
    assert_eq!(
        derived.report.workload_source,
        crate::platform::resources::WorkloadSource::Derived
    );
    // 单核不再把模式拉回 tiny：pc/server 的自动推导只有 interactive
    // （ADR-0066 §3：长流多还是交互多无法从内存判断）。
    assert_eq!(derived.report.workload, Workload::Interactive);
    // 单核也不能把池子降到两个以下。
    assert_eq!(
        derived.limits.blocking_threads,
        crate::platform::limits::MIN_BLOCKING_THREADS
    );

    // 十六核，同一预算：模式不变，池子跟核数走。
    let profile = ResourceProfile {
        cpus: Some(16),
        ..profile
    };
    let derived = derive_with(&settings, &profile);
    assert_eq!(derived.report.workload, Workload::Interactive);
    assert_eq!(derived.limits.blocking_threads, 16);

    // 核数超过池子的绝对上限时只取上限。
    let profile = ResourceProfile {
        cpus: Some(64),
        ..profile
    };
    let derived = derive_with(&settings, &profile);
    assert_eq!(
        derived.limits.blocking_threads,
        crate::platform::limits::MAX_BLOCKING_THREADS
    );
}

#[test]
fn an_explicit_value_inside_the_band_is_taken_as_written() {
    // User story 6: a tuned value inside the band must not be "optimised"
    // away, even when it is well below the shape's reference.
    let settings = Settings {
        max_connections: Some(4),
        ..Settings::default()
    };
    let derived = derive_for(2 * GIB, Some(Workload::Streaming), settings);

    assert_eq!(derived.limits.max_connections, 4);
    assert_eq!(note(&derived.report, "max_connections"), None);
}

#[test]
fn a_value_above_the_upper_bound_falls_back_to_the_shape_reference() {
    // Not to the ceiling: a typo returns to a sane number, not to the
    // largest value that happens to fit.
    let settings = Settings {
        max_body_bytes: Some(GIB),
        ..Settings::default()
    };
    let derived = derive_for(128 * MIB, Some(Workload::Tiny), settings);
    let default = derive_for(128 * MIB, Some(Workload::Tiny), Settings::default());

    assert_eq!(
        derived.limits.max_body, default.limits.max_body,
        "falls back to the tiny shape's reference body"
    );
    let note = note(&derived.report, "max_body_bytes").expect("a note");
    assert_eq!(note.configured, GIB);
    assert_eq!(note.effective, derived.limits.max_body);
    assert_eq!(note.reason, OverrideReason::AboveUpperBound);
}

#[test]
fn a_value_below_the_floor_is_raised_with_a_note() {
    let settings = Settings {
        max_streams: Some(0),
        request_stack_bytes: Some(1),
        ..Settings::default()
    };
    let derived = derive_for(2 * GIB, None, settings);

    assert_eq!(derived.limits.max_streams, 1);
    assert_eq!(derived.limits.request_stack_bytes, 64 * KIB as usize);
    assert_eq!(
        note(&derived.report, "max_streams").map(|note| note.reason),
        Some(OverrideReason::BelowFloor)
    );
    assert_eq!(
        note(&derived.report, "request_stack_bytes").map(|note| note.reason),
        Some(OverrideReason::BelowFloor)
    );
}

#[test]
fn the_build_cap_only_tightens_the_budget() {
    // ADR-0066：编译期 `MEM_LEVEL` 只约束 edge（受限 SKU 的承诺）。pc/server 的
    // 上限是运行时事实「可用内存 − 保留」，所以这两类要分开断言。
    let profile = ResourceProfile {
        available_memory: Some(256 * GIB),
        cgroup_remaining: Some(128 * GIB),
        cpus: Some(64),
        ..ResourceProfile::default()
    };
    for configured in [None, Some(64 * GIB), Some(u64::MAX)] {
        let settings = Settings {
            mem_budget_bytes: configured,
            profile: Some(DeploymentProfile::Edge),
            ..Settings::default()
        };
        let derived = derive_with(&settings, &profile);
        assert_eq!(derived.report.refusal, None);
        assert!(
            derived.report.budget.quantized <= BUDGET_CAP,
            "configured {configured:?}: {} > cap {}",
            derived.report.budget.quantized,
            BUDGET_CAP
        );
        assert!(derived.limits.worst_case_bytes() <= BUDGET_CAP);
    }

    // server 不再被编译期上限夹住，但被「可用内存 − 50%」夹住。
    let settings = Settings {
        mem_budget_bytes: Some(256 * GIB),
        profile: Some(DeploymentProfile::Server),
        ..Settings::default()
    };
    let derived = derive_with(&settings, &profile);
    assert_eq!(derived.report.budget.quantized, 128 * GIB);
    let rewrite = derived
        .report
        .notes
        .iter()
        .find(|note| note.key == "mem_budget_bytes")
        .expect("the runtime cap reports itself");
    assert_eq!(rewrite.effective, 128 * GIB);
    assert_eq!(rewrite.reason, OverrideReason::MemoryLimit);

    // A deliberately tiny explicit budget is taken as written, so the
    // invariant refuses startup instead of silently raising it to 64 MiB.
    let settings = Settings {
        mem_budget_bytes: Some(1),
        ..Settings::default()
    };
    let derived = derive_with(&settings, &profile);
    assert!(derived.report.refusal.is_some());

    // 明确声明 edge 时，超过编译期上限的配置仍然记 `build-cap`。
    let settings = Settings {
        mem_budget_bytes: Some(64 * GIB),
        profile: Some(DeploymentProfile::Edge),
        ..Settings::default()
    };
    let derived = derive_with(&settings, &profile);
    assert_eq!(
        note(&derived.report, "mem_budget_bytes").map(|note| note.reason),
        Some(OverrideReason::BuildCap)
    );

    // server 下 64 GiB 低于运行时上限（128 GiB），原样生效、不记改写。
    let settings = Settings {
        mem_budget_bytes: Some(64 * GIB),
        profile: Some(DeploymentProfile::Server),
        ..Settings::default()
    };
    let derived = derive_with(&settings, &profile);
    assert_eq!(derived.report.budget.raw, 64 * GIB);
    assert_eq!(
        note(&derived.report, "mem_budget_bytes").map(|note| note.reason),
        None
    );
}

#[test]
fn a_configuration_that_cannot_fit_is_refused_with_the_terms() {
    // The stack term is fixed per shape and cannot be shrunk, so a large
    // stack on a small budget has no legal answer.
    // Pinned connections keep the solver from absorbing the overshoot: with
    // an unconfigured count the budget would simply hold fewer slots, which is
    // the intended answer, not a refusal.
    let settings = Settings {
        request_stack_bytes: Some(8 * MIB as usize),
        blocking_threads: Some(8),
        max_connections: Some(64),
        ..Settings::default()
    };
    let derived = derive_for(MIN_BUDGET, Some(Workload::Streaming), settings);

    let reason = derived.report.refusal.expect("refuses");
    assert!(reason.contains("does not fit"), "{reason}");
    assert!(reason.contains("thread stacks"), "{reason}");
}

/// Not in a `mem_low` build: the fixed terms alone (128 × 2 MiB of queued
/// frames) need more than its 128 MiB budget, so the shrink has nowhere to
/// go and the derivation refuses instead — which is
/// `every_shape_refuses_when_the_fixed_terms_alone_do_not_fit`.
#[cfg(not(mem_low))]
#[test]
fn a_maxed_out_legal_configuration_is_shrunk_until_the_invariant_holds() {
    // Every value here is inside its band, but together they cannot fit:
    // the derivation shrinks the single request body first, then the
    // concurrency, and reports both.
    // The connection count is pinned: an unconfigured one is solved to fit,
    // which would shrink the answer instead of the configuration.
    // 容量模式下默认的缓冲体只有 64 KiB，2048 条连接放得下 2 GiB，所以这里
    // 显式把 body 抬到 2 MiB——它是合法值（ADR-0066 §2：抬高是拿功能换并发），
    // 只是放不进预算，正好用来验证不变式。
    let settings = Settings {
        max_streams: Some(1024),
        ws_raw_max_bytes: Some(2 * MIB as usize),
        ws_raw_queue: Some(128),
        request_stack_bytes: Some(8 * MIB as usize),
        blocking_threads: Some(8),
        max_connections: Some(2048),
        max_complete_body_bytes: Some(2 * MIB),
        ..Settings::default()
    };
    let derived = derive_for(2 * GIB, Some(Workload::Streaming), settings);

    assert_eq!(derived.report.refusal, None);
    assert!(derived.limits.worst_case_bytes() <= 2 * GIB);
    let shrunk = derived
        .report
        .notes
        .iter()
        .find(|note| note.reason == OverrideReason::InvariantShrink)
        .unwrap_or_else(|| panic!("no invariant note: {:?}", derived.report.notes));
    assert_eq!(shrunk.key, "max_complete_body_bytes");
    assert!(shrunk.effective < shrunk.configured);
    assert_eq!(shrunk.configured, 2 * MIB);
}

#[test]
fn a_pinned_huge_connection_count_is_shrunk_without_collapsing_the_body() {
    // The tiny shape's single-request body (25 KiB) is below the measured
    // connection floor (80 KiB), so shrinking the body cannot pay for a
    // connection. The oversized pinned count has to come down instead, and the
    // body must keep the value the shape would have derived on its own.
    let settings = Settings {
        max_connections: Some(4000),
        ..Settings::default()
    };
    let derived = derive_for(64 * MIB, Some(Workload::Tiny), settings);
    let default = derive_for(64 * MIB, Some(Workload::Tiny), Settings::default());

    assert_eq!(derived.report.refusal, None);
    assert!(derived.limits.worst_case_bytes() <= 64 * MIB);
    assert!(derived.limits.max_connections < 4000);
    assert_eq!(
        derived.limits.max_complete_body, default.limits.max_complete_body,
        "the body was shrunk although the connection floor, not the body, set the cost"
    );
    assert_eq!(
        note(&derived.report, "max_connections").map(|note| note.reason),
        Some(OverrideReason::InvariantShrink)
    );
}
#[test]
fn the_blocking_queue_follows_the_connection_count_and_can_be_lowered() {
    // Unconfigured: the connection count (a queued job belongs to one).
    let defaults = derive_for(2 * GIB, Some(Workload::Streaming), Settings::default()).limits;
    assert_eq!(
        defaults.blocking_queue, defaults.max_connections,
        "queue {} connections {}",
        defaults.blocking_queue, defaults.max_connections
    );

    // A queue larger than the admitted connections can never fill, so it is
    // clamped instead of being advertised (900 is inside its band; above the
    // band the key falls back to the shape default like every other key).
    let huge = derive_for(
        128 * MIB,
        Some(Workload::Tiny),
        Settings {
            blocking_queue: Some(900),
            ..Settings::default()
        },
    )
    .limits;
    assert_eq!(huge.blocking_queue, huge.max_connections.min(900));

    // An explicit smaller queue is taken as written: an operator may want the
    // pool to refuse earlier than the connection cap.
    let small = derive_for(
        2 * GIB,
        Some(Workload::Streaming),
        Settings {
            blocking_queue: Some(8),
            ..Settings::default()
        },
    )
    .limits;
    assert_eq!(small.blocking_queue, 8);
}

#[test]
fn every_limit_has_a_floor() {
    let settings = Settings {
        request_stack_bytes: Some(0),
        io_stack_bytes: Some(0),
        blocking_threads: Some(0),
        max_body_bytes: Some(0),
        max_json_body_bytes: Some(0),
        max_complete_body_bytes: Some(0),
        max_header_bytes: Some(0),
        max_streams: Some(0),
        stream_buffer_bytes: Some(0),
        max_connections: Some(0),
        max_connections_per_ip: Some(0),
        max_subscriptions: Some(0),
        max_subscribers_per_plugin: Some(0),
        http_idle_timeout_secs: Some(0),
        log_max_bytes: Some(0),
        log_rotations: Some(0),
        max_package_bytes: Some(0),
        transfer_timeout_secs: Some(0),
        control_timeout_secs: Some(0),
        default_timeout_ms: Some(0),
        max_timeout_ms: Some(0),
        ws_max_message_bytes: Some(0),
        ws_inflight_bytes: Some(0),
        ws_inflight_requests: Some(0),
        ws_buffer_shrink_bytes: Some(0),
        ws_raw_max_bytes: Some(0),
        ws_raw_queue: Some(0),
        pending_queue: Some(0),
        progress_queue: Some(0),
        ..Settings::default()
    };
    let limits = derive_for(2 * GIB, None, settings).limits;

    assert_eq!(limits.request_stack_bytes, 64 * KIB as usize);
    assert_eq!(limits.io_stack_bytes, 32 * KIB as usize);
    assert_eq!(limits.blocking_threads, 2);
    assert_eq!(limits.max_body, 64 * KIB);
    assert_eq!(limits.max_json_body, 4 * KIB);
    assert_eq!(limits.max_complete_body, 16 * KIB);
    assert_eq!(limits.max_header, 1024_usize);
    assert_eq!(limits.max_streams, 1_usize);
    assert_eq!(limits.stream_buffer, 4 * KIB as usize);
    assert_eq!(limits.max_connections, 1_usize);
    assert_eq!(limits.max_connections_per_ip, 1_usize);
    assert_eq!(limits.max_subscriptions, 0_usize);
    assert_eq!(limits.max_subscribers_per_plugin, 0_usize);
    assert_eq!(limits.idle_timeout, Duration::from_secs(1));
    assert_eq!(limits.log_max_bytes, 4 * KIB);
    assert_eq!(limits.log_rotations, 1_usize);
    assert_eq!(limits.max_package_bytes, MIB);
    assert_eq!(limits.transfer_timeout, Duration::from_secs(10));
    assert_eq!(limits.control_timeout, Duration::from_secs(1));
    assert_eq!(limits.default_timeout, Duration::from_millis(100));
    assert_eq!(limits.max_timeout, Duration::from_millis(100));
    assert_eq!(limits.ws_max_message_bytes, 1024_usize);
    assert_eq!(limits.ws_inflight_bytes, 64 * KIB as usize);
    assert_eq!(limits.ws_inflight_requests, 1_usize);
    assert_eq!(limits.ws_buffer_shrink_bytes, 4 * KIB as usize);
    assert_eq!(limits.ws_raw_max_bytes, 1024_usize);
    assert_eq!(limits.ws_raw_queue, 4_usize);
    assert_eq!(limits.pending_queue, 8_usize);
    assert_eq!(limits.progress_queue, 4_usize);
}

#[test]
fn a_huge_value_is_clamped_to_the_ceiling_and_kept_legal() {
    let settings = Settings {
        max_streams: Some(usize::MAX),
        max_connections: Some(usize::MAX),
        ..Settings::default()
    };
    let derived = derive_for(2 * GIB, Some(Workload::Streaming), settings);
    // The contract for a value above its upper bound: clamp to the absolute
    // ceiling, record it, and let the invariant keep the result legal. Streams
    // follow the connection count now, so the shape's solved value is not a
    // fallback any more.
    assert!(derived.limits.max_streams <= 4096);
    assert_eq!(
        note(&derived.report, "max_streams").map(|note| note.reason),
        Some(OverrideReason::AboveUpperBound)
    );
    assert!(derived.limits.max_connections <= crate::platform::limits::MAX_CONNECTIONS_CEILING);
    assert_eq!(
        note(&derived.report, "max_connections").map(|note| note.reason),
        Some(OverrideReason::AboveUpperBound)
    );
    // The ceiling is only reachable when this build may plan for the requested
    // budget: a lower MEM_LEVEL caps the budget below 2 GiB and the invariant
    // legitimately solves fewer connections than the ceiling.
    if crate::platform::limits::BUDGET_CAP >= 2 * GIB {
        assert_eq!(
            derived.limits.max_connections,
            crate::platform::limits::MAX_CONNECTIONS_CEILING
        );
    }
    assert!(derived.limits.worst_case_bytes() <= 2 * GIB);
}

#[test]
fn blocking_threads_follow_the_shape_on_edge_and_the_cores_on_capacity() {
    // edge：池子跟形状（tiny 4 / interactive 8 / streaming 16）。
    assert_eq!(
        derive_for(128 * MIB, Some(Workload::Tiny), Settings::default())
            .limits
            .blocking_threads,
        specs::BLOCKING_THREADS.default_value(specs::Mode::Shape(Workload::Tiny), 128 * MIB, None)
            as usize
    );
    // pc/server：池子跟核数，量不到核数时退回 interactive 的默认值。
    let default = derive_for(2 * GIB, None, Settings::default())
        .limits
        .blocking_threads;
    assert_eq!(
        default,
        specs::BLOCKING_THREADS.default_value(
            specs::Mode::Capacity(Workload::of_budget(2 * GIB)),
            2 * GIB,
            None
        ) as usize
    );

    for (configured, expected) in [
        (0, 2),
        (1, 2),
        (2, 2),
        (5, 5),
        (16, 16),
        (32, 32),
        (33, default),
        (64, default),
    ] {
        let settings = Settings {
            blocking_threads: Some(configured),
            ..Settings::default()
        };
        assert_eq!(
            derive_for(2 * GIB, None, settings).limits.blocking_threads,
            expected,
            "configured {configured}"
        );
    }
}

#[test]
fn hook_parallel_defaults_to_four_and_is_bounded() {
    assert_eq!(derive(&Settings::default()).limits.hook_parallel, 4);

    for (configured, expected) in [(0, 1), (1, 1), (2, 2), (32, 32), (33, 4), (64, 4)] {
        let settings = Settings {
            hook_parallel: Some(configured),
            ..Settings::default()
        };
        let derived = derive_for(2 * GIB, None, settings);
        assert_eq!(
            derived.limits.hook_parallel, expected,
            "configured {configured}"
        );
        if configured > 32 {
            assert_eq!(
                note(&derived.report, "hook_parallel").map(|note| note.reason),
                Some(OverrideReason::AboveUpperBound)
            );
        }
    }
}

#[test]
fn hook_queue_defaults_to_sixteen_and_is_bounded() {
    assert_eq!(derive(&Settings::default()).limits.hook_queue, 16);

    for (configured, expected) in [(0, 1), (1, 1), (16, 16), (1024, 1024), (1025, 16)] {
        let settings = Settings {
            hook_queue: Some(configured),
            ..Settings::default()
        };
        let derived = derive_for(2 * GIB, None, settings);
        assert_eq!(
            derived.limits.hook_queue, expected,
            "configured {configured}"
        );
        if configured > 1024 {
            assert_eq!(
                note(&derived.report, "hook_queue").map(|note| note.reason),
                Some(OverrideReason::AboveUpperBound)
            );
        }
    }
}

#[test]
fn a_large_default_never_exceeds_the_max_timeout() {
    let settings = Settings {
        default_timeout_ms: Some(300_000),
        max_timeout_ms: Some(1),
        ..Settings::default()
    };
    let limits = derive_for(2 * GIB, None, settings).limits;

    assert_eq!(limits.default_timeout, Duration::from_millis(300_000));
    assert_eq!(limits.max_timeout, Duration::from_millis(300_000));
}

#[test]
fn a_lower_budget_never_raises_a_derived_value() {
    // Per shape: the unconfigured budget also picks the shape, and a shape
    // change legitimately moves the connection count (a smaller body holds
    // more slots), so comparing across shapes would test the wrong thing.
    for workload in Workload::ALL {
        let mut previous: Option<Limits> = None;
        for budget in [2 * GIB, GIB, 512 * MIB, 256 * MIB, 128 * MIB, 64 * MIB] {
            let limits = derive_for(budget, Some(workload), Settings::default()).limits;
            if let Some(previous) = previous {
                assert!(
                    limits.max_connections <= previous.max_connections,
                    "{} at {budget}",
                    workload.as_str()
                );
                assert!(limits.max_body <= previous.max_body);
                assert!(limits.ws_inflight_bytes <= previous.ws_inflight_bytes);
                assert!(limits.pending_queue <= previous.pending_queue);
            }
            previous = Some(limits);
        }
    }
}

#[test]
fn the_notes_are_readable() {
    let note = Override::new(
        "max_body_bytes",
        1024,
        8192,
        OverrideReason::AboveUpperBound,
    );

    assert_eq!(
        note.to_string(),
        "max_body_bytes: 1024 -> 8192 (above-upper-bound)"
    );
    assert_eq!(note.reason.as_str(), "above-upper-bound");
}

#[test]
fn the_report_carries_the_four_status_fields_and_the_notes() {
    let settings = Settings {
        max_body_bytes: Some(GIB),
        ..Settings::default()
    };
    let derived = derive_for(128 * MIB, Some(Workload::Tiny), settings);
    let json = derived.report.to_json();

    assert_eq!(json["budget_quantized"], 128 * MIB);
    assert_eq!(json["budget_source"], "configured");
    assert_eq!(json["build_cap"], BUDGET_CAP);
    assert_eq!(json["workload"], "tiny");
    assert_eq!(json["workload_source"], "configured");
    assert_eq!(json["notes"][0]["key"], "max_body_bytes");
    assert_eq!(json["notes"][0]["reason"], "above-upper-bound");
    assert!(json["worst_case"].as_u64().unwrap() <= 128 * MIB);

    let lines = derived.report.lines();
    assert!(lines
        .iter()
        .any(|line| line.contains("workload: tiny (configured)")));
    assert!(lines.iter().any(|line| line.contains("worst case")));
}

#[test]
fn a_derived_workload_is_labelled_as_derived() {
    // 2 GiB 预算按档位阈值落在 server：容量模式的自动推导只有 interactive
    // （ADR-0066 §3），不再按预算大小猜长流还是交互。
    let derived = derive_for(2 * GIB, None, Settings::default());
    assert!(
        derived.report.budget.quantized >= 2 * GIB,
        "the budget must still reach the server threshold"
    );
    assert_eq!(derived.report.workload, Workload::Interactive);
    assert_eq!(derived.report.workload_source, WorkloadSource::Derived);
    assert_eq!(
        derived.report.budget.source,
        crate::platform::resources::BudgetSource::Configured
    );
}

#[test]
fn the_worst_case_is_what_the_report_says_it_is() {
    let derived = at_reference(Workload::Interactive);

    assert_eq!(derived.report.worst_case, derived.limits.worst_case_bytes());
    // Adding a connection cannot lower the worst case.
    let mut raised = derived.limits.clone();
    raised.max_connections += 1;
    assert!(raised.worst_case_bytes() > derived.limits.worst_case_bytes());
}

#[test]
fn the_thread_term_counts_the_loops_not_the_connections() {
    // Both hosts run the poll loop: a connection is a wait-set entry, so the
    // thread term must not grow with `max_connections`.
    let limits = at_reference(Workload::Interactive).limits;

    assert_eq!(limits.threads(), LOOP_THREADS + limits.blocking_threads);
    let mut more = limits.clone();
    more.max_connections += 64;
    assert_eq!(more.threads(), limits.threads());
}

/// 部署档上限是 journal 预算的最后一层：写大了被夹回去，并在报告里留一行
/// `profile-cap`，operator 能看出「我写的值为什么变小了」（#727）。
#[test]
fn the_deployment_profile_clamps_flow_budgets_and_reports_each_rewrite() {
    use crate::platform::profile::DeploymentProfile;

    let settings = Settings {
        mem_budget_bytes: Some(128 * MIB),
        flow_journal_max_events: Some(1_000_000),
        flow_journal_max_bytes: Some(0),
        ..Settings::default()
    };
    let derived = derive_with(&settings, &ResourceProfile::default());

    assert_eq!(derived.deployment.profile, DeploymentProfile::Edge);
    assert_eq!(derived.deployment.caps.journal_max_events, 5_000);
    assert_eq!(derived.flow.journal.max_events, 5_000);
    assert_eq!(derived.flow.journal.max_bytes, MIB);

    let clips: Vec<_> = derived
        .report
        .notes
        .iter()
        .filter(|note| note.reason == OverrideReason::ProfileCap)
        .collect();
    assert_eq!(clips.len(), 2, "two rewrites: {clips:?}");
    assert!(clips
        .iter()
        .any(|note| note.key == "flow_journal_max_events"
            && note.configured == 1_000_000
            && note.effective == 5_000));
    assert!(clips
        .iter()
        .any(|note| note.key == "flow_journal_max_bytes" && note.effective == MIB));
}

/// 显式指定的档位优先于内存预算推导；预算只缩放档位表。
#[test]
fn an_explicit_profile_beats_the_budget_derivation() {
    use crate::platform::profile::DeploymentProfile;

    let settings = Settings {
        mem_budget_bytes: Some(4 * GIB),
        profile: Some(DeploymentProfile::Server),
        ..Settings::default()
    };
    let derived = derive_with(&settings, &ResourceProfile::default());

    assert_eq!(derived.deployment.profile, DeploymentProfile::Server);
    assert_eq!(derived.deployment.caps.max_nodes, 128);
    assert!(!derived
        .report
        .notes
        .iter()
        .any(|note| note.reason == OverrideReason::ProfileCap));
}
