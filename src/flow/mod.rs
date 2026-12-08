//! flow v4：通用工作流 IR 的文档、校验与静态编译。
//!
//! 旧 `orchestrate` 在迁移期保留；v4 达到行为对等后整块替换。

pub mod compile;
pub mod doc;
pub mod validate;
