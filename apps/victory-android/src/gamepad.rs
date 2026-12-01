//! On-screen virtual Xbox gamepad and machine telemetry HUD renderer.
//!
//! Kept deliberately decoupled from file/memory HLE and GPU hot loops:
//! Android touch/controller events update a small [`GamepadState`] snapshot,
//! and [`render_hud_rgba`] draws both the translucent Xbox controller layout
//! and the top machine-status bar into a compact 512x256 RGBA8 texture.

use android_activity::input::{KeyAction, KeyEvent, Keycode, MotionAction, MotionEvent};

pub const HUD_W: u32 = 512;
pub const HUD_H: u32 = 256;

/// Xbox GDK-aligned digital button bitmask.
pub struct Buttons;

impl Buttons {
    pub const A: u32 = 1 << 0;
    pub const B: u32 = 1 << 1;
    pub const X: u32 = 1 << 2;
    pub const Y: u32 = 1 << 3;
    pub const DPAD_UP: u32 = 1 << 4;
    pub const DPAD_DOWN: u32 = 1 << 5;
    pub const DPAD_LEFT: u32 = 1 << 6;
    pub const DPAD_RIGHT: u32 = 1 << 7;
    pub const LB: u32 = 1 << 8;
    pub const RB: u32 = 1 << 9;
    pub const MENU: u32 = 1 << 10;
    pub const VIEW: u32 = 1 << 11;
}

/// Snapshot of the active virtual + hardware gamepad state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GamepadState {
    pub buttons: u32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
}

/// Live machine telemetry shown in the top overlay bar.
#[derive(Clone, Debug)]
pub struct MachineStats {
    pub fps: f32,
    pub frame_ms: f32,
    pub width: u32,
    pub height: u32,
    pub bindless: bool,
    pub timeline: bool,
    pub guest_status: String,
    pub driver_tag: String,
}

impl Default for MachineStats {
    fn default() -> Self {
        Self {
            fps: 0.0,
            frame_ms: 0.0,
            width: 0,
            height: 0,
            bindless: false,
            timeline: false,
            guest_status: "BOOTING".into(),
            driver_tag: "ADRENO".into(),
        }
    }
}

/// Tracks active touch pointers and hardware controller keys, producing a
/// combined [`GamepadState`].
#[derive(Default)]
pub struct VirtualGamepad {
    touch_state: GamepadState,
    hw_buttons: u32,
}

impl VirtualGamepad {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> GamepadState {
        let mut s = self.touch_state;
        s.buttons |= self.hw_buttons;
        s
    }

    /// Processes an Android `MotionEvent` against normalized screen coordinates.
    pub fn on_motion(&mut self, motion: &MotionEvent<'_>, width: f32, height: f32) -> bool {
        let prev = self.state();
        let w = width.max(1.0);
        let h = height.max(1.0);
        let action = motion.action();
        let up_idx = match action {
            MotionAction::Up | MotionAction::PointerUp | MotionAction::Cancel => {
                Some(motion.pointer_index())
            }
            _ => None,
        };

        let mut next = GamepadState::default();
        if action != MotionAction::Cancel {
            for (idx, ptr) in motion.pointers().enumerate() {
                if up_idx == Some(idx) {
                    continue;
                }
                let nx = (ptr.x() / w).clamp(0.0, 1.0);
                let ny = (ptr.y() / h).clamp(0.0, 1.0);
                apply_touch_point(&mut next, nx, ny);
            }
        }
        self.touch_state = next;
        self.state() != prev
    }

    /// Processes a hardware Bluetooth/USB gamepad `KeyEvent`.
    pub fn on_key(&mut self, key: &KeyEvent<'_>) -> bool {
        let bit = match key.key_code() {
            Keycode::ButtonA => Buttons::A,
            Keycode::ButtonB => Buttons::B,
            Keycode::ButtonX => Buttons::X,
            Keycode::ButtonY => Buttons::Y,
            Keycode::ButtonL1 => Buttons::LB,
            Keycode::ButtonR1 => Buttons::RB,
            Keycode::ButtonStart => Buttons::MENU,
            Keycode::ButtonSelect => Buttons::VIEW,
            Keycode::DpadUp => Buttons::DPAD_UP,
            Keycode::DpadDown => Buttons::DPAD_DOWN,
            Keycode::DpadLeft => Buttons::DPAD_LEFT,
            Keycode::DpadRight => Buttons::DPAD_RIGHT,
            _ => return false,
        };
        let prev = self.hw_buttons;
        match key.action() {
            KeyAction::Down => self.hw_buttons |= bit,
            KeyAction::Up => self.hw_buttons &= !bit,
            _ => {}
        }
        self.hw_buttons != prev
    }
}

