//! Builtin capability settings. The `file` / `script` services do not depend on
//! the `flow` feature, so their keys sit in the always-visible security group
//! and the console offers them in every build that can call a service.

use super::{ConfKey, Group, Kind};

pub(super) const BUILTIN_KEYS: &[ConfKey] = &[
    ConfKey {
        key: "file_roots",
        label: "file 能力根目录",
        group: Group::Security,
        kind: Kind::Path,
        default: "调用方数据目录 + <data>/temp + 本项追加",
        doc: "内置 file 能力的附加根目录，逗号或分号分隔的绝对路径。默认按调用方给：流用 <data>/flows/<flowId>/data；插件用 <data>/plugins/<pluginId>/data（反向调用尚未开放）；全局默认 <data>/temp；外部调用用 <data>/temp 加本项。",
        recommend: "只加流程需要的额外目录；调用方数据目录首次调用时自动创建。",
        editable_in_console: true,
        needs_restart: true,
    },
    ConfKey {
        key: "script_allow",
        label: "script 程序白名单",
        group: Group::Security,
        kind: Kind::Path,
        default: "调用方数据目录 + <data>/temp + 本项追加",
        doc: "内置 script 能力允许执行的附加程序或目录，逗号或分号分隔的绝对路径；目录下的程序都可执行。默认按调用方给：流用 <data>/flows/<flowId>/data；插件用 <data>/plugins/<pluginId>/data（反向调用尚未开放）；全局默认 <data>/temp；外部调用用 <data>/temp 加本项。",
        recommend: "优先指向具体程序或专用脚本目录；调用方数据目录里的程序默认可执行。",
        editable_in_console: true,
        needs_restart: true,
    },
];
