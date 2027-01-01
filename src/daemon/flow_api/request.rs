//! Request 控制方法到 FlowRuntime 的参数投影；scoping 与校验由 runtime 负责。

use serde_json::{json, Map, Value};

use crate::face::flow_control::FlowCommand;
use crate::flow::policy::{Clock, SystemClock};
use crate::kernel::failure::ProblemError;

use super::super::permissions::Principal;
use super::super::Daemon;

pub(super) fn command(
    daemon: &mut Daemon,
    principal: &Principal,
    command: FlowCommand,
) -> Result<Value, ProblemError> {
    let (method, params) = match command {
        FlowCommand::RequestsList {
            run,
            flow,
            kind,
            provider,
            status,
            deadline,
            work_unit_id,
            cursor,
            limit,
        } => {
            let mut params = Map::new();
            for (key, value) in [
                ("run", run.map(Value::String)),
                ("flow", flow.map(Value::String)),
                ("kind", kind.map(Value::String)),
                ("provider", provider.map(Value::String)),
                ("status", status.map(Value::String)),
                ("deadline", deadline),
                ("work_unit_id", work_unit_id.map(Value::String)),
                ("cursor", cursor.map(Value::String)),
            ] {
                if let Some(value) = value {
                    params.insert(key.to_string(), value);
                }
            }
            if let Some(limit) = limit {
                params.insert("limit".to_string(), json!(limit));
            }
            ("requests.list", params)
        }
        FlowCommand::RequestGet { id, run } => {
            let mut params = Map::new();
            params.insert("id".to_string(), json!(id));
            if let Some(run) = run {
                params.insert("run".to_string(), json!(run));
            }
            ("requests.get", params)
        }
        FlowCommand::RequestAnswer {
            run,
            group_id,
            request_id,
            submission_id,
            answers,
        } => {
            let mut params = Map::new();
            if let Some(run) = run {
                params.insert("run".to_string(), json!(run));
            }
            if let Some(group_id) = group_id {
                params.insert("group_id".to_string(), json!(group_id));
            }
            if let Some(request_id) = request_id {
                params.insert("request_id".to_string(), json!(request_id));
            }
            params.insert("submission_id".to_string(), json!(submission_id));
            params.insert("answers".to_string(), answers);
            ("requests.answer", params)
        }
        _ => unreachable!("request::command only receives request commands"),
    };
    daemon.flow.request_command(
        principal,
        method,
        &Value::Object(params),
        SystemClock.now_ms(),
    )
}
