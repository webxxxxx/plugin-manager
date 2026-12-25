//! 调用作业（call job）的领域类型（ADR-0070）。
//!
//! 宿主内核把一次能力调用统一表示为一个作业：带 id、owner、状态、等待预算、
//! 执行预算、取消、结果或失败。这里只放不依赖进程/文件/时钟的纯值；作业表的
//! 运行时与持久化在 daemon 的 `jobs` 模块里。

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::failure::{Failure, Retry};

/// 作业状态机。终态一旦到达就不再改变；迟到的载体结果丢弃。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl JobState {
    /// 从稳定的 snake_case 名字反查状态（serde 的线格式是唯一来源）。
    pub fn parse(name: &str) -> Option<JobState> {
        serde_json::from_value(serde_json::Value::String(name.to_string())).ok()
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, JobState::Running)
    }
}

/// 作业所有权（ADR-0070 §3、ADR-0072）：插件、flow run、插件页面作用域或管理面操作者。
///
/// 持久化时用 [`JobOwner::key`] 的稳定字符串（`plugin:<id>` / `flow:<run>` /
/// `ui:<scope>` / `operator`），跨重启还能按同一个 owner 做隔离与容量计数。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum JobOwner {
    Plugin(String),
    Flow(String),
    /// 插件页面（`/plugin-ui/{id}/{token}/rpc`）提交的作业；`scope` 是页面 token
    /// 绑定的作用域：普通插件 id 或复合应用的 `<app>:<dep>`。
    Ui(String),
    Operator,
}

impl JobOwner {
    pub fn key(&self) -> String {
        match self {
            JobOwner::Plugin(id) => format!("plugin:{id}"),
            JobOwner::Flow(run) => format!("flow:{run}"),
            JobOwner::Ui(scope) => format!("ui:{scope}"),
            JobOwner::Operator => "operator".to_string(),
        }
    }

    pub fn parse(text: &str) -> Option<JobOwner> {
        if text == "operator" {
            return Some(JobOwner::Operator);
        }
        if let Some(id) = text.strip_prefix("plugin:") {
            if !id.is_empty() {
                return Some(JobOwner::Plugin(id.to_string()));
            }
        }
        if let Some(run) = text.strip_prefix("flow:") {
            if !run.is_empty() {
                return Some(JobOwner::Flow(run.to_string()));
            }
        }
        if let Some(scope) = text.strip_prefix("ui:") {
            if !scope.is_empty() {
                return Some(JobOwner::Ui(scope.to_string()));
            }
        }
        None
    }

    /// 管理面操作者能看到并操作全部作业；插件、插件页面与 flow run 只看到自己的。
    pub fn can_access(&self, owner: &JobOwner) -> bool {
        matches!(self, JobOwner::Operator) || self == owner
    }
}

impl Serialize for JobOwner {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.key())
    }
}

impl<'de> Deserialize<'de> for JobOwner {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let text = String::deserialize(deserializer)?;
        JobOwner::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown job owner {text:?}")))
    }
}

/// 作业失败视图：保留内核的 `{ class, retry, detail }`，不改写成工具错误文本。
///
/// `retry` 沿用内核的三档语义：`"never"` / `"now"` / `{"after_ms": N}`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobFailure {
    pub class: String,
    pub retry: Value,
    pub detail: String,
}

impl JobFailure {
    pub fn from_failure(failure: &Failure) -> JobFailure {
        JobFailure {
            class: failure.class.as_str().to_string(),
            retry: retry_value(failure.retry),
            detail: failure.detail.clone(),
        }
    }
}

/// 重试建议的 JSON 形状；三档都不会丢失。
pub fn retry_value(retry: Retry) -> Value {
    match retry {
        Retry::Never => json!("never"),
        Retry::Now => json!("now"),
        Retry::After(delay) => json!({ "after_ms": delay_ms(delay) }),
    }
}

fn delay_ms(delay: Duration) -> u64 {
    delay.as_millis().min(u128::from(u64::MAX)) as u64
}

/// 作业视图：`job_start` / `job_wait` / `job_get` / `job_cancel` 的返回值，
/// 也是持久化索引中元数据记录的主体（索引不存 `result`，结果按 id 旁挂）。
/// `result` 是能力值（大结果走 `$blob`），失败保留 [`JobFailure`]。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobView {
    pub id: String,
    pub state: JobState,
    pub service: String,
    pub capability: String,
    /// 内部作业标记：带用途说明的作业只对 operator 列表可见，owner 仍可按
    /// id 查询/等待/取消；普通作业不带此字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub owner: JobOwner,
    /// 这次调用的执行预算（毫秒，已按契约 `max_timeout` 夹取）。
    pub timeout_ms: u64,
    pub created_at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<JobFailure>,
}

impl JobView {
    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    pub fn is_internal(&self) -> bool {
        self.purpose.is_some()
    }

