//! The moving light behind Now Playing: the blurred cover with spots of itself that turn and drift
//! over it, faster and wider on every beat, as in Apple Music.
//!
//! The window shows one tiny picture, stretched, and each step mixes a new one. That takes the
//! processor well under a millisecond, where layers that move over each other would keep the
//! graphics card busy with the whole window several times.

use std::cell::RefCell;
use std::sync::Arc;

use rune::Pixels;

use crate::art::WASH;

/// Pixels a side of the picture.
const SIDE: u32 = 96;

/// Seconds between two steps. Each one repaints the whole window, and nobody can tell 30 a second
/// from 120 with something this soft.
const STEP: f64 = 1.0 / 30.0;

/// The path of one copy of the cover, relative to the window: its size, how far it travels, how
/// fast it goes back and forth each way and turns, in radians per second, where it starts, and how
/// much a beat swells it.
struct Path {
    size: f32,
    reach: [f32; 2],
    speed: [f64; 2],
    spin: f64,
    from: f64,
    swell: f32,
}

/// The first one fills the window. The others are spots over it.
const PATHS: [Path; 3] = [
    Path {
        size: 1.6,
        reach: [0.11, 0.11],
        speed: [0.23, 0.17],
        spin: 0.0,
        from: 0.0,
        swell: 0.04,
    },
    Path {
        size: 1.5,
        reach: [0.28, 0.22],
        speed: [0.47, 0.36],
        spin: 0.21,
        from: 1.0,
        swell: 0.16,
    },
    Path {
        size: 1.1,
        reach: [0.30, 0.28],
        speed: [-0.61, 0.52],
        spin: -0.34,
        from: 3.6,
        swell: 0.24,
    },
];

/// The colours of one cover, `WASH` pixels a side, and the picture mixed from them.
#[derive(Clone)]
pub struct Light {
    colours: Arc<[u8]>,
    pub picture: Pixels,
}

impl Light {
    pub fn new(colours: Vec<u8>) -> Self {
        Self {
            colours: colours.into(),
            picture: Pixels::new(),
        }
    }

    /// The colour at `x`, `y`, from 0 to 1. The edge goes on outside.
    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        let last = WASH as usize - 1;
        let cell = |v: f32| {
            let v = (v * WASH as f32 - 0.5).clamp(0.0, last as f32);
            (v as usize, (v as usize + 1).min(last), v.fract())
        };
        let ((x0, x1, fx), (y0, y1, fy)) = (cell(x), cell(y));
        let px =
            |x: usize, y: usize, c: usize| f32::from(self.colours[(y * WASH as usize + x) * 4 + c]);
        [0, 1, 2].map(|c| {
            let top = px(x0, y0, c) + (px(x1, y0, c) - px(x0, y0, c)) * fx;
            let low = px(x0, y1, c) + (px(x1, y1, c) - px(x0, y1, c)) * fx;
            top + (low - top) * fy
        })
    }
}

#[derive(Default)]
pub struct Flow {
    /// The lights in the window: the playing song's, and the one before it while that fades.
    shown: RefCell<[Option<Light>; 2]>,
    at: f64,
    /// The picture of the moving cover that was in the window at the last look.
    film: Option<f64>,
    phase: f64,
    /// The usual bass level of the song, and how far a beat is over it right now, from 0 to 1.
    usual: f32,
    beat: f32,
}

