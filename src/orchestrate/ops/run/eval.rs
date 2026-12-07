//! 求值与视图：从 `run.rs` 拆出。

use super::*;

impl ActiveRun {
    /// 步骤查找闭包：直接借用运行状态，不复制 `BTreeMap`。
    ///
    /// 旧实现每次求值都重建 `views`；循环/流式路径里每个 item 一次，
    /// 代价是 O(步数) 的 map 节点与 id 字符串。闭包只读 `self.steps`。
    pub(super) fn lookup<'a>(&'a self) -> impl Fn(&str) -> Option<StepView<'a>> + 'a {
        |id| {
            self.steps.get(id).map(|step| StepView {
                state: step.state,
                class: step.class.as_deref(),
                output: step.output.as_ref(),
            })
        }
    }

    pub(crate) fn eval_value(
        &self,
        expr: &crate::orchestrate::model::Expr,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<Value, EvalError> {
        let lookup = self.lookup();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &lookup,
            run: None,
            reply: None,
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate_in(expr, &scope, &self.eval_work, self.eval_caps)
    }

    pub(super) fn eval_bool(
        &self,
        expr: &crate::orchestrate::model::Expr,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<bool, EvalError> {
        let lookup = self.lookup();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &lookup,
            run: None,
            reply: None,
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate_bool_in(expr, &scope, &self.eval_work, self.eval_caps)
    }

    /// `repeat.until` 的求值：`/reply` 可见（#592）。
    pub(super) fn eval_reply_bool(
        &self,
        expr: &crate::orchestrate::model::Expr,
        reply: &Value,
    ) -> Result<bool, EvalError> {
        let lookup = self.lookup();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &lookup,
            run: None,
            reply: Some(reply),
            item: None,
            index: None,
            acc: None,
            chunk: None,
        };
        evaluate_bool_in(expr, &scope, &self.eval_work, self.eval_caps)
    }

    pub(super) fn eval_when(
        &self,
        expr: &crate::orchestrate::model::Expr,
    ) -> Result<bool, EvalError> {
        self.eval_bool(expr, None, None)
    }

    pub(crate) fn eval_output(
        &self,
        expr: &crate::orchestrate::model::Expr,
        reply: &Value,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<Value, EvalError> {
        let lookup = self.lookup();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &lookup,
            run: None,
            reply: Some(reply),
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate_in(expr, &scope, &self.eval_work, self.eval_caps)
    }
}
