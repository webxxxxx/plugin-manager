//! Pull a window out of the taskbar and put it in front.
//!
//! `tao::window::Window::set_focus` deliberately does nothing while a window is
//! minimized, and `set_visible(true)` leaves the minimize state alone. A tray
//! double-click or a second shortcut launch therefore has to restore the window
//! explicitly; without that the request appears to be ignored.

use tao::window::Window;

/// The window calls [`bring_to_front`] needs. The trait keeps the ordering
/// testable without an event loop (tao windows can only be built on the main
/// thread).
pub(crate) trait Surface {
    fn minimized(&self) -> bool;
    fn restore(&self);
    fn show(&self);
    fn focus(&self);
}

/// Restore a minimized window, make it visible and focus it. A window that is
/// already restored is only shown and focused, so repeated requests do not
/// fight each other.
pub(crate) fn bring_to_front(surface: &impl Surface) {
    if surface.minimized() {
        surface.restore();
    }
    surface.show();
    surface.focus();
}

impl Surface for Window {
    fn minimized(&self) -> bool {
        self.is_minimized()
    }

    fn restore(&self) {
        self.set_minimized(false);
    }

    fn show(&self) {
        self.set_visible(true);
    }

    fn focus(&self) {
        self.set_focus();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[derive(Default)]
    struct Recorder {
        minimized: Cell<bool>,
        visible: Cell<bool>,
        calls: RefCell<Vec<&'static str>>,
    }

    impl Recorder {
        fn minimized() -> Recorder {
            Recorder {
                minimized: Cell::new(true),
                ..Recorder::default()
            }
        }

        fn calls(&self) -> Vec<&'static str> {
            self.calls.borrow().clone()
        }
    }

    impl Surface for Recorder {
        fn minimized(&self) -> bool {
            self.minimized.get()
        }

        fn restore(&self) {
            self.calls.borrow_mut().push("restore");
            self.minimized.set(false);
        }

        fn show(&self) {
            self.calls.borrow_mut().push("show");
            self.visible.set(true);
        }

        fn focus(&self) {
            self.calls.borrow_mut().push("focus");
        }
    }

    #[test]
    fn a_minimized_window_is_restored_before_it_is_shown_and_focused() {
        let window = Recorder::minimized();
        bring_to_front(&window);
        assert_eq!(window.calls(), ["restore", "show", "focus"]);
        assert!(!window.minimized.get());
        assert!(window.visible.get());
    }

    #[test]
    fn a_hidden_but_restored_window_is_shown_without_a_restore() {
        let window = Recorder::default();
        bring_to_front(&window);
        assert_eq!(window.calls(), ["show", "focus"]);
        assert!(window.visible.get());
    }

    #[test]
    fn a_second_request_does_not_restore_again() {
        let window = Recorder::minimized();
        bring_to_front(&window);
        window.calls.borrow_mut().clear();
        bring_to_front(&window);
        assert_eq!(window.calls(), ["show", "focus"]);
    }
}
