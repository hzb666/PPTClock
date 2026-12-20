#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod digits;
mod stopwatch;
#[cfg(target_os = "windows")]
mod windows_integration;
#[cfg(not(target_os = "windows"))]
#[path = "platform_stub.rs"]
mod windows_integration;

use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    h_flex,
    slider::{Slider, SliderEvent, SliderState},
    ActiveTheme as _, IconName, Sizable, Theme, ThemeMode,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    black, div, px, size, white, App, AppContext as _, Bounds, Context, Entity,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseUpEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions,
};
#[cfg(target_os = "windows")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    fs,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
use stopwatch::{format_time, Stopwatch, LIMIT};
use windows_integration::{self as win, UiCommand};

const DEFAULT_OPACITY: f32 = 0.50;
const CONTROL_OPACITY: f32 = 0.50;
const DEFAULT_WIDTH: i32 = 280;
const DEFAULT_HEIGHT: i32 = 110;
const MIN_WIDTH: i32 = 180;
const MIN_HEIGHT: i32 = 68;

fn apply_palette(inverted: bool, cx: &mut App) {
    Theme::change(
        if inverted {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        },
        None,
        cx,
    );
    Theme::update(cx, |theme| {
        let (ink, panel) = if inverted {
            (black(), white())
        } else {
            (white(), black())
        };
        // Root paints behind the clock. Only the clock surface should contribute alpha.
        theme.background = theme.transparent;
        theme.foreground = ink;
        theme.popover = panel;
        theme.popover_foreground = ink;
        theme.border = ink.opacity(0.42);
        theme.slider_thumb = ink;
        theme.slider_bar = ink.opacity(0.75);
        theme.ring = ink;
    });
    win::set_inverted(inverted);
}

fn opacity_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let root = std::env::var_os("APPDATA").map(PathBuf::from)?;
    #[cfg(target_os = "macos")]
    let root = PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let root = PathBuf::from(std::env::var_os("HOME")?).join(".config");
    Some(root.join("PPTClock").join("settings"))
}

#[cfg(target_os = "windows")]
fn native_window_id(window: &Window) -> isize {
    let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window)
        .expect("GPUI window handle")
        .as_raw()
    else {
        unreachable!("Windows only")
    };
    handle.hwnd.get()
}

#[cfg(not(target_os = "windows"))]
fn native_window_id(_: &Window) -> isize {
    0
}

fn load_opacity() -> f32 {
    opacity_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| (0.0..=1.0).contains(value))
        .unwrap_or(DEFAULT_OPACITY)
}

fn save_opacity(value: f32) -> std::io::Result<()> {
    if let Some(path) = opacity_path() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&temp, value.to_string())?;
        fs::rename(temp, path)?;
    }
    Ok(())
}

struct Clock {
    timer: Stopwatch,
    displayed_second: u64,
    readout: SharedString,
    font: Option<Rc<digits::Digits>>,
    adjusting: bool,
    drag_anchor: Option<win::DragAnchor>,
    hwnd: isize,
    startup_show_scheduled: bool,
    slider: Entity<SliderState>,
    tick_task: Option<Task<()>>,
    _native_task: Task<()>,
    _subscriptions: [Subscription; 2],
    settings: async_channel::Sender<f32>,
}

