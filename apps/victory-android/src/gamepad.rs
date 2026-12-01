//! Crisp 1280x600 anti-aliased virtual Xbox gamepad and minimal telemetry HUD.

use android_activity::input::{KeyAction, KeyEvent, Keycode, MotionAction, MotionEvent};

pub const HUD_W: u32 = 1280;
pub const HUD_H: u32 = 600;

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

/// Live machine telemetry shown in the compact top-left pill.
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

/// Tracks active touch pointers and hardware controller keys.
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

// Ergonomic landscape layout centers in pixel space on 1280x600.
const LSTICK_CX: f32 = 172.0;
const LSTICK_CY: f32 = 435.0;
const LSTICK_R: f32 = 76.0;

const RSTICK_CX: f32 = 918.0;
const RSTICK_CY: f32 = 468.0;
const RSTICK_R: f32 = 64.0;

const DPAD_CX: f32 = 152.0;
const DPAD_CY: f32 = 258.0;
const DPAD_ARM: f32 = 58.0;
const DPAD_THICK: f32 = 34.0;

const FACE_CX: f32 = 1126.0;
const FACE_CY: f32 = 365.0;
const FACE_SPREAD: f32 = 68.0;
const FACE_R: f32 = 30.0;

/// Returns `true` when the user taps the top-right `EXIT` pill to return to the launcher.
pub fn hit_exit_button(motion: &MotionEvent<'_>, width: f32, height: f32) -> bool {
    if !matches!(motion.action(), MotionAction::Up | MotionAction::PointerUp) {
        return false;
    }
    let idx = motion.pointer_index();
    let Some(ptr) = motion.pointers().nth(idx) else {
        return false;
    };
    let px = (ptr.x() / width.max(1.0)).clamp(0.0, 1.0) * HUD_W as f32;
    let py = (ptr.y() / height.max(1.0)).clamp(0.0, 1.0) * HUD_H as f32;
    (1140.0..=1268.0).contains(&px) && (8.0..=64.0).contains(&py)
}

