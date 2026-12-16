//! flows 目录的读写（P4，#726）：一条 flow 一个 `<dir>/<id>.json`。
//!
//! 第一性原理：flow store 是文件，不是数据库。列表就是逐个 parse + validate，
//! 写入就是校验后原子替换；没有索引，也没有第二套格式。v1 的步骤文档
//! 文档在 [`validate::parse`] 就被拒绝（只认精确的 `flow/2.0`），不转换、
//! 不迁移——旧文件只会以「无效」出现在 roster 里，编辑者能看到问题并重写。
//!
//! 校验口径与 daemon 一致：单文档结构 + 部署档上限 + 跨 flow 递归组检查，
//! 也就是 [`loader::validate_with_capabilities`] 这一条路径，不在控制面另开一套。

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::catalog::{CapabilityCatalog, Catalog, FlowCatalog};
use super::doc::{FlowDoc, Trigger};
use super::loader;
use super::validate::{self, Issue};
use crate::platform::profile::DeploymentCaps;

/// 定义文件的扩展名；id 与文件名一一对应。
const SUFFIX: &str = ".json";
/// id 的长度上限。太长的 id 会顶到路径长度限制，也说明它在表达别的东西。
const MAX_ID: usize = 64;

/// 一个 flows 目录。`Clone` 只复制路径，不复制内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowStore {
    dir: PathBuf,
}

impl FlowStore {
    pub fn new(dir: impl Into<PathBuf>) -> FlowStore {
        FlowStore { dir: dir.into() }
    }

    /// 全部能跑的文档；坏文件不进来。子流解析与递归组检查只看这份快照。
    pub fn catalog(&self) -> Catalog {
        let mut catalog = Catalog::new();
        for (_, doc) in self.documents() {
            catalog.insert(doc);
        }
        catalog
    }

