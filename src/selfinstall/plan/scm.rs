//! Windows SCM: service registration, its DACL, and the uninstall ops (#457).

use super::{conf_arg, run_allowing, Layout, Op};

pub(crate) const SCM_NAME: &str = "svcd";

pub(crate) const SCM_DISPLAY_NAME: &str = "svcd";

/// The local group that shares the control channel's read endpoint. The channel
/// authorizes by endpoint ACL, so the group has to exist before the service
/// starts.
pub(crate) const SCM_GROUP: &str = "svcd";

/// The service DACL. SYSTEM and Administrators keep full control; service
/// logon accounts stay query-only; interactive users may also start and stop
/// the daemon, matching the control channel's User tier (#457).
const SCM_SD: &str = "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWLOCRRC;;;IU)(A;;RPWP;;;IU)(A;;CCLCSWLOCRRC;;;SU)";

pub(crate) fn scm_install(layout: &Layout) -> Vec<Op> {
    let bin_path = format!(
        "\"{}\" run --foreground{}",
        layout.program.display(),
        conf_arg(layout)
    );
    vec![
        // The read endpoint is shared with this group, so it must exist before
        // the daemon binds. `net.exe` exits 2 for every failure; 1379
        // (ERROR_ALIAS_EXISTS) only appears in the message, so a reinstall
        // cannot key off the exit code alone. Tolerate exit 2 here and prove
        // the group below: a real failure (access denied, no SAM) still fails
        // the verify step and aborts before the service is created.
        Op::Run {
            argv: vec![
                "net".into(),
                "localgroup".into(),
                SCM_GROUP.into(),
                "/add".into(),
            ],
            allow_codes: Some(vec![0, 2]),
        },
        Op::Run {
            argv: vec!["net".into(), "localgroup".into(), SCM_GROUP.into()],
            allow_codes: Some(vec![0]),
        },
        Op::Run {
            argv: vec![
                "sc".into(),
                "create".into(),
                SCM_NAME.into(),
                "binPath=".into(),
                bin_path.clone(),
                "start=".into(),
                "auto".into(),
                "DisplayName=".into(),
                SCM_DISPLAY_NAME.into(),
            ],
            // 1073: ERROR_SERVICE_EXISTS — a reinstall converges with `sc config`.
            allow_codes: Some(vec![0, 1073]),
        },
        Op::Run {
            argv: vec![
                "sc".into(),
                "description".into(),
                SCM_NAME.into(),
                SCM_DISPLAY_NAME.into(),
            ],
            allow_codes: Some(vec![0]),
        },
        Op::Run {
            argv: vec![
                "sc".into(),
                "failure".into(),
                SCM_NAME.into(),
                "reset=".into(),
                "86400".into(),
                "actions=".into(),
                "restart/5000/restart/10000/restart/30000".into(),
            ],
            allow_codes: Some(vec![0]),
        },
        // Let an ordinary user start and stop the daemon (#457); the
        // control-channel User tier already allows the same lifecycle.
        Op::Run {
            argv: vec!["sc".into(), "sdset".into(), SCM_NAME.into(), SCM_SD.into()],
            allow_codes: Some(vec![0]),
        },
        // An install over a running daemon must replace the process, not just
        // the file: the old process keeps the old pipe ACL and code (#457).
        // 1051: not started, 1060: no such service, 1062: not active.
        run_allowing(&["sc", "stop", SCM_NAME], &[0, 1051, 1060, 1062]),
        Op::Run {
            argv: vec![
                "sc".into(),
                "config".into(),
                SCM_NAME.into(),
                "binPath=".into(),
                bin_path,
                "start=".into(),
                "auto".into(),
            ],
            allow_codes: Some(vec![0]),
        },
        // 1056: ERROR_SERVICE_ALREADY_RUNNING.
        run_allowing(&["sc", "start", SCM_NAME], &[0, 1056]),
    ]
}

/// Stop the service without removing it (#899).
///
/// `sc stop` only posts the STOP control and returns; the caller waits for the
/// process itself. Deleting the registration here is what turned a swap that
/// failed one second later into a host with no service at all.
pub(crate) fn scm_stop() -> Vec<Op> {
    // 1051: not started, 1060: no such service, 1062: not active.
    vec![run_allowing(
        &["sc", "stop", SCM_NAME],
        &[0, 1051, 1060, 1062],
    )]
}

pub(crate) fn scm_uninstall() -> Vec<Op> {
    vec![
        // 1051: not started, 1060: no such service, 1062: not active.
        run_allowing(&["sc", "stop", SCM_NAME], &[0, 1051, 1060, 1062]),
        // 1060: no such service, 1072: marked for deletion.
        run_allowing(&["sc", "delete", SCM_NAME], &[0, 1060, 1072]),
    ]
}
