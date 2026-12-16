//! 应用自带 flow 的安装/卸载文件事务（#955）。
//!
//! flow store 的路径、校验后的序列化、旁路配置与原子替换都由 flow 域持有；
//! manage 的安装事务只通过这里写入/删除应用 flow，不复制文件规则。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::kernel::failure::{Problem, ProblemError};

use super::config::{self, ConfigError};
use super::store::{self, StoreError};
use super::validate;

#[derive(Debug)]
struct Backup {
    path: PathBuf,
    previous: Option<Vec<u8>>,
}

/// 一次复合应用安装里应用 flow 的备份与待清理项。
#[derive(Debug, Default)]
pub struct AppFlowInstall {
    backups: Vec<Backup>,
    stale: Vec<String>,
}

impl AppFlowInstall {
    /// 写入包内 flow 定义并给新 flow 写默认停用的旁路配置；已有配置保留。
    /// `old_ids` 是这个应用升级前的 flow，允许被同名新定义覆盖。
    pub fn begin(
        dir: &Path,
        flows: &[(String, Value)],
        old_ids: &[String],
    ) -> Result<Self, ProblemError> {
        let mut tx = AppFlowInstall::default();
        let old: BTreeSet<&str> = old_ids.iter().map(String::as_str).collect();
        let prepared = (|| -> Result<(), ProblemError> {
            for (id, value) in flows {
                let path = store::definition_path(dir, id);
                if path.exists() && !old.contains(id.as_str()) {
                    return Err(Problem::Conflict.error(format!(
                        "flow id {id} already exists; choose another flow name in the app"
                    )));
                }
                let doc = validate::parse(value.clone()).map_err(|issues| {
                    Problem::Invalid
                        .error(format!("flow {id}: {}", validate::describe_issues(&issues)))
                })?;
                if doc.id != *id {
                    return Err(Problem::Invalid.error(format!(
                        "flow {id} id changed during validation: {}",
                        doc.id
                    )));
                }
                let bytes = serde_json::to_vec_pretty(&doc).map_err(|error| {
                    Problem::Internal.error(format!("encode flow {id}: {error}"))
                })?;
                let config_path = config::path(dir, id);
                backup(&mut tx.backups, &path)?;
                backup(&mut tx.backups, &config_path)?;
                store::write_atomic(&path, &bytes).map_err(store_error)?;
                if !config_path.exists() {
                    config::set_armed(dir, id, false).map_err(config_error)?;
                }
            }
            let new_ids: BTreeSet<&str> = flows.iter().map(|(id, _)| id.as_str()).collect();
            tx.stale = old_ids
                .iter()
                .filter(|id| !new_ids.contains(id.as_str()))
                .cloned()
                .collect();
            Ok(())
        })();
        match prepared {
            Ok(()) => Ok(tx),
            Err(error) => {
                tx.rollback();
                Err(error)
            }
        }
    }

    /// 应用安装成功：删掉这个应用新版本不再声明的旧 flow（定义与旁路配置）。
    pub fn commit(self, dir: &Path) {
        for id in self.stale {
            if let Err(error) = remove_flow(dir, &id) {
                warn!("flow {id} stale cleanup after install: {}", error.detail());
            }
        }
    }

    /// 应用安装失败：恢复被覆盖的 flow 文件与旁路配置，删掉本次新建的文件。
    pub fn rollback(self) {
        for backup in self.backups.into_iter().rev() {
            match backup.previous {
                Some(bytes) => {
                    if let Err(error) = store::write_atomic(&backup.path, &bytes) {
                        warn!(
                            "app flow rollback: restore {}: {}",
                            backup.path.display(),
                            error
                        );
                    }
                }
                None => {
                    let _ = fs::remove_file(&backup.path);
                }
            }
        }
    }
}

/// 删除一组应用 flow 的定义与旁路配置；不存在的文件不算错误。
pub fn remove_flows(dir: &Path, ids: &[String]) -> Result<(), ProblemError> {
    for id in ids {
        remove_flow(dir, id)?;
    }
    Ok(())
}

fn remove_flow(dir: &Path, id: &str) -> Result<(), ProblemError> {
    for path in [store::definition_path(dir, id), config::path(dir, id)] {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Problem::Internal.error(format!(
                    "remove {}: {}",
                    path.display(),
                    error
                )))
            }
        }
    }
    Ok(())
}

fn backup(backups: &mut Vec<Backup>, path: &Path) -> Result<(), ProblemError> {
    if backups.iter().any(|backup| backup.path == path) {
        return Ok(());
    }
    let previous = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(Problem::Internal.error(format!(
                "read {} before install: {}",
                path.display(),
                error
            )))
        }
    };
    backups.push(Backup {
        path: path.to_path_buf(),
        previous,
    });
    Ok(())
}

fn store_error(error: StoreError) -> ProblemError {
    match error {
        StoreError::InvalidId(id) => Problem::Invalid.error(format!("flow id {id:?} 不合法")),
        StoreError::Io { path, detail } => {
            Problem::Internal.error(format!("{}: {detail}", path.display()))
        }
        other => Problem::Internal.error(other.to_string()),
    }
}

fn config_error(error: ConfigError) -> ProblemError {
    Problem::Internal.error(error.to_string())
}
