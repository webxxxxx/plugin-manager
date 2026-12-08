//! flow v4：通用工作流 IR 的文档、校验、静态编译、run 事件与状态机。
//!
//! 旧 `orchestrate` 在迁移期保留；v4 达到行为对等后整块替换。

pub mod compile;
pub mod doc;
// v4 引擎要等 P4 接控制面才有二进制调用方；在那之前这些模块只由测试驱动，
// 非 test 构建仍有未用项。P4 接线后删除这些豁免（#726）。
#[allow(dead_code)]
pub mod binding;
#[allow(dead_code)]
pub mod catalog;
pub mod deployment;
#[allow(dead_code)]
pub mod engine;
#[allow(dead_code)]
pub mod event;
#[allow(dead_code)]
pub mod expr;
#[allow(dead_code)]
pub mod feed;
#[allow(dead_code)]
pub mod form;
#[allow(dead_code)]
pub mod journal;
#[allow(dead_code)]
pub mod loader;
#[allow(dead_code)]
pub mod policy;
#[allow(dead_code)]
pub mod provider;
#[allow(dead_code)]
#[allow(dead_code)]
pub mod run;
#[allow(dead_code)]
pub mod runlog;
#[allow(dead_code)]
pub mod store;
#[allow(dead_code)]
pub mod stream;
pub mod validate;
// worker 释放/唤起 seam（#746）：P4 接控制面（#726）之前只有测试驱动；
// 单实现 seam 的例外说明见 ADR-0064，接线时删掉这条豁免。
#[allow(dead_code)]
pub mod worker;
