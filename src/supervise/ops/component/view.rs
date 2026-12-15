//! 组件运行时的控制台投影：状态聚合、实例行与日志清理。

use super::Supervisor;
use crate::kernel::projection::{anchored_secs, anchored_secs_opt, Live, Status};
use crate::kernel::registry::{Service, State};
use crate::platform::clock::Now;
use serde_json::Value;

impl Supervisor {
    /// 应用服务状态：把各组件实例的状态/退出/失败合到应用条目。
    pub(crate) fn component_app_status(&self, service: &Service, now: Now) -> Status {
        let ids: Vec<String> = self
            .components
            .app_instances
            .get(&service.id)
            .cloned()
            .unwrap_or_default();
        let errors = self
            .components
            .errors
            .get(&service.id)
            .cloned()
            .unwrap_or_default();
        let mut lives: Vec<Live> = Vec::new();
        let mut tool_only = false;
        for id in &ids {
            let Some(meta) = self.components.instances.get(id) else {
                continue;
            };
            if meta.service.is_tool_only() {
                tool_only = true;
                continue;
            }
            if let Some(slot) = self.slots.get(id) {
                lives.push(slot.machine.live());
            }
        }
        let state = if !errors.is_empty() || lives.iter().any(|live| live.state == State::Failed) {
            State::Failed
        } else if lives.iter().any(|live| live.state == State::Backoff) {
            State::Backoff
        } else if lives.iter().any(|live| live.state == State::Starting) {
            State::Starting
        } else if lives.iter().any(|live| live.state == State::Stopping) {
            State::Stopping
        } else if lives.iter().any(|live| live.state == State::Stopped) {
            State::Stopped
        } else if !lives.is_empty() || tool_only {
            State::Running
        } else {
            State::Stopped
        };
        let mut status = Status::of(service);
        status.summary.state = state;
        status.summary.pid = lives.iter().find_map(|live| live.pid);
        status.summary.since = lives
            .iter()
            .map(|live| live.since_ms)
            .filter(|since| *since != 0)
            .min()
            .and_then(|since| anchored_secs(now, since));
        status.details.ready_since = lives
            .iter()
            .filter_map(|live| live.ready_since_ms)
            .max()
            .and_then(|ready| anchored_secs_opt(now, Some(ready)));
        status.details.next_at = lives
            .iter()
            .filter_map(|live| live.next_at_ms)
            .min()
            .and_then(|at| anchored_secs_opt(now, Some(at)));
        status.details.failures =
            lives.iter().map(|live| live.failures).sum::<u32>() + errors.len() as u32;
        status.details.last_exit = lives.iter().rev().find_map(|live| live.last_exit);
        status.details.restart = Some(service.restart.as_str().into());
        status.details.unkillable = lives.iter().any(|live| live.unkillable);
        if !errors.is_empty() {
            let messages: Vec<String> = errors
                .iter()
                .map(|(dep, reason)| format!("{}: {}", dep, reason))
                .collect();
            status.details.probe = Some(messages.join("; "));
        }
        status
    }

    /// 组件实例状态行（给控制台手风琴 / 应用组件 API 用）。
    pub(crate) fn component_rows(&self, app_id: &str, now: Now) -> Vec<Value> {
        let Some(app) = self.components.catalog.apps.get(app_id) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        for binding in &app.bindings {
            let Some(slot_id) = self
                .components
                .bindings
                .get(&(app_id.to_string(), binding.dep_id.clone()))
            else {
                continue;
            };
            let Some(meta) = self.components.instances.get(slot_id) else {
                continue;
            };
            let status = if meta.service.is_tool_only() {
                let mut status = Status::of(&meta.service);
                status.summary.state = State::Running;
                status
            } else if let Some(slot) = self.slots.get(slot_id) {
                Status::live(&meta.service, &slot.machine.live(), now)
            } else {
                Status::of(&meta.service)
            };
            rows.push(serde_json::json!({
                "dep": binding.dep_id,
                "id": meta.identity.id,
                "version": meta.identity.version,
                "platform": meta.identity.platform,
                "sha256": meta.identity.sha256,
                "instanceId": slot_id,
                "configFingerprint": meta.config_fingerprint,
                "configPath": meta.config_path.to_string_lossy(),
                "hasUI": binding.install.manifest.ui.as_ref().is_some_and(|ui| ui.kind == "web" || ui.kind == "gui"),
                "state": status.summary.state.as_str(),
                "pid": status.summary.pid,
                "failures": status.details.failures,
                "lastExit": status.details.last_exit,
            }));
        }
        for (dep, reason) in &app.errors {
            rows.push(serde_json::json!({
                "dep": dep,
                "state": "failed",
                "error": reason,
            }));
        }
        rows
    }

    /// 清理一个应用（及其组件实例）的日志；组件实例日志按实例 id 落盘。
    pub(crate) fn clear_component_logs(&mut self, app_id: &str) -> std::io::Result<usize> {
        let ids: Vec<String> = self
            .components
            .app_instances
            .get(app_id)
            .cloned()
            .unwrap_or_default();
        let mut removed = 0;
        for id in ids {
            if let Some(slot) = self.slots.get_mut(&id) {
                removed += slot.clear_logs()?;
            } else {
                removed += crate::platform::log::remove_log_files(
                    &self.config.paths.logs_dir,
                    &id,
                    self.config.limits.log_rotations,
                )?;
            }
            removed += crate::platform::log::remove_log_files(
                &self.config.paths.logs_dir,
                &format!("{}-hooks", id),
                self.config.limits.log_rotations,
            )?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn is_component_app_matches_only_the_component_tag() {
        use crate::supervise::ops::component::is_component_app;
        let mut service = crate::kernel::fixtures::test_service();
        assert!(!is_component_app(&service));
        service.impl_ref = Some(crate::kernel::contract::ImplRef {
            tag: "component".into(),
            binding: serde_json::json!({"app": "demo"}),
        });
        assert!(is_component_app(&service));
    }
}
