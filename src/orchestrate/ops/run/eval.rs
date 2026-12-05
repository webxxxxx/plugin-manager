//! 求值与视图：从 `run.rs` 拆出。

use super::*;

impl ActiveRun {
    pub(super) fn eval_value(
        &self,
        expr: &crate::orchestrate::model::Expr,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<Value, EvalError> {
        let views = self.views();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &views,
            run: None,
            reply: None,
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate(expr, &scope)
    }

    pub(super) fn eval_bool(
        &self,
        expr: &crate::orchestrate::model::Expr,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<bool, EvalError> {
        let views = self.views();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &views,
            run: None,
            reply: None,
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate_bool(expr, &scope)
    }

    /// `repeat.until` 的求值：`/reply` 可见（#592）。
    pub(super) fn eval_reply_bool(
        &self,
        expr: &crate::orchestrate::model::Expr,
        reply: &Value,
    ) -> Result<bool, EvalError> {
        let views = self.views();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &views,
            run: None,
            reply: Some(reply),
            item: None,
            index: None,
            acc: None,
            chunk: None,
        };
        evaluate_bool(expr, &scope)
    }

    pub(super) fn eval_when(
        &self,
        expr: &crate::orchestrate::model::Expr,
    ) -> Result<bool, EvalError> {
        self.eval_bool(expr, None, None)
    }

    pub(super) fn eval_output(
        &self,
        expr: &crate::orchestrate::model::Expr,
        reply: &Value,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<Value, EvalError> {
        let views = self.views();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &views,
            run: None,
            reply: Some(reply),
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate(expr, &scope)
    }

    pub(super) fn views(&self) -> BTreeMap<String, StepView<'_>> {
        self.steps
            .iter()
            .map(|(id, step)| {
                (
                    id.clone(),
                    StepView {
                        state: step.state,
                        class: step.class.as_deref(),
                        output: step.output.as_ref(),
                    },
                )
            })
            .collect()
    }
}
