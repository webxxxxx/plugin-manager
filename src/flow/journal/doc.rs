//! run 起跑时的文档快照（`<journal-root>/<run>.flow.json`，#820）。
//!
//! 根 run 与子 run 都在写 journal **之前**冻结文档：恢复只认这份快照，不读
//! 当前 `flows/` 里的定义——定义在起跑后被改/删都不影响已起的 run（与
//! ADR-0065 §3 同一契约）。顺序反过来会在「有 journal 无快照」的崩溃窗口里
//! 留下无法恢复的 run，所以快照先行。
//!
//! 子 run 另写一份 `<run>.parent` 旁注（父 run id）：`run.queued.parent` 被
//! compact 折叠、或读到的是本票之前的旧 journal 时，恢复仍能拿到显式的父子
//! 关系，不必只靠 run id 前缀猜。两个文件都放在 journal 根目录旁边而不是 run
//! 目录里：run 目录只归输出 blob，启动清扫按「没有 journal 文件」删 run 目录，
//! 不能把快照一起扫掉；归属删除由 [`JournalStore::remove`] 统一处理。

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde_json::Value;

use crate::flow::doc::FlowDoc;

use super::store::write_atomic;
use super::{valid_run_id, Error, JournalStore};

impl JournalStore {
    /// `<run>.flow.json` 文档快照的路径；根 run 与子 run 共用同一命名。
    fn doc_path(&self, run: &str) -> PathBuf {
        self.root.join(format!("{run}.flow.json"))
    }

    /// `<run>.parent` 父 run 旁注的路径。
    fn parent_path(&self, run: &str) -> PathBuf {
        self.root.join(format!("{run}.parent"))
    }

    /// 冻结一条 run 起跑时的文档快照；`parent` 非空时同时写父子关系旁注。
    ///
    /// 原子写（临时文件 → fsync → rename）。子 run 只在新建时调用，重开已有
    /// 子 run 不覆盖快照。
    pub fn put_doc(&self, run: &str, doc: &FlowDoc, parent: Option<&str>) -> Result<(), Error> {
        valid_run_id(run)?;
        let bytes = serde_json::to_vec_pretty(doc)
            .map_err(|error| Error::Io(io::Error::new(io::ErrorKind::InvalidData, error)))?;
        write_atomic(&self.doc_path(run), &bytes)?;
        if let Some(parent) = parent {
            valid_run_id(parent)?;
            write_atomic(&self.parent_path(run), parent.as_bytes())?;
        }
        Ok(())
    }

    /// 读回 run 的文档快照。
    ///
    /// 文件不存在返回 `Ok(None)`（调用方决定恢复失败还是回退 catalog）；文件
    /// 存在但读不成文档返回 `Err`——损坏必须 fail closed，不能当「没有快照」
    /// 静默退回当前定义（ADR-0065 §3）。
    pub fn get_doc(&self, run: &str) -> Result<Option<FlowDoc>, Error> {
        Ok(self.get_doc_snapshot(run)?.map(|(doc, _revision)| doc))
    }

    /// 读回 run 的文档快照与它文件字节的 revision（与 flow 定义同一套
    /// 内容哈希）；对外只读快照用，快照不变则 revision 不变。
    pub fn get_doc_snapshot(&self, run: &str) -> Result<Option<(FlowDoc, String)>, Error> {
        valid_run_id(run)?;
        let path = self.doc_path(run);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let revision = crate::flow::store::revision(&bytes);
        let value: Value = serde_json::from_slice(&bytes).map_err(|error| Error::Doc {
            path: path.clone(),
            detail: error.to_string(),
        })?;
        crate::flow::validate::parse(value)
            .map(|doc| Some((doc, revision)))
            .map_err(|issues| Error::Doc {
                path,
                detail: format!("文档校验失败（{} 个 issue）", issues.len()),
            })
    }

    /// 子 run 的父 run 旁注；没有旁注（根 run / 本票之前的旧 journal）返回
    /// `None`。内容不是合法 run id 时也按没有旁注处理：恢复还有 run id 前缀
    /// 兜底，不能因为一行坏数据把子 run 当根 run 起来。
    pub fn parent(&self, run: &str) -> Option<String> {
        valid_run_id(run).ok()?;
        let bytes = fs::read(self.parent_path(run)).ok()?;
        let parent = String::from_utf8(bytes).ok()?;
        let parent = parent.trim();
        valid_run_id(parent).ok()?;
        Some(parent.to_string())
    }

    /// 归属删除的顺序：journal 文件先删，文档快照与父旁注最后删。
    ///
    /// [`JournalStore::remove`] 用这个顺序：journal 删到一半失败时快照还在，
    /// run 仍可恢复；反过来先删快照会留下「有 journal 无快照」的 run。
    pub(super) fn removal_paths(&self, run: &str) -> Vec<PathBuf> {
        let mut paths = self.files(run);
        paths.sort_by_key(|path| is_document(path));
        paths
    }

    /// 删除没有对应 journal 的文档快照与旁注，返回被清掉的 run id。
    ///
    /// 起跑顺序是快照先于 journal，进程死在两者之间会留下只有快照的孤儿文件；
    /// daemon 启动时（还没有 active run）调用一次。有 journal 的 run 一个字节
    /// 都不动。
    pub fn sweep_orphan_documents(&self) -> Vec<String> {
        let runs: BTreeSet<String> = self.list_runs().into_iter().collect();
        let Ok(dir) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut swept = BTreeSet::new();
        for item in dir.flatten() {
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            let run = name
                .strip_suffix(".flow.json")
                .or_else(|| name.strip_suffix(".parent"));
            let Some(run) = run else { continue };
            if runs.contains(run) || valid_run_id(run).is_err() {
                continue;
            }
            if fs::remove_file(item.path()).is_ok() {
                swept.insert(run.to_string());
            }
        }
        swept.into_iter().collect()
    }
}

/// 这个名字属于文档快照 / 父旁注，而不是 journal 自身的文件。
fn is_document(path: &std::path::Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    name.ends_with(".flow.json") || name.ends_with(".parent")
}
