use crate::flow::work::{AttemptOutcome, RequestGroupSpec, RequestKind};
use crate::kernel::failure::ProblemError;

/// Worker finish 的 RequestGroup 形状约束：只有 needs_input 可以携带，且只开放
/// question / approval / gate；recovery 留给 flow 侧专用命令。
pub(super) fn validate_finish_group(
    status: AttemptOutcome,
    group: Option<&RequestGroupSpec>,
) -> Result<(), ProblemError> {
    match (status, group) {
        (AttemptOutcome::NeedsInput, Some(group)) => {
            let allowed = |kind: RequestKind| {
                matches!(
                    kind,
                    RequestKind::Question | RequestKind::Approval | RequestKind::Gate
                )
            };
            if !allowed(group.kind) || group.requests.iter().any(|request| !allowed(request.kind)) {
                return Err(super::invalid(
                    "worker needs_input only supports question/approval/gate request groups",
                ));
            }
            Ok(())
        }
        (AttemptOutcome::NeedsInput, None) => {
            Err(super::invalid("needs_input requires request_group"))
        }
        (_, Some(_)) => Err(super::invalid(
            "request_group is only allowed with needs_input",
        )),
        _ => Ok(()),
    }
}
