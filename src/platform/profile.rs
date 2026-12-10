//! 部署档（deployment profile）：flow 运行期预算的**上限所有者**。
//!
//! 三个档位来自 `docs/specs/2026-12-07-flow-ir-and-runtime.md` §23.1：
//! `edge` / `pc` / `server`。档位给出一组硬上限；operator 写在 `svcd.conf`
//! 里的相关 `flow_*` 只能收窄，超出的值被夹取并记进 `ResourceReport`
//! （`profile-cap`）。档位默认由内存预算推导（`auto`），也可以显式指定。
//!
//! 与 [`crate::platform::resources::ResourceProfile`] 的区别：那个是**本机
//! 探测结果**（可用内存、cgroup、CPU、磁盘），这里是**部署承诺**。代码里
//! 一律用 `DeploymentProfile` 与 `ResourceProfile` 两个名字，词条见
//! `GLOSSARY.md`「部署档」。
//!
//! 数值取自 §23.3 的表，已按 #747 的实测校准
//! （`docs/perf/2026-12-09-flow-profile-budgets.md`）。节点数与递归深度在
//! 加载/运行期强制（#815）；journal 字节是磁盘预算，不是常驻内存预算。
//! 内存预算比档位预期小时按比例缩小，避免在 64 MiB 的 edge 设备上承诺
//! 128 MiB 档位的数值；放大则永远不发生。

use std::fmt;

use crate::platform::limits::{Override, OverrideReason};
use crate::platform::settings::{FlowSettings, Settings};

const MIB: u64 = 1024 * 1024;

/// 低于这个内存预算按 `edge` 处理（§23.3 的 edge 预期就是 128 MiB 量级）。
const EDGE_FLOOR: u64 = 256 * MIB;
/// 低于这个内存预算按 `pc` 处理。
const PC_FLOOR: u64 = 2 * 1024 * MIB;

/// 一个部署档。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentProfile {
    Edge,
    Pc,
    Server,
}

impl DeploymentProfile {
    pub fn parse(value: &str) -> Option<DeploymentProfile> {
        match value {
            "edge" => Some(DeploymentProfile::Edge),
            "pc" => Some(DeploymentProfile::Pc),
            "server" => Some(DeploymentProfile::Server),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DeploymentProfile::Edge => "edge",
            DeploymentProfile::Pc => "pc",
            DeploymentProfile::Server => "server",
        }
    }

    /// `auto`：按内存预算推导档位。阈值取 §23.3 三档的预期预算中点。
    pub fn from_budget(bytes: u64) -> DeploymentProfile {
        if bytes < EDGE_FLOOR {
            DeploymentProfile::Edge
        } else if bytes < PC_FLOOR {
            DeploymentProfile::Pc
        } else {
            DeploymentProfile::Server
        }
    }

    /// 档位预期的内存预算；用于把表值按比例缩到更小的机器上。
    pub fn expected_budget(self) -> u64 {
        match self {
            DeploymentProfile::Edge => 128 * MIB,
            DeploymentProfile::Pc => 512 * MIB,
            DeploymentProfile::Server => 2 * 1024 * MIB,
        }
    }
}

impl fmt::Display for DeploymentProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 一个档位的 v4 硬上限。
///
/// 覆盖 §23.3 的 v4 维度：静态图规模（节点、深度）、journal 上限与表达式求值
/// 预算。v1 的调用数、并行 step、缓存条目与事件缓冲随 v1 执行器删除，不在档位
/// 表里；循环由 `recursion` 的 `max_calls` 表达，没有单独的 loop items 上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// 展开后可加载的节点数。
    pub max_nodes: u32,
    /// 图深度。
    pub max_depth: u32,
    /// 单 run journal 保留段的事件上限。
    pub journal_max_events: u64,
    /// 单 run journal 保留段的字节上限。
    pub journal_max_bytes: u64,
    /// 单条 journal 事件的序列化字节上限（#792）。
    pub journal_max_event_bytes: u64,
    /// 节点/run 输出内联进 journal 事件的字节上限（#798）；0 = 一律 blob。
    pub output_inline_bytes: u64,
    /// 一次表达式求值的步数上限（#792）。
    pub eval_max_ops: usize,
    /// 集合算子一次处理的项数上限（#792）。
    pub eval_max_collection_items: usize,
    /// `$reduce` 累加值的序列化字节上限（#792）。
    pub eval_max_reduce_bytes: usize,
}

