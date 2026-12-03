use std::{f32::consts::TAU, time::Duration};

use glam::{Quat, Vec2, Vec3};
use render::Camera;
use winit::{event::MouseButton, keyboard::KeyCode};
use world::MAX_DISTANCE;

const BASE_SPEED: f32 = 9.0;
const MIN_SPEED: f32 = 0.01;
const MAX_SPEED: f32 = 2.0;
const SPEED_STEP: f32 = 0.06;
const FAST: f32 = 5.0;
const SLOW: f32 = 0.2;
const ACCELERATION_PER_SECOND: f32 = 1.8;
const MAX_BOOST_TIME: f32 = 10.0;
const EASING: f32 = 0.4;
const CHASE: f32 = EASING / 4.0;
const MAX_STEP: f32 = 0.1;
const LOOK_RADIANS_PER_COUNT: f32 = 0.0022;
const MAX_PITCH: f32 = 89f32.to_radians();
const START_PIVOT_DISTANCE: f32 = 10.0;
const MIN_PIVOT_DISTANCE: f32 = 1.0;
const ZOOM_HEIGHT_MARGIN: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Idle,
    Fly,
    Zoom { start: Vec3, start_distance: f32, height: f32, drag_down: f32 },
    Pan,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Motion {
    Still,
    Moving { boost_time: f32 },
    Stopping { from: Vec3, elapsed: f32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Held {
    forward: bool,
    back: bool,
    left: bool,
    right: bool,
    up: bool,
    down: bool,
}

impl Held {
    fn slot(&mut self, key: KeyCode) -> Option<&mut bool> {
        match key {
            KeyCode::KeyW => Some(&mut self.forward),
            KeyCode::KeyS => Some(&mut self.back),
            KeyCode::KeyA => Some(&mut self.left),
            KeyCode::KeyD => Some(&mut self.right),
            KeyCode::KeyE => Some(&mut self.up),
            KeyCode::KeyQ => Some(&mut self.down),
            _ => None,
        }
    }

    fn direction(self) -> Vec3 {
        let axis = |positive: bool, negative: bool| f32::from(positive) - f32::from(negative);
        Vec3::new(
            axis(self.right, self.left),
            axis(self.up, self.down),
            axis(self.back, self.forward),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Navigation {
    position: Vec3,
    yaw: f32,
    pitch: f32,
    pivot_distance: f32,
    speed: f32,
    velocity: Vec3,
    motion: Motion,
    action: Action,
    held: Held,
    shift: bool,
    alt: bool,
}

impl Navigation {
    pub fn looking_at(position: Vec3, target: Vec3) -> Self {
        let mut navigation = Self {
            position,
            yaw: 0.0,
            pitch: 0.0,
            pivot_distance: START_PIVOT_DISTANCE,
            speed: 1.0,
            velocity: Vec3::ZERO,
            motion: Motion::Still,
            action: Action::Idle,
            held: Held::default(),
            shift: false,
            alt: false,
        };
        navigation.look(position, target - position);
        navigation
    }

    pub fn look(&mut self, position: Vec3, forward: Vec3) {
        self.release();
        let direction = forward.normalize_or(Vec3::NEG_Z);
        self.position = self.limit(position);
        self.yaw = (-direction.x).atan2(-direction.z).rem_euclid(TAU);
        self.pitch = direction.y.asin().clamp(-MAX_PITCH, MAX_PITCH);
        self.pivot_distance = START_PIVOT_DISTANCE;
    }

    pub fn camera(&self, fov_y: f32) -> Camera {
        Camera { position: self.position, rotation: self.rotation(), fov_y }
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    pub fn position(&self) -> Vec3 {
        self.position
    }

    pub fn dragging(&self) -> bool {
        self.action != Action::Idle
    }

    pub fn key(&mut self, key: KeyCode, pressed: bool) {
        if let Some(slot) = self.held.slot(key) {
            *slot = pressed;
            self.update_motion();
        }
    }

    pub fn modifiers(&mut self, shift: bool, alt: bool) {
        self.shift = shift;
        self.alt = alt;
        self.update_motion();
    }

    pub fn button(&mut self, button: MouseButton, pressed: bool, pointer_y: f32) {
        if pressed {
            self.start(button, pointer_y);
        } else if self.owner() == Some(button) {
            self.action = Action::Idle;
            self.update_motion();
        }
    }

    pub fn wheel(&mut self, notches: f32) {
        if self.action == Action::Fly && notches.is_finite() {
            self.speed = (self.speed + SPEED_STEP * notches).clamp(MIN_SPEED, MAX_SPEED);
            self.update_motion();
        }
    }

    pub fn mouse_motion(&mut self, delta: Vec2, viewport_height: f32, fov_y: f32) {
        if !delta.is_finite() {
            return;
        }
        match self.action {
            Action::Idle => {}
            Action::Fly => {
                self.yaw = (self.yaw - delta.x * LOOK_RADIANS_PER_COUNT).rem_euclid(TAU);
                self.pitch =
                    (self.pitch - delta.y * LOOK_RADIANS_PER_COUNT).clamp(-MAX_PITCH, MAX_PITCH);
            }
            Action::Zoom { start, start_distance, height, drag_down } => {
                let drag_down = drag_down + delta.y;
                self.action = Action::Zoom { start, start_distance, height, drag_down };
                let travel =
                    (-2.0 * start_distance * drag_down / height).max(start_distance - MAX_DISTANCE);
                self.pivot_distance = (start_distance - travel).max(MIN_PIVOT_DISTANCE);
                self.position = self.limit(start + self.forward() * travel);
            }
            Action::Pan => {
                let per_pixel =
                    2.0 * self.pivot_distance * (fov_y * 0.5).tan() / viewport_height.max(1.0);
                let rotation = self.rotation();
                let offset = rotation * Vec3::new(-delta.x, delta.y, 0.0) * per_pixel;
                self.position = self.limit(self.position + offset);
            }
        }
    }

    pub fn release(&mut self) {
        self.held = Held::default();
        self.shift = false;
        self.alt = false;
        self.action = Action::Idle;
        self.stop();
    }

    pub fn advance(&mut self, elapsed: Duration) {
        let dt = elapsed.as_secs_f32().min(MAX_STEP);
        let displacement = match self.motion {
            Motion::Still => Vec3::ZERO,
            Motion::Moving { boost_time } => {
                let growth = ACCELERATION_PER_SECOND.ln();
                let growing = (MAX_BOOST_TIME - boost_time).clamp(0.0, dt);
                let target = self.target_direction() * self.base_speed();
                let target = target * (growth * boost_time).exp();
                let (first, velocity) = chase(self.velocity, target, growth, growing);
                let target = target * (growth * growing).exp();
                let (second, velocity) = chase(velocity, target, 0.0, dt - growing);
                self.velocity = velocity;
                self.motion = Motion::Moving { boost_time: boost_time + growing };
                first + second
            }
            Motion::Stopping { from, elapsed } => {
                let (displacement, velocity) = ease_out(from, elapsed, dt);
                if elapsed + dt >= EASING {
                    self.stop();
                } else {
                    self.velocity = velocity;
                    self.motion = Motion::Stopping { from, elapsed: elapsed + dt };
                }
                displacement
            }
        };
        self.position = self.limit(self.position + self.rotation() * displacement);
    }

    fn start(&mut self, button: MouseButton, pointer_y: f32) {
        if self.action != Action::Idle {
            return;
        }
        self.action = match button {
            MouseButton::Right if self.alt => Action::Zoom {
                start: self.position,
                start_distance: self.pivot_distance,
                height: ZOOM_HEIGHT_MARGIN + pointer_y.max(0.0),
                drag_down: 0.0,
            },
            MouseButton::Right => Action::Fly,
            MouseButton::Middle => Action::Pan,
            _ => return,
        };
        if self.action == Action::Fly {
            self.update_motion();
        } else {
            self.stop();
        }
    }

    fn owner(&self) -> Option<MouseButton> {
        match self.action {
            Action::Idle => None,
            Action::Fly | Action::Zoom { .. } => Some(MouseButton::Right),
            Action::Pan => Some(MouseButton::Middle),
        }
    }

    fn update_motion(&mut self) {
        let moving = self.target_direction() != Vec3::ZERO;
        self.motion = match (self.motion, moving) {
            (Motion::Moving { boost_time }, true) => Motion::Moving { boost_time },
            (_, true) => Motion::Moving { boost_time: 0.0 },
            (Motion::Moving { .. }, false) if self.velocity != Vec3::ZERO => {
                Motion::Stopping { from: self.velocity, elapsed: 0.0 }
            }
            (Motion::Moving { .. }, false) => Motion::Still,
            (motion, false) => motion,
        };
    }

    fn stop(&mut self) {
        self.velocity = Vec3::ZERO;
        self.motion = Motion::Still;
    }

    fn base_speed(&self) -> f32 {
        let modifier = if self.shift {
            FAST
        } else if self.alt {
            SLOW
        } else {
            1.0
        };
        BASE_SPEED * self.speed * modifier
    }

    fn target_direction(&self) -> Vec3 {
        if self.action != Action::Fly {
            return Vec3::ZERO;
        }
        let direction = self.held.direction();
        let rotation = self.rotation();
        let world = rotation * Vec3::new(direction.x, 0.0, direction.z) + Vec3::Y * direction.y;
        rotation.inverse() * world.normalize_or_zero()
    }

    fn rotation(&self) -> Quat {
        Quat::from_rotation_y(self.yaw) * Quat::from_rotation_x(self.pitch)
    }

    fn forward(&self) -> Vec3 {
        self.rotation() * Vec3::NEG_Z
    }

    fn limit(&self, position: Vec3) -> Vec3 {
        position.clamp_length_max(MAX_DISTANCE)
    }
}

fn chase(velocity: Vec3, target: Vec3, growth: f32, dt: f32) -> (Vec3, Vec3) {
    let grown = (growth * dt).exp();
    let decay = (-dt / CHASE).exp();
    let settled = target / (1.0 + growth * CHASE);
    let offset = velocity - settled;
    let growing_time = if growth == 0.0 { dt } else { (grown - 1.0) / growth };
    let displacement = settled * growing_time + offset * CHASE * (1.0 - decay);
    (displacement, settled * grown + offset * decay)
}

fn ease_out(from: Vec3, elapsed: f32, dt: f32) -> (Vec3, Vec3) {
    let remaining = |time: f32| (1.0 - time / EASING).max(0.0);
    let (before, after) = (remaining(elapsed), remaining(elapsed + dt));
    let displacement = from * EASING / 5.0 * (before.powi(5) - after.powi(5));
    (displacement, from * after.powi(4))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flying_forward() -> Navigation {
        let mut navigation = Navigation::looking_at(Vec3::ZERO, Vec3::NEG_Z);
        navigation.button(MouseButton::Right, true, 0.0);
        navigation.key(KeyCode::KeyW, true);
        navigation
    }

    fn assert_close(a: Vec3, b: Vec3) {
        assert!(a.abs_diff_eq(b, 1e-4), "{a} != {b}");
    }

    #[test]
    fn step_size_does_not_change_motion() {
        let mut large = flying_forward();
        let mut small = flying_forward();
        let mut run = |press: KeyCode, release: KeyCode| {
            for navigation in [&mut large, &mut small] {
                navigation.key(release, false);
                navigation.key(press, true);
            }
            large.advance(Duration::from_millis(100));
            for _ in 0..10 {
                small.advance(Duration::from_millis(10));
            }
            assert_close(large.position, small.position);
            assert_close(large.velocity, small.velocity);
        };
        run(KeyCode::KeyW, KeyCode::KeyS);
        run(KeyCode::KeyS, KeyCode::KeyW);
        run(KeyCode::KeyW, KeyCode::KeyS);
    }

    #[test]
    fn releasing_right_mouse_eases_to_a_stop() {
        let mut navigation = flying_forward();
        for _ in 0..20 {
            navigation.advance(Duration::from_millis(100));
        }
        let moving = navigation.velocity;
        navigation.button(MouseButton::Right, false, 0.0);
        let advance = |navigation: &mut Navigation, steps| {
            for _ in 0..steps {
                navigation.advance(Duration::from_millis(100));
            }
        };
        advance(&mut navigation, 2);
        assert_close(navigation.velocity, moving * 0.5f32.powi(4));
        advance(&mut navigation, 2);
        assert_eq!(navigation.velocity, Vec3::ZERO);
    }
}
