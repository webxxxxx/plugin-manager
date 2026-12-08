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
//! 数值取自 §23.3 的表，标 provisional：校准由 #747 的实测负责。内存预算比
//! 档位预期小时按比例缩小，避免在 64 MiB 的 edge 设备上承诺 128 MiB 档位的
//! 数值；放大则永远不发生。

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
/// 覆盖 §23.3 里能落到 v4 的维度：静态图规模（节点、深度，加载期拒绝文档）
/// 与 journal 上限。v1 的调用数、并行 step、缓存条目随 v1 执行器删除；§23.3
/// 的 loop items 在 v4 没有对应节点（循环由 `recursion` 的 `max_calls` 表达），
/// 事件缓冲的上级仍是引擎常量（每 step 256 条 / 64 KiB、每 run 256 KiB），
/// 都不在这里伪造一个没有消费方的字段。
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
}

impl Caps {
    /// §23.3 的档位表（provisional，校准见 #747）。`server` 的 journal 与缓存
    /// 在规格里是「可配」，这里取一个宽容默认。
    pub fn table(profile: DeploymentProfile) -> Caps {
        match profile {
            DeploymentProfile::Edge => Caps {
                max_nodes: 64,
                max_depth: 8,
                journal_max_events: 5_000,
                journal_max_bytes: MIB,
            },
            DeploymentProfile::Pc => Caps {
                max_nodes: 128,
                max_depth: 32,
                journal_max_events: 50_000,
                journal_max_bytes: 16 * MIB,
            },
            DeploymentProfile::Server => Caps {
                max_nodes: 128,
                max_depth: 64,
                journal_max_events: 200_000,
                journal_max_bytes: 64 * MIB,
            },
        }
    }

    /// 表值按内存预算缩小：预算达到档位预期时原样，低于时按比例线性缩小，
    /// 每一项有下限（再小就只剩「能跑」的骨架）。永不放大的原因：档位上限是
    /// 部署承诺，operator 调大 `mem_budget_bytes` 不会让 edge 变成 server。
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
    /// 一次改写——它确实是 operator 写的值。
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
        (flow, overrides)
    }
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

        let server = Caps::table(DeploymentProfile::Server);
        assert_eq!(server.max_nodes, 128);
        assert_eq!(server.max_depth, 64);
        assert_eq!(server.journal_max_bytes, 64 * MIB);
    }

    #[test]
    fn a_smaller_budget_shrinks_the_table_but_never_below_the_floor() {
        let half = Caps::for_budget(DeploymentProfile::Edge, 64 * MIB);
        assert_eq!(half.max_nodes, 32);
        assert_eq!(half.journal_max_bytes, 512 * 1024);

        let tiny = Caps::for_budget(DeploymentProfile::Edge, 1);
        assert_eq!(tiny.max_nodes, 8);
        assert_eq!(tiny.max_depth, 2);
        assert_eq!(tiny.journal_max_bytes, 256 * 1024);
        assert_eq!(tiny.journal_max_events, 1_000);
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
    }

    #[test]
    fn clamping_records_every_rewrite() {
        let settings = Settings {
            flow_journal_max_events: Some(1_000_000),
            flow_journal_max_bytes: Some(0),
            ..Settings::default()
        };
        let (clamped, overrides) = Caps::table(DeploymentProfile::Edge).derive_flow(&settings);
        assert_eq!(clamped.journal.max_events, 5_000);
        assert_eq!(clamped.journal.max_bytes, MIB);
        assert_eq!(overrides.len(), 2);
        assert_eq!(overrides[0].key, "flow_journal_max_events");
        assert_eq!(overrides[0].configured, 1_000_000);
        assert_eq!(overrides[0].effective, 5_000);
        assert_eq!(overrides[1].key, "flow_journal_max_bytes");
        assert_eq!(overrides[1].configured, 0);
        assert_eq!(overrides[1].effective, MIB);
        assert!(overrides
            .iter()
            .all(|row| row.reason == OverrideReason::ProfileCap));
    }

    #[test]
    fn values_inside_the_caps_are_left_alone() {
        let settings = Settings {
            flow_journal_max_events: Some(1_000),
            flow_journal_max_bytes: Some(512 * 1024),
            ..Settings::default()
        };
        let (clamped, overrides) = Caps::table(DeploymentProfile::Edge).derive_flow(&settings);
        assert!(overrides.is_empty());
        assert_eq!(clamped.journal.max_events, 1_000);
        assert_eq!(clamped.journal.max_bytes, 512 * 1024);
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
