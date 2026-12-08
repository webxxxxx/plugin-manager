//! provider seam（P1-C）：run 起点解析出的绑定指向一个已注册的 provider，
//! router 只按 provider id 派发一次调用。
//!
//! 这里不实现具体 provider（builtin / plugin / script 的适配归 P4/P5），
//! 只定义宿主必须提供的形状：能力声明与一次调用。`timeout` 是**协作式**的：
//! `CallContext::deadline_ms` 传给 provider，由 provider 在调用内部中止；同步
//! 调用没有抢占，引擎不会在 provider 返回后再把结果改判成超时。

use serde_json::Value;

#[cfg(test)]
use std::collections::BTreeMap;

#[cfg(test)]
use super::binding::{self, Bindings, ResolvedBinding};
#[cfg(test)]
use super::doc::Effect;
#[cfg(test)]
use super::engine::CapabilityRouter;
use super::run::RunError;

/// 失败是否允许自动重试。默认 `Never`；只有 provider 明确说「瞬时可重试」
/// 才进入重试策略，安全门（只读 / 幂等写）另算。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    Never,
    Transient,
}

/// 一次 provider 调用的失败。`error` 进 journal，`retry` 只影响本次 run 的重试决策。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallError {
    pub error: RunError,
    pub retry: Retry,
}

impl CallError {
    pub fn never(class: impl Into<String>, detail: impl Into<String>) -> CallError {
        CallError {
            error: RunError {
                class: class.into(),
                detail: detail.into(),
            },
            retry: Retry::Never,
        }
    }

    pub fn transient(class: impl Into<String>, detail: impl Into<String>) -> CallError {
        CallError {
            error: RunError {
                class: class.into(),
                detail: detail.into(),
            },
            retry: Retry::Transient,
        }
    }
}

/// provider 对一条能力需求的声明。一个 provider 只实现一个需求；
/// `requirement` 必须与绑定使用的 `uses` 完全一致。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg(test)]
pub struct ProviderDecl {
    /// provider id，例如 `builtin:url.get`。
    pub id: String,
    /// 实现的 `uses`，例如 `http.get@1`。
    pub requirement: String,
    pub version: String,
    pub effect: Effect,
    pub idempotent: bool,
    /// 调用期间会不会投递 data 块；`stream` 策略只对它生效。
    pub stream: bool,
}

/// 一次调用的上下文。
pub struct CallContext<'a> {
    /// run 内的绝对毫秒时间；`None` 表示没有声明超时。
    pub deadline_ms: Option<u64>,
    /// data 块 sink；只有声明 `stream` 的 provider 会用。返回错误表示收集端
    /// 拒绝（例如 collect 溢出），provider 必须中止并原样返回失败。
    pub sink: Option<&'a mut dyn FnMut(Value) -> Result<(), RunError>>,
}

/// 宿主侧的一条能力实现（测试替身用；生产在 daemon 的宿主桥）。
#[cfg(test)]
pub trait Provider {
    fn decl(&self) -> &ProviderDecl;
    fn call(&mut self, input: &Value, ctx: &mut CallContext<'_>) -> Result<Value, CallError>;
}

/// 进程内的 provider 集合（测试用；P4 的生产 router 在 daemon 的宿主桥）。
#[cfg(test)]
#[derive(Default)]
pub struct ProviderSet {
    providers: BTreeMap<String, Box<dyn Provider>>,
}

#[cfg(test)]
impl ProviderSet {
    pub fn new() -> ProviderSet {
        ProviderSet::default()
    }

    pub fn insert(&mut self, provider: impl Provider + 'static) {
        let id = provider.decl().id.clone();
        self.providers.insert(id, Box::new(provider));
    }

    pub fn decl(&self, id: &str) -> Option<&ProviderDecl> {
        self.providers.get(id).map(|provider| provider.decl())
    }

    pub fn dispatch(
        &mut self,
        id: &str,
        input: &Value,
        ctx: &mut CallContext<'_>,
    ) -> Result<Value, CallError> {
        match self.providers.get_mut(id) {
            Some(provider) => provider.call(input, ctx),
            None => Err(CallError::never(
                "provider_unknown",
                format!("provider {id} 没有注册"),
            )),
        }
    }
}

/// router：解析 `uses`，按解析结果派发。策略执行在引擎里，provider 集合
/// 只负责「找实现 + 调一次」。
#[cfg(test)]
impl CapabilityRouter for ProviderSet {
    fn resolve(&mut self, uses: &str, bindings: &Bindings) -> Result<ResolvedBinding, RunError> {
        binding::resolve(uses, bindings, self)
    }