// Normalized layout centers (landscape phone screen, [0..1] x [0..1]).
const LSTICK: (f32, f32, f32) = (0.14, 0.74, 0.11);
const RSTICK: (f32, f32, f32) = (0.72, 0.78, 0.09);
const DPAD: (f32, f32, f32) = (0.12, 0.44, 0.08);
const BTN_A: (f32, f32, f32) = (0.87, 0.79, 0.045);
const BTN_B: (f32, f32, f32) = (0.93, 0.67, 0.045);
const BTN_X: (f32, f32, f32) = (0.81, 0.67, 0.045);
const BTN_Y: (f32, f32, f32) = (0.87, 0.55, 0.045);

fn apply_touch_point(state: &mut GamepadState, nx: f32, ny: f32) {
    // Top shoulder zones (LT/LB left, RB/RT right)
    if (0.16..=0.28).contains(&ny) {
        if (0.03..=0.14).contains(&nx) {
            state.left_trigger = 1.0;
            return;
        }
        if (0.16..=0.27).contains(&nx) {
            state.buttons |= Buttons::LB;
            return;
        }
        if (0.73..=0.84).contains(&nx) {
            state.buttons |= Buttons::RB;
            return;
        }
        if (0.86..=0.97).contains(&nx) {
            state.right_trigger = 1.0;
            return;
        }
        if (0.41..=0.49).contains(&nx) {
            state.buttons |= Buttons::VIEW;
            return;
        }
        if (0.51..=0.59).contains(&nx) {
            state.buttons |= Buttons::MENU;
            return;
        }
    }

    // Left stick
    let ldx = nx - LSTICK.0;
    let ldy = ny - LSTICK.1;
    let ldist = (ldx * ldx + ldy * ldy).sqrt();
    if ldist <= LSTICK.2 * 1.25 {
        state.left_x = (ldx / LSTICK.2).clamp(-1.0, 1.0);
        state.left_y = (ldy / LSTICK.2).clamp(-1.0, 1.0);
        return;
    }

    // Right stick
    let rdx = nx - RSTICK.0;
    let rdy = ny - RSTICK.1;
    let rdist = (rdx * rdx + rdy * rdy).sqrt();
    if rdist <= RSTICK.2 * 1.25 {
        state.right_x = (rdx / RSTICK.2).clamp(-1.0, 1.0);
        state.right_y = (rdy / RSTICK.2).clamp(-1.0, 1.0);
        return;
    }

    // D-Pad
    let ddx = nx - DPAD.0;
    let ddy = ny - DPAD.1;
    if ddx.abs() <= DPAD.2 && ddy.abs() <= DPAD.2 {
        if ddx.abs() > ddy.abs() {
            if ddx < 0.0 {
                state.buttons |= Buttons::DPAD_LEFT;
            } else {
                state.buttons |= Buttons::DPAD_RIGHT;
            }
        } else if ddy < 0.0 {
            state.buttons |= Buttons::DPAD_UP;
        } else {
            state.buttons |= Buttons::DPAD_DOWN;
        }
        return;
    }

    // Face buttons A / B / X / Y
    for (btn, bit) in [
        (BTN_A, Buttons::A),
        (BTN_B, Buttons::B),
        (BTN_X, Buttons::X),
        (BTN_Y, Buttons::Y),
    ] {
        let dx = nx - btn.0;
        let dy = ny - btn.1;
        if dx * dx + dy * dy <= (btn.2 * 1.35) * (btn.2 * 1.35) {
            state.buttons |= bit;
            return;
        }
    }
}

