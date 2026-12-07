//! 服务契约：一个值（[`Contract`]）+ 两个入口（[`Instance::call`] 完成回调与
//! [`Instance::lifecycle`]）。
//!
//! 契约里没有进程、pid、端口、重启次数——那是实现（adapter）的事。四种运行方式
//! （本机进程、内置、复合、远程）只实现同一个 [`Wire`]，由装配点按
//! [`ImplRef::tag`] 注册的 [`Launcher`] 创建。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::failure::{CallError, Class, Failure, Rejection, Retry};

/// 服务 id。与能力名分开，避免编排里把两者混用。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServiceId(String);

impl ServiceId {
    pub fn new(id: impl Into<String>) -> ServiceId {
        ServiceId(id.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 能力名。在一条 `surface` 内唯一。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CapabilityName(String);

impl CapabilityName {
    pub fn new(name: impl Into<String>) -> CapabilityName {
        CapabilityName(name.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 一次调用会改变什么。编排的重试决策先看它，再看失败类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// 无副作用：重试总是安全的。
    ///
    /// 只有内核的单测构造它（`surface_is_sorted_so_projections_are_stable`）；
    /// 生产里所有能力都是 `Read` 或 `Write`。
    #[cfg_attr(not(test), allow(dead_code))]
    Pure,
    /// 只读：重试安全。
    Read,
    /// 有副作用：只有 `idempotent` 为真时才能自动重试。
    Write,
}

/// 一项能力。能力面是**显式声明**的，不从被调服务推导。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    pub name: CapabilityName,
    pub desc: String,
    /// 入参的 JSON Schema（可选：没声明就不校验）。
    pub input_schema: Option<Value>,
    /// 出参的 JSON Schema（可选：`None` = 未声明，输出原样透传）。
    ///
    /// 只做声明与投影：内核不按它校验返回值（见 #260 的 Out of Scope）。
    pub output_schema: Option<Value>,
    pub effect: Effect,
    /// 同一 `idempotency` 键重复调用是否等价于一次（决定能不能自动重试）。
    pub idempotent: bool,
    /// 这项能力在调用期间会投递事件（#523）。v1 只声明真假，事件 schema
    /// 留给后续；编辑器据此画 stream 端口。
    pub stream: bool,
}

/// 健康探测方式。默认 `ExitOnly`：进程退出即不健康，不需要实现作答。
///
/// 义务模型里的「主动探测」（ping / status）两档已删（#325）：没有任何契约
/// 构造它们，`Obligations` 的每个构造点都是 [`Obligations::default`]。将来要做
/// 主动健康探测，在这里加回档位，并在构造点（`registry` / adapter）真正写入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthCheck {
    ExitOnly,
}

/// 生命周期义务。默认 `Process`：进程在即生命周期，不需要实现声明动作。
///
/// 「由 hook 声明生命周期」那一档已删（#325）：manifest 的 `lifecycle` 是真的，
/// 但没人把它写进 `Obligations`，而 ADR-0015 把 exec 服务的生命周期交给了监督
/// 槽——槽对 `Ensure` / `Quiesce` 直接拒绝，动作由 daemon 执行，不经 Wire。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleObligation {
    Process,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obligations {
    pub health: HealthCheck,
    pub lifecycle: LifecycleObligation,
    pub one_shot: bool,
}

impl Default for Obligations {
    fn default() -> Self {
        Obligations {
            health: HealthCheck::ExitOnly,
            lifecycle: LifecycleObligation::Process,
            one_shot: false,
        }
    }
}

/// Contract-wide concurrency ceiling. The slot uses the same value as its
/// in-flight bound, so the contract cannot promise more than the carrier
/// enforces.
pub const MAX_IN_FLIGHT: usize = 64;

/// 调用与并发的硬上限。来自 `kernel` 的默认值，可被契约覆盖。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// 一次调用的内联参数上限；更大的内容必须走 `$blob` 引用。
    pub max_inline: usize,
    pub max_in_flight: usize,
    pub default_timeout: Duration,
    /// 调用方给的 timeout 超过它就被压到这里。
    pub max_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_inline: 1024 * 1024,
            max_in_flight: MAX_IN_FLIGHT,
            default_timeout: Duration::from_secs(30),
            max_timeout: Duration::from_secs(300),
        }
    }
}