    /// roster 行。坏文件也列出来（`valid = false` + issues），编辑器能打开修。
    pub fn list(&self, caps: &DeploymentCaps, capabilities: &dyn CapabilityCatalog) -> Vec<Entry> {
        let catalog = self.catalog();
        let mut entries = Vec::new();
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return entries;
        };
        for item in dir.flatten() {
            let path = item.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
            else {
                continue;
            };
            if !valid_id(&id) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            entries.push(entry_from(&id, &path, &bytes, &catalog, caps, capabilities));
        }
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        entries
    }

    /// 读一份定义，raw 与解析结果都返回：无效文档照样能打开（否则编不了）。
    pub fn read(&self, id: &str) -> Result<Stored, StoreError> {
        valid_id_or_error(id)?;
        let path = self.path(id);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(id.to_string()))
            }
            Err(error) => {
                return Err(StoreError::Io {
                    path,
                    detail: error.to_string(),
                })
            }
        };
        let value: Value = serde_json::from_slice(&bytes).map_err(|error| StoreError::Corrupt {
            id: id.to_string(),
            detail: error.to_string(),
        })?;
        Ok(Stored {
            value: value.clone(),
            doc: validate::parse(value),
            revision: revision(&bytes),
            updated_at: modified_at(&path),
        })
    }

    /// 校验后原子替换。`expected` 是乐观并发的版本令牌：给了就必须与当前文件
    /// 一致，否则拒绝（不静默覆盖别人的改动）。
    pub fn write(
        &self,
        id: &str,
        value: &Value,
        expected: Option<&str>,
        caps: &DeploymentCaps,
        capabilities: &dyn CapabilityCatalog,
    ) -> Result<Stored, StoreError> {
        valid_id_or_error(id)?;
        let doc = validate::parse(value.clone()).map_err(|issues| StoreError::Invalid {
            id: id.to_string(),
            issues,
        })?;
        if doc.id != id {
            return Err(StoreError::IdMismatch {
                path_id: id.to_string(),
                doc_id: doc.id,
            });
        }
        let mut catalog = self.catalog();
        catalog.insert(doc.clone());
        let issues = loader::validate_with_capabilities(&doc, &catalog, capabilities, caps);
        if !issues.is_empty() {
            return Err(StoreError::Invalid {
                id: id.to_string(),
                issues,
            });
        }
        let path = self.path(id);
        let current = match fs::read(&path) {
            Ok(bytes) => Some(revision(&bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(StoreError::Io {
                    path,
                    detail: error.to_string(),
                })
            }
        };
        if let Some(expected) = expected {
            if current.as_deref() != Some(expected) {
                return Err(StoreError::Conflict {
                    id: id.to_string(),
                    expected: expected.to_string(),
                    actual: current.unwrap_or_default(),
                });
            }
        } else if let Some(actual) = current {
            // 替换已有定义必须带 revision：不带令牌的写入会静默覆盖别人的改动。
            return Err(StoreError::RevisionRequired {
                id: id.to_string(),
                actual,
            });
        }
        let bytes = serde_json::to_vec_pretty(&doc).map_err(|error| StoreError::Encode {
            id: id.to_string(),
            detail: error.to_string(),
        })?;
        // 写出去的文件必须还能原样读回来：序列化与反序列化不对称时在这里失败，
        // 而不是在磁盘上留下一个自己打不开的定义。
        let encoded: Value =
            serde_json::from_slice(&bytes).map_err(|error| StoreError::Encode {
                id: id.to_string(),
                detail: error.to_string(),
            })?;
        if let Err(issues) = validate::parse(encoded) {
            return Err(StoreError::Encode {
                id: id.to_string(),
                detail: format!("写入后无法重新解析：{issues:?}"),
            });
        }
        write_atomic(&path, &bytes)?;
        self.read(id)
    }

    /// 改名：把 `from` 换成 `to`，内容一次写入，成功后删掉旧文件。
    ///
    /// 内容与 id 是同一次写入，所以「改 id + 改图」不会留下中间态；任何一步
    /// 失败都回滚，读者要么看到旧定义，要么看到新定义。`expected` 是旧文件的
    /// 版本令牌（改名同样不许覆盖别人的改动）；目标 id 已存在时拒绝，改名不
    /// 替代删除。
    pub fn rename(
        &self,
        from: &str,
        to: &str,
        value: &Value,
        expected: Option<&str>,
        caps: &DeploymentCaps,
        capabilities: &dyn CapabilityCatalog,
    ) -> Result<Stored, StoreError> {
        valid_id_or_error(from)?;
        valid_id_or_error(to)?;
        if from == to {
            return self.write(from, value, expected, caps, capabilities);
        }
        if self.exists(to)? {
            return Err(StoreError::TargetExists { id: to.to_string() });
        }
        let current = self.read(from)?;
        if let Some(expected) = expected {
            if current.revision != expected {
                return Err(StoreError::Conflict {
                    id: from.to_string(),
                    expected: expected.to_string(),
                    actual: current.revision,
                });
            }
        }
        // 先写目标、再删旧文件：写失败时旧文件原样还在。
        let written = self.write(to, value, None, caps, capabilities)?;
        if let Err(error) = self.delete(from) {
            // 删不掉旧文件就把新文件撤掉，别留下「同一条 flow 两份定义」。
            let _ = self.delete(to);
            return Err(error);
        }
        Ok(written)
    }

    /// 定义文件是否存在。只 stat 文件、不解析：损坏的定义也应该能被删掉。
    pub fn exists(&self, id: &str) -> Result<bool, StoreError> {
        valid_id_or_error(id)?;
        let path = self.path(id);
        match fs::metadata(&path) {
            Ok(metadata) => Ok(metadata.is_file()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(StoreError::Io {
                path,
                detail: error.to_string(),
            }),
        }
    }

    /// 删除一份定义。删不存在的文件是 `NotFound`，不是成功。
    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        valid_id_or_error(id)?;
        let path = self.path(id);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err(StoreError::NotFound(id.to_string()))
            }
            Err(error) => Err(StoreError::Io {
                path,
                detail: error.to_string(),
            }),
        }
    }

    fn path(&self, id: &str) -> PathBuf {
        definition_path(&self.dir, id)
    }

    /// 目录里所有能解析的文档，按 id。调度器重扫定义与 [`FlowStore::catalog`]
    /// 共用这一份读盘口径：坏文件不进来。
    pub fn documents(&self) -> BTreeMap<String, FlowDoc> {
        let mut docs = BTreeMap::new();
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return docs;
        };
        for item in dir.flatten() {
            let path = item.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
            else {
                continue;
            };
            if !valid_id(&id) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let Ok(doc) = validate::parse(value) else {
                continue;
            };
            if doc.id == id {
                docs.insert(id, doc);
            }
        }
        docs
    }
}