impl Caps {
    /// §23.3 的档位表（按 #747 的实测校准）。`server` 的 journal 在规格里是
    /// 「可配」，这里取 64 MiB 的宽容默认。
    ///
    /// 求值预算按档位放大约一个数量级：edge 只允许小表达式，pc 能跑中等批处理，
    /// server 允许到配置解析上限（例如 1 MiB 文本按行聚合的十几万项）。校准见
    /// `docs/perf/2026-12-09-flow-profile-budgets.md`：内存不构成这些数值的约束，
    /// 它们按产品语义与吞吐定；节点数与深度另有加载/运行期强制（#815）。
    pub fn table(profile: DeploymentProfile) -> Caps {
        match profile {
            DeploymentProfile::Edge => Caps {
                max_nodes: 64,
                max_depth: 8,
                journal_max_events: 5_000,
                journal_max_bytes: MIB,
                journal_max_event_bytes: 64 * 1024,
                output_inline_bytes: 4 * 1024,
                eval_max_ops: 50_000,
                eval_max_collection_items: 1_000,
                eval_max_reduce_bytes: MIB as usize,
            },
            DeploymentProfile::Pc => Caps {
                max_nodes: 128,
                max_depth: 32,
                journal_max_events: 50_000,
                journal_max_bytes: 16 * MIB,
                journal_max_event_bytes: MIB,
                output_inline_bytes: 16 * 1024,
                // #826：pc 是桌面/个人档，1 MiB 文本按行聚合（约 131k 项）是正常
                // 需求；原来的 1M 步 / 10k 项是未实测的保守估计，按 aggregate
                // 样例实测后提到 200k 项 / 5M 步。
                eval_max_ops: 5_000_000,
                eval_max_collection_items: 200_000,
                eval_max_reduce_bytes: 16 * MIB as usize,
            },
            DeploymentProfile::Server => Caps {
                max_nodes: 128,
                max_depth: 64,
                journal_max_events: 200_000,
                journal_max_bytes: 64 * MIB,
                journal_max_event_bytes: 16 * MIB,
                output_inline_bytes: 64 * 1024,
                eval_max_ops: 10_000_000,
                eval_max_collection_items: 1_000_000,
                eval_max_reduce_bytes: 1024 * MIB as usize,
            },
        }
    }

    /// 表值按内存预算缩小：预算达到档位预期时原样，低于时按比例线性缩小，
    /// 每一项有下限（再小就只剩「能跑」的骨架）。永不放大的原因：档位上限是
    /// 部署承诺，operator 调大 `mem_budget_bytes` 不会让 edge 变成 server。
    ///
    /// **求值三项不缩放**（#915）：步数、集合项数、累加器字节是防跑飞的语义上限，
    /// 不是内存预留（见 [`Caps::table`] 的说明）。以前跟着内存等比缩到 1/4，
    /// 512 MiB 预算的 `server` 只剩 250k 项，operator 在配置里写多大都没用。
    /// 真正和内存相关的是节点/深度、journal 事件与字节、单事件上限、输出内联。
    pub fn for_budget(profile: DeploymentProfile, bytes: u64) -> Caps {
        let expected = profile.expected_budget();
        let table = Caps::table(profile);
        if bytes >= expected {
            return table;
        }
        let scale = |value: u64, floor: u64| -> u64 {
            let scaled = value.saturating_mul(bytes) / expected;
            scaled.max(floor).min(value)
        };
        Caps {
            max_nodes: scale(u64::from(table.max_nodes), 8) as u32,
            max_depth: scale(u64::from(table.max_depth), 2) as u32,
            journal_max_events: scale(table.journal_max_events, 1_000),
            journal_max_bytes: scale(table.journal_max_bytes, 256 * 1024),
            journal_max_event_bytes: scale(table.journal_max_event_bytes, 4 * 1024),
            output_inline_bytes: scale(table.output_inline_bytes, 1024),
            eval_max_ops: table.eval_max_ops,
            eval_max_collection_items: table.eval_max_collection_items,
            eval_max_reduce_bytes: table.eval_max_reduce_bytes,
        }
    }

