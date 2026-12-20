//! No Windows tray integration on macOS; the clock window remains the primary UI.

#[derive(Clone, Copy)]
pub struct DragAnchor;

#[derive(Clone, Copy)]
pub enum UiCommand {
    Show,
    Hide,
    Start,
    Pause,
    Reset,
    Invert,
    ResetDefaults,
    Exit,
}

#[repr(u32)]
#[derive(Clone, Copy)]
pub enum TimerState {
    Reset,
    Running,
    Paused,
}

pub fn begin_drag(_: isize) -> Option<DragAnchor> {
    None
}

pub fn move_window(_: isize, _: DragAnchor) {}
pub fn visible(_: isize) -> bool {
    true
}
pub fn set_main_visible(_: isize, _: bool) {}
pub fn reset_window(_: isize) {}
pub fn prepare_main_window(_: isize) {}
pub fn set_inverted(_: bool) {}
pub fn set_timer_state(_: TimerState) {}
pub fn shutdown() {}

pub fn start() -> async_channel::Receiver<UiCommand> {
    let (_, receiver) = async_channel::unbounded();
    receiver
}
