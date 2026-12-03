//! The Android host.
//!
//! This is the phone-side counterpart of `apps/victory`. The desktop front end
//! is a command line that opens a Win32 window and drives a title through the
//! Windows loader; Android has no command line, no Win32 window, and no x86-64
//! CPU, so the entry point is an `ANativeActivity` (`android_main` below), the
//! window arrives as an `ANativeWindow`, and the files live in the app's
//! private directory.
//!
//! What is here is the *host*: a Vulkan device and swap chain on the phone's
//! adapter, the in-game HUD and gamepad, and a `GuestSession` that maps the
//! title with `victory-guest`, executes its x86-64 code on FEXCore, and routes
//! its imports to `victory-hle::android_dispatch`. The launcher in `android/`
//! chooses the game folder and writes the configuration this file reads.
//!
//! What is still missing is the bridge from the running guest to the frame: the
//! title's `D3D12.X` command stream is answered by guarded HLE stubs, not yet
//! recorded into `victory-gpu`'s Vulkan backend. `docs/android.md` states what
//! each remaining layer touches.

#![cfg(target_os = "android")]

mod boot;
mod gamepad;
mod guest;
mod render;
mod shader;
mod title;

use std::time::Duration;

use android_activity::input::InputEvent;
use android_activity::InputStatus;
use android_activity::ndk::native_window::NativeWindow;
use android_activity::{AndroidApp, MainEvent, PollEvent};

use render::{Frame, Renderer};

/// How long the loop waits for events before drawing again. `FIFO` present is
/// what actually paces the app; this only keeps the loop from spinning while
/// the activity is idle.
const POLL: Duration = Duration::from_millis(16);

struct Host {
    window: Option<NativeWindow>,
    renderer: Option<Renderer>,
    guest: Option<guest::GuestSession>,
    gamepad: gamepad::VirtualGamepad,
    resized: bool,
    running: bool,
}

impl Host {
    fn new() -> Self {
        Host {
            window: None,
            renderer: None,
            guest: None,
            gamepad: gamepad::VirtualGamepad::new(),
            resized: false,
            running: true,
        }
    }

    fn on_event(&mut self, app: &AndroidApp, event: PollEvent<'_>) {
        let PollEvent::Main(event) = event else {
            return;
        };
        match event {
            MainEvent::InitWindow { .. } => self.start(app),
            MainEvent::TerminateWindow { .. } => {
                tracing::info!("native window gone");
                self.renderer = None;
                self.window = None;
            }
            MainEvent::WindowResized { .. } => {
                tracing::debug!("window resized");
                self.resized = true;
            }
            MainEvent::ContentRectChanged { .. } => {
                tracing::debug!("content rect changed");
                self.resized = true;
            }
            MainEvent::RedrawNeeded { .. } => self.draw(),
            MainEvent::LowMemory => {
                // The pipeline cache is the biggest thing we own outright and
                // the cheapest to rebuild, but dropping it mid-frame buys
                // almost nothing; say so rather than pretend to help.
                tracing::warn!("the system is low on memory");
            }
            MainEvent::Destroy => {
                tracing::info!("activity destroyed");
                self.running = false;
            }
            MainEvent::InputAvailable => self.drain_input(app),
            _ => {}
        }
    }

    /// Brings up the device and the swap chain on the activity's surface.
    ///
    /// A failure here is fatal for the host: there is no second adapter to
    /// fall back to and no window to draw without, so the loop stops with the
    /// error in logcat instead of retrying forever behind a black screen.
    fn start(&mut self, app: &AndroidApp) {
        let Some(window) = app.native_window() else {
            tracing::error!("InitWindow without a native window");
            return;
        };
        boot::log_line(&format!(
            "[WINDOW] InitWindow {}x{}",
            window.width(),
            window.height()
        ));
        tracing::info!(
            width = window.width(),
            height = window.height(),
            "native window"
        );
        let launcher_cfg = guest::read_launcher_cfg(&boot::launcher_config());
        match Renderer::new(
            &window,
            boot::cache_dir(),
            &boot::shader_dir(),
            launcher_cfg.driver_so.as_deref(),
        ) {
            Ok(mut renderer) => {
                let extent = renderer.extent();
                boot::log_line(&format!(
                    "[VULKAN] Renderer ready ({}x{})",
                    extent.width, extent.height
                ));
                tracing::info!(
                    width = extent.width,
                    height = extent.height,
                    "Vulkan host ready"
                );
                // The guest's D3D12 bridge has to record on the device the
                // renderer already presents with; anything else would draw
                // into a device nobody ever shows.
                let executor = match unsafe {
                    victory_gpu::vulkan::Executor::new(
                        renderer.device(),
                        renderer.queue(),
                        renderer.queue_family(),
                        renderer.memory_properties(),
                        victory_gpu::vulkan::Budget::phone(),
                        16,
                        4 << 20,
                    )
                } {
                    Ok(executor) => Some(executor),
                    Err(error) => {
                        boot::log_line(&format!(
                            "[GPU ERROR] D3D12 executor init failed: {error:#}"
                        ));
                        None
                    }
                };
                let session = guest::GuestSession::probe(
                    &boot::launcher_config(),
                    &boot::titles_dir(),
                    boot::cache_dir(),
                    &boot::runtime_log(),
                    executor,
                );
                let init_status = session.current_status();
                self.gamepad.set_config(launcher_cfg.gamepad);
                renderer.set_gamepad_config(launcher_cfg.gamepad);
                renderer.set_guest_status(init_status.clone());
                tracing::info!(status = %init_status, "guest session initialized");
                self.guest = Some(session);
                self.renderer = Some(renderer);
                self.window = Some(window);
            }
            Err(error) => {
                boot::log_line(&format!("[VULKAN ERROR] Renderer::new failed: {error:#}"));
                tracing::error!(error = format!("{error:#}"), "Vulkan host failed");
                self.running = false;
            }
        }
    }

