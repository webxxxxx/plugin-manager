//! The static flow model: pure data, no registry and no clock.

pub mod expr;
pub mod fanin;
pub mod flow;
pub mod step;

pub use expr::Expr;
pub use fanin::Join;
pub use flow::{Entry, Flow, Limits};
pub use step::{Loop, Step, Target};
