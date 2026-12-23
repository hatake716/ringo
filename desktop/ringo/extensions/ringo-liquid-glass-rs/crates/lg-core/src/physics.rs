//! Spring physics, tweens, and macOS-style menu / dock glass morph animations.

use std::f64::consts::PI;

pub const MAX_STEP_S: f64 = 0.066;
pub const SUB_STEP_S: f64 = 0.002;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    pub stiffness: f64,
    pub damping: f64,
    pub mass: f64,
}

impl SpringParams {
    pub const fn new(stiffness: f64, damping: f64, mass: f64) -> Self {
        Self {
            stiffness,
            damping,
            mass,
        }
    }
}

/// Damped Hooke's law spring integrated with sub-stepped semi-implicit Euler.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub stiffness: f64,
    pub damping: f64,
    pub mass: f64,
    pub value: f64,
    pub velocity: f64,
    pub target: f64,
}

impl Spring {
    pub fn new(stiffness: f64, damping: f64, mass: f64) -> Self {
        Self {
            stiffness,
            damping,
            mass: mass.max(1e-6),
            value: 0.0,
            velocity: 0.0,
            target: 0.0,
        }
    }

    pub fn update_params(&mut self, stiffness: f64, damping: f64, mass: f64) {
        if stiffness.is_finite() && stiffness > 0.0 {
            self.stiffness = stiffness;
        }
        if damping.is_finite() && damping >= 0.0 {
            self.damping = damping;
        }
        if mass.is_finite() && mass > 0.01 {
            self.mass = mass;
        }
    }

    pub fn update(&mut self, elapsed_ms: f64) -> bool {
        let (settled, value, velocity) = step_spring(
            self.stiffness,
            self.damping,
            self.mass,
            self.value,
            self.velocity,
            self.target,
            elapsed_ms,
        );
        self.value = value;
        self.velocity = velocity;
        settled
    }
}

/// Pure step function for a damped linear spring (`elapsed_ms` clamped to `MAX_STEP_S * 1000`).
pub fn step_spring(
    stiffness: f64,
    damping: f64,
    mass: f64,
    mut value: f64,
    mut velocity: f64,
    target: f64,
    elapsed_ms: f64,
) -> (bool, f64, f64) {
    let dt = if elapsed_ms.is_finite() {
        (elapsed_ms / 1000.0).clamp(0.0, MAX_STEP_S)
    } else {
        0.0
    };
    let inv_mass = 1.0 / mass.max(1e-6);

    if (target - value).abs() < 1e-3 && velocity.abs() < 1e-3 {
        return (true, target, 0.0);
    }
    if dt <= 0.0 {
        return (false, value, velocity);
    }

    let mut remaining = dt;
    while remaining > 1e-9 {
        let h = remaining.min(SUB_STEP_S);
        let force = stiffness * (target - value) - damping * velocity;
        velocity += force * inv_mass * h;
        value += velocity * h;
        remaining -= h;
    }

    if (target - value).abs() < 1e-3 && velocity.abs() < 1e-3 {
        (true, target, 0.0)
    } else {
        (false, value, velocity)
    }
}

/// Analytical harmonic oscillator parameterized by SwiftUI's `(response, damping_fraction)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwiftSpring {
    pub response: f64,
    pub damping_fraction: f64,
    pub mass: f64,
    pub value: f64,
    pub velocity: f64,
    pub target: f64,
}

impl SwiftSpring {
    pub fn new(response: f64, damping_fraction: f64, mass: f64) -> Self {
        let mut s = Self {
            response: 0.4,
            damping_fraction: 0.7,
            mass: 1.0,
            value: 0.0,
            velocity: 0.0,
            target: 0.0,
        };
        s.update_params(response, damping_fraction, mass);
        s
    }

    pub fn update_params(&mut self, response: f64, damping_fraction: f64, mass: f64) {
        if response > 0.01 {
            self.response = response;
        }
        if damping_fraction >= 0.0 {
            self.damping_fraction = damping_fraction;
        }
        if mass > 0.01 {
            self.mass = mass;
        }
    }

    pub fn update(&mut self, elapsed_ms: f64) -> bool {
        let (settled, value, velocity) = step_swift_spring(
            self.response,
            self.damping_fraction,
            self.value,
            self.velocity,
            self.target,
            elapsed_ms,
        );
        self.value = value;
        self.velocity = velocity;
        settled
    }
}

