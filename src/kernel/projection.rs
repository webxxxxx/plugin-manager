//! 值投影：面中立的值形状（ADR-0025）。
//!
//! 一个服务对外可见的状态由两半组成：定义（[`crate::kernel::registry::Service`]）
//! 与运行面（[`Live`]）。这里只做纯变换——不碰进程、socket、文件，也不认识任何
//! 协议；各对外面把这份值渲染成自己的报文（见 ADR-0025）。
//!
//! 运行面的三个时刻保持监督侧的**单调毫秒**，由 [`Status::live`] 用 [`Now`]
//! 锚定成 epoch 秒：跨层边界只传值，不传时钟。

use serde::{Deserialize, Serialize};

use crate::kernel::registry::{Kind, Restart, Service, State};
use crate::platform::clock::Now;

/// 一个服务此刻由监督决定的运行事实。
///
/// 只收状态投影真正读到的字段；`Machine` 的 `remain_after_exit` /
/// `fail_after_stop` / `degraded` 不进——今天没有任何对外面读到它们。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Live {
    pub state: State,
    pub pid: Option<u32>,
    pub failures: u32,
    /// 单调毫秒。
    pub since_ms: u64,
    /// 单调毫秒。
    pub ready_since_ms: Option<u64>,
    /// 单调毫秒。
    pub next_at_ms: Option<u64>,
    pub last_exit: Option<i32>,
    pub unkillable: bool,
    pub restart: Restart,
}

/// The fixed `svc status` payload. `svc list` and the text output are both
/// projections of this shape; the control channel, HTTP face and MCP face all
/// consume the same JSON.
///
/// `since`, `ready_since` and `next_at` are Unix epoch seconds; `last_exit` is
/// the last recorded exit code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub summary: Summary,
    pub details: Details,
}