    fn call(
        &mut self,
        uses: &str,
        binding: &ResolvedBinding,
        input: &Value,
        ctx: &mut CallContext<'_>,
    ) -> Result<Value, CallError> {
        let Some(decl) = self.decl(&binding.provider) else {
            return Err(CallError::never(
                "provider_unknown",
                format!("provider {} 没有注册", binding.provider),
            ));
        };
        if decl.requirement != uses
            || decl.version != binding.version
            || decl.effect != binding.effect
            || decl.idempotent != binding.idempotent
            || decl.stream != binding.stream
        {
            return Err(CallError::never(
                "provider_changed",
                format!(
                    "provider {} 在 run 绑定后变了（需求 {uses} / 绑定 {} / effect {:?} / idempotent {} / stream {}）",
                    binding.provider, binding.version, binding.effect, binding.idempotent, binding.stream
                ),
            ));
        }
        self.dispatch(&binding.provider, input, ctx)
    }
}

/// 测试用的脚本化 provider：按顺序返回结果，记录输入与 deadline，可投递块。
#[cfg(test)]
pub(crate) mod stub {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use serde_json::Value;

    use super::super::doc::Effect;
    use super::{CallContext, CallError, Provider, ProviderDecl, Retry};

    pub struct ScriptedProvider {
        decl: ProviderDecl,
        outcomes: VecDeque<Result<Value, CallError>>,
        chunks: Vec<Value>,
        ignore_sink_errors: bool,
        calls: Rc<RefCell<Vec<Value>>>,
        deadlines: Rc<RefCell<Vec<Option<u64>>>>,
    }

    impl ScriptedProvider {
        pub fn new(
            decl: ProviderDecl,
            outcomes: Vec<Result<Value, CallError>>,
        ) -> ScriptedProvider {
            ScriptedProvider {
                decl,
                outcomes: outcomes.into(),
                chunks: Vec::new(),
                ignore_sink_errors: false,
                calls: Rc::new(RefCell::new(Vec::new())),
                deadlines: Rc::new(RefCell::new(Vec::new())),
            }
        }

        pub fn replying(decl: ProviderDecl, reply: Value) -> ScriptedProvider {
            ScriptedProvider::new(decl, vec![Ok(reply)])
        }

        pub fn with_chunks(mut self, chunks: Vec<Value>) -> ScriptedProvider {
            self.chunks = chunks;
            self
        }

        /// 模拟一个不检查 sink 返回值的 provider。
        pub fn ignoring_sink_errors(mut self) -> ScriptedProvider {
            self.ignore_sink_errors = true;
            self
        }

        /// 调用记录；插入 `ProviderSet` 之前 clone 一份用于断言。
        pub fn calls(&self) -> Rc<RefCell<Vec<Value>>> {
            Rc::clone(&self.calls)
        }

        pub fn deadlines(&self) -> Rc<RefCell<Vec<Option<u64>>>> {
            Rc::clone(&self.deadlines)
        }
    }

    impl Provider for ScriptedProvider {
        fn decl(&self) -> &ProviderDecl {
            &self.decl
        }

        fn call(&mut self, input: &Value, ctx: &mut CallContext<'_>) -> Result<Value, CallError> {
            self.calls.borrow_mut().push(input.clone());
            self.deadlines.borrow_mut().push(ctx.deadline_ms);
            for chunk in self.chunks.clone() {
                if let Some(sink) = ctx.sink.as_mut() {
                    let result = (*sink)(chunk);
                    if !self.ignore_sink_errors {
                        result.map_err(|error| CallError {
                            error,
                            retry: Retry::Never,
                        })?;
                    }
                }
            }
            self.outcomes.pop_front().unwrap_or_else(|| {
                Err(CallError::never(
                    "script_exhausted",
                    "测试 provider 的脚本用完了",
                ))
            })
        }
    }

    pub fn decl(
        id: &str,
        requirement: &str,
        effect: Effect,
        idempotent: bool,
        stream: bool,
    ) -> ProviderDecl {
        ProviderDecl {
            id: id.into(),
            requirement: requirement.into(),
            version: "1.0.0".into(),
            effect,
            idempotent,
            stream,
        }
    }

    pub fn transient(detail: &str) -> CallError {
        CallError::transient("unavailable", detail)
    }

    pub fn permanent(detail: &str) -> CallError {
        CallError::never("rejected", detail)
    }
}
