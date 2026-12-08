//! flow v4：通用工作流 IR 的文档、校验、静态编译、run 事件与状态机。
//!
//! 旧 `orchestrate` 在迁移期保留；v4 达到行为对等后整块替换。

pub mod compile;
pub mod doc;
pub mod event;
pub mod journal;
pub mod run;
pub mod validate;