/// 旧状态文件没有 `category` 时的读回值：与"未声明"同一口径（#513）。
fn default_category() -> String {
    crate::kernel::category::OTHER.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub kind: Kind,
    pub state: State,
    pub enabled: bool,
    pub pid: Option<u32>,
    pub since: Option<u64>,
    pub version: String,
    /// Plugin display name (`name`); absent for core services. Display only —
    /// every lookup and path keys off `id`.
    #[serde(
        rename = "displayName",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<String>,
    /// 展示分类（#513）：作者声明的值，内置能力 `builtin`，其余 `other`。
    /// 永远有值；旧状态文件没有这个字段时读成 `other`。
    #[serde(default = "default_category")]
    pub category: String,
    /// Where a plugin is installed (`<root>/<id>`); absent for core services.
    #[serde(
        rename = "installDir",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub install_dir: Option<String>,
    /// 清单声明的执行模式，规范顺序 `service` / `tool`；没有 `exec` 的项为空。
    ///
    /// 这是 flow/CLI 在调用前判断“这个包是否支持 tool 模式”的第一个事实：
    /// `["tool"]` 是纯工具型，`["service","tool"]` 是双模式。具体哪些能力能
    /// 走一次性 hook 看 [`Self::tool_capabilities`]。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<String>,
    /// 可作为一次性 hook 调用的能力名；工具型包的默认 hook 也在这里。
    ///
    /// 双模式包停着时，只有这些能力能被 flow/MCP 以普通名字调用；没有列出的
    /// `doc_*` 等能力仍只走服务通道。`tool_only` 的包通常等于能力全集。
    #[serde(
        rename = "toolCapabilities",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub tool_capabilities: Vec<String>,
    /// The device ids this package is restricted to (`compat.devices` in the
    /// manifest); absent when any device of the platform may run it.
    ///
    /// A variant build shares its `id` and its version with the portable
    /// package for the same platform, so a client that reads only `id` cannot
    /// tell which one is installed — it sees one row per artifact instead
    /// (#350).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<String>,
    /// 复合应用包（#955）：应用条目本身没有单一进程，子插件实例在
    /// `details.components` 里按应用配置展示（控制台手风琴）。
    #[serde(
        rename = "isComposite",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub is_composite: bool,
    /// Agent 扩展声明摘要（安装/启动扫描索引）；未声明扩展时省略。
    #[serde(
        rename = "agentExtensions",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_extensions: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Details {
    pub dependencies: Vec<String>,
    pub last_exit: Option<i32>,
    pub next_at: Option<u64>,
    pub ready_since: Option<u64>,
    pub failures: u32,
    pub config: Option<String>,
    /// Crash-restart policy; only a live service carries it.
    pub restart: Option<String>,
    /// `true` only when a forced stop ran out of its kill window.
    pub unkillable: bool,
    /// Supplementary detail from the optional core status action; only
    /// `svc status` probes it, and its exit code never changes the service
    /// state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<String>,
    /// 复合应用包当前配置下的组件条目（状态、版本、配置 tab、UI 入口）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<serde_json::Value>,
}

impl Status {
    /// The on-disk/offline projection of a service definition.
    pub fn of(service: &Service) -> Self {
        let modes = service
            .exec
            .as_ref()
            .map(|exec| exec.modes)
            .unwrap_or_default();
        let mut mode_names = Vec::new();
        if modes.service {
            mode_names.push("service".to_string());
        }
        if modes.tool {
            mode_names.push("tool".to_string());
        }
        let mut tool_capabilities: Vec<String> = service.capability_hooks.keys().cloned().collect();
        tool_capabilities.sort();
        Status {
            summary: Summary {
                id: service.id.clone(),
                kind: service.kind,
                state: service.state,
                enabled: service.enabled,
                pid: service.pid,
                since: service.since,
                version: service.version.clone(),
                display_name: service.display_name.clone(),
                category: service.category_label().to_string(),
                modes: mode_names,
                tool_capabilities,
                install_dir: service.install_dir.clone(),
                devices: service
                    .compat
                    .as_ref()
                    .map(|spec| spec.devices.clone())
                    .unwrap_or_default(),
                is_composite: false,
                agent_extensions: service.agent_extensions.clone(),
            },
            details: Details {
                dependencies: service.deps.clone(),
                last_exit: service.last_exit,
                next_at: service.next_at,
                ready_since: service.ready_since,
                failures: service.failures,
                config: service.config.clone(),
                restart: None,
                unkillable: false,
                probe: None,
                components: Vec::new(),
            },
        }
    }

    /// The live projection of a supervised service. The [`Live`] facet carries
    /// monotonic stamps; the `now` pair anchors them back to epoch seconds.
    pub fn live(service: &Service, live: &Live, now: Now) -> Self {
        let mut status = Status::of(service);
        status.summary.state = live.state;
        status.summary.pid = live.pid;
        status.summary.since = anchored_secs(now, live.since_ms);
        status.details.last_exit = live.last_exit;
        status.details.next_at = anchored_secs_opt(now, live.next_at_ms);
        status.details.ready_since = anchored_secs_opt(now, live.ready_since_ms);
        status.details.failures = live.failures;
        status.details.restart = Some(live.restart.as_str().into());
        status.details.unkillable = live.unkillable;
        status
    }

    /// The in-process `svc` service is always running and never supervised.
    pub fn builtin(service: &Service) -> Self {
        let mut status = Status::of(service);
        status.summary.state = State::Running;
        status.summary.enabled = true;
        status.summary.pid = None;
        status.summary.since = None;
        status.details.restart = Some(service.restart.as_str().into());
        status
    }
}

/// Anchor a monotonic supervisor stamp to epoch seconds; `0` means "never
/// happened", so it stays [`None`] instead of becoming a plausible-looking but
/// wrong epoch second.
///
/// This is the production's only implementation of that conversion. Both
/// consumers call it: [`Status::live`] for the status projection and
/// `daemon::persist_states` for the runtime record. Keeping the guard here is
/// what makes the same fact (`one start`) produce the same `since` in
/// `svc status` and `<data>/run/<id>.json`.
pub(crate) fn anchored_secs(now: Now, ms: u64) -> Option<u64> {
    if ms == 0 {
        return None;
    }
    Some(now.epoch_of(ms))
}

pub(crate) fn anchored_secs_opt(now: Now, ms: Option<u64>) -> Option<u64> {
    ms.and_then(|value| anchored_secs(now, value))
}

/// The inverse of [`anchored_secs`]: epoch seconds back to the supervisor's
/// monotonic timeline.
///
/// A missing value stays missing. A runtime record without `since` means
/// "never happened"; substituting `now` would invent a start that the status
/// projection then reports as a plausible-looking epoch second.
pub(crate) fn anchored_mono_ms(now: Now, epoch: Option<u64>) -> Option<u64> {
    epoch.map(|value| now.mono_of(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::fixtures::test_service;

    #[test]
    fn json_has_the_fixed_summary_and_details_shape() {
        let value = serde_json::to_value(Status::of(&test_service())).expect("serialize");

        assert_eq!(
            value,
            serde_json::json!({
                "summary": {
                    "id": "demo",
                    "kind": "core",
                    "state": "running",
                    "enabled": true,
                    "pid": 42,
                    "since": 1_700_000_000u64,
                    "version": "1.2.3",
                    "category": "other",
                    "modes": ["service"]
                },
                "details": {
                    "dependencies": ["base"],
                    "last_exit": 3,
                    "next_at": null,
                    "ready_since": 1_700_000_002u64,
                    "failures": 0,
                    "config": "/var/lib/svcd/demo/config",
                    "restart": null,
                    "unkillable": false
                }
            })
        );

        let object = value.as_object().expect("object");
        assert_eq!(object.len(), 2);
        assert!(object.contains_key("summary"));
        assert!(object.contains_key("details"));
    }

    /// 调用方在写 flow/决定是否停服务之前，要能从 `svc.status` 直接看出
    /// `modes` 和可走 hook 的能力，不必再去读 manifest。
    #[test]
    fn tool_modes_and_hook_capabilities_are_projected_for_preflight() {
        let mut service = test_service();
        service.exec.as_mut().expect("exec").modes = crate::kernel::registry::Modes {
            service: true,
            tool: true,
            concurrent: true,
        };
        service.capability_hooks.insert(
            "batch".into(),
            crate::kernel::registry::Hook {
                path: "payload/bin/demo".into(),
                args: vec!["batch".into()],
                env: Default::default(),
                timeout_ms: 1_000,
                interpreter: None,
            },
        );

        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert_eq!(
            value["summary"]["modes"],
            serde_json::json!(["service", "tool"])
        );
        assert_eq!(
            value["summary"]["toolCapabilities"],
            serde_json::json!(["batch"])
        );

        // 纯工具型：服务位为 false，hook 能力全列；没有 hook 的能力不出现。
        service.exec.as_mut().expect("exec").modes =
            crate::kernel::registry::Modes::from_declared(&[crate::kernel::registry::Mode::Tool]);
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert_eq!(value["summary"]["modes"], serde_json::json!(["tool"]));
        assert_eq!(
            value["summary"]["toolCapabilities"],
            serde_json::json!(["batch"])
        );
    }

    #[test]
    fn a_display_name_is_projected_only_for_a_plugin_that_has_one() {
        let mut service = test_service();
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert!(!value["summary"]
            .as_object()
            .expect("summary")
            .contains_key("displayName"));

        service.display_name = Some("示例插件".into());
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert_eq!(value["summary"]["displayName"], "示例插件");
        assert_eq!(value["summary"]["id"], "demo");
    }

    /// #513：分类在状态投影里永远有值；旧状态文件缺字段读成 `other`。
    #[test]
    fn a_category_is_always_projected_and_defaults_to_other() {
        let mut service = test_service();
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert_eq!(value["summary"]["category"], crate::kernel::category::OTHER);

        service.category = Some("storage".into());
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert_eq!(value["summary"]["category"], "storage");

        let mut summary = value["summary"].clone();
        summary.as_object_mut().expect("object").remove("category");
        let status: Status = serde_json::from_value(serde_json::json!({
            "summary": summary,
            "details": value["details"].clone(),
        }))
        .expect("an old status file still reads");
        assert_eq!(status.summary.category, crate::kernel::category::OTHER);
    }

    /// A device-locked package keeps its `id` and version, so `devices` is the
    /// only thing that tells a client which artifact is installed (#350).
    #[test]
    fn a_device_locked_package_projects_the_devices_it_accepts() {
        let mut service = test_service();
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert!(!value["summary"]
            .as_object()
            .expect("summary")
            .contains_key("devices"));

        service.compat = Some(crate::platform::compat::CompatSpec {
            devices: vec!["sr6110".into()],
        });
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert_eq!(value["summary"]["devices"], serde_json::json!(["sr6110"]));

        // An empty list is the same fact as a missing key: any device may run it.
        service.compat = Some(crate::platform::compat::CompatSpec::default());
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert!(!value["summary"]
            .as_object()
            .expect("summary")
            .contains_key("devices"));
    }

    #[test]
    fn agent_extensions_are_projected_only_when_present() {
        let mut service = test_service();
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert!(!value["summary"]
            .as_object()
            .expect("summary")
            .contains_key("agentExtensions"));

        service.agent_extensions = Some(serde_json::json!({
            "count": 1,
            "types": ["panel"],
            "permissions": ["context.read"],
            "extensions": [{"id": "board", "qualifiedId": "demo/board", "type": "panel", "permissions": ["context.read"]}]
        }));
        let value = serde_json::to_value(Status::of(&service)).expect("serialize");
        assert_eq!(value["summary"]["agentExtensions"]["count"], 1);
        assert_eq!(
            value["summary"]["agentExtensions"]["extensions"][0]["qualifiedId"],
            "demo/board"
        );
    }

    #[test]
    fn an_installed_plugin_projects_its_install_directory() {
        let mut service = test_service();
        service.kind = Kind::Plugin;
        service.install_dir = Some("/mnt/card/plugins/demo".into());

        let value = serde_json::to_value(Status::of(&service)).expect("serialize");

        assert_eq!(value["summary"]["installDir"], "/mnt/card/plugins/demo");
        assert_eq!(value["summary"]["id"], "demo");
    }

    #[test]
    fn stopped_service_serializes_null_runtime_fields() {
        let mut service = test_service();
        service.state = State::Stopped;
        service.enabled = false;
        service.pid = None;
        service.since = None;
        service.ready_since = None;
        service.last_exit = None;
        service.config = None;

        let value = serde_json::to_value(Status::of(&service)).expect("serialize");

        assert_eq!(value["summary"]["state"], "stopped");
        assert_eq!(value["summary"]["enabled"], false);
        assert!(value["summary"]["pid"].is_null());
        assert!(value["summary"]["since"].is_null());
        assert!(value["details"]["last_exit"].is_null());
        assert!(value["details"]["config"].is_null());
        assert!(value["details"]["restart"].is_null());
        assert_eq!(value["details"]["unkillable"], false);
    }

    fn live() -> Live {
        Live {
            state: State::Backoff,
            pid: None,
            failures: 2,
            since_ms: 1_700_000_000_000,
            ready_since_ms: None,
            next_at_ms: Some(1_700_000_005_000),
            last_exit: Some(1),
            unkillable: true,
            restart: Restart::OnFailure,
        }
    }

    #[test]
    fn live_status_anchors_the_facet_to_epoch_seconds() {
        let status = Status::live(
            &test_service(),
            &live(),
            Now::at(1_700_000_010_000, 1_700_000_010),
        );

        assert_eq!(status.summary.state, State::Backoff);
        assert_eq!(status.summary.pid, None);
        assert_eq!(status.summary.since, Some(1_700_000_000));
        assert_eq!(status.details.next_at, Some(1_700_000_005));
        assert_eq!(status.details.ready_since, None);
        assert_eq!(status.details.failures, 2);
        assert_eq!(status.details.last_exit, Some(1));
        assert_eq!(status.details.restart.as_deref(), Some("on-failure"));
        assert!(status.details.unkillable);
    }

    #[test]
    fn a_never_started_facet_reports_no_since() {
        let mut live = live();
        live.since_ms = 0;

        let status = Status::live(
            &test_service(),
            &live,
            Now::at(1_700_000_010_000, 1_700_000_010),
        );

        assert_eq!(status.summary.since, None);
    }

    #[test]
    fn builtin_is_running_and_never_has_a_pid() {
        let status = Status::builtin(&test_service());

        assert_eq!(status.summary.state, State::Running);
        assert!(status.summary.enabled);
        assert_eq!(status.summary.pid, None);
        assert_eq!(status.summary.since, None);
        assert_eq!(status.details.restart.as_deref(), Some("on-failure"));
    }
}