/// 契约：一个服务对外承诺的全部内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contract {
    pub id: ServiceId,
    pub version: String,
    surface: Vec<Capability>,
    pub obligations: Obligations,
    /// 它**可能**给出的失败类别子集；越界的类别会被归一为
    /// [`Class::ImplementationError`]。
    pub failures: Vec<Class>,
    pub limits: Limits,
}

impl Contract {
    /// 规范化：`surface` 按能力名排序，保证三处投影的输出稳定。
    pub fn new(
        id: ServiceId,
        version: impl Into<String>,
        surface: Vec<Capability>,
        obligations: Obligations,
        failures: Vec<Class>,
        limits: Limits,
    ) -> Contract {
        let mut surface = surface;
        surface.sort_by(|left, right| left.name.cmp(&right.name));
        Contract {
            id,
            version: version.into(),
            surface,
            obligations,
            failures,
            limits,
        }
    }

    pub fn surface(&self) -> &[Capability] {
        &self.surface
    }

    pub fn capability(&self, name: &CapabilityName) -> Option<&Capability> {
        self.surface
            .iter()
            .find(|capability| &capability.name == name)
    }

    /// 契约自身是否合法：能力名唯一、失败类别子集非空、上限单调。
    pub fn validate(&self) -> Result<(), String> {
        if self.id.as_str().is_empty() {
            return Err("contract: service id is empty".into());
        }
        for pair in self.surface.windows(2) {
            if pair[0].name == pair[1].name {
                return Err(format!(
                    "contract {}: duplicate capability {}",
                    self.id.as_str(),
                    pair[0].name.as_str()
                ));
            }
        }
        if self.failures.is_empty() {
            return Err(format!(
                "contract {}: declares no failure class",
                self.id.as_str()
            ));
        }
        if self.limits.max_inline == 0 {
            return Err(format!("contract {}: max_inline is zero", self.id.as_str()));
        }
        if self.limits.default_timeout > self.limits.max_timeout {
            return Err(format!(
                "contract {}: default_timeout exceeds max_timeout",
                self.id.as_str()
            ));
        }
        Ok(())
    }

    /// The caller-boundary checks every carrier shares: the capability is on
    /// the surface, the timeout is positive, the arguments fit inline, and the
    /// timeout is clamped to the contract ceiling.
    ///
    /// A [`Rejection`] means the call never reached an implementation, so no
    /// completion fires. [`Instance::call`] and the one-shot carrier (#624)
    /// share this so a tool-only call is refused with the same shapes as a
    /// slot call.
    pub(crate) fn prepare(&self, invocation: &mut Invocation) -> Result<(), Rejection> {
        if self.capability(&invocation.capability).is_none() {
            return Err(Rejection::UnknownCapability {
                capability: invocation.capability.as_str().to_string(),
            });
        }
        if invocation.timeout.is_zero() {
            return Err(Rejection::BadArguments {
                detail: "timeout must be greater than zero".into(),
            });
        }
        let inline = inline_len(&invocation.arguments);
        if inline > self.limits.max_inline {
            return Err(Rejection::BadArguments {
                detail: format!(
                    "arguments are {} bytes inline, limit is {}",
                    inline, self.limits.max_inline
                ),
            });
        }
        // 超出上限按上限计：防呆，不是调用方错误。
        if invocation.timeout > self.limits.max_timeout {
            invocation.timeout = self.limits.max_timeout;
        }
        Ok(())
    }
}

/// 实现引用：`tag` 决定由哪个 [`Launcher`] 创建，`binding` 只有那个 launcher 看得懂。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplRef {
    pub tag: String,
    pub binding: Value,
}

