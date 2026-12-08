//! flow v4：通用工作流 IR 的文档、校验、静态编译、执行引擎与控制面运行时。
//!
//! 旧 `orchestrate` 在迁移期保留；v4 达到行为对等后整块替换（#726）。

pub mod binding;
pub mod catalog;
pub mod compile;
pub mod config;
pub mod deployment;
pub mod doc;
pub mod engine;
pub mod event;
pub mod expr;
pub mod feed;
pub mod form;
pub mod journal;
pub mod loader;
pub mod params;
pub mod policy;
pub mod provider;
pub mod run;
pub mod runlog;
pub mod store;
pub mod stream;
pub mod trigger;
pub mod validate;
pub mod worker;