/// Analytical solver for `SwiftSpring` so any stiffness/response remains unconditionally stable.
pub fn step_swift_spring(
    response: f64,
    damping_fraction: f64,
    value: f64,
    velocity: f64,
    target: f64,
    elapsed_ms: f64,
) -> (bool, f64, f64) {
    let dt = if elapsed_ms.is_finite() {
        (elapsed_ms / 1000.0).clamp(0.0, MAX_STEP_S)
    } else {
        0.0
    };
    let x0 = value - target;
    let v0 = velocity;
    if x0.abs() < 5e-4 && v0.abs() < 5e-4 {
        return (true, target, 0.0);
    }
    if dt <= 0.0 {
        return (false, value, velocity);
    }

    let resp = if response > 0.01 { response } else { 0.4 };
    let zeta = if damping_fraction >= 0.0 {
        damping_fraction
    } else {
        0.7
    };
    let omega = 2.0 * PI / resp;

    let (x, v) = if zeta < 1.0 - 1e-6 {
        let wd = omega * (1.0 - zeta * zeta).sqrt();
        let decay = (-zeta * omega * dt).exp();
        let a = x0;
        let b = (v0 + zeta * omega * x0) / wd;
        let cos = (wd * dt).cos();
        let sin = (wd * dt).sin();
        let pos = decay * (a * cos + b * sin);
        let vel = decay * ((b * wd - zeta * omega * a) * cos - (a * wd + zeta * omega * b) * sin);
        (pos, vel)
    } else if (zeta - 1.0).abs() <= 1e-6 {
        let decay = (-omega * dt).exp();
        let c2 = v0 + omega * x0;
        let pos = decay * (x0 + c2 * dt);
        let vel = decay * (c2 - omega * (x0 + c2 * dt));
        (pos, vel)
    } else {
        let s = omega * (zeta * zeta - 1.0).sqrt();
        let r1 = -zeta * omega + s;
        let r2 = -zeta * omega - s;
        let a = (v0 - r2 * x0) / (2.0 * s);
        let b = x0 - a;
        let e1 = (r1 * dt).exp();
        let e2 = (r2 * dt).exp();
        let pos = a * e1 + b * e2;
        let vel = a * r1 * e1 + b * r2 * e2;
        (pos, vel)
    };

    if x.abs() < 5e-4 && v.abs() < 5e-4 {
        (true, target, 0.0)
    } else {
        (false, target + x, v)
    }
}

/// Rectangle carried toward a target by a `SwiftSpring` so it overshoots subtly.
#[derive(Debug, Clone)]
pub struct RectSpring {
    from: [f64; 4],
    to: [f64; 4],
    progress: SwiftSpring,
    last_us: i64,
}

impl RectSpring {
    pub fn new(rect: [f64; 4], response: f64, damping_fraction: f64) -> Self {
        let mut progress = SwiftSpring::new(response, damping_fraction, 1.0);
        progress.value = 1.0;
        progress.target = 1.0;
        Self {
            from: rect,
            to: rect,
            progress,
            last_us: 0,
        }
    }

    pub fn set_target(&mut self, target: [f64; 4], now_us: i64) {
        if (0..4).all(|i| (target[i] - self.to[i]).abs() < 0.5) {
            return;
        }
        self.from = self.rect(now_us);
        self.to = target;
        self.progress.value = 0.0;
        self.progress.velocity = 0.0;
        self.progress.target = 1.0;
        self.last_us = now_us;
    }

    pub fn rect(&mut self, now_us: i64) -> [f64; 4] {
        if self.last_us != 0 {
            let dt_ms = (now_us - self.last_us) as f64 / 1000.0;
            self.progress.update(dt_ms);
        }
        self.last_us = now_us;
        let p = self.progress.value;
        [
            self.from[0] + (self.to[0] - self.from[0]) * p,
            self.from[1] + (self.to[1] - self.from[1]) * p,
            self.from[2] + (self.to[2] - self.from[2]) * p,
            self.from[3] + (self.to[3] - self.from[3]) * p,
        ]
    }

