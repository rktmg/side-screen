//! Turns fingers on the picture into what a mouse would do.
//!
//! One finger clicks and drags. Two fingers scroll, and a tap with two fingers
//! is a right click. The left button is therefore only pressed once it is clear
//! that no second finger belongs to the touch: when the first one moves or
//! lifts. All places are in the phone's pixels.

/// What to tell the Mac.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gesture {
    Down { id: u32, x: f32, y: f32 },
    Move { id: u32, x: f32, y: f32 },
    Up { id: u32, x: f32, y: f32 },
    Cancel { id: u32, x: f32, y: f32 },
    /// Put the pointer there, so that the wheel turns what is under it.
    Hover { x: f32, y: f32 },
    /// How far the fingers went since the last time.
    Scroll { dx: f32, dy: f32 },
    RightClick { x: f32, y: f32 },
}

#[derive(Debug, Clone, Copy, Default)]
enum State {
    #[default]
    Idle,
    /// One finger that has not moved yet.
    Pending { id: u32, x: f32, y: f32 },
    Drag { id: u32, x: f32, y: f32 },
    Two { at: (f32, f32), from: (f32, f32), last: (f32, f32), scrolling: bool },
    /// Two fingers of which one has lifted.
    Ending { click: Option<(f32, f32)> },
}

#[derive(Debug, Default)]
pub struct Gestures {
    state: State,
    /// A finger may tremble this far.
    slop: f32,
}

fn middle(fingers: &[(u32, f32, f32)]) -> (f32, f32) {
    let two = &fingers[..fingers.len().min(2)];
    let n = two.len().max(1) as f32;
    (two.iter().map(|f| f.1).sum::<f32>() / n, two.iter().map(|f| f.2).sum::<f32>() / n)
}

impl Gestures {
    pub fn new(slop: f32) -> Self {
        Self { state: State::Idle, slop }
    }

    /// Is a finger (or two) on the picture?
    pub fn is_active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// The first finger touches.
    pub fn down(&mut self, id: u32, x: f32, y: f32) {
        self.state = State::Pending { id, x, y };
    }

    /// One more finger touches. `fingers` are all of them, the first one first.
    pub fn another(&mut self, fingers: &[(u32, f32, f32)], out: &mut Vec<Gesture>) {
        if let State::Pending { x, y, .. } = self.state {
            if fingers.len() == 2 {
                let now = middle(fingers);
                out.push(Gesture::Hover { x, y });
                self.state = State::Two { at: (x, y), from: now, last: now, scrolling: false };
            }
        }
    }

    pub fn moved(&mut self, fingers: &[(u32, f32, f32)], out: &mut Vec<Gesture>) {
        match &mut self.state {
            State::Pending { id, x, y } => {
                let (id, x, y) = (*id, *x, *y);
                let Some(&(_, nx, ny)) = fingers.iter().find(|f| f.0 == id) else { return };
                if (nx - x).hypot(ny - y) > self.slop {
                    out.push(Gesture::Down { id, x, y });
                    out.push(Gesture::Move { id, x: nx, y: ny });
                    self.state = State::Drag { id, x: nx, y: ny };
                }
            }
            State::Drag { id, x, y } => {
                if let Some(&(_, nx, ny)) = fingers.iter().find(|f| f.0 == *id) {
                    (*x, *y) = (nx, ny);
                    out.push(Gesture::Move { id: *id, x: nx, y: ny });
                }
            }
            State::Two { from, last, scrolling, .. } if fingers.len() >= 2 => {
                let now = middle(fingers);
                *scrolling |= (now.0 - from.0).hypot(now.1 - from.1) > self.slop;
                if *scrolling && now != *last {
                    out.push(Gesture::Scroll { dx: now.0 - last.0, dy: now.1 - last.1 });
                    *last = now;
                }
            }
            _ => {}
        }
    }

    /// A finger lifts while another one stays.
    pub fn one_lifted(&mut self, id: u32, out: &mut Vec<Gesture>) {
        match self.state {
            State::Drag { id: first, x, y } if first == id => {
                out.push(Gesture::Up { id, x, y });
                self.state = State::Ending { click: None };
            }
            State::Two { at, scrolling, .. } => self.state = State::Ending { click: (!scrolling).then_some(at) },
            _ => {}
        }
    }

