//! 把引擎的能力调用接到 provider 集合（P1-C）。
//!
//! router 本身不含策略：解析一次 `uses`，派发一次调用。timeout / retry / cache /
//! stream 由引擎按节点策略执行，这样 journal 里的 attempt 事件仍由引擎写。

use serde_json::Value;

use super::binding::{self, Bindings, ResolvedBinding};
use super::engine::CapabilityRouter;
use super::provider::{CallContext, CallError, ProviderSet};
use super::run::RunError;

pub struct Router<'a> {
    providers: &'a mut ProviderSet,
}

impl<'a> Router<'a> {
    pub fn new(providers: &'a mut ProviderSet) -> Router<'a> {
        Router { providers }
    }
}

impl CapabilityRouter for Router<'_> {
    fn resolve(&mut self, uses: &str, bindings: &Bindings) -> Result<ResolvedBinding, RunError> {
        binding::resolve(uses, bindings, self.providers)
    }

    fn call(
        &mut self,
        target: &ResolvedBinding,
        input: &Value,
        ctx: &mut CallContext<'_>,
    ) -> Result<Value, CallError> {
        self.providers.call(&target.provider, input, ctx)
    }
}