impl FlowCatalog for FlowStore {
    /// 每次解析都读盘（子流目标是低频操作）；要批量校验时用 [`FlowStore::catalog`]。
    fn resolve(&self, flow: &str, version: Option<&str>) -> Option<FlowDoc> {
        let stored = self.read(flow).ok()?;
        let doc = stored.doc.ok()?;
        match version {
            Some(version) if version != doc.version => None,
            _ => Some(doc),
        }
    }
}

/// 一次读的结果：raw 值（编辑器保存回来时原样往返）+ 解析/结构校验结果。
#[derive(Clone, Debug)]
pub struct Stored {
    pub value: Value,
    pub doc: Result<FlowDoc, Vec<Issue>>,
    /// 文件内容哈希；PUT 时的乐观并发令牌。
    pub revision: String,
    pub updated_at: u64,
}

/// roster 上的一行。
#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    /// 无效文档没有版本（解析不出），空串表示「读不出来」。
    pub version: String,
    /// 展示描述（`meta.desc`）；无效或旧文档为空串。
    pub desc: String,
    pub valid: bool,
    pub issues: Vec<Issue>,
    pub triggers: Vec<Trigger>,
    pub revision: String,
    pub updated_at: u64,
}

#[derive(Debug)]
pub enum StoreError {
    NotFound(String),
    InvalidId(String),
    IdMismatch {
        path_id: String,
        doc_id: String,
    },
    Invalid {
        id: String,
        issues: Vec<Issue>,
    },
    Conflict {
        id: String,
        expected: String,
        actual: String,
    },
    /// 改名的目标 id 已经有一条定义。
    TargetExists {
        id: String,
    },
    /// 替换已有定义却没带 `revision`。
    RevisionRequired {
        id: String,
        actual: String,
    },
    Corrupt {
        id: String,
        detail: String,
    },
    Encode {
        id: String,
        detail: String,
    },
    Io {
        path: PathBuf,
        detail: String,
    },
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::NotFound(id) => write!(formatter, "flow {id} 不存在"),
            StoreError::InvalidId(id) => write!(
                formatter,
                "flow id {id:?} 不合法：只允许 1..={MAX_ID} 个 ASCII 字母、数字、-、_、.，且不能以 . 开头或 .config 结尾"
            ),
            StoreError::IdMismatch { path_id, doc_id } => write!(
                formatter,
                "文档 id {doc_id:?} 与文件名 {path_id:?} 不一致"
            ),
            StoreError::Invalid { id, issues } => {
                write!(
                    formatter,
                    "flow {id} 校验失败：{}",
                    validate::describe_issues(issues)
                )
            }
            StoreError::Conflict {
                id,
                expected,
                actual,
            } => write!(
                formatter,
                "flow {id} 已被改动：期望版本 {expected:?}，当前 {actual:?}"
            ),
            StoreError::RevisionRequired { id, actual } => write!(
                formatter,
                "flow {id} 已存在（当前版本 {actual:?}）：替换时必须带 If-Match / revision"
            ),
            StoreError::TargetExists { id } => {
                write!(formatter, "flow {id} 已存在：改名不会覆盖另一条 flow")
            }
            StoreError::Corrupt { id, detail } => {
                write!(formatter, "flow {id} 不是合法 JSON：{detail}")
            }
            StoreError::Encode { id, detail } => {
                write!(formatter, "flow {id} 编码失败：{detail}")
            }
            StoreError::Io { path, detail } => {
                write!(formatter, "{}: {detail}", path.display())
            }
        }
    }
}

impl std::error::Error for StoreError {}