    /// The last finger lifts.
    pub fn up(&mut self, x: f32, y: f32, out: &mut Vec<Gesture>) {
        match std::mem::take(&mut self.state) {
            State::Pending { id, x: sx, y: sy } => {
                out.push(Gesture::Down { id, x: sx, y: sy });
                out.push(Gesture::Up { id, x, y });
            }
            State::Drag { id, .. } => out.push(Gesture::Up { id, x, y }),
            State::Two { at, scrolling: false, .. } | State::Ending { click: Some(at) } => {
                out.push(Gesture::RightClick { x: at.0, y: at.1 });
            }
            _ => {}
        }
    }

    /// Something else takes over, for example a dialog.
    pub fn cancel(&mut self, out: &mut Vec<Gesture>) {
        if let State::Drag { id, x, y } = std::mem::take(&mut self.state) {
            out.push(Gesture::Cancel { id, x, y });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Gesture::*;
    use super::*;

    fn run(f: impl FnOnce(&mut Gestures, &mut Vec<Gesture>)) -> Vec<Gesture> {
        let mut out = Vec::new();
        let mut g = Gestures::new(10.0);
        f(&mut g, &mut out);
        assert!(!g.is_active(), "every touch ends");
        out
    }

    #[test]
    fn a_tap_clicks_where_it_began() {
        let out = run(|g, o| {
            g.down(0, 100.0, 100.0);
            g.moved(&[(0, 103.0, 101.0)], o);
            assert!(o.is_empty(), "nothing is pressed yet");
            g.up(103.0, 101.0, o);
        });
        assert_eq!(out, [Down { id: 0, x: 100.0, y: 100.0 }, Up { id: 0, x: 103.0, y: 101.0 }]);
    }

    #[test]
    fn a_moving_finger_drags_from_where_it_began() {
        let out = run(|g, o| {
            g.down(0, 100.0, 100.0);
            g.moved(&[(0, 150.0, 100.0)], o);
            g.up(160.0, 100.0, o);
        });
        assert_eq!(out, [Down { id: 0, x: 100.0, y: 100.0 }, Move { id: 0, x: 150.0, y: 100.0 }, Up { id: 0, x: 160.0, y: 100.0 }]);
    }

    #[test]
    fn two_fingers_scroll_and_never_press_a_button() {
        let out = run(|g, o| {
            g.down(0, 100.0, 100.0);
            g.another(&[(0, 100.0, 100.0), (1, 200.0, 100.0)], o);
            g.moved(&[(0, 100.0, 130.0), (1, 200.0, 130.0)], o);
            g.moved(&[(0, 100.0, 150.0), (1, 200.0, 150.0)], o);
            g.one_lifted(1, o);
            g.moved(&[(0, 100.0, 300.0)], o);
            g.up(100.0, 300.0, o);
        });
        assert_eq!(out, [Hover { x: 100.0, y: 100.0 }, Scroll { dx: 0.0, dy: 30.0 }, Scroll { dx: 0.0, dy: 20.0 }]);
    }

    #[test]
    fn a_tap_with_two_fingers_is_a_right_click() {
        let out = run(|g, o| {
            g.down(0, 100.0, 100.0);
            g.another(&[(0, 100.0, 100.0), (1, 200.0, 100.0)], o);
            g.one_lifted(0, o);
            g.up(200.0, 100.0, o);
        });
        assert_eq!(out, [Hover { x: 100.0, y: 100.0 }, RightClick { x: 100.0, y: 100.0 }]);
    }

    #[test]
    fn an_interrupted_drag_lets_go_and_an_interrupted_tap_does_nothing() {
        let out = run(|g, o| {
            g.down(0, 1.0, 1.0);
            g.cancel(o);
            g.down(0, 1.0, 1.0);
            g.moved(&[(0, 50.0, 1.0)], o);
            g.cancel(o);
        });
        assert_eq!(out.last(), Some(&Cancel { id: 0, x: 50.0, y: 1.0 }));
        assert_eq!(out.len(), 3);
    }
}