impl Clock {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = native_window_id(window);
        win::prepare_main_window(hwnd);
        let receiver = win::start();
        let slider = cx.new(|_| SliderState::new().default_value(load_opacity() * 100.));
        // A single writer serializes updates, including rapid releases and tray resets.
        let (settings, pending) = async_channel::unbounded();
        let writer = cx.background_spawn(async move {
            while let Ok(mut value) = pending.recv().await {
                while let Ok(latest) = pending.try_recv() {
                    value = latest;
                }
                if let Err(err) = save_opacity(value) {
                    eprintln!("Cannot save opacity: {err}");
                }
            }
        });
        // Keep the writer alive after the last window closes. GPUI bounds shutdown time.
        let mut writer = Some(writer);
        let flush = settings.clone();
        App::on_app_quit(cx, move |_| {
            flush.close();
            let task = writer.take();
            async move {
                if let Some(task) = task {
                    task.await;
                }
            }
        })
        .detach();
        let slider_subscription = cx.subscribe(&slider, |this, _, event, cx| {
            if let SliderEvent::Release(value) = event {
                this.adjusting = false;
                let _ = this.settings.try_send(value.end() / 100.);
            }
            cx.notify();
        });
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.cancel_pointer(cx);
            }
        });
        let native_task = cx.spawn(async move |this, cx| {
            while let Ok(command) = receiver.recv().await {
                if this
                    .update_in(cx, |clock, window, cx| clock.command(command, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            timer: Stopwatch::default(),
            displayed_second: 0,
            readout: SharedString::new_static("00:00"),
            font: digits::Digits::load(),
            adjusting: false,
            drag_anchor: None,
            hwnd,
            startup_show_scheduled: false,
            slider,
            tick_task: None,
            _native_task: native_task,
            _subscriptions: [slider_subscription, activation],
            settings,
        }
    }

    fn command(&mut self, command: UiCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            UiCommand::Show => win::set_main_visible(self.hwnd, true),
            UiCommand::Hide => win::set_main_visible(self.hwnd, false),
            UiCommand::Start => self.start(cx),
            UiCommand::Pause => self.pause(cx),
            UiCommand::Reset => self.reset(cx),
            UiCommand::Invert => apply_palette(cx.theme().is_dark(), cx),
            UiCommand::ResetDefaults => {
                self.cancel_pointer(cx);
                apply_palette(false, cx);
                self.slider.update(cx, |slider, cx| {
                    slider.set_value(DEFAULT_OPACITY * 100., window, cx)
                });
                let _ = self.settings.try_send(DEFAULT_OPACITY);
                win::reset_window(self.hwnd);
                if !win::visible(self.hwnd) {
                    win::set_main_visible(self.hwnd, true);
                }
                // SetWindowPos sends WM_SIZE while GPUI is already updating this window.
                // Sync the viewport before layout instead of waiting for the next input.
                window.bounds_changed(cx);
            }
            UiCommand::Exit => {
                self.quit(cx);
                return;
            }
        }
        cx.notify();
    }

    fn quit(&mut self, cx: &mut Context<Self>) {
        win::set_main_visible(self.hwnd, false);
        win::shutdown();
        cx.quit();
    }

    fn cancel_pointer(&mut self, cx: &mut Context<Self>) {
        self.drag_anchor = None;
        if std::mem::take(&mut self.adjusting) {
            self.slider
                .update(cx, |slider, cx| slider.handle_release(cx));
        }
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if !self.timer.start(now) {
            return;
        }
        win::set_timer_state(win::TimerState::Running);
        let Some(mut deadline) = self.timer.next_deadline(now) else {
            return;
        };
        // Dropping this foreground task on pause/reset cancels the pending wakeup.
        self.tick_task = Some(cx.spawn(async move |this, cx| loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            cx.background_executor()
                .timer(wait.max(Duration::from_millis(1)))
                .await;
            let Ok(Some(next)) = this.update(cx, |clock, cx| {
                let now = Instant::now();
                if now < deadline {
                    return Some(deadline);
                }
                let next = clock.timer.next_deadline(now);
                if next.is_none() {
                    win::set_timer_state(win::TimerState::Paused);
                }
                if win::visible(clock.hwnd) {
                    cx.notify();
                }
                next
            }) else {
                break;
            };
            deadline = next;
        }));
        cx.notify();
    }

    fn pause(&mut self, cx: &mut Context<Self>) {
        let was_running = self.timer.is_running(Instant::now());
        self.timer.pause(Instant::now());
        if was_running {
            win::set_timer_state(win::TimerState::Paused);
        }
        self.tick_task = None;
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.timer = Stopwatch::default();
        win::set_timer_state(win::TimerState::Reset);
        self.tick_task = None;
        cx.notify();
    }

    fn render_controls(&self, now: Instant, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.timer.is_running(now);
        let toolbar = h_flex()
            .flex_none()
            .gap_1()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover.opacity(CONTROL_OPACITY))
            .px_1()
            .py_1()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                control("start", IconName::Play, "开始")
                    .disabled(running || self.timer.elapsed(now) == LIMIT)
                    .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
            )
            .child(
                control("pause", IconName::Pause, "暂停")
                    .disabled(!running)
                    .on_click(cx.listener(|this, _, _, cx| this.pause(cx))),
            )
            .child(
                control("reset", IconName::RotateCw, "归零")
                    .on_click(cx.listener(|this, _, _, cx| this.reset(cx))),
            )
            .child(
                div()
                    .w_20()
                    .px_3()
                    .flex_none()
                    .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, _| {
                        if event.button == MouseButton::Left {
                            this.adjusting = true;
                            this.drag_anchor = None;
                        }
                    }))
                    .child(Slider::new(&self.slider).accessibility_label("不透明度")),
            );
        h_flex()
            .absolute()
            .bottom_1()
            .left_0()
            .right_0()
            .justify_center()
            .child(toolbar)
    }
}