/// Renders the translucent virtual Xbox gamepad and top machine telemetry bar
/// into a `HUD_W * HUD_H * 4` RGBA8 pixel buffer.
pub fn render_hud_rgba(state: &GamepadState, stats: &MachineStats, out: &mut [u8]) {
    out.fill(0);
    let w = HUD_W as i32;
    let h = HUD_H as i32;

    // 1. Top Machine & Live Guest Overlay Bar (2 compact lines)
    fill_rect(out, w, h, 8, 4, w - 16, 32, [10, 14, 22, 195]);
    stroke_rect(out, w, h, 8, 4, w - 16, 32, [59, 130, 246, 200]);

    let bl = if stats.bindless { "ON" } else { "OFF" };
    let tl = if stats.timeline { "ON" } else { "OFF" };
    let line1 = format!(
        "VIXEMU  FPS:{:4.1}  {:4.1}MS  {}X{}  DRV:{}  BL:{} TL:{}",
        stats.fps, stats.frame_ms, stats.width, stats.height, stats.driver_tag, bl, tl
    );
    draw_text(out, w, h, 14, 9, &line1, [225, 240, 255, 245]);
    let line2 = format!("GUEST: {}", stats.guest_status);
    draw_text(out, w, h, 14, 22, &line2, [110, 231, 183, 245]);

    // 2. Shoulder pills (LT, LB, VIEW, MENU, RB, RT)
    draw_pill(out, w, h, 15, 42, 56, 20, "LT", state.left_trigger > 0.5);
    draw_pill(out, w, h, 80, 42, 56, 20, "LB", state.buttons & Buttons::LB != 0);
    draw_pill(out, w, h, 210, 42, 42, 18, "VW", state.buttons & Buttons::VIEW != 0);
    draw_pill(out, w, h, 260, 42, 42, 18, "MN", state.buttons & Buttons::MENU != 0);
    draw_pill(out, w, h, 376, 42, 56, 20, "RB", state.buttons & Buttons::RB != 0);
    draw_pill(out, w, h, 441, 42, 56, 20, "RT", state.right_trigger > 0.5);

    // 3. D-Pad cross
    let dcx = (DPAD.0 * HUD_W as f32) as i32;
    let dcy = (DPAD.1 * HUD_H as f32) as i32;
    fill_rect(out, w, h, dcx - 10, dcy - 26, 20, 52, [28, 34, 46, 150]);
    fill_rect(out, w, h, dcx - 26, dcy - 10, 52, 20, [28, 34, 46, 150]);
    if state.buttons & Buttons::DPAD_UP != 0 {
        fill_rect(out, w, h, dcx - 9, dcy - 25, 18, 18, [80, 190, 255, 220]);
    }
    if state.buttons & Buttons::DPAD_DOWN != 0 {
        fill_rect(out, w, h, dcx - 9, dcy + 7, 18, 18, [80, 190, 255, 220]);
    }
    if state.buttons & Buttons::DPAD_LEFT != 0 {
        fill_rect(out, w, h, dcx - 25, dcy - 9, 18, 18, [80, 190, 255, 220]);
    }
    if state.buttons & Buttons::DPAD_RIGHT != 0 {
        fill_rect(out, w, h, dcx + 7, dcy - 9, 18, 18, [80, 190, 255, 220]);
    }

    // 4. Left & Right Analog Sticks
    draw_stick(
        out,
        w,
        h,
        (LSTICK.0 * HUD_W as f32) as i32,
        (LSTICK.1 * HUD_H as f32) as i32,
        34,
        state.left_x,
        state.left_y,
    );
    draw_stick(
        out,
        w,
        h,
        (RSTICK.0 * HUD_W as f32) as i32,
        (RSTICK.1 * HUD_H as f32) as i32,
        28,
        state.right_x,
        state.right_y,
    );

    // 5. Xbox Face Buttons A / B / X / Y
    draw_face_btn(
        out,
        w,
        h,
        (BTN_A.0 * HUD_W as f32) as i32,
        (BTN_A.1 * HUD_H as f32) as i32,
        15,
        'A',
        [45, 205, 95],
        state.buttons & Buttons::A != 0,
    );
    draw_face_btn(
        out,
        w,
        h,
        (BTN_B.0 * HUD_W as f32) as i32,
        (BTN_B.1 * HUD_H as f32) as i32,
        15,
        'B',
        [235, 65, 65],
        state.buttons & Buttons::B != 0,
    );
    draw_face_btn(
        out,
        w,
        h,
        (BTN_X.0 * HUD_W as f32) as i32,
        (BTN_X.1 * HUD_H as f32) as i32,
        15,
        'X',
        [65, 145, 245],
        state.buttons & Buttons::X != 0,
    );
    draw_face_btn(
        out,
        w,
        h,
        (BTN_Y.0 * HUD_W as f32) as i32,
        (BTN_Y.1 * HUD_H as f32) as i32,
        15,
        'Y',
        [240, 200, 45],
        state.buttons & Buttons::Y != 0,
    );
}