    /// 不限：只用于「已经准入过」的路径与结构测试。
    #[cfg(test)]
    pub fn unbounded() -> Caps {
        Caps {
            max_nodes: u32::MAX,
            max_depth: u32::MAX,
            journal_max_events: u64::MAX,
            journal_max_bytes: u64::MAX,
            journal_max_event_bytes: u64::MAX,
            output_inline_bytes: u64::MAX,
            eval_max_ops: usize::MAX,
            eval_max_collection_items: usize::MAX,
            eval_max_reduce_bytes: usize::MAX,
        }
    }

    /// 按档位给出有效的 v4 配置。
    ///
    /// 两条规则：
    /// - **未写的键**沿用文档默认值，但被档位上限压低（不记改写）：默认值
    ///   不是 operator 的承诺，压低它不需要解释。
    /// - **写进文档的值**只能收窄；超上限的被夹取并记一条
    ///   [`Override`]（原因 `profile-cap`）进启动报告，operator 才看得见
    ///   「我写的值为什么变小了」。
    ///
    /// `0` 表示不限的键（journal 事件与字节）与硬上限冲突时上限优先，且记
    /// 一次改写——它确实是 operator 写的值。单条事件上限、输出内联上限与三个
    /// 求值上限按 `settle` 收窄：未写的键压低默认值，写超的键夹取并记
    /// `profile-cap`。输出内联上限的 0 是「一律写 blob」，是合法收窄而非改写。
    pub fn derive_flow(self, settings: &Settings) -> (FlowSettings, Vec<Override>) {
        let mut flow = settings.flow();
        let mut overrides = Vec::new();
        flow.journal.max_events = unlimited_or_settle(
            settings.flow_journal_max_events,
            self.journal_max_events,
            flow.journal.max_events,
            "flow_journal_max_events",
            &mut overrides,
        );
        flow.journal.max_bytes = unlimited_or_settle(
            settings.flow_journal_max_bytes,
            self.journal_max_bytes,
            flow.journal.max_bytes,
            "flow_journal_max_bytes",
            &mut overrides,
        );
        flow.journal.max_event_bytes = settle(
            settings.flow_journal_max_event_bytes,
            self.journal_max_event_bytes,
            flow.journal.max_event_bytes,
            "flow_journal_max_event_bytes",
            &mut overrides,
        );
        // #798：0 是合法值（一律 blob），所以只按上限收窄；未写的键压低默认值。
        flow.output_inline_bytes = settle(
            settings.flow_output_inline_bytes,
            self.output_inline_bytes,
            flow.output_inline_bytes as u64,
            "flow_output_inline_bytes",
            &mut overrides,
        ) as usize;
        flow.eval.max_ops = settle_usize(
            settings.flow_eval_max_ops,
            self.eval_max_ops,
            flow.eval.max_ops,
            "flow_eval_max_ops",
            &mut overrides,
        );
        flow.eval.max_collection_items = settle_usize(
            settings.flow_eval_max_collection_items,
            self.eval_max_collection_items,
            flow.eval.max_collection_items,
            "flow_eval_max_collection_items",
            &mut overrides,
        );
        flow.eval.max_reduce_bytes = settle_usize(
            settings.flow_eval_max_reduce_bytes,
            self.eval_max_reduce_bytes,
            flow.eval.max_reduce_bytes,
            "flow_eval_max_reduce_bytes",
            &mut overrides,
        );
        (flow, overrides)
    }
}

/// 只能收窄、不能写 0 的键：未写时按档位压低默认值（不记改写），写超时夹取
/// 并记一次 [`Override`]。`0` 在这里是解析阶段就拒绝的非法值。
fn settle(
    configured: Option<u64>,
    cap: u64,
    default: u64,
    key: &'static str,
    overrides: &mut Vec<Override>,
) -> u64 {
    match configured {
        None => default.min(cap),
        Some(value) if value > cap => {
            overrides.push(Override::new(key, value, cap, OverrideReason::ProfileCap));
            cap
        }
        Some(value) => value,
    }
}

fn settle_usize(
    configured: Option<usize>,
    cap: usize,
    default: usize,
    key: &'static str,
    overrides: &mut Vec<Override>,
) -> usize {
    settle(
        configured.map(|value| value as u64),
        cap as u64,
        default as u64,
        key,
        overrides,
    ) as usize
}