    fn tick(&mut self) {
        if let Some(guest) = self.guest.as_mut() {
            let latest = guest.current_status();
            if latest != guest.status_tag {
                tracing::info!(status = %latest, "guest status updated");
                guest.status_tag = latest.clone();
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.set_guest_status(latest);
                }
            }
        }
        if self.resized
            && let Some(renderer) = self.renderer.as_mut()
            && let Some(window) = &self.window
        {
            let size = size_of(window);
            self.resized = false;
            if let Err(error) = renderer.resize(size) {
                tracing::error!(error = format!("{error:#}"), "resize failed");
                self.renderer = None;
                self.running = false;
                return;
            }
        }
        self.draw();
    }

    fn draw(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let size = size_of(window);
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        match renderer.draw(size) {
            Ok(Frame::Presented) | Ok(Frame::Rebuilt) => {}
            Err(error) => {
                tracing::error!(error = format!("{error:#}"), "frame failed");
                self.renderer = None;
                self.running = false;
            }
        }
    }

    /// Drains the input queue. Android stops sending `InputAvailable` until the
    /// queue is read, so this runs even while nothing acts on input yet; the
    /// title's own input goes through `victory-hle`'s GameInput module, which
    /// is a later layer than the surface.
    fn drain_input(&mut self, app: &AndroidApp) {
        let Ok(mut events) = app.input_events_iter() else {
            return;
        };
        let (w, h) = self
            .window
            .as_ref()
            .map(|win| {
                let (w, h) = size_of(win);
                (w as f32, h as f32)
            })
            .unwrap_or((1.0, 1.0));
        let mut changed = false;
        let mut should_exit = false;
        while events.next(|event| match event {
            InputEvent::MotionEvent(motion) => {
                if gamepad::hit_exit_button(&motion, w, h) {
                    should_exit = true;
                    return InputStatus::Handled;
                }
                if self.gamepad.on_motion(&motion, w, h) {
                    changed = true;
                }
                InputStatus::Handled
            }
            InputEvent::KeyEvent(key) => {
                if key.key_code() == android_activity::input::Keycode::Back {
                    if key.action() == android_activity::input::KeyAction::Up {
                        should_exit = true;
                    }
                    return InputStatus::Unhandled;
                }
                if self.gamepad.on_key(&key) {
                    changed = true;
                }
                InputStatus::Handled
            }
            _ => InputStatus::Unhandled,
        }) {}
        if should_exit {
            boot::log_line("[HOST] Returning to launcher");
            self.running = false;
            return;
        }
        if changed
            && let Some(renderer) = self.renderer.as_mut()
        {
            renderer.update_gamepad(self.gamepad.state());
        }
    }
}

fn size_of(window: &NativeWindow) -> (u32, u32) {
    (
        window.width().max(1) as u32,
        window.height().max(1) as u32,
    )
}

/// The native activity entry point. `android-activity` exports
/// `ANativeActivity_onCreate` from the same crate and calls this from the
/// activity's own thread.
///
/// `#[unsafe(no_mangle)]` because the Java side looks the symbol up by name;
/// the ABI is the one `android-activity` documents, a single `AndroidApp`
/// handle.
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    boot::start(&app);
    let mut host = Host::new();
    while host.running {
        app.poll_events(Some(POLL), |event| host.on_event(&app, event));
        host.tick();
    }
    tracing::info!("android_main returning");
}