/// 生命周期动词。健康走 `Probe`，不是第三个入口，也不是保留能力。
///
/// 生产实现了 `lifecycle` 却没有调用者：`SlotWire` 把 Ensure / Quiesce 转成
/// `implementation_error`（ADR-0015 把 exec 服务的生命周期交给监督槽），
/// `BuiltinWire` 会作答。真正发起这三个动词的只有 `conformance`。
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Ensure,
    Quiesce,
    Probe,
}

/// 生命周期动词的结局。它是**状态**，不是值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    Live,
    Ready,
    Degraded(String),
    Stopped,
}

/// 服务级健康读数。`Settled` 是 lifecycle 动词的结局；`Health` 是对外读数。
/// 四态与 `Settled` 相同：`Live` 只说明进程活着，`Ready` / `Degraded` 才可接受调用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    pub state: Settled,
}

impl Health {
    pub fn from_settled(state: Settled) -> Health {
        Health { state }
    }

    pub fn state(&self) -> &Settled {
        &self.state
    }

    /// 进程还在：`Live` / `Ready` / `Degraded`。
    ///
    /// 只有测试读它（`conformance` 与内核单测）；生产按 `Settled` 的四个值直接分支。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_alive(&self) -> bool {
        !matches!(self.state, Settled::Stopped)
    }

    /// 能接受调用：`Ready` / `Degraded`。
    ///
    /// 同 [`Health::is_alive`]：只有测试读它。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_usable(&self) -> bool {
        matches!(self.state, Settled::Ready | Settled::Degraded(_))
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, Settled::Ready)
    }
}

/// 一次调用的结果。
///
/// 只有值这一档。流式回复那一档已删（#325）：它没有任何构造点，两处匹配都只是
/// 把收到它当实现错误拒绝。真做流式时在这里加回档位，并同时接上生产端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Value(Value),
}

/// 协作式取消：调用方置位，实现自行决定何时观察。取消后不得返回 `Ok`。
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// 只有 `conformance` 会主动取消（它断言「取消后不得返回 Ok」）；生产里
    /// 取消还没有驱动者。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// 一次调用的资源预算。`timeout` 是硬截止；这里放“还能花多少”的上限。
/// 内核只透传，不解释；adapter / 编排按字段执行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Budget {
    /// 允许触发的子调用 / 步骤数；`None` = 不限。
    pub steps: Option<u32>,
    /// 允许写回 / 流出的字节数；`None` = 契约的 `limits.max_inline`。
    pub bytes: Option<usize>,
}

/// 进度关联 token，与 MCP 的 `progressToken` 同义。
/// 内核只透传；进度事件由 adapter / 服务器投递。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProgressToken(String);