fn entry_from(
    id: &str,
    path: &Path,
    bytes: &[u8],
    catalog: &Catalog,
    caps: &DeploymentCaps,
    capabilities: &dyn CapabilityCatalog,
) -> Entry {
    let value = serde_json::from_slice::<Value>(bytes);
    let parsed = value.map_err(|error| {
        vec![Issue::new(
            "/",
            "flow.schema",
            format!("不是合法 JSON：{error}"),
        )]
    });
    let (doc, issues) = match parsed {
        Ok(value) => match validate::parse(value) {
            Ok(doc) => {
                let issues = loader::validate_with_capabilities(&doc, catalog, capabilities, caps);
                (Some(doc), issues)
            }
            Err(issues) => (None, issues),
        },
        Err(issues) => (None, issues),
    };
    Entry {
        id: id.to_string(),
        version: doc
            .as_ref()
            .map(|doc| doc.version.clone())
            .unwrap_or_default(),
        desc: doc
            .as_ref()
            .and_then(|doc| doc.meta.as_ref())
            .map(|meta| meta.desc.clone())
            .unwrap_or_default(),
        valid: issues.is_empty(),
        triggers: doc
            .as_ref()
            .map(|doc| doc.interface.triggers.clone())
            .unwrap_or_default(),
        issues,
        revision: revision(bytes),
        updated_at: modified_at(path),
    }
}

/// 一条 flow 定义在 store 目录里的文件路径；路径命名由 flow 域统一持有。
pub(super) fn definition_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}{SUFFIX}"))
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && !id.starts_with('.')
        // `.config` 后缀留给 flow 的旁路配置（`flow/config.rs` 的
        // `<id>.config.json`）：定义与配置同目录，不能让一个 flow id 覆盖它。
        && !id.ends_with(super::config::RESERVED_ID_SUFFIX)
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn valid_id_or_error(id: &str) -> Result<(), StoreError> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(StoreError::InvalidId(id.to_string()))
    }
}

