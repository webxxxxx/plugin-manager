//! run 起跑时的文档快照（`<journal-root>/<run>.flow.json`，#820）。
//!
//! 根 run 由控制面在写 `run.queued` 之后冻结；子 run 由父 run 的引擎在创建
//! 子 run 时冻结。恢复只认这份快照，不读当前 `flows/` 里的定义：定义在起跑后
//! 被改/删都不影响已起的 run（与 ADR-0065 §3 同一契约）。
//!
//! 快照放在 journal 根目录旁边而不是 run 目录里：run 目录只归输出 blob，
//! 启动清扫按「没有 journal 文件」删 run 目录，不能把快照一起扫掉。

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

    /// 冻结一条 run 起跑时的文档快照（原子写：临时文件 → fsync → rename）。
    ///
    /// 写成已有快照会覆盖它：只有「新建 run」的调用方应该调用；重开已有 run
    /// 时子 run 的快照不得覆盖（见 `engine::open_child_log`）。
    pub fn put_doc(&self, run: &str, doc: &FlowDoc) -> Result<(), Error> {
        valid_run_id(run)?;
        let bytes = serde_json::to_vec_pretty(doc)
            .map_err(|error| Error::Io(io::Error::new(io::ErrorKind::InvalidData, error)))?;
        write_atomic(&self.doc_path(run), &bytes)?;
        Ok(())
    }

    /// 读回 run 的文档快照；不存在、run id 不合法或内容读不成文档时返回
    /// `None`，由调用方决定是恢复失败还是回退到 catalog。
    pub fn get_doc(&self, run: &str) -> Option<FlowDoc> {
        valid_run_id(run).ok()?;
        let bytes = fs::read(self.doc_path(run)).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        crate::flow::validate::parse(value).ok()
    }

    /// 删除 run 的文档快照；文件本来就不存在不算错误。
    pub fn remove_doc(&self, run: &str) -> Result<(), Error> {
        valid_run_id(run)?;
        match fs::remove_file(self.doc_path(run)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
