//! The desktop close-window choices, kept next to the configuration parser.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// 1: close the window, the tray entry stays.
    Tray,
    /// 2: close the window and remove the tray entry (or exit the client when
    /// the main window has no other tray surface).
    Hide,
    /// 3: close the window, remove the tray entry and stop the process behind
    /// it. For a plugin that is the plugin; for the main window it is svcd.
    Quit,
}

impl CloseAction {
    pub const ALL: [CloseAction; 3] = [CloseAction::Tray, CloseAction::Hide, CloseAction::Quit];

    /// Accept both the readable names and the 1/2/3 the requirement uses.
    pub fn parse(value: &str) -> Option<CloseAction> {
        match value.trim() {
            "tray" | "1" => Some(CloseAction::Tray),
            "hide" | "2" => Some(CloseAction::Hide),
            "quit" | "3" => Some(CloseAction::Quit),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CloseAction::Tray => "tray",
            CloseAction::Hide => "hide",
            CloseAction::Quit => "quit",
        }
    }
}
