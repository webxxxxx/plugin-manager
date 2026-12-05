//! The composite launcher: a flow run exposed as a service.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{
    Contract, Control, ImplRef, Invocation, Launcher, ReplySink, Settled, Wire,
};
use crate::kernel::failure::{Class, Failure, Rejection, Retry};
use crate::orchestrate::model::run::Trigger;
use crate::orchestrate::model::Flow;

use super::{EngineHandle, Enqueue};

/// 一次解析的产物：解析用的 binding 与 `Arc<Flow>`。
///
/// 命中条件是 binding 内容相等；`svc reload` 换了定义后第一次调用会因为
/// binding 不等而重新解析，不需要额外的失效钩子。
struct CachedFlow {
    binding: Arc<Value>,
    flow: Arc<Flow>,
}

type FlowCache = Arc<Mutex<HashMap<String, Arc<CachedFlow>>>>;

/// 缓存条数上限：正常只有已加载的 flow 服务会进表；插件反复装卸留下的
/// 失效 id 不能无限增长。超限时整表清空，下一次调用重新解析，语义不变。
const MAX_CACHED_FLOWS: usize = 1024;

pub(super) struct CompositeLauncher {
    handle: EngineHandle,
    cache: FlowCache,
}

impl CompositeLauncher {
    pub(super) fn new(handle: EngineHandle) -> Self {
        Self {
            handle,
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn cached(&self, id: &str, binding: &Value) -> Option<Arc<CachedFlow>> {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        cache
            .get(id)
            .filter(|entry| entry.binding.as_ref() == binding)
            .cloned()
    }
}

impl Launcher for CompositeLauncher {
    fn launch(&self, contract: &Contract, spec: &ImplRef) -> Result<Box<dyn Wire>, Failure> {
        let cached = self.cached(contract.id.as_str(), &spec.binding);
        let (flow, binding) = match cached {
            Some(entry) => (Some(entry.flow.clone()), entry.binding.clone()),
            None => (None, Arc::new(spec.binding.clone())),
        };
        Ok(Box::new(CompositeWire {
            handle: self.handle.clone(),
            service: contract.id.as_str().to_string(),
            flow,
            binding,
            cache: self.cache.clone(),
        }))
    }
}

struct CompositeWire {
    handle: EngineHandle,
    service: String,
    /// `Some` 表示 launch 命中了缓存；`None` 在 `call` 里（取消检查之后）解析。
    flow: Option<Arc<Flow>>,
    /// 解析与入队共用的绑定；命中缓存时是缓存里的同一份 `Arc`。
    binding: Arc<Value>,
    cache: FlowCache,
}

impl CompositeWire {
    fn parse(&self) -> Result<Arc<Flow>, Failure> {
        let flow = crate::orchestrate::parse(self.binding.as_ref(), &self.handle.platform)
            .map_err(|error| {
                Failure::new(Class::ImplementationError, Retry::Never, error.to_string())
            })?;
        let flow = Arc::new(flow);
        let entry = Arc::new(CachedFlow {
            binding: self.binding.clone(),
            flow: flow.clone(),
        });
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if cache.len() >= MAX_CACHED_FLOWS {
            cache.clear();
        }
        cache.insert(self.service.clone(), entry);
        Ok(flow)
    }
}

impl Wire for CompositeWire {
    fn call(
        &mut self,
        invocation: Invocation,
        _events: Option<crate::kernel::contract::EventSink>,
        done: ReplySink,
    ) -> Result<(), Rejection> {
        if invocation.cancel.is_cancelled() {
            done(Err(Failure::new(
                Class::Cancelled,
                Retry::Never,
                "call was cancelled before the run was queued",
            )));
            return Ok(());
        }
        let flow = match self.flow.take() {
            Some(flow) => flow,
            None => match self.parse() {
                Ok(flow) => flow,
                Err(failure) => {
                    done(Err(failure));
                    return Ok(());
                }
            },
        };
        if !self.handle.admit() {
            done(Err(Failure::new(
                Class::Busy,
                Retry::After(Duration::from_millis(100)),
                "the flow run queue is full",
            )));
            return Ok(());
        }
        let call = invocation
            .trace
            .as_deref()
            .and_then(|trace| trace.parse::<u64>().ok());
        let enqueue = Enqueue {
            service: self.service.clone(),
            flow,
            binding: self.binding.clone(),
            input: invocation.arguments,
            trigger: Trigger::Capability { call },
            done: Some(done),
            parent: invocation.parent.clone(),
            cancel: invocation
                .parent
                .as_ref()
                .map(|_| invocation.cancel.clone()),
        };
        match self.handle.tx.send(enqueue) {
            Ok(()) => {}
            Err(error) => {
                self.handle.release();
                if let Some(done) = error.0.done {
                    done(Err(Failure::new(
                        Class::NotRunning,
                        Retry::After(Duration::from_secs(1)),
                        "the flow engine is gone",
                    )));
                }
            }
        }
        Ok(())
    }

    fn lifecycle(&mut self, _control: Control) -> Result<Settled, Failure> {
        Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            "a composite service has no separate lifecycle",
        ))
    }
}