impl ProgressToken {
    pub fn new(token: impl Into<String>) -> ProgressToken {
        ProgressToken(token.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 子流的父引用：父 run 与父 step（#589）。只用于记录与取消传播，
/// 不进表达式面。
///
/// #700 起还带上这次派发的坐标（attempt / item / round）与预分配给子 run 的
/// id：子 run 的记录与 journal 靠它们指回「哪一次派发」，恢复才能确定性重接。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParentRef {
    pub run: String,
    pub step: String,
    /// 父 step 的 attempt（1 起）；非 flow 调用为 0。
    pub attempt: u32,
    /// loop item 下标。
    pub item: Option<u64>,
    /// repeat 轮次（1 起）。
    pub round: Option<u64>,
    /// 预分配给子 run 的 id；非复合调用为 `None`。
    pub child: Option<String>,
}

/// 谁发起了这次调用。
///
/// 流和插件各有自己的数据目录，builtin 用它决定默认根；外部调用（MCP /
/// CLI / API）没有身份，只按配置追加的根授权。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caller {
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    Flow(String),
    /// Plugin→builtin calls do not exist yet; the variant keeps the permission
    /// model ready for that path.
    #[allow(dead_code)]
    Plugin(String),
}

impl Caller {
    pub fn id(&self) -> &str {
        match self {
            Caller::Flow(id) | Caller::Plugin(id) => id,
        }
    }
}

/// 一次调用：能力名、参数、期限 / 预算，以及可选的幂等键、进度 token 与 trace。
#[derive(Debug, Clone)]
pub struct Invocation {
    pub capability: CapabilityName,
    pub arguments: Value,
    /// 调用方给的时限预算；内核到点即判 [`Class::Timeout`]，实现不得延长。
    pub timeout: Duration,
    /// 调用方身份；builtin 用它选默认数据根。
    pub caller: Option<Caller>,
    /// 调用方愿意为这次调用花的资源上限；内核只透传。
    ///
    /// 只有内核自己的单测读写它；生产还没有按预算裁事的执行器。
    #[cfg_attr(not(test), allow(dead_code))]
    pub budget: Budget,
    /// 自动重试的幂等键：同一个键重复调用等价于一次（仅当能力 `idempotent`）。
    ///
    /// ADR-0013 规定信封可带它。flow 的 step 派发与恢复重试会填它（#692）；
    /// 插件帧目前只带 progressToken，能力端还看不到这个键。
    #[allow(dead_code)]
    pub idempotency: Option<String>,
    /// 进度关联 token；`None` = 调用方不要进度。
    pub progress: Option<ProgressToken>,
    /// 这次调用所属管理请求的号（`call=N`）：槽的超时行与 hook 日志的起始行
    /// 用它把一条失败接回 `svcd.log`。
    ///
    /// ADR-0013 规定信封可带它；#348 起 `Daemon` 在每次 `tools/call` 时填入调用
    /// 号。它只停在宿主内部——插件帧的 `params._meta` 仍然只有 progressToken。
    pub trace: Option<String>,
    pub cancel: CancelToken,
    /// 父 run / 父 step；每个 step 调用都会填，只有复合服务（子流）会用到（#589）。
    ///
    /// 类型在 lean 构建里也要编（`Invocation` 是共享信封），但只有一个 feature
    /// 会读写它。
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub parent: Option<ParentRef>,
}

impl Invocation {
    pub fn new(capability: impl Into<String>, arguments: Value, timeout: Duration) -> Invocation {
        Invocation {
            capability: CapabilityName::new(capability),
            arguments,
            timeout,
            caller: None,
            budget: Budget::default(),
            idempotency: None,
            progress: None,
            trace: None,
            cancel: CancelToken::default(),
            parent: None,
        }
    }

    /// 标记这次调用来自某条流或某个插件；内置能力据此给默认数据根。
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub fn with_caller(mut self, caller: Caller) -> Invocation {
        self.caller = Some(caller);
        self
    }

    /// 标记这次调用是父 run 的哪一步发起的（#589）。
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub fn with_parent(mut self, parent: ParentRef) -> Invocation {
        self.parent = Some(parent);
        self
    }

    /// 设置预算。只有内核单测用它（`invocation_carries_budget_and_progress`）；
    /// 生产还没有按预算裁事的执行器。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_budget(mut self, budget: Budget) -> Invocation {
        self.budget = budget;
        self
    }

    /// 设置进度 token。生产直接写 `invocation.progress`，不走这个 builder；
    /// 只有上面那个单测用它。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_progress(mut self, token: ProgressToken) -> Invocation {
        self.progress = Some(token);
        self
    }
}

/// 一次调用的完成回调。实现可以在 `call` 返回后调用它，也可以同步调用。
pub type ReplySink = Box<dyn FnOnce(Result<Reply, Failure>) + Send + 'static>;

/// 调用期间的一个事件：进度通知或一个数据块。
///
/// 结果仍由 [`Reply`] 交付；事件只描述「调用进行到哪了 / 又产生了什么」，
/// 不替代最终结果。没有消费者时调用方传 `None`，实现不产生事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub kind: EventKind,
    pub data: Value,
}

/// 事件的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// MCP 的 `notifications/progress`：`progress` / `total` / `message`。
    Progress,
    /// 生产者产生的一个数据块；内置流能力用它投递流内容。
    ///
    /// 真实生产者是 #521 的 `url.sse` / `url.ws`。
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    Data,
}

