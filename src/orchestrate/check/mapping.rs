//! RFC 6901 pointers and the root rules of a value tree (491 §3).
//!
//! `/const/<name>` and `/steps/<id>` are validated here so a typo is a load
//! error instead of a run-time null: the run would otherwise stop with a hard
//! failure anyway, but only after a trigger fired.

use super::error::Error;
use super::scope::Scope;

/// Whether a pointer is used as a value (`$from`) or only probed (`$exists`).
///
/// `$exists` deliberately tolerates a missing const: asking whether a constant
/// exists is the point of the operator.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup {
    Value,
    Exists,
}

/// The const-name charset. A name ends up as one pointer token, so the ASCII
/// subset removes every escaping question (the same reason step ids use it).
pub(crate) fn valid_const_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .next()
            .map(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            .unwrap_or(false)
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Validate one `$from`/`$exists` pointer against the current scope and return
/// its tokens, so the executor can reuse the split instead of re-parsing the
/// pointer on every evaluation.
pub(crate) fn check_pointer(
    pointer: &str,
    scope: &Scope,
    lookup: Lookup,
) -> Result<Vec<String>, Error> {
    let tokens = tokens(pointer)?;
    let Some((root, rest)) = tokens.split_first() else {
        return Err(Error::map(format!(
            "\"{}\": a JSON Pointer needs a root",
            pointer
        )));
    };
    let check = match root.as_str() {
        "input" => {
            // 只有 stream.fold 的表达式看不到 /input；`$reduce` 的 each 仍可读。
            if scope.chunk {
                return Err(Error::map(format!(
                    "\"{pointer}\": /input is not in scope in a fold expression"
                )));
            }
            Ok(())
        }
        "const" => {
            let Some(name) = rest.first() else {
                return Err(Error::map(format!(
                    "\"{}\": /const needs a constant name",
                    pointer
                )));
            };
            if !valid_const_name(name) {
                return Err(Error::map(format!(
                    "\"{}\": const name \"{}\" is invalid; expected [a-z0-9][a-z0-9_-]{{0,63}}",
                    pointer, name
                )));
            }
            if lookup == Lookup::Value && !scope.consts.contains_key(name) {
                return Err(Error::map(format!(
                    "\"{}\": unknown constant \"{}\"",
                    pointer, name
                )));
            }
            Ok(())
        }
        "steps" => {
            let Some(id) = rest.first() else {
                return Err(Error::map(format!(
                    "\"{}\": /steps needs a step id",
                    pointer
                )));
            };
            if !scope.steps.contains(id) {
                return Err(Error::map(format!(
                    "\"{}\": step \"{}\" is not readable here; a step reads its transitive needs and a notification reads any step",
                    pointer, id
                )));
            }
            Ok(())
        }
        "acc" => {
            if scope.acc {
                Ok(())
            } else {
                Err(Error::map(format!(
                    "\"{pointer}\": /acc is only visible in $reduce.each or a fold expression"
                )))
            }
        }
        "chunk" => {
            if scope.chunk {
                Ok(())
            } else {
                Err(Error::map(format!(
                    "\"{pointer}\": /chunk is only visible in a fold expression"
                )))
            }
        }
        "run" => {
            if scope.run {
                Ok(())
            } else {
                Err(Error::map(format!(
                    "\"{}\": /run is only visible in a completion notification",
                    pointer
                )))
            }
        }
        "reply" => {
            if scope.reply {
                Ok(())
            } else {
                Err(Error::map(format!(
                    "\"{}\": /reply is only visible in a step output mapping",
                    pointer
                )))
            }
        }
        "item" => {
            if scope.item {
                Ok(())
            } else {
                Err(Error::map(format!(
                    "\"{}\": /item is only visible inside a loop, $map, $filter or $reduce per-item expression",
                    pointer
                )))
            }
        }
        "index" => {
            if !scope.item {
                return Err(Error::map(format!(
                    "\"{}\": /index is only visible inside a loop, $map, $filter or $reduce per-item expression",
                    pointer
                )));
            }
            if !rest.is_empty() {
                return Err(Error::map(format!(
                    "\"{}\": /index is a number and has no children",
                    pointer
                )));
            }
            Ok(())
        }
        other => Err(Error::map(format!(
            "\"{}\": unknown pointer root \"{}\"; expected input, const, steps, run, reply, item or index",
            pointer, other
        ))),
    };
    check?;
    Ok(tokens)
}

/// Split a pointer into unescaped tokens. `~` must be followed by `0` or `1`.
///
/// The runtime evaluator shares this split so a pointer is tokenized exactly
/// one way; load-time validation already proved it well-formed.
pub(crate) fn tokens(pointer: &str) -> Result<Vec<String>, Error> {
    if !pointer.starts_with('/') {
        return Err(Error::map(format!(
            "\"{}\": a JSON Pointer must start with '/'",
            pointer
        )));
    }
    pointer[1..]
        .split('/')
        .map(|token| unescape(token, pointer))
        .collect()
}

fn unescape(token: &str, pointer: &str) -> Result<String, Error> {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars();
    while let Some(character) = chars.next() {
        if character != '~' {
            out.push(character);
            continue;
        }
        match chars.next() {
            Some('0') => out.push('~'),
            Some('1') => out.push('/'),
            Some(other) => {
                return Err(Error::map(format!(
                    "\"{}\": invalid pointer escape \"~{}\" (only ~0 and ~1 are defined)",
                    pointer, other
                )))
            }
            None => {
                return Err(Error::map(format!(
                    "\"{}\": a pointer token must not end with '~'",
                    pointer
                )))
            }
        }
    }
    Ok(out)
}
