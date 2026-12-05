//! Stable load-time error codes (491 §7, extended by 488).
//!
//! Every issue the loader prints is `flow.<code>: <detail>`, so an operator can
//! grep one code and a future implementation ticket can keep the vocabulary.

use std::fmt;

/// The stable code set. #499 added `flow.trigger`; #500 adds `flow.notify`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// JSON shape or field type is wrong.
    Schema,
    /// `exec`/`flow` shape violation, a field a flow may not carry, or a
    /// hand-written dependency list. The loader also emits this code as a plain
    /// string (a lean build cannot name this type), so the variant has no
    /// constructor on its own.
    #[allow(dead_code)]
    Forbidden,
    /// Empty step list, duplicate id, or an invalid step id.
    Steps,
    /// Unknown/self `needs` or a needs cycle.
    Edge,
    /// The target service or capability does not exist (second phase).
    Target,
    /// JSON Pointer, root, ancestor, const name, or literal `$` key.
    Map,
    /// Unknown join mode or a count outside `1..=needs.len()`.
    Join,
    /// Bad or missing entrance capability fields.
    Capability,
    /// A static bound was exceeded.
    Limit,
    /// Expression operator, arity, or a known literal with the wrong type.
    Expr,
    /// Loop shape, missing `max`, or a bounds violation.
    Loop,
    /// Trigger shape, an unknown kind/field, a bad interval/cron/tz, or an
    /// expression that can never fire.
    Trigger,
    /// Completion-notification shape, an unknown field, or a target that is not
    /// a plugin capability.
    Notify,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Schema => "flow.schema",
            Code::Forbidden => "flow.forbidden",
            Code::Steps => "flow.steps",
            Code::Edge => "flow.edge",
            Code::Target => "flow.target",
            Code::Map => "flow.map",
            Code::Join => "flow.join",
            Code::Capability => "flow.capability",
            Code::Limit => "flow.limit",
            Code::Expr => "flow.expr",
            Code::Loop => "flow.loop",
            Code::Trigger => "flow.trigger",
            Code::Notify => "flow.notify",
        }
    }
}

/// One rejected flow definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub code: Code,
    pub detail: String,
    /// The step the detail names, when it names one (#607).
    ///
    /// Most errors are written as `step "<id>": …` or `step "<id>" targets …`;
    /// the editor needs that id as data, not as a string to regex. The loader
    /// keeps building the same detail string, and this field is derived once at
    /// construction so the forty-odd call sites stay unchanged.
    pub step: Option<String>,
}

impl Error {
    pub fn new(code: Code, detail: impl Into<String>) -> Error {
        let detail = detail.into();
        let step = step_of(&detail);
        Error {
            code,
            detail,
            step,
        }
    }

    pub fn schema(detail: impl Into<String>) -> Error {
        Error::new(Code::Schema, detail)
    }

    #[allow(dead_code)] // kept next to `Code::Forbidden` for the loader's use
    pub fn forbidden(detail: impl Into<String>) -> Error {
        Error::new(Code::Forbidden, detail)
    }

    pub fn map(detail: impl Into<String>) -> Error {
        Error::new(Code::Map, detail)
    }

    pub fn expr(detail: impl Into<String>) -> Error {
        Error::new(Code::Expr, detail)
    }

    pub fn limit(detail: impl Into<String>) -> Error {
        Error::new(Code::Limit, detail)
    }

    pub fn target(detail: impl Into<String>) -> Error {
        Error::new(Code::Target, detail)
    }

    pub fn trigger(detail: impl Into<String>) -> Error {
        Error::new(Code::Trigger, detail)
    }

    pub fn notify(detail: impl Into<String>) -> Error {
        Error::new(Code::Notify, detail)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code.as_str(), self.detail)
    }
}

/// The step id a detail names, if it names one.
///
/// Every step-level message the loader writes starts with `step "<id>"` (or
/// contains it after a prefix), so one scan covers them all without teaching
/// forty constructors a new argument. A detail that only talks about flows
/// (a dependency cycle) has no step, which is the honest answer for a fact that
/// spans whole flows.
pub(crate) fn step_of(detail: &str) -> Option<String> {
    // A needs cycle names its members as a chain, not as `step "…"`; the first
    // member is the one an editor should highlight.
    if let Some(rest) = detail.strip_prefix("needs cycle: ") {
        let first = rest.split(" -> ").next().unwrap_or_default().trim();
        return (!first.is_empty()).then(|| first.to_string());
    }
    let start = detail.find("step \"")? + "step \"".len();
    let rest = &detail[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string()).filter(|step| !step.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_level_detail_exposes_the_step_id() {
        let error = Error::target("step \"fetch\" targets unknown service \"nope\"");
        assert_eq!(error.step.as_deref(), Some("fetch"));
        assert_eq!(
            error.detail,
            "step \"fetch\" targets unknown service \"nope\"",
            "the human string stays exactly as before"
        );
    }

    #[test]
    fn a_detail_that_names_no_step_has_none() {
        let cycle = Error::new(Code::Edge, "flow dependency cycle: a -> b -> a");
        assert_eq!(cycle.step, None);
        assert_eq!(Error::schema("flow has no steps").step, None);
        assert_eq!(Error::schema("step \"\"").step, None, "an empty id is no id");
    }

    #[test]
    fn the_first_step_mention_wins() {
        let error = Error::new(
            Code::Edge,
            "step \"later\" needs \"earlier\" which is not an ancestor of \"later\"",
        );
        assert_eq!(error.step.as_deref(), Some("later"));
    }
}