impl EventKind {
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Progress => "progress",
            EventKind::Data => "data",
        }
    }
}

/// 一次调用的事件投递回调。与 `done` 同层：实现可以在 `call` 返回后继续投递，
/// 直到 `done` 触发。没有消费者时传 `None`。
pub type EventSink = Box<dyn Fn(Event) + Send + 'static>;

/// 运行实现唯一需要实现的两个入口。
pub trait Wire {
    /// 开始一次调用。返回 `Err(Rejection)` 表示调用没有被尝试；失败通过
    /// `done` 交付，因为实现可能在另一个线程/事件循环上完成。事件通过
    /// `events` 投递，可以在 `done` 之前任意时刻调用。
    fn call(
        &mut self,
        invocation: Invocation,
        events: Option<EventSink>,
        done: ReplySink,
    ) -> Result<(), Rejection>;
    /// 生产还没有驱动这个入口（见 [`Control`]）；`conformance` 用它断言实现
    /// 是「自己拥有生命周期」还是「委托给别人」。
    #[cfg_attr(not(test), allow(dead_code))]
    fn lifecycle(&mut self, control: Control) -> Result<Settled, Failure>;
}

/// 一个运行中的服务：契约 + 实现。内核在两个入口上做本地拒绝与归一。
pub struct Instance {
    contract: Contract,
    wire: Box<dyn Wire>,
}

impl Instance {
    /// 创建前先校验契约：不合法的契约不该有实例。
    pub fn new(contract: Contract, wire: Box<dyn Wire>) -> Result<Instance, String> {
        contract.validate()?;
        Ok(Instance { contract, wire })
    }

    /// 调用。三种情况**不会**到达实现：能力不在能力面、参数超内联上限、
    /// timeout 为零——它们返回 [`Rejection`]，不带失败类别。结果（成功或失败）
    /// 一律通过 `done` 交付，因为实现可能是异步的；事件通过 `events` 投递。
    pub fn call(
        &mut self,
        mut invocation: Invocation,
        events: Option<EventSink>,
        done: ReplySink,
    ) -> Result<(), Rejection> {
        self.contract.prepare(&mut invocation)?;
        let failures = self.contract.failures.clone();
        let done: ReplySink = Box::new(move |outcome| done(normalize(&failures, outcome)));
        self.wire.call(invocation, events, done)
    }

    /// Test-only blocking adapter over [`Instance::call`]. Production paths must
    /// use the completion callback so the daemon event loop never blocks.
    #[cfg(test)]
    pub fn call_blocking(&mut self, invocation: Invocation) -> Result<Reply, CallError> {
        let timeout = invocation.timeout;
        let (tx, rx) = std::sync::mpsc::channel();
        self.call(
            invocation,
            None,
            Box::new(move |outcome| {
                let _ = tx.send(outcome);
            }),
        )
        .map_err(CallError::Rejected)?;
        match rx.recv_timeout(timeout.saturating_add(Duration::from_secs(1))) {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(failure)) => Err(CallError::Failed(failure)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                panic!("adapter did not call the completion sink before the test deadline")
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("adapter dropped the completion sink without calling it")
            }
        }
    }

    /// 生产还没有驱动它（见 [`Wire::lifecycle`]）；`conformance` 用它断言
    /// 实现的生命周期行为。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn lifecycle(&mut self, control: Control) -> Result<Settled, CallError> {
        self.wire.lifecycle(control).map_err(CallError::Failed)
    }
}