    pub fn settled(&self) -> bool {
        (self.progress.value - self.progress.target).abs() < 1e-9 && self.progress.velocity == 0.0
    }
}

fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

/// Fixed-duration cubic-out eased rectangle without overshoot.
#[derive(Debug, Clone)]
pub struct RectTween {
    duration_ms: f64,
    from: [f64; 4],
    to: [f64; 4],
    start_us: i64,
}

impl RectTween {
    pub fn new(duration_ms: f64) -> Self {
        Self {
            duration_ms: duration_ms.max(1.0),
            from: [0.0, 0.0, 1.0, 1.0],
            to: [0.0, 0.0, 1.0, 1.0],
            start_us: 0,
        }
    }

    pub fn start(&mut self, rect: [f64; 4], target: [f64; 4], now_us: i64) {
        self.from = rect;
        self.to = target;
        self.start_us = now_us;
    }

    pub fn set_target(&mut self, target: [f64; 4], now_us: i64) {
        if (0..4).all(|i| (target[i] - self.to[i]).abs() < 0.5) {
            return;
        }
        let current = self.rect(now_us);
        self.start(current, target, now_us);
    }

    pub fn remaining_ms(&self, now_us: i64) -> f64 {
        (self.duration_ms - (now_us - self.start_us) as f64 / 1000.0).max(0.0)
    }

    pub fn rect(&self, now_us: i64) -> [f64; 4] {
        let t = ((now_us - self.start_us) as f64 / (self.duration_ms * 1000.0)).clamp(0.0, 1.0);
        let k = ease_out_cubic(t);
        [
            self.from[0] + (self.to[0] - self.from[0]) * k,
            self.from[1] + (self.to[1] - self.from[1]) * k,
            self.from[2] + (self.to[2] - self.from[2]) * k,
            self.from[3] + (self.to[3] - self.from[3]) * k,
        ]
    }
}

pub const DROP_CENTER_OPEN: SpringParams = SpringParams::new(170.0, 17.0, 1.0);
pub const DROP_SIZE_OPEN: SpringParams = SpringParams::new(125.0, 16.0, 1.0);
pub const DROP_CENTER_CLOSE: SpringParams = SpringParams::new(150.0, 20.0, 1.0);
pub const DROP_SIZE_CLOSE: SpringParams = SpringParams::new(150.0, 13.5, 1.0);
pub const DROP_THROW_OPEN: f64 = 9.5;
pub const DROP_THROW_CLOSE: f64 = 2.2;
pub const DROP_SPEED_AT_MAX: f64 = 2400.0;
pub const DROP_STRETCH_MAX: f64 = 0.45;
pub const DROP_BLOOM_DELAY: f64 = 0.045;
pub const DROP_CONTENT_AT: f64 = 0.26;
pub const DROP_CONTENT_S: f64 = 0.26;
pub const DROP_CONTENT_OUT_S: f64 = 0.12;
pub const DROP_ARRIVE_PAD: f64 = 1.25;
pub const DROP_ARRIVE_MAX_S: f64 = 0.45;
pub const DROP_GLASS_IN_S: f64 = 0.05;
pub const DROP_GLASS_OUT_S: f64 = 0.13;

#[derive(Debug, Clone, Default)]
pub struct DropMorphInitState {
    pub body: Option<[f64; 4]>,
    pub vel: Option<[f64; 2]>,
    pub content: Option<f64>,
    pub sz: Option<[f64; 2]>,
}

#[derive(Debug, Clone, Copy)]
pub struct DropMorphOpts {
    pub pace: f64,
    pub jiggle: f64,
}

