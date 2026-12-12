//! flow 的旁路配置：定义旁边的 `<id>.config.json`（ADR-0065 §11）。
//!
//! 定义的保存与「触发器是否启用」是两件不同的事：定义是编辑器写的 artifact，
//! 开关是操作员的本地状态。放在同一个文件里，任何一次保存都会把开关带回默认
//! 值；所以配置单独一个文件，`FlowStore` 的扫描按 id 规则忽略它
//! （`.config` 后缀是保留名，见 [`super::store`]）。
//!
//! 文件不存在 = 启用。读失败（损坏、权限）也按启用处理并在平台日志里写明：
//! 触发器是 daemon 的自主行为，一个读不出来的开关不该静默停掉用户的定时任务；
//! 写走同目录临时文件 + rename，读者要么看到旧文件，要么看到新文件。

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::store::StoreError;
use crate::platform::log::{self, Level};

/// 配置文件的文件名后缀。id 以 [`RESERVED_ID_SUFFIX`] 结尾时与它撞名，所以
/// [`super::store`] 的 id 规则把该后缀列为保留名。
pub const SUFFIX: &str = ".config.json";
/// flow id 的保留后缀：`<id>.config.json` 是旁路配置，定义文件命名必须让开。
pub(super) const RESERVED_ID_SUFFIX: &str = ".config";

/// 一条 flow 的旁路配置。字段默认值就是「启用」，旧文件或空文件都能读。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowConfig {
    /// 触发器是否武装；`false` 时调度器跳过这条 flow，手动起 run 不受影响。
    #[serde(default = "armed_by_default")]
    pub triggers_armed: bool,
}

fn armed_by_default() -> bool {
    true
}

impl Default for FlowConfig {
    fn default() -> FlowConfig {
        FlowConfig {
            triggers_armed: true,
        }
    }
}

/// 写配置失败的原因；HTTP/CLI 按变体投影状态码。
#[derive(Debug)]
pub enum ConfigError {
    /// id 不合法：不能让配置写到 flows 目录之外。
    InvalidId(String),
    /// 读写文件本身失败。
    Io { path: PathBuf, detail: String },
    /// 序列化失败（理论上不可达，仍显式报错而不是写半个文件）。
    Encode { detail: String },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::InvalidId(id) => write!(formatter, "flow id {id:?} 不合法"),
            ConfigError::Io { path, detail } => {
                write!(formatter, "{}: {detail}", path.display())
            }
            ConfigError::Encode { detail } => formatter.write_str(detail),
        }
    }
}

/// `<dir>/<id>.config.json`。id 由调用方先校验。
pub fn path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}{SUFFIX}"))
}

/// 读一条 flow 的配置。文件不存在、读失败或内容损坏都按默认值（启用）处理，
/// 失败路径在平台日志里留一条 warn。
pub fn read(dir: &Path, id: &str) -> FlowConfig {
    if !super::store::valid_id(id) {
        log::record(
            Level::Warn,
            &format!("flow {id:?} 的 id 不合法，触发器开关按启用处理"),
        );
        return FlowConfig::default();
    }
    let path = path(dir, id);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return FlowConfig::default(),
        Err(error) => {
            log::record(
                Level::Warn,
                &format!("flow {id} 的配置读不出来，触发器开关按启用处理：{error}"),
            );
            return FlowConfig::default();
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(config) => config,
        Err(error) => {
            log::record(
                Level::Warn,
                &format!("flow {id} 的配置不是合法 JSON，触发器开关按启用处理：{error}"),
            );
            FlowConfig::default()
        }
    }
}

/// 定义改名时把 `<from>.config.json` 跟着搬过去。没有配置文件是常态（默认
/// 启用），不算失败；目标已有配置时以目标为准，不覆盖。
pub fn rename(dir: &Path, from: &str, to: &str) -> Result<(), ConfigError> {
    if !super::store::valid_id(from) {
        return Err(ConfigError::InvalidId(from.to_string()));
    }
    if !super::store::valid_id(to) {
        return Err(ConfigError::InvalidId(to.to_string()));
    }
    let from = path(dir, from);
    let to = path(dir, to);
    match fs::rename(&from, &to) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(ConfigError::Io {
            path: from,
            detail: error.to_string(),
        }),
    }
}

/// 写一条 flow 的触发器开关。同目录临时文件 + rename：并发读者不会看到半个
/// JSON，写入中途崩溃也只会留下一个临时文件。
pub fn set_armed(dir: &Path, id: &str, armed: bool) -> Result<FlowConfig, ConfigError> {
    if !super::store::valid_id(id) {
        return Err(ConfigError::InvalidId(id.to_string()));
    }
    let config = FlowConfig {
        triggers_armed: armed,
    };
    let bytes = serde_json::to_vec_pretty(&config).map_err(|error| ConfigError::Encode {
        detail: format!("flow {id} 的配置序列化失败：{error}"),
    })?;
    super::store::write_atomic(&path(dir, id), &bytes).map_err(|error| match error {
        StoreError::Io { path, detail } => ConfigError::Io { path, detail },
        other => ConfigError::Io {
            path: path(dir, id),
            detail: other.to_string(),
        },
    })?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    /// 文件不存在就是「启用」：既有 flow 不需要先写一份配置。
    #[test]
    fn a_missing_config_file_means_armed() {
        let dir = TempDir::new();
        assert!(read(&dir.0, "demo").triggers_armed);
    }

    #[test]
    fn set_armed_round_trips_through_the_file() {
        let dir = TempDir::new();
        set_armed(&dir.0, "demo", false).expect("disable");
        assert!(!read(&dir.0, "demo").triggers_armed);
        let text = fs::read_to_string(path(&dir.0, "demo")).expect("read config");
        assert_eq!(text, "{\n  \"triggers_armed\": false\n}");
        // 原子写不留临时文件；目录里只有配置文件本身。
        let names: Vec<String> = fs::read_dir(&dir.0)
            .expect("dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["demo.config.json"], "{names:?}");

        set_armed(&dir.0, "demo", true).expect("enable");
        assert!(read(&dir.0, "demo").triggers_armed);
    }

    /// 损坏的文件按启用处理（fail-open），并保留原文件等操作员修。
    #[test]
    fn a_corrupt_config_reads_as_armed_and_a_bad_id_is_refused() {
        let dir = TempDir::new();
        fs::create_dir_all(&dir.0).expect("dir");
        fs::write(path(&dir.0, "demo"), "not json").expect("write");
        assert!(read(&dir.0, "demo").triggers_armed);
        assert_eq!(
            fs::read_to_string(path(&dir.0, "demo")).expect("kept"),
            "not json"
        );

        assert!(matches!(
            set_armed(&dir.0, "../escape", true),
            Err(ConfigError::InvalidId(_))
        ));
        // `.config` 后缀是保留名，不能拿来当 flow id。
        assert!(matches!(
            set_armed(&dir.0, "demo.config", true),
            Err(ConfigError::InvalidId(_))
        ));
        assert!(!dir.0.join("escape").exists());
    }
}
