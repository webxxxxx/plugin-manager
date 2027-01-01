//! `flow/2.0` 的文档模型。
//!
//! 只放 IR 的静态形状：不读 registry、不解析 provider、不执行。
//!
//! 顶层 `bindings` 是可选的定义自带固定绑定（应用 flow；#953），只做形状
//! 校验，provider 是否存在仍由起跑路径解析。

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use super::binding::Bindings;

pub const IR_VERSION: &str = "flow/2.0";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FlowDoc {
    pub ir: String,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub meta: Option<Meta>,
    pub contract: Contract,
    pub interface: Interface,
    #[serde(default, rename = "const")]
    pub constants: BTreeMap<String, Value>,
    pub graph: Graph,
    #[serde(default)]
    pub extensions: BTreeMap<String, Value>,
    #[serde(default)]
    pub requires: Vec<String>,
    /// 定义自带的固定 `uses → provider` 绑定（应用 flow 用）：声明后起 run
    /// 不再接受客户端另行指定；普通 flow 不写这个字段，维持显式绑定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<Bindings>,
    #[serde(default)]
    pub layout: Option<Value>,
}

impl FlowDoc {
    /// 当前 loader 只认 `flow/2.0`。minor 的兼容窗口等真有 2.1 时再开；
    /// 现在接受任意 `flow/2.x` 会把未知 minor 的字段当成合法文档。
    pub fn supported(&self) -> bool {
        self.ir == IR_VERSION
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub desc: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub output: Value,
    #[serde(default)]
    pub params: BTreeMap<String, Param>,
    #[serde(default)]
    pub secrets: Vec<Secret>,
    #[serde(default)]
    pub effect: Effect,
    #[serde(default)]
    pub idempotent: bool,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub requirements: Requirements,
    #[serde(default)]
    pub recursion: Option<RecursionDecl>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Param {
    pub schema: Value,
    #[serde(default)]
    pub default: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    pub name: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub desc: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    #[default]
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default)]
    pub max_nodes: Option<u32>,
    #[serde(default)]
    pub max_depth: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    #[serde(default)]
    pub ui: UiRequirement,
    #[serde(default)]
    pub event_ingress: EventIngress,
    #[serde(default)]
    pub network: NetworkRequirement,
    #[serde(default)]
    pub memory: MemoryRequirement,
    #[serde(default)]
    pub storage: StorageRequirement,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UiRequirement {
    #[default]
    Optional,
    Required,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventIngress {
    #[default]
    Optional,
    Required,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NetworkRequirement {
    #[default]
    None,
    Outbound,
    Inbound,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryRequirement {
    #[default]
    Normal,
    Small,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StorageRequirement {
    #[default]
    Local,
    Shared,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecursionDecl {
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub measure: Option<Value>,
    #[serde(default)]
    pub max_depth: Option<u32>,
    #[serde(default)]
    pub max_calls: Option<u32>,
    /// 护栏触发时的行为；规格只允许 `fail`。
    #[serde(default, rename = "on_exhausted")]
    pub on_exhausted: OnExhausted,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnExhausted {
    #[default]
    Fail,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Interface {
    #[serde(default)]
    pub capability: Option<CapabilityEntry>,
    #[serde(default)]
    pub triggers: Vec<Trigger>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CapabilityEntry {
    pub name: String,
    pub entry: String,
    #[serde(default)]
    pub output: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    pub id: String,
    pub kind: String,
    #[serde(default, alias = "expr")]
    pub cron: Option<String>,
    #[serde(default)]
    pub tz: Option<String>,
    /// `interval` 触发器的周期（秒，>= 1）；`schedule` 用它没有意义。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_secs: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Graph {
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Node {
    Task(TaskNode),
    Activity(ActivityNode),
    Value(ValueNode),
    Region(RegionNode),
    Subflow(SubflowNode),
    Recursion(RecursionNode),
    Human(HumanNode),
    Wait(WaitNode),
    Opaque(OpaqueNode),
}

impl Node {
    pub fn common(&self) -> &NodeCommon {
        match self {
            Node::Task(node) => &node.common,
            Node::Activity(node) => &node.common,
            Node::Value(node) => &node.common,
            Node::Region(node) => &node.common,
            Node::Subflow(node) => &node.common,
            Node::Recursion(node) => &node.common,
            Node::Human(node) => &node.common,
            Node::Wait(node) => &node.common,
            Node::Opaque(node) => &node.common,
        }
    }

    pub fn common_mut(&mut self) -> &mut NodeCommon {
        match self {
            Node::Task(node) => &mut node.common,
            Node::Activity(node) => &mut node.common,
            Node::Value(node) => &mut node.common,
            Node::Region(node) => &mut node.common,
            Node::Subflow(node) => &mut node.common,
            Node::Recursion(node) => &mut node.common,
            Node::Human(node) => &mut node.common,
            Node::Wait(node) => &mut node.common,
            Node::Opaque(node) => &mut node.common,
        }
    }

    pub fn id(&self) -> &str {
        &self.common().id
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Node::Task(_) => "task",
            Node::Activity(_) => "activity",
            Node::Value(_) => "value",
            Node::Region(_) => "region",
            Node::Subflow(_) => "subflow",
            Node::Recursion(_) => "recursion",
            Node::Human(_) => "human",
            Node::Wait(_) => "wait",
            Node::Opaque(_) => "opaque",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct NodeCommon {
    pub id: String,
    /// 节点说明；纯展示信息，不参与执行与内容哈希。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub desc: String,
    #[serde(default, skip_serializing_if = "Join::is_default")]
    pub join: Join,
    #[serde(default)]
    pub on_error: OnError,
    #[serde(default)]
    pub extensions: BTreeMap<String, Value>,
    /// 节点结构没定义的字段。加载期拒绝（`flow.schema`），避免静默丢字段；
    /// `flatten` 之后不能靠 `deny_unknown_fields`，只能在这里收口。
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct TaskNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    pub uses: String,
    #[serde(default = "empty_object", rename = "in")]
    pub input: Value,
    #[serde(default, rename = "out")]
    pub output: Option<Value>,
    #[serde(default)]
    pub policy: Policy,
}

/// 根 run 顶层平铺图里的 durable activity（ADR-0083 §1）。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ActivityNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    pub uses: String,
    #[serde(default = "empty_object", rename = "in")]
    pub input: Value,
    #[serde(default, rename = "out")]
    pub output: Option<Value>,
    #[serde(default)]
    pub policy: Policy,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ValueNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    #[serde(rename = "out")]
    pub output: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct RegionNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    pub mode: RegionMode,
    #[serde(default, rename = "over")]
    pub over: Option<Value>,
    #[serde(default)]
    pub max: Option<u32>,
    #[serde(default)]
    pub parallel: Option<u32>,
    #[serde(default)]
    pub max_failures: Option<u32>,
    #[serde(default)]
    pub body: Graph,
    #[serde(default, rename = "out")]
    pub output: Option<Value>,
    #[serde(default)]
    pub until: Option<Value>,
    #[serde(default)]
    pub state: Option<Value>,
    #[serde(default)]
    pub next: Option<Value>,
    #[serde(default)]
    pub interval_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RegionMode {
    Sequence,
    Parallel,
    Map,
    Loop,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct SubflowNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    pub flow: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default = "empty_object", rename = "in")]
    pub input: Value,
    #[serde(default, rename = "out")]
    pub output: Option<Value>,
    /// 递归调用的策略；cache/gate/stream 在加载期拒绝，timeout/retry 由引擎执行。
    #[serde(default)]
    pub policy: Policy,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct RecursionNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    /// 可省略：缺省 `iterate`；有 `combine` 没写 mode 时按 `recurse`。
    #[serde(default)]
    pub mode: Option<RecursionMode>,
    /// 首轮状态；`iterate` 缺省 = `/input`。序列化为 `in`。
    #[serde(default = "empty_object", rename = "in")]
    pub input: Value,
    #[serde(default)]
    pub max: Option<u32>,
    /// `recurse` 的帧深度上限；1..=64。
    #[serde(default)]
    pub max_depth: Option<u32>,
    /// 整棵递归树的总帧数上限；缺省 10000。
    #[serde(default)]
    pub max_calls: Option<u32>,
    #[serde(default)]
    pub base: Option<Value>,
    #[serde(default)]
    pub base_out: Option<Value>,
    #[serde(default)]
    pub measure: Option<Value>,
    #[serde(default)]
    pub until: Option<Value>,
    #[serde(default)]
    pub next: Option<Value>,
    #[serde(default)]
    pub combine: Option<Value>,
    #[serde(default)]
    pub body: Graph,
    #[serde(default, rename = "out")]
    pub output: Option<Value>,
}

impl RecursionNode {
    /// 规格 §7.4.10 5.4：没写 mode 时，有 `combine` 视为 `recurse`，否则 `iterate`。
    pub fn effective_mode(&self) -> RecursionMode {
        self.mode.unwrap_or_else(|| {
            if self.combine.is_some() {
                RecursionMode::Recurse
            } else {
                RecursionMode::Iterate
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecursionMode {
    #[default]
    Iterate,
    Recurse,
}

/// 暂停回调：`run.paused` commit 后宿主注入暂停上下文调用 `uses` 能力。
/// 回调是 side effect，必须轻量；失败只记日志不影响暂停。v1 仅根 run。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct OnPause {
    pub uses: String,
    #[serde(default = "empty_object", rename = "in")]
    pub input: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HumanNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    pub form: HumanForm,
    /// 审核页只读展示字段：字段名 → 表达式；暂停时求值并写进 `run.paused`。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub display: BTreeMap<String, Value>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub on_timeout: OnTimeout,
    #[serde(default, rename = "out")]
    pub output: Option<Value>,
    /// 暂停回调（`run.paused` commit 后调用）；v1 仅根 run 自身节点生效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_pause: Option<OnPause>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HumanForm {
    pub schema: Value,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnTimeout {
    #[default]
    Fail,
    Cancel,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct WaitNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    #[serde(rename = "for")]
    pub wait_for: WaitFor,
    /// 可选的显式信号表单：只有 `for.signal` 可以声明，复用 human 表单子集；
    /// 声明后 signal payload 按它校验，未声明沿用下游引用推导的 `signal_schema`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<HumanForm>,
    /// `for.signal` 的可选等待超时；到点按 `timeout` 失败节点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// 暂停回调（仅 `for.signal`；v1 仅根 run 自身节点生效）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_pause: Option<OnPause>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum WaitFor {
    Duration { duration_ms: u64 },
    Signal { signal: String },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct OpaqueNode {
    #[serde(flatten)]
    pub common: NodeCommon,
    pub origin: OpaqueOrigin,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct OpaqueOrigin {
    pub format: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub digest: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Policy {
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub retry: Option<RetryPolicy>,
    #[serde(default)]
    pub cache: Option<CachePolicy>,
    #[serde(default)]
    pub gate: bool,
    #[serde(default)]
    pub stream: Option<Value>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicy {
    #[serde(default)]
    pub attempts: Option<u8>,
    #[serde(default)]
    pub backoff_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CachePolicy {
    #[serde(default)]
    pub ttl_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OnError {
    #[default]
    Fail,
    Continue,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub on: EdgeOn,
    #[serde(default)]
    pub when: Option<Value>,
    #[serde(default)]
    pub port: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EdgeOn {
    #[default]
    Success,
    Failure,
    Skipped,
    Settled,
}

/// `join` 接受 `"all"`、`{"mode":"all"}` 与 `{"mode":"quorum","n":2}`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Join {
    #[default]
    All,
    Any,
    Quorum(u32),
    BestEffort,
    NoFailure,
}

impl Join {
    /// 默认的 `all` 不落盘：文档里省略即是它，编辑器与手写文件都保持精简。
    fn is_default(&self) -> bool {
        *self == Join::All
    }
}

/// 序列化必须与 [`Join`] 的反序列化对称：小写字符串，`quorum` 是对象。
/// 这里手写而不是 `derive`，否则 `"All"` 这种变体名会被写进文件、再读不回来。
impl Serialize for Join {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Join::Quorum(n) => {
                let mut object = serializer.serialize_struct("Join", 2)?;
                object.serialize_field("mode", "quorum")?;
                object.serialize_field("n", n)?;
                object.end()
            }
            Join::All => serializer.serialize_str("all"),
            Join::Any => serializer.serialize_str("any"),
            Join::BestEffort => serializer.serialize_str("best_effort"),
            Join::NoFailure => serializer.serialize_str("no_failure"),
        }
    }
}

impl<'de> Deserialize<'de> for Join {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct JoinVisitor;

        impl<'de> Visitor<'de> for JoinVisitor {
            type Value = Join;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("join mode string or object")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Join, E> {
                join_from_str(value).ok_or_else(|| E::custom(format!("unknown join mode {value}")))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Join, A::Error> {
                let mut mode: Option<String> = None;
                let mut count: Option<u32> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "mode" => mode = Some(map.next_value()?),
                        "n" | "count" => count = Some(map.next_value()?),
                        other => {
                            return Err(de::Error::custom(format!("unknown join field {other}")));
                        }
                    }
                }
                let mode = mode.ok_or_else(|| de::Error::custom("join object needs mode"))?;
                match mode.as_str() {
                    "quorum" => {
                        let n = count.ok_or_else(|| de::Error::custom("quorum needs n"))?;
                        Ok(Join::Quorum(n))
                    }
                    other => join_from_str(other)
                        .ok_or_else(|| de::Error::custom(format!("unknown join mode {other}"))),
                }
            }
        }

        deserializer.deserialize_any(JoinVisitor)
    }
}

fn join_from_str(value: &str) -> Option<Join> {
    match value {
        "all" => Some(Join::All),
        "any" => Some(Join::Any),
        "best_effort" => Some(Join::BestEffort),
        "no_failure" => Some(Join::NoFailure),
        _ => None,
    }
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}