impl Default for DropMorphOpts {
    fn default() -> Self {
        Self {
            pace: 1.0,
            jiggle: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropMorphFrame {
    pub body: [f64; 4],
    pub body_radius: f64,
    pub content_scale: f64,
    pub content_opacity: f64,
    pub lens: f64,
    pub glass_opacity: f64,
    pub soften: f64,
    pub done: bool,
    pub vel: [f64; 2],
    pub scale: [f64; 2],
    pub stretch: f64,
    pub axis_y: bool,
}

fn rect_center(r: [f64; 4]) -> [f64; 2] {
    [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]
}

fn drop_dimensions(button: [f64; 4]) -> [f64; 2] {
    let side = (button[3] * 1.05).min(button[2]).max(1.0);
    [side, side]
}

/// Liquid drop morph animation connecting a button anchor to a menu panel.
#[derive(Debug, Clone)]
pub struct DropMorphMotion {
    pub opening: bool,
    button_rect: [f64; 4],
    menu_rect: [f64; 4],
    menu_radius: f64,
    pace: f64,
    jiggle: f64,
    cx: Spring,
    cy: Spring,
    w: Spring,
    h: Spring,
    age_s: f64,
    arrived_at_s: Option<f64>,
    content_t: f64,
    glass_t: f64,
    axis_y: bool,
    done: bool,
    last_frame: Option<DropMorphFrame>,
}

impl DropMorphMotion {
    pub fn new(
        opening: bool,
        button_rect: [f64; 4],
        menu_rect: [f64; 4],
        menu_radius: f64,
        state: Option<DropMorphInitState>,
        opts: DropMorphOpts,
    ) -> Self {
        let pace = if opts.pace.is_finite() && opts.pace > 0.1 {
            opts.pace
        } else {
            1.0
        };
        let jiggle = if opts.jiggle.is_finite() && opts.jiggle > 0.05 {
            opts.jiggle
        } else {
            1.0
        };

        let drop_sz = drop_dimensions(button_rect);
        let btn_c = rect_center(button_rect);
        let menu_c = rect_center(menu_rect);

        let center_params = if opening {
            DROP_CENTER_OPEN
        } else {
            DROP_CENTER_CLOSE
        };
        let size_params = if opening {
            DROP_SIZE_OPEN
        } else {
            DROP_SIZE_CLOSE
        };
        let damp_scale = 1.0 / jiggle.clamp(0.3, 2.0).sqrt();

        let mut cx = Spring::new(
            center_params.stiffness,
            center_params.damping * damp_scale,
            center_params.mass,
        );
        let mut cy = Spring::new(
            center_params.stiffness,
            center_params.damping * damp_scale,
            center_params.mass,
        );
        let mut w = Spring::new(
            size_params.stiffness,
            size_params.damping * damp_scale,
            size_params.mass,
        );
        let mut h = Spring::new(
            size_params.stiffness,
            size_params.damping * damp_scale,
            size_params.mass,
        );

        let init = state.unwrap_or_default();
        if opening {
            let start_rect = init
                .body
                .unwrap_or([btn_c[0] - drop_sz[0] * 0.5, btn_c[1] - drop_sz[1] * 0.5, drop_sz[0], drop_sz[1]]);
            let sc = rect_center(start_rect);
            cx.value = sc[0];
            cy.value = sc[1];
            cx.target = menu_c[0];
            cy.target = menu_c[1];
            w.value = start_rect[2].max(1.0);
            h.value = start_rect[3].max(1.0);
            w.target = menu_rect[2].max(1.0);
            h.target = menu_rect[3].max(1.0);

            if let Some(vel) = init.vel {
                cx.velocity = vel[0];
                cy.velocity = vel[1];
            } else {
                cx.velocity = (menu_c[0] - sc[0]) * DROP_THROW_OPEN;
                cy.velocity = (menu_c[1] - sc[1]) * DROP_THROW_OPEN;
            }
        } else {
            let start_rect = init.body.unwrap_or(menu_rect);
            let sc = rect_center(start_rect);
            cx.value = sc[0];
            cy.value = sc[1];
            cx.target = btn_c[0];
            cy.target = btn_c[1];
            w.value = start_rect[2].max(1.0);
            h.value = start_rect[3].max(1.0);
            w.target = drop_sz[0];
            h.target = drop_sz[1];

            if let Some(vel) = init.vel {
                cx.velocity = vel[0];
                cy.velocity = vel[1];
            } else {
                cx.velocity = (btn_c[0] - sc[0]) * DROP_THROW_CLOSE;
                cy.velocity = (btn_c[1] - sc[1]) * DROP_THROW_CLOSE;
            }
        }

        if let Some(sz_v) = init.sz {
            if sz_v[0].is_finite() {
                w.velocity = sz_v[0];
            }
            if sz_v[1].is_finite() {
                h.velocity = sz_v[1];
            }
        }

        let content_t = init.content.unwrap_or(if opening { 0.0 } else { 1.0 }).clamp(0.0, 1.0);
        let glass_t = if opening && init.body.is_none() {
            0.0
        } else {
            1.0
        };
        let axis_y = (menu_c[1] - btn_c[1]).abs() >= (menu_c[0] - btn_c[0]).abs();

        Self {
            opening,
            button_rect,
            menu_rect,
            menu_radius,
            pace,
            jiggle,
            cx,
            cy,
            w,
            h,
            age_s: 0.0,
            arrived_at_s: None,
            content_t,
            glass_t,
            axis_y,
            done: false,
            last_frame: None,
        }
    }

    pub fn retarget(
        &mut self,
        button_rect: [f64; 4],
        menu_rect: Option<[f64; 4]>,
        menu_radius: f64,
    ) {
        self.button_rect = button_rect;
        self.menu_radius = menu_radius;
        if let Some(mr) = menu_rect {
            self.menu_rect = mr;
        }
        if self.opening {
            let mc = rect_center(self.menu_rect);
            self.cx.target = mc[0];
            self.cy.target = mc[1];
            self.w.target = self.menu_rect[2].max(1.0);
            self.h.target = self.menu_rect[3].max(1.0);
        } else {
            let bc = rect_center(self.button_rect);
            let drop_sz = drop_dimensions(self.button_rect);
            self.cx.target = bc[0];
            self.cy.target = bc[1];
            self.w.target = drop_sz[0];
            self.h.target = drop_sz[1];
        }
    }

    pub fn step(&mut self, elapsed_s: f64) -> DropMorphFrame {
        if self.done {
            if let Some(frame) = self.last_frame {
                return frame;
            }
        }

        let dt = if elapsed_s.is_finite() {
            elapsed_s.clamp(0.0, MAX_STEP_S) * self.pace
        } else {
            0.0
        };
        self.age_s += dt;
        let ms = dt * 1000.0;

        let cx_done = self.cx.update(ms);
        let cy_done = self.cy.update(ms);

        let bloom_active = !self.opening || self.age_s >= DROP_BLOOM_DELAY;
        let (w_done, h_done) = if bloom_active {
            (self.w.update(ms), self.h.update(ms))
        } else {
            (false, false)
        };

        let vx = self.cx.velocity;
        let vy = self.cy.velocity;
        if vx.abs() > 1.0 || vy.abs() > 1.0 {
            self.axis_y = vy.abs() >= vx.abs();
        }
        let speed = vx.hypot(vy);
        let stretch =
            ((speed / DROP_SPEED_AT_MAX).min(1.0) * DROP_STRETCH_MAX * self.jiggle).clamp(0.0, 0.75);
        let along = 1.0 + stretch;
        let across = 1.0 / (1.0 + stretch * 0.45);
        let (sx_stretch, sy_stretch) = if self.axis_y {
            (across, along)
        } else {
            (along, across)
        };

        let bw = (self.w.value * sx_stretch).max(1.0);
        let bh = (self.h.value * sy_stretch).max(1.0);
        let bx = self.cx.value - bw * 0.5;
        let by = self.cy.value - bh * 0.5;

        let drop_sz = drop_dimensions(self.button_rect);
        let progress = if self.menu_rect[3] > drop_sz[1] {
            ((self.h.value - drop_sz[1]) / (self.menu_rect[3] - drop_sz[1])).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let drop_radius = drop_sz[0].min(drop_sz[1]) * 0.5;
        let body_radius = drop_radius + (self.menu_radius - drop_radius) * progress;

        if self.opening {
            self.glass_t = (self.glass_t + dt / DROP_GLASS_IN_S).min(1.0);
            let arrived = progress >= DROP_CONTENT_AT
                || (self.cx.value - self.cx.target).hypot(self.cy.value - self.cy.target)
                    <= DROP_ARRIVE_PAD
                || self.age_s >= DROP_ARRIVE_MAX_S;
            if arrived && self.arrived_at_s.is_none() {
                self.arrived_at_s = Some(self.age_s);
            }
            if self.arrived_at_s.is_some() {
                self.content_t = (self.content_t + dt / DROP_CONTENT_S).min(1.0);
            }
        } else {
            self.content_t = (self.content_t - dt / DROP_CONTENT_OUT_S).max(0.0);
            let tail_dist =
                (self.cx.value - self.cx.target).hypot(self.cy.value - self.cy.target);
            if tail_dist < 40.0 || self.age_s > 0.14 {
                self.glass_t = (self.glass_t - dt / DROP_GLASS_OUT_S).max(0.0);
            }
        }

        let mw = self.menu_rect[2].max(1.0);
        let mh = self.menu_rect[3].max(1.0);
        let sx = bw / mw;
        let sy = bh / mh;

        let content_opacity = ease_out_cubic(self.content_t);
        let content_scale = if self.opening {
            0.9 + 0.1 * content_opacity
        } else {
            (0.75 + 0.25 * content_opacity).min(sx.max(sy))
        };

        let all_settled = if self.opening {
            cx_done && cy_done && w_done && h_done && self.content_t >= 1.0 && self.glass_t >= 1.0
        } else {
            (cx_done && cy_done && w_done && h_done && self.glass_t <= 0.0)
                || (self.glass_t <= 0.0 && self.content_t <= 0.0 && self.age_s > 0.18)
        };
        self.done = all_settled;

        let frame = DropMorphFrame {
            body: [bx, by, bw, bh],
            body_radius,
            content_scale,
            content_opacity,
            lens: (1.0 - progress) * 0.4 + stretch * 0.6,
            glass_opacity: self.glass_t,
            soften: stretch * 0.5,
            done: self.done,
            vel: [vx, vy],
            scale: [sx, sy],
            stretch,
            axis_y: self.axis_y,
        };
        self.last_frame = Some(frame);
        frame
    }

    pub fn frame(&self) -> Option<DropMorphFrame> {
        self.last_frame
    }

    pub fn done(&self) -> bool {
        self.done
    }

    pub fn velocities(&self) -> [f64; 2] {
        [self.cx.velocity, self.cy.velocity]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuMorphMode {
    GlassFade,
    Materialize,
    SlideUp,
    SlideDown,
    Elastic,
    DropMorph,
}

impl MenuMorphMode {
    pub fn parse(s: &str) -> Self {
        match s {
            "materialize" => Self::Materialize,
            "slide-up" => Self::SlideUp,
            "slide-down" => Self::SlideDown,
            "elastic" => Self::Elastic,
            "drop-morph" => Self::DropMorph,
            _ => Self::GlassFade,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuMorphFrame {
    pub rect: [f64; 4],
    pub radius: f64,
    pub content_scale: f64,
    pub content_opacity: f64,
    pub glass_opacity: f64,
    pub done: bool,
}

/// Steps menu open/close spring pair `(progress, scale)`.
pub fn step_menu_spring(
    progress: &mut Spring,
    scale: &mut Spring,
    opening: bool,
    elapsed_ms: f64,
) -> (bool, f64, f64) {
    progress.target = if opening { 1.0 } else { 0.0 };
    scale.target = if opening { 1.0 } else { 0.85 };
    let p_done = progress.update(elapsed_ms);
    let s_done = scale.update(elapsed_ms);
    (p_done && s_done, progress.value, scale.value)
}

/// General menu morph animator supporting all menu animation presets + DropMorph handoff.
#[derive(Debug, Clone)]
pub struct MenuMorphMotion {
    pub mode: MenuMorphMode,
    pub opening: bool,
    origin: [f64; 4],
    target: [f64; 4],
    radius: f64,
    progress: SwiftSpring,
    drop: Option<DropMorphMotion>,
}

impl MenuMorphMotion {
    pub fn new(
        mode: MenuMorphMode,
        opening: bool,
        origin: [f64; 4],
        target: [f64; 4],
        radius: f64,
    ) -> Self {
        let mut progress = SwiftSpring::new(if opening { 0.28 } else { 0.20 }, if mode == MenuMorphMode::Elastic { 0.68 } else { 0.92 }, 1.0);
        progress.value = if opening { 0.0 } else { 1.0 };
        progress.target = if opening { 1.0 } else { 0.0 };

        let drop = if mode == MenuMorphMode::DropMorph {
            Some(DropMorphMotion::new(
                opening,
                origin,
                target,
                radius,
                None,
                DropMorphOpts::default(),
            ))
        } else {
            None
        };

        Self {
            mode,
            opening,
            origin,
            target,
            radius,
            progress,
            drop,
        }
    }

    pub fn retarget(&mut self, origin: [f64; 4], target: [f64; 4], radius: f64) {
        self.origin = origin;
        self.target = target;
        self.radius = radius;
        if let Some(drop) = &mut self.drop {
            drop.retarget(origin, Some(target), radius);
        }
    }

    pub fn step(&mut self, elapsed_ms: f64) -> MenuMorphFrame {
        if let Some(drop) = &mut self.drop {
            let f = drop.step(elapsed_ms / 1000.0);
            return MenuMorphFrame {
                rect: f.body,
                radius: f.body_radius,
                content_scale: f.content_scale,
                content_opacity: f.content_opacity,
                glass_opacity: f.glass_opacity,
                done: f.done,
            };
        }

        let done = self.progress.update(elapsed_ms);
        let t = self.progress.value.clamp(0.0, 1.35);
        let k = self.progress.value;

        let (rect, content_scale, content_opacity, glass_opacity) = match self.mode {
            MenuMorphMode::GlassFade => (self.target, 1.0, t.clamp(0.0, 1.0), t.clamp(0.0, 1.0)),
            MenuMorphMode::Materialize | MenuMorphMode::Elastic => {
                let s = 0.92 + 0.08 * k;
                let w = self.target[2] * s;
                let h = self.target[3] * s;
                let x = self.target[0] + (self.target[2] - w) * 0.5;
                let y = self.target[1] + (self.target[3] - h) * 0.5;
                ([x, y, w, h], s, t.clamp(0.0, 1.0), t.clamp(0.0, 1.0))
            }
            MenuMorphMode::SlideUp => {
                let dy = (1.0 - k) * 18.0;
                (
                    [self.target[0], self.target[1] + dy, self.target[2], self.target[3]],
                    1.0,
                    t.clamp(0.0, 1.0),
                    t.clamp(0.0, 1.0),
                )
            }
            MenuMorphMode::SlideDown => {
                let dy = -(1.0 - k) * 18.0;
                (
                    [self.target[0], self.target[1] + dy, self.target[2], self.target[3]],
                    1.0,
                    t.clamp(0.0, 1.0),
                    t.clamp(0.0, 1.0),
                )
            }
            MenuMorphMode::DropMorph => unreachable!(),
        };

        MenuMorphFrame {
            rect,
            radius: self.radius,
            content_scale,
            content_opacity,
            glass_opacity,
            done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_and_swift_spring_settle_at_target() {
        let mut s = Spring::new(200.0, 22.0, 1.0);
        s.target = 100.0;
        let mut settled = false;
        for _ in 0..240 {
            if s.update(16.0) {
                settled = true;
                break;
            }
        }
        assert!(settled);
        assert_eq!(s.value, 100.0);

        let mut sw = SwiftSpring::new(0.35, 0.72, 1.0);
        sw.target = 50.0;
        let mut sw_settled = false;
        for _ in 0..240 {
            if sw.update(16.0) {
                sw_settled = true;
                break;
            }
        }
        assert!(sw_settled);
        assert_eq!(sw.value, 50.0);
    }

    #[test]
    fn drop_morph_opens_and_closes_cleanly() {
        let btn = [100.0, 10.0, 40.0, 24.0];
        let menu = [60.0, 44.0, 320.0, 400.0];
        let mut open = DropMorphMotion::new(true, btn, menu, 16.0, None, DropMorphOpts::default());
        let mut last = open.step(0.016);
        assert!(last.body[2].is_finite() && last.body[3].is_finite());
        for _ in 0..180 {
            last = open.step(0.016);
            if last.done {
                break;
            }
        }
        assert!(last.done);
        assert!((last.body[2] - 320.0).abs() < 1.0);
        assert_eq!(last.glass_opacity, 1.0);

        let mut close = DropMorphMotion::new(false, btn, menu, 16.0, None, DropMorphOpts::default());
        let mut cf = close.step(0.016);
        for _ in 0..180 {
            cf = close.step(0.016);
            if cf.done {
                break;
            }
        }
        assert!(cf.done);
        assert_eq!(cf.glass_opacity, 0.0);
    }
}