fn apply_touch_point(state: &mut GamepadState, nx: f32, ny: f32) {
    let px = nx * HUD_W as f32;
    let py = ny * HUD_H as f32;

    // Top shoulder pills
    if (96.0..=142.0).contains(&py) {
        if (34.0..=126.0).contains(&px) {
            state.left_trigger = 1.0;
            return;
        }
        if (140.0..=232.0).contains(&px) {
            state.buttons |= Buttons::LB;
            return;
        }
        if (1048.0..=1140.0).contains(&px) {
            state.buttons |= Buttons::RB;
            return;
        }
        if (1154.0..=1246.0).contains(&px) {
            state.right_trigger = 1.0;
            return;
        }
    }

    // Center-bottom View / Menu pills
    if (536.0..=574.0).contains(&py) {
        if (536.0..=626.0).contains(&px) {
            state.buttons |= Buttons::VIEW;
            return;
        }
        if (654.0..=744.0).contains(&px) {
            state.buttons |= Buttons::MENU;
            return;
        }
    }

    // Left stick
    let ldx = px - LSTICK_CX;
    let ldy = py - LSTICK_CY;
    if ldx * ldx + ldy * ldy <= (LSTICK_R * 1.25).powi(2) {
        state.left_x = (ldx / LSTICK_R).clamp(-1.0, 1.0);
        state.left_y = (ldy / LSTICK_R).clamp(-1.0, 1.0);
        return;
    }

    // Right stick
    let rdx = px - RSTICK_CX;
    let rdy = py - RSTICK_CY;
    if rdx * rdx + rdy * rdy <= (RSTICK_R * 1.25).powi(2) {
        state.right_x = (rdx / RSTICK_R).clamp(-1.0, 1.0);
        state.right_y = (rdy / RSTICK_R).clamp(-1.0, 1.0);
        return;
    }

    // D-pad
    let ddx = px - DPAD_CX;
    let ddy = py - DPAD_CY;
    if ddx.abs() <= DPAD_ARM + 12.0 && ddy.abs() <= DPAD_ARM + 12.0 {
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

    // ABXY face buttons
    let face_buttons = [
        (FACE_CX, FACE_CY + FACE_SPREAD, Buttons::A),
        (FACE_CX + FACE_SPREAD, FACE_CY, Buttons::B),
        (FACE_CX - FACE_SPREAD, FACE_CY, Buttons::X),
        (FACE_CX, FACE_CY - FACE_SPREAD, Buttons::Y),
    ];
    for (bx, by, bit) in face_buttons {
        let dx = px - bx;
        let dy = py - by;
        if dx * dx + dy * dy <= (FACE_R * 1.35).powi(2) {
            state.buttons |= bit;
            return;
        }
    }
}

/// Renders the anti-aliased virtual Xbox gamepad and compact telemetry pill.
pub fn render_hud_rgba(state: &GamepadState, stats: &MachineStats, out: &mut [u8]) {
    out.fill(0);
    let w = HUD_W as i32;
    let h = HUD_H as i32;

    // 1. Minimal top-left telemetry pill
    let status = format!(
        "{:.0} FPS  |  {:.1}ms  |  {}  |  {}",
        stats.fps, stats.frame_ms, stats.driver_tag, stats.guest_status
    );
    let pill_w = ((status.len() as i32) * 11 + 36).clamp(240, w - 180);
    draw_rounded_box(
        out,
        w,
        h,
        24.0,
        18.0,
        pill_w as f32,
        34.0,
        17.0,
        [10, 13, 20, 175],
        [255, 255, 255, 42],
    );
    draw_text(out, w, h, 42, 28, &status, 2, [226, 234, 246, 235]);

    // 1b. Top-right "EXIT" pill (returns cleanly to LauncherActivity)
    draw_rounded_box(
        out,
        w,
        h,
        1152.0,
        18.0,
        104.0,
        34.0,
        17.0,
        [45, 16, 22, 185],
        [248, 113, 113, 150],
    );
    draw_text(out, w, h, 1180, 28, "EXIT", 2, [254, 226, 226, 240]);

    // 2. Shoulder pills (LT, LB, RB, RT)
    let shoulders = [
        (34.0, 96.0, "LT", state.left_trigger > 0.2),
        (140.0, 96.0, "LB", (state.buttons & Buttons::LB) != 0),
        (1048.0, 96.0, "RB", (state.buttons & Buttons::RB) != 0),
        (1154.0, 96.0, "RT", state.right_trigger > 0.2),
    ];
    for (x, y, label, active) in shoulders {
        let fill = if active { [255, 255, 255, 78] } else { [18, 22, 32, 108] };
        let stroke = if active { [255, 255, 255, 210] } else { [255, 255, 255, 58] };
        draw_rounded_box(out, w, h, x, y, 92.0, 40.0, 20.0, fill, stroke);
        draw_text(out, w, h, x as i32 + 34, y as i32 + 13, label, 2, [235, 240, 248, 210]);
    }

    // 3. Center-bottom View / Menu pills
    for (x, label, active) in [
        (536.0, "VIEW", (state.buttons & Buttons::VIEW) != 0),
        (654.0, "MENU", (state.buttons & Buttons::MENU) != 0),
    ] {
        let fill = if active { [255, 255, 255, 78] } else { [18, 22, 32, 96] };
        let stroke = if active { [255, 255, 255, 190] } else { [255, 255, 255, 48] };
        draw_rounded_box(out, w, h, x, 540.0, 90.0, 32.0, 16.0, fill, stroke);
        draw_text(out, w, h, x as i32 + 23, 549, label, 2, [216, 224, 236, 195]);
    }

    // 4. D-Pad (clean frosted cross)
    let up = (state.buttons & Buttons::DPAD_UP) != 0;
    let down = (state.buttons & Buttons::DPAD_DOWN) != 0;
    let left = (state.buttons & Buttons::DPAD_LEFT) != 0;
    let right = (state.buttons & Buttons::DPAD_RIGHT) != 0;
    draw_rounded_box(
        out,
        w,
        h,
        DPAD_CX - DPAD_ARM,
        DPAD_CY - DPAD_THICK * 0.5,
        DPAD_ARM * 2.0,
        DPAD_THICK,
        9.0,
        [18, 22, 32, 105],
        [255, 255, 255, 52],
    );
    draw_rounded_box(
        out,
        w,
        h,
        DPAD_CX - DPAD_THICK * 0.5,
        DPAD_CY - DPAD_ARM,
        DPAD_THICK,
        DPAD_ARM * 2.0,
        9.0,
        [18, 22, 32, 105],
        [255, 255, 255, 52],
    );
    if up {
        draw_rounded_box(out, w, h, DPAD_CX - 14.0, DPAD_CY - DPAD_ARM + 4.0, 28.0, 34.0, 6.0, [255, 255, 255, 110], [0, 0, 0, 0]);
    }
    if down {
        draw_rounded_box(out, w, h, DPAD_CX - 14.0, DPAD_CY + DPAD_ARM - 38.0, 28.0, 34.0, 6.0, [255, 255, 255, 110], [0, 0, 0, 0]);
    }
    if left {
        draw_rounded_box(out, w, h, DPAD_CX - DPAD_ARM + 4.0, DPAD_CY - 14.0, 34.0, 28.0, 6.0, [255, 255, 255, 110], [0, 0, 0, 0]);
    }
    if right {
        draw_rounded_box(out, w, h, DPAD_CX + DPAD_ARM - 38.0, DPAD_CY - 14.0, 34.0, 28.0, 6.0, [255, 255, 255, 110], [0, 0, 0, 0]);
    }

    // 5. Left & Right Analog Sticks (true 1:1 smooth AA circles)
    draw_stick(out, w, h, LSTICK_CX, LSTICK_CY, LSTICK_R, state.left_x, state.left_y);
    draw_stick(out, w, h, RSTICK_CX, RSTICK_CY, RSTICK_R, state.right_x, state.right_y);

    // 6. Xbox ABXY Face Buttons (frosted glass + subtle color accent ring)
    let buttons = [
        (FACE_CX, FACE_CY + FACE_SPREAD, "A", Buttons::A, [34, 197, 94]),
        (FACE_CX + FACE_SPREAD, FACE_CY, "B", Buttons::B, [239, 68, 68]),
        (FACE_CX - FACE_SPREAD, FACE_CY, "X", Buttons::X, [59, 130, 246]),
        (FACE_CX, FACE_CY - FACE_SPREAD, "Y", Buttons::Y, [245, 158, 11]),
    ];
    for (bx, by, ch, bit, rgb) in buttons {
        let active = (state.buttons & bit) != 0;
        let fill = if active {
            [rgb[0], rgb[1], rgb[2], 175]
        } else {
            [18, 22, 32, 115]
        };
        let stroke = if active {
            [255, 255, 255, 235]
        } else {
            [rgb[0], rgb[1], rgb[2], 185]
        };
        draw_aa_circle(out, w, h, bx, by, FACE_R, fill, stroke, 2.2);
        draw_text(
            out,
            w,
            h,
            bx as i32 - 6,
            by as i32 - 9,
            ch,
            3,
            if active { [255, 255, 255, 250] } else { [238, 242, 248, 225] },
        );
    }
}

fn draw_stick(
    out: &mut [u8],
    w: i32,
    h: i32,
    cx: f32,
    cy: f32,
    radius: f32,
    axis_x: f32,
    axis_y: f32,
) {
    draw_aa_circle(
        out,
        w,
        h,
        cx,
        cy,
        radius,
        [16, 20, 30, 88],
        [255, 255, 255, 62],
        2.0,
    );
    let kx = cx + axis_x * (radius * 0.42);
    let ky = cy + axis_y * (radius * 0.42);
    let active = axis_x.abs() > 0.05 || axis_y.abs() > 0.05;
    draw_aa_circle(
        out,
        w,
        h,
        kx,
        ky,
        radius * 0.42,
        if active { [255, 255, 255, 115] } else { [210, 220, 238, 68] },
        [255, 255, 255, 155],
        1.8,
    );
}

#[inline]
fn blend_px(out: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 || x >= w || y >= h || rgba[3] == 0 {
        return;
    }
    let idx = (((h - 1 - y) * w + x) * 4) as usize;
    let sa = rgba[3] as u32;
    let da = out[idx + 3] as u32;
    let inv = 255 - sa;
    out[idx] = ((rgba[0] as u32 * sa + out[idx] as u32 * inv) / 255) as u8;
    out[idx + 1] = ((rgba[1] as u32 * sa + out[idx + 1] as u32 * inv) / 255) as u8;
    out[idx + 2] = ((rgba[2] as u32 * sa + out[idx + 2] as u32 * inv) / 255) as u8;
    out[idx + 3] = (sa + (da * inv) / 255).min(255) as u8;
}

fn draw_aa_circle(
    out: &mut [u8],
    w: i32,
    h: i32,
    cx: f32,
    cy: f32,
    r: f32,
    fill: [u8; 4],
    stroke: [u8; 4],
    stroke_w: f32,
) {
    let min_x = (cx - r - 2.0).floor() as i32;
    let max_x = (cx + r + 2.0).ceil() as i32;
    let min_y = (cy - r - 2.0).floor() as i32;
    let max_y = (cy + r + 2.0).ceil() as i32;

    for y in min_y.max(0)..=max_y.min(h - 1) {
        let dy = y as f32 + 0.5 - cy;
        for x in min_x.max(0)..=max_x.min(w - 1) {
            let dx = x as f32 + 0.5 - cx;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > r + 1.0 {
                continue;
            }
            let outer_cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            let inner_r = r - stroke_w;
            if dist <= inner_r - 0.5 {
                blend_px(out, w, h, x, y, fill);
            } else if dist <= inner_r + 0.5 {
                let t = (dist - (inner_r - 0.5)).clamp(0.0, 1.0);
                let c = [
                    (fill[0] as f32 * (1.0 - t) + stroke[0] as f32 * t) as u8,
                    (fill[1] as f32 * (1.0 - t) + stroke[1] as f32 * t) as u8,
                    (fill[2] as f32 * (1.0 - t) + stroke[2] as f32 * t) as u8,
                    ((fill[3] as f32 * (1.0 - t) + stroke[3] as f32 * t) * outer_cov) as u8,
                ];
                blend_px(out, w, h, x, y, c);
            } else {
                let c = [stroke[0], stroke[1], stroke[2], (stroke[3] as f32 * outer_cov) as u8];
                blend_px(out, w, h, x, y, c);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_rounded_box(
    out: &mut [u8],
    w: i32,
    h: i32,
    x: f32,
    y: f32,
    bw: f32,
    bh: f32,
    r: f32,
    fill: [u8; 4],
    stroke: [u8; 4],
) {
    let cx = x + bw * 0.5;
    let cy = y + bh * 0.5;
    let hx = bw * 0.5 - r;
    let hy = bh * 0.5 - r;
    let min_x = (x - 2.0).floor() as i32;
    let max_x = (x + bw + 2.0).ceil() as i32;
    let min_y = (y - 2.0).floor() as i32;
    let max_y = (y + bh + 2.0).ceil() as i32;

    for py in min_y.max(0)..=max_y.min(h - 1) {
        let dy = (py as f32 + 0.5 - cy).abs() - hy;
        for px in min_x.max(0)..=max_x.min(w - 1) {
            let dx = (px as f32 + 0.5 - cx).abs() - hx;
            let qx = dx.max(0.0);
            let qy = dy.max(0.0);
            let sdf = (qx * qx + qy * qy).sqrt() + dx.max(dy).min(0.0) - r;
            if sdf > 1.0 {
                continue;
            }
            let cov = (0.5 - sdf).clamp(0.0, 1.0);
            if stroke[3] > 0 && sdf > -1.8 {
                let c = [stroke[0], stroke[1], stroke[2], (stroke[3] as f32 * cov) as u8];
                blend_px(out, w, h, px, py, c);
            } else {
                let c = [fill[0], fill[1], fill[2], (fill[3] as f32 * cov) as u8];
                blend_px(out, w, h, px, py, c);
            }
        }
    }
}

fn draw_text(out: &mut [u8], w: i32, h: i32, mut x: i32, y: i32, text: &str, scale: i32, rgba: [u8; 4]) {
    let adv = 5 * scale + scale;
    for ch in text.chars() {
        let glyph = glyph_5x7(ch.to_ascii_uppercase());
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            blend_px(
                                out,
                                w,
                                h,
                                x + col * scale + sx,
                                y + (row as i32) * scale + sy,
                                rgba,
                            );
                        }
                    }
                }
            }
        }
        x += adv;
    }
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        _ => [0x00; 7],
    }
}