/// 文件内容哈希（十六进制 SHA-256）。同内容同版本，与 mtime 无关。
pub(crate) fn revision(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn modified_at(path: &Path) -> u64 {
    let Ok(modified) = fs::metadata(path).and_then(|meta| meta.modified()) else {
        return 0;
    };
    modified
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// 同目录临时文件 + rename：读者要么看到旧文件，要么看到新文件。
///
/// `pub(super)` 因为 [`super::config`] 的旁路配置也用同一条写入路径：两条写
/// 都要原子替换、都要拒绝替换 symlink，不各写一套。
pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(StoreError::Io {
                path: path.to_path_buf(),
                detail: "拒绝替换 symlink".to_string(),
            })
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(StoreError::Io {
                path: path.to_path_buf(),
                detail: error.to_string(),
            })
        }
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir).map_err(|error| StoreError::Io {
        path: dir.to_path_buf(),
        detail: error.to_string(),
    })?;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("flow.json");
    let temp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<(), StoreError> {
        fs::write(&temp, bytes).map_err(|error| StoreError::Io {
            path: temp.clone(),
            detail: error.to_string(),
        })?;
        fs::rename(&temp, path).map_err(|error| StoreError::Io {
            path: path.to_path_buf(),
            detail: error.to_string(),
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::profile::{Caps, DeploymentProfile};
    use crate::platform::test_support::TempDir;
    use serde_json::json;

    fn store() -> (TempDir, FlowStore) {
        let dir = TempDir::with_prefix("flow-store");
        let store = FlowStore::new(dir.path());
        (dir, store)
    }

    fn doc(id: &str) -> Value {
        json!({
            "ir": "flow/2.0",
            "id": id,
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{"id": "t", "kind": "task", "uses": "echo@1"}],
                "edges": []
            }
        })
    }

    fn unbounded() -> DeploymentCaps {
        DeploymentCaps::unbounded()
    }

    fn no_caps() -> crate::flow::catalog::NoCapabilities {
        crate::flow::catalog::NoCapabilities
    }

    #[test]
    fn a_written_flow_reads_back_with_a_revision() {
        let (_dir, store) = store();
        let written = store
            .write("alpha", &doc("alpha"), None, &unbounded(), &no_caps())
            .expect("write");
        assert_eq!(written.revision.len(), 64);
        assert_eq!(written.doc.expect("parsed").id, "alpha");

        let read = store.read("alpha").expect("read");
        assert_eq!(read.value["id"], json!("alpha"));
        assert_eq!(read.revision, written.revision);
        assert!(read.updated_at > 0);

        let roster = store.list(&unbounded(), &no_caps());
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].id, "alpha");
        assert!(roster[0].valid, "{:?}", roster[0].issues);
        assert_eq!(roster[0].version, "1.0.0");
        assert!(roster[0].triggers.is_empty());
    }

    #[test]
    fn a_flow_1_document_is_rejected_and_nothing_is_written() {
        let (_dir, store) = store();
        let v1 = json!({
            "ir": "flow/1.0",
            "id": "old",
            "version": "1",
            "steps": [{"id": "s", "target": "svc.cap"}]
        });
        let error = store
            .write("old", &v1, None, &unbounded(), &no_caps())
            .expect_err("v1");
        assert!(matches!(error, StoreError::Invalid { .. }), "{error}");
        assert!(matches!(store.read("old"), Err(StoreError::NotFound(_))));
        assert!(store.list(&unbounded(), &no_caps()).is_empty());
    }

    #[test]
    fn a_document_over_the_deployment_caps_is_rejected() {
        let (_dir, store) = store();
        let mut value = doc("wide");
        value["contract"] = json!({"requirements": {"ui": "required"}});
        let edge = DeploymentCaps::new(
            DeploymentProfile::Edge,
            Caps::table(DeploymentProfile::Edge),
        );
        let error = store
            .write("wide", &value, None, &edge, &no_caps())
            .expect_err("over cap");
        match error {
            StoreError::Invalid { issues, .. } => assert!(
                issues
                    .iter()
                    .any(|issue| issue.code == "flow.requirement.ui"),
                "{issues:?}"
            ),
            other => panic!("{other}"),
        }
    }

    #[test]
    fn a_stale_revision_is_a_conflict_and_a_matching_one_replaces() {
        let (_dir, store) = store();
        let first = store
            .write("a", &doc("a"), None, &unbounded(), &no_caps())
            .expect("write");
        let error = store
            .write("a", &doc("a"), Some("deadbeef"), &unbounded(), &no_caps())
            .expect_err("stale");
        assert!(matches!(error, StoreError::Conflict { .. }), "{error}");
        let second = store
            .write(
                "a",
                &doc("a"),
                Some(&first.revision),
                &unbounded(),
                &no_caps(),
            )
            .expect("replace");
        assert_eq!(second.revision, first.revision, "内容相同则版本相同");
    }

    #[test]
    fn renaming_moves_the_definition_and_keeps_one_copy() {
        let (_dir, store) = store();
        let first = store
            .write("old", &doc("old"), None, &unbounded(), &no_caps())
            .expect("write");
        let renamed = store
            .rename(
                "old",
                "new",
                &doc("new"),
                Some(&first.revision),
                &unbounded(),
                &no_caps(),
            )
            .expect("rename");
        assert_eq!(renamed.doc.expect("parsed").id, "new");
        assert!(matches!(store.read("old"), Err(StoreError::NotFound(_))));
        let roster = store.list(&unbounded(), &no_caps());
        assert_eq!(roster.len(), 1, "改名只留一条：{:?}", roster.len());
        assert_eq!(roster[0].id, "new");
    }

    #[test]
    fn renaming_onto_an_existing_id_is_refused_and_leaves_both() {
        let (_dir, store) = store();
        store
            .write("old", &doc("old"), None, &unbounded(), &no_caps())
            .expect("write old");
        store
            .write("taken", &doc("taken"), None, &unbounded(), &no_caps())
            .expect("write taken");
        let error = store
            .rename(
                "old",
                "taken",
                &doc("taken"),
                None,
                &unbounded(),
                &no_caps(),
            )
            .expect_err("目标已存在");
        assert!(matches!(error, StoreError::TargetExists { .. }), "{error}");
        assert!(store.exists("old").expect("stat old"));
        assert!(store.exists("taken").expect("stat taken"));
    }

    #[test]
    fn renaming_with_a_stale_revision_is_a_conflict_and_changes_nothing() {
        let (_dir, store) = store();
        store
            .write("old", &doc("old"), None, &unbounded(), &no_caps())
            .expect("write");
        let error = store
            .rename(
                "old",
                "new",
                &doc("new"),
                Some("deadbeef"),
                &unbounded(),
                &no_caps(),
            )
            .expect_err("过期令牌");
        assert!(matches!(error, StoreError::Conflict { .. }), "{error}");
        assert!(store.exists("old").expect("stat old"));
        assert!(!store.exists("new").expect("stat new"));
    }

    #[test]
    fn replacing_a_flow_without_a_revision_is_refused() {
        let (_dir, store) = store();
        store
            .write("a", &doc("a"), None, &unbounded(), &no_caps())
            .expect("write");
        let error = store
            .write("a", &doc("a"), None, &unbounded(), &no_caps())
            .expect_err("缺令牌");
        assert!(
            matches!(error, StoreError::RevisionRequired { .. }),
            "{error}"
        );
    }

    #[test]
    fn a_document_whose_id_differs_from_its_file_is_rejected() {
        let (_dir, store) = store();
        let error = store
            .write(
                "file-name",
                &doc("doc-name"),
                None,
                &unbounded(),
                &no_caps(),
            )
            .expect_err("mismatch");
        assert!(matches!(error, StoreError::IdMismatch { .. }), "{error}");
    }

    #[test]
    fn a_path_like_id_never_reaches_the_filesystem() {
        let (dir, store) = store();
        for id in ["../escape", "a/b", "", ".hidden", "space id"] {
            let error = store
                .write(id, &doc(id), None, &unbounded(), &no_caps())
                .expect_err(id);
            assert!(matches!(error, StoreError::InvalidId(_)), "{id}: {error}");
        }
        assert_eq!(fs::read_dir(dir.path()).expect("dir").count(), 0);
    }

    #[test]
    fn deleting_removes_the_file_and_a_second_delete_is_not_found() {
        let (_dir, store) = store();
        store
            .write("gone", &doc("gone"), None, &unbounded(), &no_caps())
            .expect("write");
        store.delete("gone").expect("delete");
        assert!(matches!(store.read("gone"), Err(StoreError::NotFound(_))));
        assert!(matches!(store.delete("gone"), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn a_broken_file_stays_on_the_roster_for_repair() {
        let (dir, store) = store();
        fs::write(dir.path().join("broken.json"), b"{not json").expect("write");
        let roster = store.list(&unbounded(), &no_caps());
        assert_eq!(roster.len(), 1);
        assert!(!roster[0].valid);
        assert!(roster[0]
            .issues
            .iter()
            .any(|issue| issue.code == "flow.schema"));
        assert!(matches!(
            store.read("broken"),
            Err(StoreError::Corrupt { .. })
        ));
        assert_eq!(store.catalog().len(), 0, "坏文档不进 catalog");
    }

    #[test]
    fn a_leftover_v1_file_is_listed_invalid() {
        let (dir, store) = store();
        fs::write(
            dir.path().join("legacy.json"),
            serde_json::to_vec(&json!({"id": "legacy", "steps": []})).expect("json"),
        )
        .expect("write");
        let roster = store.list(&unbounded(), &no_caps());
        assert_eq!(roster.len(), 1);
        assert!(!roster[0].valid);
        assert!(roster[0].issues.iter().any(|issue| issue.code == "flow.ir"));
    }

    #[test]
    fn a_subflow_reference_must_resolve_before_the_parent_saves() {
        let (_dir, store) = store();
        let parent = json!({
            "ir": "flow/2.0",
            "id": "parent",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{"id": "s", "kind": "subflow", "flow": "child", "version": "1.0.0"}],
                "edges": []
            }
        });
        let error = store
            .write("parent", &parent, None, &unbounded(), &no_caps())
            .expect_err("missing child");
        assert!(matches!(error, StoreError::Invalid { .. }), "{error}");

        store
            .write("child", &doc("child"), None, &unbounded(), &no_caps())
            .expect("child");
        store
            .write("parent", &parent, None, &unbounded(), &no_caps())
            .expect("parent after child");
        assert_eq!(store.catalog().len(), 2);
        assert_eq!(
            FlowCatalog::resolve(&store, "child", Some("1.0.0"))
                .expect("resolved")
                .id,
            "child"
        );
        assert!(FlowCatalog::resolve(&store, "child", Some("2.0.0")).is_none());
    }

    #[test]
    fn the_roster_is_sorted_by_id() {
        let (_dir, store) = store();
        for id in ["charlie", "alpha", "bravo"] {
            store
                .write(id, &doc(id), None, &unbounded(), &no_caps())
                .expect("write");
        }
        let ids: Vec<String> = store
            .list(&unbounded(), &no_caps())
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(ids, ["alpha", "bravo", "charlie"]);
    }
}
