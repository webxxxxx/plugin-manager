//! 包执行模式（#624）。
//!
//! 清单可以声明 `modes`：`service` 是历史默认值，`tool` 表示宿主可以把每个能力
//! 调用当成一次短命进程来驱动。装载期把清单解析成 [`Modes`] 存进
//! [`Exec`](super::Exec)，运行时的载体判定与默认 hook 规则都读这一份值，不再回头
//! 解析清单。

use serde::Deserialize;

/// 清单里可声明的一种执行模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Service,
    Tool,
}

impl Mode {
    /// 清单里的拼写，只用于错误消息。
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Service => "service",
            Mode::Tool => "tool",
        }
    }
}

/// 一份清单声明的模式集合，运行时只看这两个位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    pub service: bool,
    pub tool: bool,
}

impl Modes {
    /// 历史形态：只做被监督的服务，没有一次性模式。
    pub const SERVICE: Modes = Modes {
        service: true,
        tool: false,
    };

    /// 解析一份已经通过校验的清单列表。校验保证列表非空；空输入在这里落到
    /// “两个都不是”，不会匹配任何载体。
    pub fn from_declared(declared: &[Mode]) -> Modes {
        Modes {
            service: declared.contains(&Mode::Service),
            tool: declared.contains(&Mode::Tool),
        }
    }

    /// 只声明了 `tool`：宿主不建监督槽，每次调用一个短命进程。
    pub fn is_tool_only(self) -> bool {
        self.tool && !self.service
    }
}

impl Default for Modes {
    fn default() -> Self {
        Self::SERVICE
    }
}

/// 能力名会原样成为默认 hook 的一个 argv（#624），所以必须是不会被当成选项或
/// 路径的裸词：`[a-z0-9][a-z0-9_-]*`。与 [`valid_id`](super::valid_id) 的字符集
/// 一致，但不加 id 的 64 字符上限——能力名不是文件名。
pub fn valid_capability_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_default_is_service_only() {
        assert_eq!(
            Modes::default(),
            Modes {
                service: true,
                tool: false
            }
        );
        assert!(!Modes::default().is_tool_only());
    }

    #[test]
    fn declared_modes_map_to_both_bits() {
        assert_eq!(Modes::from_declared(&[Mode::Service]), Modes::SERVICE);
        assert_eq!(
            Modes::from_declared(&[Mode::Tool]),
            Modes {
                service: false,
                tool: true
            }
        );
        let both = Modes::from_declared(&[Mode::Service, Mode::Tool]);
        assert!(both.service && both.tool);
        // `["service", "tool"]` is still a service, not a tool-only package.
        assert!(!both.is_tool_only());
    }

    #[test]
    fn a_capability_name_is_a_safe_argv_word() {
        for name in ["status", "run1", "a_b-c", "0", "x"] {
            assert!(valid_capability_name(name), "{name}");
        }
        for name in [
            "", "Ping", "svc.foo", "-flag", ".hidden", "a b", "a/b", "café",
        ] {
            assert!(!valid_capability_name(name), "{name:?}");
        }
    }
}