fn draw_pill(
    out: &mut [u8],
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    pw: i32,
    ph: i32,
    label: &str,
    pressed: bool,
) {
    let fill = if pressed {
        [75, 175, 255, 220]
    } else {
        [24, 30, 42, 155]
    };
    fill_rect(out, w, h, x, y, pw, ph, fill);
    stroke_rect(out, w, h, x, y, pw, ph, [160, 185, 220, 190]);
    let tx = x + (pw - (label.len() as i32 * 6)) / 2;
    let ty = y + (ph - 7) / 2;
    draw_text(out, w, h, tx, ty, label, [240, 245, 255, 240]);
}

#[allow(clippy::too_many_arguments)]
fn draw_stick(out: &mut [u8], w: i32, h: i32, cx: i32, cy: i32, r: i32, ax: f32, ay: f32) {
    fill_circle(out, w, h, cx, cy, r, [22, 28, 40, 125]);
    stroke_circle(out, w, h, cx, cy, r, [160, 185, 220, 190]);
    let nx = cx + (ax * (r as f32 * 0.55)) as i32;
    let ny = cy + (ay * (r as f32 * 0.55)) as i32;
    let active = ax.abs() > 0.05 || ay.abs() > 0.05;
    let nub = if active {
        [85, 190, 255, 225]
    } else {
        [150, 170, 200, 175]
    };
    fill_circle(out, w, h, nx, ny, r / 2, nub);
}

#[allow(clippy::too_many_arguments)]
fn draw_face_btn(
    out: &mut [u8],
    w: i32,
    h: i32,
    cx: i32,
    cy: i32,
    r: i32,
    ch: char,
    rgb: [u8; 3],
    pressed: bool,
) {
    let alpha = if pressed { 235 } else { 145 };
    fill_circle(out, w, h, cx, cy, r, [rgb[0], rgb[1], rgb[2], alpha]);
    stroke_circle(out, w, h, cx, cy, r, [240, 245, 255, 210]);
    let mut s = [0u8; 4];
    draw_text(out, w, h, cx - 2, cy - 3, ch.encode_utf8(&mut s), [255, 255, 255, 250]);
}

fn put_px(out: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let idx = ((y * w + x) * 4) as usize;
    out[idx..idx + 4].copy_from_slice(&rgba);
}

fn fill_rect(out: &mut [u8], w: i32, h: i32, x: i32, y: i32, rw: i32, rh: i32, rgba: [u8; 4]) {
    for py in y..(y + rh) {
        for px in x..(x + rw) {
            put_px(out, w, h, px, py, rgba);
        }
    }
}

fn stroke_rect(out: &mut [u8], w: i32, h: i32, x: i32, y: i32, rw: i32, rh: i32, rgba: [u8; 4]) {
    for px in x..(x + rw) {
        put_px(out, w, h, px, y, rgba);
        put_px(out, w, h, px, y + rh - 1, rgba);
    }
    for py in y..(y + rh) {
        put_px(out, w, h, x, py, rgba);
        put_px(out, w, h, x + rw - 1, py, rgba);
    }
}

fn fill_circle(out: &mut [u8], w: i32, h: i32, cx: i32, cy: i32, r: i32, rgba: [u8; 4]) {
    let r2 = r * r;
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r2 {
                put_px(out, w, h, cx + dx, cy + dy, rgba);
            }
        }
    }
}

fn stroke_circle(out: &mut [u8], w: i32, h: i32, cx: i32, cy: i32, r: i32, rgba: [u8; 4]) {
    let outer = r * r;
    let inner = (r - 2).max(0) * (r - 2).max(0);
    for dy in -r..=r {
        for dx in -r..=r {
            let d2 = dx * dx + dy * dy;
            if d2 <= outer && d2 >= inner {
                put_px(out, w, h, cx + dx, cy + dy, rgba);
            }
        }
    }
}

/// Minimal 5x7 ASCII bitmap font for the machine telemetry bar and button labels.
fn draw_text(out: &mut [u8], w: i32, h: i32, mut x: i32, y: i32, text: &str, rgba: [u8; 4]) {
    for ch in text.chars() {
        let rows = glyph(ch.to_ascii_uppercase());
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits >> (4 - rx)) & 1 != 0 {
                    put_px(out, w, h, x + rx, y + ry as i32, rgba);
                }
            }
        }
        x += 6;
    }
}

fn glyph(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        _ => [0x00; 7],
    }
}
