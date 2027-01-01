use crate::flow::work::{AttemptOutcome, RequestGroupSpec, RequestKind};
use crate::kernel::failure::ProblemError;

/// Worker finish 的 RequestGroup 形状约束：只有 needs_input 可以携带，且只开放
/// question / approval；gate / recovery 留给后续 flow 侧专用命令。
pub(super) fn validate_finish_group(
    status: AttemptOutcome,
    group: Option<&RequestGroupSpec>,
) -> Result<(), ProblemError> {
    match (status, group) {
        (AttemptOutcome::NeedsInput, Some(group)) => {
            if !matches!(group.kind, RequestKind::Question | RequestKind::Approval)
                || group.requests.iter().any(|request| {
                    !matches!(request.kind, RequestKind::Question | RequestKind::Approval)
                })
            {
                return Err(super::invalid(
                    "worker needs_input only supports question/approval request groups",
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