fn control(id: &'static str, icon: IconName, label: &'static str) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .cursor_pointer()
        .icon(icon)
        .accessibility_label(label)
}

impl Render for Clock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        if !self.startup_show_scheduled {
            self.startup_show_scheduled = true;
            cx.spawn(async move |this, cx| {
                // Start the reveal delay only after GPUI has produced the first application UI.
                // This avoids both the old fixed 180 ms startup wait and a blank native window.
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let _ = this.update_in(cx, |clock, window, cx| {
                    window.bounds_changed(cx);
                    cx.notify();
                    win::set_main_visible(clock.hwnd, true);
                });
            })
            .detach();
        }
        let elapsed = self.timer.elapsed(now);
        if self.displayed_second != elapsed.as_secs() {
            self.displayed_second = elapsed.as_secs();
            self.readout = format_time(elapsed).into();
        }
        // Windows reports a window leave even when the last element hit never changes.
        let show_controls = window.is_window_hovered() || self.adjusting;
        let opacity = (self.slider.read(cx).value().end() / 100.).clamp(0., 1.);
        let panel = cx.theme().popover;
        let ink = cx.theme().foreground;
        div()
            .id("clock-window")
            .aria_label(self.readout.clone())
            .relative()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .overflow_hidden()
            .bg(panel.opacity(opacity))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.drag_anchor = win::begin_drag(this.hwnd);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &gpui_kit::MouseMoveEvent, _, _| {
                if event.pressed_button.is_none() {
                    this.drag_anchor = None;
                } else if let Some(anchor) = this.drag_anchor {
                    win::move_window(this.hwnd, anchor);
                }
            }))
            .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, _, cx| {
                if event.button == MouseButton::Left {
                    this.drag_anchor = None;
                    if std::mem::take(&mut this.adjusting) {
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.cancel_pointer(cx)),
            )
            .child(digits::display(
                self.font.clone(),
                self.readout.clone(),
                ink,
                window.viewport_size(),
            ))
            .when(show_controls, |root| {
                let controls = h_flex()
                    .absolute()
                    .top_1()
                    .right_1()
                    .gap_1()
                    .rounded_md()
                    .bg(panel.opacity(CONTROL_OPACITY))
                    .border_1()
                    .border_color(cx.theme().border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        control("hide", IconName::Minus, "隐藏").on_click(cx.listener(
                            |this, _, _, _| {
                                win::set_main_visible(this.hwnd, false);
                            },
                        )),
                    )
                    .child(
                        control("close", IconName::Close, "退出")
                            .on_click(cx.listener(|this, _, _, cx| this.quit(cx))),
                    );
                root.child(self.render_controls(now, cx))
                    .child(controls)
                    .child(
                        div()
                            .absolute()
                            .right_0()
                            .bottom_0()
                            .size_5()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                gpui_kit::component::Icon::new(IconName::ResizeCorner)
                                    .small()
                                    .text_color(ink),
                            ),
                    )
            })
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx: &mut App| {
            gpui_kit::init(cx);
            apply_palette(false, cx);
            let options = WindowOptions {
                titlebar: None,
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(DEFAULT_WIDTH as f32), px(DEFAULT_HEIGHT as f32)),
                    cx,
                ))),
                window_min_size: Some(size(px(MIN_WIDTH as f32), px(MIN_HEIGHT as f32))),
                window_background: WindowBackgroundAppearance::Transparent,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_minimizable: false,
                is_resizable: true,
                show: !cfg!(target_os = "windows"),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Clock::new(window, cx))
            });
            cx.spawn(async move |cx| match open.await {
                Ok(_) => {}
                Err(error) => {
                    eprintln!("Cannot open clock: {error}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
}
