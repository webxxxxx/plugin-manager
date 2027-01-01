//! flow v4：通用工作流 IR 的文档、校验、静态编译、执行引擎与控制面运行时。
//!
//! v4 的唯一实现（#726）：定义、编译、运行、journal 与触发器都在这里。

pub mod app;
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
pub mod wait;
pub mod work;
pub mod worker;