/// A failure class the contract does not declare is normalized to
/// `ImplementationError`: the implementation either lied or the contract is
/// missing a class. [`Instance::call`] and the one-shot carrier (#624) share
/// this so a hook failure keeps the same class on both paths.
///
/// `Cancelled` is the one exception. It is the kernel's class for a caller that
/// hung up (ADR-0013: "Cancelled 只用于调用方主动取消"), not something an
/// implementation may claim — [`Failure::from_plugin_error`] already turns a
/// plugin-supplied `cancelled` into `ImplementationError` before it reaches
/// here. Normalizing it away would report "the implementation lied" when the
/// caller is the one who left (#632).
pub(crate) fn normalize(
    failures: &[Class],
    outcome: Result<Reply, Failure>,
) -> Result<Reply, Failure> {
    match outcome {
        Ok(reply) => Ok(reply),
        Err(failure) if failure.class == Class::Cancelled => Err(failure),
        Err(failure) if failures.contains(&failure.class) => Err(failure),
        Err(failure) => Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            format!(
                "undeclared failure class {}: {}",
                failure.class.as_str(),
                failure.detail
            ),
        )),
    }
}

/// 内联参数的字节数。用序列化长度，因为它就是线格式的代价。
pub fn inline_len(arguments: &Value) -> usize {
    serde_json::to_vec(arguments)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX)
}

/// 装配点注册：`tag` → 创建实现的工厂。新增运行载体只加一个 launcher。
pub trait Launcher: Send + Sync {
    fn launch(&self, contract: &Contract, spec: &ImplRef) -> Result<Box<dyn Wire>, Failure>;
}

#[derive(Default)]
pub struct Launchers {
    by_tag: HashMap<String, Box<dyn Launcher>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LaunchError {
    UnknownTag(String),
    Failed(Failure),
}

impl LaunchError {
    /// A launch is assembly, not a call: an unregistered tag is an
    /// implementation error, while a registered launcher keeps its own class.
    pub(crate) fn into_failure(self) -> Failure {
        match self {
            LaunchError::UnknownTag(tag) => Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("no launcher is registered for tag \"{tag}\""),
            ),
            LaunchError::Failed(failure) => failure,
        }
    }
}

impl Launchers {
    pub fn register(&mut self, tag: impl Into<String>, launcher: Box<dyn Launcher>) {
        self.by_tag.insert(tag.into(), launcher);
    }