    /// 只复制元数据，不复制 `result` 的值；用于列表、索引和结果释放路径。
    pub fn without_result(&self) -> JobView {
        JobView {
            id: self.id.clone(),
            state: self.state,
            service: self.service.clone(),
            capability: self.capability.clone(),
            purpose: self.purpose.clone(),
            owner: self.owner.clone(),
            timeout_ms: self.timeout_ms,
            created_at_ms: self.created_at_ms,
            started_at_ms: self.started_at_ms,
            finished_at_ms: self.finished_at_ms,
            result: None,
            failure: self.failure.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::failure::{Class, Failure};

    #[test]
    fn states_round_trip_through_their_stable_names() {
        for (state, name) in [
            (JobState::Running, "running"),
            (JobState::Completed, "completed"),
            (JobState::Failed, "failed"),
            (JobState::Cancelled, "cancelled"),
            (JobState::Interrupted, "interrupted"),
        ] {
            assert_eq!(JobState::parse(name), Some(state));
            assert_eq!(serde_json::to_value(state).expect("json"), json!(name));
        }
        assert_eq!(JobState::parse("stopping"), None);
        assert!(!JobState::Running.is_terminal());
        for state in [
            JobState::Completed,
            JobState::Failed,
            JobState::Cancelled,
            JobState::Interrupted,
        ] {
            assert!(state.is_terminal());
        }
    }

    #[test]
    fn owners_round_trip_and_gate_visibility() {
        let plugin = JobOwner::Plugin("demo".into());
        let flow = JobOwner::Flow("run-1-1".into());
        let ui = JobOwner::Ui("demo".into());
        let operator = JobOwner::Operator;
        for owner in [&plugin, &flow, &ui, &operator] {
            assert_eq!(JobOwner::parse(&owner.key()), Some(owner.clone()));
        }
        assert_eq!(JobOwner::parse("plugin:"), None);
        assert_eq!(JobOwner::parse("flow:"), None);
        assert_eq!(JobOwner::parse("ui:"), None);
        assert_eq!(JobOwner::parse("nobody"), None);
        assert!(operator.can_access(&plugin));
        assert!(operator.can_access(&flow));
        assert!(operator.can_access(&ui));
        assert!(plugin.can_access(&plugin));
        assert!(ui.can_access(&ui));
        assert!(!ui.can_access(&plugin));
        assert!(!plugin.can_access(&ui));
        assert!(!plugin.can_access(&flow));
        assert!(!flow.can_access(&plugin));
        assert!(!flow.can_access(&operator));
    }

    #[test]
    fn a_job_view_serializes_the_internal_purpose_only_when_present() {
        let view = JobView {
            id: "job-1".into(),
            state: JobState::Running,
            service: "mcp".into(),
            capability: "tools".into(),
            purpose: Some("prefetch".into()),
            owner: JobOwner::Plugin("agent".into()),
            timeout_ms: 30_000,
            created_at_ms: 1,
            started_at_ms: Some(1),
            finished_at_ms: None,
            result: None,
            failure: None,
        };
        assert!(view.is_internal());
        let value = serde_json::to_value(&view).expect("json");
        assert_eq!(value["purpose"], "prefetch");
        let round_trip: JobView = serde_json::from_value(value).expect("round trip");
        assert_eq!(round_trip.purpose.as_deref(), Some("prefetch"));

        let ordinary = JobView {
            purpose: None,
            ..view
        };
        assert!(!ordinary.is_internal());
        let value = serde_json::to_value(&ordinary).expect("json");
        assert!(value.get("purpose").is_none(), "{value}");
    }

    #[test]
    fn a_summary_view_keeps_metadata_without_the_result() {
        let view = JobView {
            id: "job-1".into(),
            state: JobState::Completed,
            service: "mcp".into(),
            capability: "tools".into(),
            purpose: None,
            owner: JobOwner::Plugin("agent".into()),
            timeout_ms: 30_000,
            created_at_ms: 1,
            started_at_ms: Some(1),
            finished_at_ms: Some(2),
            result: Some(json!({"tools": [1, 2, 3]})),
            failure: None,
        };
        let summary = view.without_result();
        assert!(summary.result.is_none());
        assert_eq!(summary.id, view.id);
        assert_eq!(summary.state, view.state);
        assert_eq!(summary.owner, view.owner);
        assert_eq!(summary.finished_at_ms, view.finished_at_ms);
    }

    #[test]
    fn a_failure_keeps_class_retry_and_detail() {
        let failure = Failure::new(
            Class::Busy,
            Retry::After(Duration::from_millis(100)),
            "too many in-flight calls",
        );
        let view = JobFailure::from_failure(&failure);
        assert_eq!(view.class, "busy");
        assert_eq!(view.detail, "too many in-flight calls");
        assert_eq!(view.retry, json!({"after_ms": 100}));

        let never =
            JobFailure::from_failure(&Failure::new(Class::Cancelled, Retry::Never, "cancelled"));
        assert_eq!(never.retry, json!("never"));
        assert_eq!(retry_value(Retry::Now), json!("now"));
    }
}