/// `0` 在这些键上表示「不限」；硬上限优先，并记一次改写。
fn unlimited_or_settle(
    configured: Option<u64>,
    cap: u64,
    default: u64,
    key: &'static str,
    overrides: &mut Vec<Override>,
) -> u64 {
    match configured {
        None => default.min(cap),
        Some(0) => {
            overrides.push(Override::new(key, 0, cap, OverrideReason::ProfileCap));
            cap
        }
        Some(value) if value > cap => {
            overrides.push(Override::new(key, value, cap, OverrideReason::ProfileCap));
            cap
        }
        Some(value) => value,
    }
}

/// 档位与上限一起传：加载期检查与运行期预算都读这一份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeploymentCaps {
    pub profile: DeploymentProfile,
    pub caps: Caps,
}

impl DeploymentCaps {
    pub fn new(profile: DeploymentProfile, caps: Caps) -> DeploymentCaps {
        DeploymentCaps { profile, caps }
    }

    /// 不限：只给「已准入」路径与结构测试。
    #[cfg(test)]
    pub fn unbounded() -> DeploymentCaps {
        DeploymentCaps {
            profile: DeploymentProfile::Server,
            caps: Caps::unbounded(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::settings::Settings;

    #[test]
    fn auto_derives_the_profile_from_the_memory_budget() {
        assert_eq!(
            DeploymentProfile::from_budget(64 * MIB),
            DeploymentProfile::Edge
        );
        assert_eq!(
            DeploymentProfile::from_budget(256 * MIB),
            DeploymentProfile::Pc
        );
        assert_eq!(
            DeploymentProfile::from_budget(4 * 1024 * MIB),
            DeploymentProfile::Server
        );
    }

    #[test]
    fn the_table_matches_the_spec() {
        let edge = Caps::table(DeploymentProfile::Edge);
        assert_eq!(edge.max_nodes, 64);
        assert_eq!(edge.journal_max_bytes, MIB);
        assert_eq!(edge.max_depth, 8);
        assert_eq!(edge.journal_max_event_bytes, 64 * 1024);
        assert_eq!(edge.output_inline_bytes, 4 * 1024);
        assert_eq!(edge.eval_max_ops, 50_000);
        assert_eq!(edge.eval_max_collection_items, 1_000);
        assert_eq!(edge.eval_max_reduce_bytes, MIB as usize);

        let pc = Caps::table(DeploymentProfile::Pc);
        assert_eq!(pc.eval_max_ops, 5_000_000, "pc 必须够 1 MiB 文本按行聚合");
        assert_eq!(pc.eval_max_collection_items, 200_000);
        assert_eq!(pc.eval_max_reduce_bytes, 16 * MIB as usize);

        let server = Caps::table(DeploymentProfile::Server);
        assert_eq!(server.max_nodes, 128);
        assert_eq!(server.max_depth, 64);
        assert_eq!(server.journal_max_bytes, 64 * MIB);
        assert_eq!(server.journal_max_event_bytes, 16 * MIB);
        assert_eq!(server.output_inline_bytes, 64 * 1024);
        assert_eq!(server.eval_max_ops, 10_000_000);
        assert_eq!(server.eval_max_collection_items, 1_000_000);
        assert_eq!(server.eval_max_reduce_bytes, 1024 * MIB as usize);
    }

    #[test]
    fn unbounded_caps_every_new_field_at_its_maximum() {
        let caps = Caps::unbounded();
        assert_eq!(caps.max_nodes, u32::MAX);
        assert_eq!(caps.max_depth, u32::MAX);
        assert_eq!(caps.journal_max_events, u64::MAX);
        assert_eq!(caps.journal_max_bytes, u64::MAX);
        assert_eq!(caps.journal_max_event_bytes, u64::MAX);
        assert_eq!(caps.output_inline_bytes, u64::MAX);
        assert_eq!(caps.eval_max_ops, usize::MAX);
        assert_eq!(caps.eval_max_collection_items, usize::MAX);
        assert_eq!(caps.eval_max_reduce_bytes, usize::MAX);
    }

    #[test]
    fn a_smaller_budget_shrinks_the_table_but_never_below_the_floor() {
        let half = Caps::for_budget(DeploymentProfile::Edge, 64 * MIB);
        assert_eq!(half.max_nodes, 32);
        assert_eq!(half.journal_max_bytes, 512 * 1024);
        assert_eq!(half.journal_max_event_bytes, 32 * 1024);
        assert_eq!(half.output_inline_bytes, 2 * 1024);
        // 求值预算不随内存缩放（#915）：档位表写多少就是多少。
        assert_eq!(half.eval_max_ops, 50_000);
        assert_eq!(half.eval_max_collection_items, 1_000);
        assert_eq!(half.eval_max_reduce_bytes, MIB as usize);

        let tiny = Caps::for_budget(DeploymentProfile::Edge, 1);
        assert_eq!(tiny.max_nodes, 8);
        assert_eq!(tiny.max_depth, 2);
        assert_eq!(tiny.journal_max_bytes, 256 * 1024);
        assert_eq!(tiny.journal_max_events, 1_000);
        assert_eq!(tiny.journal_max_event_bytes, 4 * 1024);
        assert_eq!(tiny.output_inline_bytes, 1024);
        assert_eq!(tiny.eval_max_ops, 50_000);
        assert_eq!(tiny.eval_max_collection_items, 1_000);
        assert_eq!(tiny.eval_max_reduce_bytes, MIB as usize);
    }

    /// #915：求值预算跟档位走，不随内存预算缩。512 MiB 的 server 仍是 1M 项 /
    /// 10M 步，operator 在配置里写 1M 能生效，而不是被压到 250k。
    #[test]
    fn the_eval_budget_follows_the_profile_not_the_memory_budget() {
        let scaled = Caps::for_budget(DeploymentProfile::Server, 512 * MIB);
        let table = Caps::table(DeploymentProfile::Server);
        assert_eq!(scaled.eval_max_ops, table.eval_max_ops);
        assert_eq!(
            scaled.eval_max_collection_items,
            table.eval_max_collection_items
        );
        assert_eq!(scaled.eval_max_reduce_bytes, table.eval_max_reduce_bytes);
        // 和内存相关的项仍然按比例缩：1/4 预算 → 1/4 journal 字节。
        assert_eq!(scaled.journal_max_bytes, table.journal_max_bytes / 4);
    }

    #[test]
    fn a_larger_budget_never_widens_the_table() {
        let wide = Caps::for_budget(DeploymentProfile::Edge, 16 * 1024 * MIB);
        assert_eq!(wide, Caps::table(DeploymentProfile::Edge));
    }

    #[test]
    fn defaults_are_lowered_to_the_profile_without_a_rewrite() {
        let settings = Settings::default();
        let document_defaults = settings.flow();

        let (edge, overrides) = Caps::table(DeploymentProfile::Edge).derive_flow(&settings);
        assert!(overrides.is_empty(), "defaults are not rewrites");
        assert_eq!(edge.journal.max_events, 5_000);
        assert_eq!(edge.journal.max_bytes, MIB);
        assert_eq!(edge.journal.max_event_bytes, 64 * 1024);
        assert_eq!(
            edge.output_inline_bytes,
            4 * 1024,
            "edge lowers the default"
        );
        assert_eq!(edge.eval.max_ops, 50_000, "edge lowers the eval default");
        assert_eq!(
            edge.eval.max_collection_items,
            document_defaults.eval.max_collection_items
        );
        assert_eq!(
            edge.eval.max_reduce_bytes,
            document_defaults.eval.max_reduce_bytes
        );

        let (server, overrides) = Caps::table(DeploymentProfile::Server).derive_flow(&settings);
        assert!(overrides.is_empty());
        assert_eq!(
            server.journal.max_events,
            document_defaults.journal.max_events
        );
        assert_eq!(
            server.journal.max_bytes,
            document_defaults.journal.max_bytes
        );
        assert_eq!(
            server.journal.max_event_bytes,
            document_defaults.journal.max_event_bytes
        );
        assert_eq!(
            server.output_inline_bytes,
            document_defaults.output_inline_bytes
        );
        assert_eq!(server.eval, document_defaults.eval);
    }

    #[test]
    fn clamping_records_every_rewrite() {
        let settings = Settings {
            flow_journal_max_events: Some(1_000_000),
            flow_journal_max_bytes: Some(0),
            flow_journal_max_event_bytes: Some(100_000),
            flow_output_inline_bytes: Some(1_000_000),
            flow_eval_max_ops: Some(100_000),
            flow_eval_max_collection_items: Some(5_000),
            flow_eval_max_reduce_bytes: Some(8 * MIB as usize),
            ..Settings::default()
        };
        let (clamped, overrides) = Caps::table(DeploymentProfile::Edge).derive_flow(&settings);
        assert_eq!(clamped.journal.max_events, 5_000);
        assert_eq!(clamped.journal.max_bytes, MIB);
        assert_eq!(clamped.journal.max_event_bytes, 64 * 1024);
        assert_eq!(clamped.output_inline_bytes, 4 * 1024);
        assert_eq!(clamped.eval.max_ops, 50_000);
        assert_eq!(clamped.eval.max_collection_items, 1_000);
        assert_eq!(clamped.eval.max_reduce_bytes, MIB as usize);
        assert_eq!(overrides.len(), 7);
        assert_eq!(overrides[0].key, "flow_journal_max_events");
        assert_eq!(overrides[0].configured, 1_000_000);
        assert_eq!(overrides[0].effective, 5_000);
        assert_eq!(overrides[1].key, "flow_journal_max_bytes");
        assert_eq!(overrides[1].configured, 0);
        assert_eq!(overrides[1].effective, MIB);
        assert_eq!(overrides[2].key, "flow_journal_max_event_bytes");
        assert_eq!(overrides[2].configured, 100_000);
        assert_eq!(overrides[2].effective, 64 * 1024);
        assert_eq!(overrides[3].key, "flow_output_inline_bytes");
        assert_eq!(overrides[3].configured, 1_000_000);
        assert_eq!(overrides[3].effective, 4 * 1024);
        assert_eq!(overrides[4].key, "flow_eval_max_ops");
        assert_eq!(overrides[4].configured, 100_000);
        assert_eq!(overrides[4].effective, 50_000);
        assert_eq!(overrides[5].key, "flow_eval_max_collection_items");
        assert_eq!(overrides[5].configured, 5_000);
        assert_eq!(overrides[5].effective, 1_000);
        assert_eq!(overrides[6].key, "flow_eval_max_reduce_bytes");
        assert_eq!(overrides[6].configured, 8 * MIB);
        assert_eq!(overrides[6].effective, MIB);
        assert!(overrides
            .iter()
            .all(|row| row.reason == OverrideReason::ProfileCap));
    }

    #[test]
    fn values_inside_the_caps_are_left_alone() {
        let settings = Settings {
            flow_journal_max_events: Some(1_000),
            flow_journal_max_bytes: Some(512 * 1024),
            flow_journal_max_event_bytes: Some(16 * 1024),
            flow_output_inline_bytes: Some(2_048),
            flow_eval_max_ops: Some(40_000),
            flow_eval_max_collection_items: Some(500),
            flow_eval_max_reduce_bytes: Some(512 * 1024),
            ..Settings::default()
        };
        let (clamped, overrides) = Caps::table(DeploymentProfile::Edge).derive_flow(&settings);
        assert!(overrides.is_empty());
        assert_eq!(clamped.journal.max_events, 1_000);
        assert_eq!(clamped.journal.max_bytes, 512 * 1024);
        assert_eq!(clamped.journal.max_event_bytes, 16 * 1024);
        assert_eq!(clamped.output_inline_bytes, 2_048);
        assert_eq!(clamped.eval.max_ops, 40_000);
        assert_eq!(clamped.eval.max_collection_items, 500);
        assert_eq!(clamped.eval.max_reduce_bytes, 512 * 1024);
    }

    #[test]
    fn a_zero_inline_cap_is_a_choice_not_a_rewrite() {
        // 0 = 一律写 blob；它是合法收窄，档位不把它当「写超」。
        let settings = Settings {
            flow_output_inline_bytes: Some(0),
            ..Settings::default()
        };
        let (flow, overrides) = Caps::table(DeploymentProfile::Edge).derive_flow(&settings);
        assert!(overrides.is_empty());
        assert_eq!(flow.output_inline_bytes, 0);
    }

    #[test]
    fn the_profile_parses_its_three_names() {
        for name in ["edge", "pc", "server"] {
            let profile = DeploymentProfile::parse(name).expect(name);
            assert_eq!(profile.as_str(), name);
        }
        assert!(DeploymentProfile::parse("auto").is_none());
        assert!(DeploymentProfile::parse("Edge").is_none());
    }
}
