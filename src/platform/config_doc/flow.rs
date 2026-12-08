//! v4 运行时的配置行（P4，#726）。
//!
//! v1 的队列、每流并发、run 记录保留、求值预算、重试、target 并发与缓存键
//! 随 v1 执行器删除；这里只文档化 v4 `FlowRuntime` 读取的五个键。

use super::{ConfKey, Group, Kind};

pub(super) const FLOW_KEYS: &[ConfKey] = &[
    ConfKey {
        key: "flow_max_runs",
        label: "编排并发根 run",
        group: Group::Flow,
        kind: Kind::Count,
        default: "4（1..64）",
        doc: "同时推进的根 run 数硬顶；子流产生的子 run 不计入。",
        recommend: "默认 4；小设备降到 1-2，跑批机器再上调。",
        editable_in_console: true,
        needs_restart: true,
    },
    ConfKey {
        key: "flow_journal_fsync",
        label: "journal 落盘时机",
        group: Group::Flow,
        kind: Kind::Enum,
        default: "tick",
        doc: "强制事件（run.queued、step.dispatched/completed、run.finished 等）何时 fsync：event 每条立即落盘，tick 同一 tick 一次 commit（commit 仍在 invoke/ack 之前）。",
        recommend: "默认 tick；排查崩溃窗口或 tiny 档再改 event，写入次数会明显增加。",
        editable_in_console: true,
        needs_restart: true,
    },
    ConfKey {
        key: "flow_journal_max_events",
        label: "journal 事件上限",
        group: Group::Flow,
        kind: Kind::Count,
        default: "50000（0..10000000；0 = 不限）",
        doc: "单 run 保留段的事件数上限；到上限后按 flow_journal_on_exceed 处理。",
        recommend: "默认 50000；1000 项 loop 约 4k 事件，按单 run 规模调。",
        editable_in_console: true,
        needs_restart: true,
    },
    ConfKey {
        key: "flow_journal_max_bytes",
        label: "journal 字节上限",
        group: Group::Flow,
        kind: Kind::Bytes,
        default: "67108864（0..1073741824；0 = 不限；不含 blob）",
        doc: "单 run 保留段的字节上限；只算 journal segments，不算内容寻址 blob。两个阈值先到先触发。",
        recommend: "默认 64 MiB；存储紧张时先降这个而不是关 journal。",
        editable_in_console: true,
        needs_restart: true,
    },
    ConfKey {
        key: "flow_journal_on_exceed",
        label: "journal 超限动作",
        group: Group::Flow,
        kind: Kind::Enum,
        default: "pause",
        doc: "超过 journal 上限时：pause 停在下一个安全边界等处理，compact 写 snapshot/切段/删旧段，fail 终态失败并保留现场。",
        recommend: "默认 pause；确认审计可截断的 flow 再改 compact。",
        editable_in_console: true,
        needs_restart: true,
    },
];