impl Flow {
    /// Moves the light on to `now`, in seconds, while the bass of the song is at `level` and a
    /// moving cover shows its picture `film`. Returns the seconds left until it moves again.
    pub fn step(&mut self, now: f64, level: f32, film: Option<f64>) -> f64 {
        let dt = now - self.at;
        // Light and cover in one frame change most of the window, and then this frame and the next
        // are drawn whole. So the light moves in the frame after each new picture of the cover.
        let after = film != self.film;
        self.film = film;
        if film.is_some() && (0.0..2.0 * STEP).contains(&dt) {
            if !after || dt < 0.6 * STEP {
                return (STEP - dt).max(0.004);
            }
        } else if (0.0..STEP - 0.004).contains(&dt) {
            // A frame may come a little early.
            return STEP - dt;
        }
        let dt = dt.clamp(0.0, 3.0 * STEP);
        self.at = now;
        let ease = |secs: f64| 1.0 - (-dt / secs).exp() as f32;
        self.usual += (level - self.usual) * ease(2.0);
        let hit = if level > 0.01 {
            (level / self.usual.max(0.01) - 1.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.beat += (hit - self.beat) * ease(if hit > self.beat { 0.05 } else { 0.32 });
        self.phase += dt * (1.0 + 2.2 * f64::from(self.beat));
        for light in self.shown.borrow().iter().flatten() {
            self.mix(light);
        }
        STEP
    }

    /// Keeps `light` moving from now on, until two others came after it.
    pub fn show(&self, light: &Light) {
        self.mix(light);
        let mut shown = self.shown.borrow_mut();
        let known = |l: &Light| Arc::ptr_eq(&l.colours, &light.colours);
        if !shown.iter().flatten().any(known) {
            shown.rotate_right(1);
            shown[0] = Some(light.clone());
        }
    }

    fn mix(&self, light: &Light) {
        let copies = PATHS.map(|p| {
            let there = |speed: f64| (self.phase * speed + p.from).sin() as f32;
            let (sin, cos) = (self.phase * p.spin).sin_cos();
            (
                p.reach[0] * there(p.speed[0]),
                p.reach[1] * there(p.speed[1]),
                p.size * (1.0 + p.swell * self.beat),
                [sin as f32, cos as f32],
            )
        });
        let mut px = Vec::with_capacity((SIDE * SIDE * 4) as usize);
        for i in 0..SIDE * SIDE {
            let [x, y] = [i % SIDE, i / SIDE].map(|v| (v as f32 + 0.5) / SIDE as f32 - 0.5);
            let mut colour = [0.0; 3];
            for (k, (dx, dy, size, [sin, cos])) in copies.iter().enumerate() {
                let (u, v) = ((x - dx) / size, (y - dy) / size);
                let (u, v) = (u * cos - v * sin, u * sin + v * cos);
                let inside = (1.0 - 2.0 * u.hypot(v)).max(0.0);
                let ink = if k == 0 {
                    1.0
                } else {
                    inside * inside * (3.0 - 2.0 * inside)
                };
                if ink > 0.0 {
                    let over = light.at(u + 0.5, v + 0.5);
                    for (c, over) in colour.iter_mut().zip(over) {
                        *c += (over - *c) * ink;
                    }
                }
            }
            // Darker towards the bottom, so that white text can be read on any cover.
            let shade = 0.58 - y * if y < 0.0 { 0.16 } else { 0.32 };
            px.extend(colour.map(|c| (c * shade).round() as u8));
            px.push(255);
        }
        light.picture.set(SIDE, SIDE, px);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_beat_moves_the_light_on_and_a_hidden_window_does_not() {
        let run = |bass: fn(u32) -> f32| {
            let mut flow = Flow::default();
            let mut most = 0.0_f32;
            for frame in 1..=1_200 {
                flow.step(f64::from(frame) / 120.0, bass(frame), None);
                most = most.max(flow.beat);
            }
            (flow.phase, most)
        };
        let (still, none) = run(|_| 0.0);
        assert!((still - 10.0).abs() < 0.1 && none == 0.0, "{still} {none}");
        // A kick twice a second, over a quiet bass line.
        let (danced, most) = run(|frame| if frame % 60 < 8 { 0.4 } else { 0.05 });
        assert!(most > 0.5 && danced > still + 2.0, "{most} {danced}");
        let mut flow = Flow::default();
        flow.step(500.0, 0.0, None);
        assert!(flow.phase <= 0.1);
    }

    #[test]
    fn the_light_keeps_out_of_the_frames_of_a_moving_cover() {
        // Frames of the screen for each picture of the cover: 60, 30 and 24 pictures a second.
        for every in [2, 4, 5] {
            let mut flow = Flow::default();
            let mut steps = 0;
            for frame in 1..=1_200 {
                // The cover stops half way, and the light goes on.
                let shown = (frame - 1).min(600) / every;
                let before = flow.at;
                flow.step(f64::from(frame) / 120.0, 0.0, Some(f64::from(shown)));
                if flow.at != before {
                    steps += 1;
                    let cover_moves = frame < 600 && frame % every == 0;
                    assert!(frame == 1 || !cover_moves, "both in {frame} of {every}");
                }
            }
            assert!((180..=310).contains(&steps), "{steps} steps for {every}");
        }
    }

    #[test]
    fn the_picture_moves_and_has_no_bare_edge() {
        let half = |i: u32| {
            if i % WASH < WASH / 2 {
                [200, 80, 80, 255]
            } else {
                [80, 80, 200, 255]
            }
        };
        let light = Light::new((0..WASH * WASH).flat_map(half).collect());
        let mut flow = Flow::default();
        flow.show(&light);
        let picture = || light.picture.rgba();
        let first = picture();
        for step in 1..=60 {
            flow.step(f64::from(step) * STEP, 0.2, None);
            // Green is the same in the whole cover, so only the shade may change it.
            for (i, px) in (0u32..).zip(picture().as_chunks::<4>().0) {
                let row = i / SIDE;
                let want = if row < SIDE / 2 { 46..=53 } else { 33..=47 };
                assert!(want.contains(&px[1]), "{} in row {row}", px[1]);
            }
        }
        assert!(picture() != first);
    }
}