    pub fn launch(&self, contract: Contract, spec: &ImplRef) -> Result<Instance, LaunchError> {
        let launcher = self
            .by_tag
            .get(&spec.tag)
            .ok_or_else(|| LaunchError::UnknownTag(spec.tag.clone()))?;
        let wire = launcher
            .launch(&contract, spec)
            .map_err(LaunchError::Failed)?;
        Instance::new(contract, wire).map_err(|detail| {
            LaunchError::Failed(Failure::new(
                Class::ImplementationError,
                super::failure::Retry::Never,
                detail,
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    /// 记录调用次数与最后一次 timeout：用来证明"内核拒绝时实现一次都没被叫到"，
    /// 以及"超上限的 timeout 被压到上限"。
    struct RecordingWire {
        calls: Arc<AtomicUsize>,
        last_timeout: Arc<std::sync::Mutex<Option<Duration>>>,
        reply: Value,
    }

    type RecordingHandle = (
        Box<dyn Wire>,
        Arc<AtomicUsize>,
        Arc<std::sync::Mutex<Option<Duration>>>,
    );

    impl RecordingWire {
        fn boxed(reply: Value) -> RecordingHandle {
            let calls = Arc::new(AtomicUsize::new(0));
            let last_timeout = Arc::new(std::sync::Mutex::new(None));
            let wire = RecordingWire {
                calls: calls.clone(),
                last_timeout: last_timeout.clone(),
                reply,
            };
            (Box::new(wire), calls, last_timeout)
        }
    }

    impl Wire for RecordingWire {
        fn call(
            &mut self,
            invocation: Invocation,
            _events: Option<EventSink>,
            done: ReplySink,
        ) -> Result<(), Rejection> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_timeout.lock().expect("timeout slot") = Some(invocation.timeout);
            done(Ok(Reply::Value(self.reply.clone())));
            Ok(())
        }

        fn lifecycle(&mut self, _control: Control) -> Result<Settled, Failure> {
            Ok(Settled::Ready)
        }
    }

    fn contract_with(limits: Limits) -> Contract {
        Contract::new(
            ServiceId::new("demo"),
            "1.0.0",
            vec![Capability {
                name: CapabilityName::new("status"),
                stream: false,
                desc: "sample".into(),
                input_schema: None,
                output_schema: None,
                effect: Effect::Read,
                idempotent: true,
            }],
            Obligations::default(),
            vec![Class::NotRunning, Class::ImplementationError],
            limits,
        )
    }

    fn instance_with(
        limits: Limits,
    ) -> (
        Instance,
        Arc<AtomicUsize>,
        Arc<std::sync::Mutex<Option<Duration>>>,
    ) {
        let (wire, calls, last_timeout) = RecordingWire::boxed(json!({"ok": true}));
        let instance = Instance::new(contract_with(limits), wire).expect("valid contract");
        (instance, calls, last_timeout)
    }

    #[test]
    fn surface_is_sorted_so_projections_are_stable() {
        let capability = |name: &str| Capability {
            name: CapabilityName::new(name),
            stream: false,
            desc: String::new(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Pure,
            idempotent: true,
        };
        let contract = Contract::new(
            ServiceId::new("demo"),
            "1.0.0",
            vec![capability("zeta"), capability("alpha")],
            Obligations::default(),
            vec![Class::ImplementationError],
            Limits::default(),
        );
        let names: Vec<&str> = contract
            .surface()
            .iter()
            .map(|capability| capability.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "zeta"]);
    }

    #[test]
    fn a_contract_with_duplicate_capabilities_is_invalid() {
        let mut contract = contract_with(Limits::default());
        contract.surface.push(contract.surface[0].clone());
        let error = contract.validate().expect_err("duplicate must be rejected");
        assert!(error.contains("duplicate capability"), "{error}");
    }

    #[test]
    fn an_unknown_capability_is_rejected_without_touching_the_implementation() {
        let (mut instance, calls, _) = instance_with(Limits::default());
        let error = instance
            .call_blocking(Invocation::new("nope", json!({}), Duration::from_secs(1)))
            .expect_err("must be rejected");
        assert!(
            matches!(
                error,
                CallError::Rejected(Rejection::UnknownCapability { ref capability })
                    if capability == "nope"
            ),
            "{error:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "the implementation must not be called"
        );
    }

    #[test]
    fn arguments_over_the_inline_limit_are_rejected_before_the_call() {
        let limits = Limits {
            max_inline: 16,
            ..Limits::default()
        };
        let (mut instance, calls, _) = instance_with(limits);
        let error = instance
            .call_blocking(Invocation::new(
                "status",
                json!({"pad": "x".repeat(64)}),
                Duration::from_secs(1),
            ))
            .expect_err("too large");
        assert!(
            matches!(error, CallError::Rejected(Rejection::BadArguments { .. })),
            "{error:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "the implementation must not be called"
        );
    }

    #[test]
    fn a_zero_timeout_is_rejected() {
        let (mut instance, calls, _) = instance_with(Limits::default());
        let error = instance
            .call_blocking(Invocation::new("status", json!({}), Duration::ZERO))
            .expect_err("zero timeout");
        assert!(
            matches!(error, CallError::Rejected(Rejection::BadArguments { .. })),
            "{error:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_timeout_above_the_ceiling_is_clamped_not_rejected() {
        let limits = Limits {
            default_timeout: Duration::from_secs(5),
            max_timeout: Duration::from_secs(5),
            ..Limits::default()
        };
        let (mut instance, calls, last_timeout) = instance_with(limits);
        instance
            .call_blocking(Invocation::new(
                "status",
                json!({}),
                Duration::from_secs(60),
            ))
            .expect("clamped, not rejected");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let observed = last_timeout
            .lock()
            .expect("timeout slot")
            .expect("observed");
        assert_eq!(observed, Duration::from_secs(5), "clamped to max_timeout");
    }

    #[test]
    fn an_undeclared_failure_class_is_normalized_to_implementation_error() {
        // 契约只声明 NotRunning 与 ImplementationError；实现却报了 Busy。
        let wire = crate::kernel::memory::MemoryWire::new()
            .with_failure("status", Failure::new(Class::Busy, Retry::Never, "busy"));
        let mut instance =
            Instance::new(contract_with(Limits::default()), Box::new(wire)).expect("valid");
        match instance.call_blocking(Invocation::new("status", json!({}), Duration::from_secs(1))) {
            Err(CallError::Failed(failure)) => assert_eq!(
                failure.class,
                Class::ImplementationError,
                "an undeclared class must be normalized, not leaked"
            ),
            other => panic!("expected a normalized failure, got {other:?}"),
        }
    }

    #[test]
    fn a_caller_cancelled_failure_is_not_normalized_away() {
        // The contract deliberately omits Cancelled (a plugin may not claim it),
        // but the kernel emits it for a caller that hung up. Normalizing it
        // would report "the implementation lied" instead (#632).
        let failure = normalize(
            &[Class::NotRunning, Class::ImplementationError],
            Err(Failure::new(
                Class::Cancelled,
                Retry::Never,
                "caller hung up",
            )),
        )
        .expect_err("cancelled");
        assert_eq!(failure.class, Class::Cancelled);
        assert_eq!(failure.detail, "caller hung up");
    }

    #[test]
    fn lifecycle_is_forwarded_to_the_implementation() {
        let (mut instance, _, _) = instance_with(Limits::default());
        assert_eq!(instance.lifecycle(Control::Ensure), Ok(Settled::Ready));
        assert_eq!(instance.lifecycle(Control::Probe), Ok(Settled::Ready));
    }

    #[test]
    fn an_unregistered_tag_is_a_launch_error_not_a_call_failure() {
        let launchers = Launchers::default();
        let outcome = launchers.launch(
            contract_with(Limits::default()),
            &ImplRef {
                tag: "wasm".into(),
                binding: json!({}),
            },
        );
        match outcome {
            Err(LaunchError::UnknownTag(tag)) => assert_eq!(tag, "wasm"),
            Err(other) => panic!("unexpected launch error: {other:?}"),
            Ok(_) => panic!("an unregistered tag must fail to launch"),
        }
    }

    #[test]
    fn a_launch_error_projects_to_a_kernel_failure() {
        let failure = LaunchError::UnknownTag("wasm".into()).into_failure();
        assert_eq!(failure.class, Class::ImplementationError);
        assert_eq!(failure.retry, Retry::Never);
        assert!(failure.detail.contains("wasm"), "{}", failure.detail);
    }

    #[test]
    fn invocation_carries_budget_and_progress() {
        let invocation = Invocation::new("status", json!({}), Duration::from_secs(1))
            .with_budget(Budget {
                steps: Some(3),
                bytes: Some(4096),
            })
            .with_progress(ProgressToken::new("t1"));

        assert_eq!(invocation.budget.steps, Some(3));
        assert_eq!(invocation.budget.bytes, Some(4096));
        assert_eq!(
            invocation.progress.as_ref().map(ProgressToken::as_str),
            Some("t1")
        );
        assert_eq!(
            Invocation::new("status", json!({}), Duration::from_secs(1)).budget,
            Budget::default()
        );
    }

    #[test]
    fn health_classifies_live_ready_degraded_and_stopped() {
        let live = Health::from_settled(Settled::Live);
        assert!(live.is_alive());
        assert!(!live.is_usable(), "alive is not yet ready");
        assert!(!live.is_ready());

        let ready = Health::from_settled(Settled::Ready);
        assert!(ready.is_alive());
        assert!(ready.is_usable());
        assert!(ready.is_ready());

        let degraded = Health::from_settled(Settled::Degraded("disk".into()));
        assert!(degraded.is_alive());
        assert!(degraded.is_usable());
        assert!(!degraded.is_ready());

        let stopped = Health::from_settled(Settled::Stopped);
        assert!(!stopped.is_alive());
        assert!(!stopped.is_usable());
        assert!(!stopped.is_ready());
    }
}
