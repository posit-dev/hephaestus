//! Input events: the vocabulary a host delivers to an application.
//!
//! These types are hephaestus's own rather than any windowing backend's,
//! and they live at the crate root rather than in [`crate::window`]
//! because they are presentation-generic: a window host translates winit
//! events into them, a web page translates DOM events into them for a
//! canvas host, and the plot layer's interaction interpreter consumes
//! them — none of which should depend on a windowing implementation.
//!
//! Positions are in device pixels, the coordinate space
//! [`Frame::size`](crate::window::Frame::size) and
//! [`EventCtx::pick_at`](crate::window::EventCtx::pick_at) report in.

use crate::geometry::{Point, Size, Vec2};

/// Something the host reported between frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// The drawing surface changed size, its scale factor changed, or both.
    ///
    /// Delivered before the frame at the new size is drawn.
    Resized {
        /// New drawing surface size in device pixels.
        size: Size,
        /// New dots per inch for the surface.
        dpi: f64,
    },

    /// The cursor moved to a new position over the window.
    CursorMoved {
        /// Cursor position in device pixels.
        position: Point,
    },

    /// The cursor left the window.
    CursorLeft,

    /// A mouse button went down.
    ///
    /// The cursor position is the host's tracked cursor; the platform
    /// reports the button and the position separately.
    MouseDown {
        /// Which button.
        button: MouseButton,
    },

    /// A mouse button came back up.
    MouseUp {
        /// Which button.
        button: MouseButton,
    },

    /// The scroll wheel turned, or a scroll gesture happened on a
    /// trackpad.
    Scroll {
        /// How far the gesture asked to scroll, in the units the platform
        /// reported.
        delta: ScrollDelta,
        /// Cursor position when the gesture happened, in device pixels.
        position: Point,
    },

    /// A pinch gesture on a trackpad or touchscreen.
    ///
    /// Platforms that report pinch do so as a relative magnification
    /// change; a consumer treating the gesture as a zoom divides the span
    /// by `1.0 + delta`. (A browser reports trackpad pinch as a wheel
    /// event with the control key held — the page embedding a canvas host
    /// does that translation before it dispatches.)
    Pinch {
        /// Relative magnification change: positive zooms in (fingers
        /// moving apart), negative zooms out.
        delta: f64,
        /// Cursor position when the gesture happened, in device pixels.
        position: Point,
    },

    /// A drag gesture, synthesized by the host from the raw button and
    /// cursor events (see [`GestureTracker`](crate::event::GestureTracker)).
    ///
    /// Delivered *after* the raw event it was recognized from, which
    /// keeps flowing unchanged.
    Drag {
        /// Where in the drag's lifecycle this event falls.
        phase: DragPhase,
        /// The button held for the whole drag.
        button: MouseButton,
        /// Current cursor position in device pixels.
        position: Point,
        /// Where the drag grabbed, in device pixels.
        origin: Point,
    },

    /// The primary button was pressed twice in quick succession over
    /// roughly the same spot, synthesized by the host's
    /// [`GestureTracker`](crate::event::GestureTracker) since platforms
    /// do not agree on a click-count event.
    DoubleClick {
        /// Which button.
        button: MouseButton,
        /// Cursor position in device pixels.
        position: Point,
    },

    /// A key went down or came back up.
    ///
    /// Modifier state travels with the event rather than being polled,
    /// since a page driving a canvas host has no other channel for it.
    Key {
        /// Whether the key went down or came up.
        phase: KeyPhase,
        /// Which key.
        key: Key,
        /// Modifier keys held when the event happened.
        modifiers: Modifiers,
        /// True for an auto-repeated press from a key held down. Repeat
        /// semantics are the platform's; the rate is not reported.
        repeat: bool,
    },

    /// The set of held modifier keys changed without another event to
    /// carry it — a modifier pressed or released on its own.
    ///
    /// A consumer that tracks modifier state across events (a
    /// shift-constrained drag, say) should seed from this and read the
    /// per-event `modifiers` thereafter.
    ModifiersChanged {
        /// The modifiers now held.
        modifiers: Modifiers,
    },

    /// The window gained keyboard focus.
    FocusGained,

    /// The window lost keyboard focus.
    ///
    /// Also the signal that an in-flight drag will deliver no more
    /// events — the OS may have stolen the pointer with the focus — so
    /// the host's [`GestureTracker`](crate::event::GestureTracker) ends
    /// any active drag when it sees this.
    FocusLost,

    /// The user asked to close the window.
    ///
    /// The window stays open until the app calls
    /// [`EventCtx::exit`](crate::window::EventCtx::exit).
    CloseRequested,
}

/// How far a scroll gesture travelled.
///
/// The two units come from the platform: a notched wheel reports whole
/// lines, a trackpad or smooth wheel reports device pixels. A consumer
/// treating the gesture as a zoom should scale its response accordingly
/// — a line is a coarse step, a pixel a fine one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScrollDelta {
    /// Whole lines, from a notched wheel. Positive `y` scrolls up.
    Lines(Vec2),
    /// Device pixels, from a trackpad or smooth wheel. Positive `y`
    /// scrolls up.
    Pixels(Vec2),
}

/// Where in a drag's lifecycle one [`Event::Drag`] falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragPhase {
    /// The button went down over the window; `origin` and `position`
    /// coincide.
    Started,
    /// The cursor moved with the button held.
    Moved,
    /// The button came up. `position` is the last cursor position seen.
    Ended,
}

/// Whether a [`Event::Key`] is a press or a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPhase {
    /// The key went down. Repeated events with `repeat` set are the
    /// platform's auto-repeat of the same press.
    Down,
    /// The key came back up.
    Up,
}

/// A key on the keyboard.
///
/// The named keys are the ones a plot interaction plausibly binds —
/// navigation, escape, paging — kept as their own variants so binding
/// tables stay locale-independent. Everything else arrives as
/// [`Key::Character`], the single lowercase character the key produces
/// unmodified (as a browser's `event.key` reports it); keys producing no
/// character and no named variant are not delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// Left arrow.
    ArrowLeft,
    /// Right arrow.
    ArrowRight,
    /// Up arrow.
    ArrowUp,
    /// Down arrow.
    ArrowDown,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Home.
    Home,
    /// End.
    End,
    /// Escape.
    Escape,
    /// Enter (return).
    Enter,
    /// Tab.
    Tab,
    /// Space.
    Space,
    /// Backspace.
    Backspace,
    /// Delete (forward delete).
    Delete,
    /// Any other key, identified by the single lowercase character it
    /// produces without modifiers.
    Character(char),
}

/// The modifier keys held during an event.
///
/// A `Copy` bitset rather than four bools so it can travel on every
/// event without growing the enum; platforms report the same four.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers(u8);

impl Modifiers {
    /// No modifiers held.
    pub const NONE: Self = Self(0);

    const SHIFT: u8 = 1;
    const CTRL: u8 = 2;
    const ALT: u8 = 4;
    const META: u8 = 8;

    /// Shift held.
    pub fn shift(self) -> bool {
        self.0 & Self::SHIFT != 0
    }

    /// Control held.
    pub fn ctrl(self) -> bool {
        self.0 & Self::CTRL != 0
    }

    /// Alt (option) held.
    pub fn alt(self) -> bool {
        self.0 & Self::ALT != 0
    }

    /// The platform's command key held: command on macOS, the windows
    /// key elsewhere.
    pub fn meta(self) -> bool {
        self.0 & Self::META != 0
    }

    /// The platform's primary shortcut modifier: `meta` on macOS,
    /// `ctrl` elsewhere. What "cmd+scroll" or "ctrl+scroll" should test.
    pub fn primary(self) -> bool {
        if cfg!(target_os = "macos") {
            self.meta()
        } else {
            self.ctrl()
        }
    }

    /// Set or clear one modifier. Hosts build the set from whatever the
    /// platform reports.
    pub fn with(&mut self, modifier: Modifier, held: bool) {
        let bit = match modifier {
            Modifier::Shift => Self::SHIFT,
            Modifier::Ctrl => Self::CTRL,
            Modifier::Alt => Self::ALT,
            Modifier::Meta => Self::META,
        };
        if held {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
}

/// One modifier key, for [`Modifiers::with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modifier {
    /// Shift.
    Shift,
    /// Control.
    Ctrl,
    /// Alt (option).
    Alt,
    /// The platform's command key.
    Meta,
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// The primary button.
    Left,
    /// The secondary button.
    Right,
    /// The middle button, usually the scroll wheel.
    Middle,
    /// The "back" side button.
    Back,
    /// The "forward" side button.
    Forward,
    /// Any further button, identified by its platform index.
    Other(u16),
}

/// Longest gap between a release and the next press that still reads as
/// a double-click, in milliseconds.
const DOUBLE_CLICK_WINDOW_MS: f64 = 500.0;
/// Furthest the cursor may travel between the two presses, in device
/// pixels. Generous because a double-click's jitter is several CSS
/// pixels, which a high-density display doubles.
const DOUBLE_CLICK_RADIUS: f64 = 12.0;

/// Recognises drags and double-clicks in a raw event stream.
///
/// One drag is tracked at a time: a second button going down mid-drag is
/// ignored until the first drag ends. Cursor position is tracked from
/// the same stream, since button events carry no position of their own.
/// A press that completes a double-click does not also start a drag.
#[derive(Debug)]
pub struct GestureTracker {
    cursor: Option<Point>,
    active: Option<(MouseButton, Point)>,
    /// `(button, position, milliseconds on the tracker's clock)`.
    last_release: Option<(MouseButton, Point, f64)>,
    /// Monotonic milliseconds. Injected because a wasm host's clock is
    /// `Performance.now()` while a desktop's is `Instant`, and
    /// `std::time::Instant` panics on `wasm32-unknown-unknown`.
    clock: fn() -> f64,
}

impl GestureTracker {
    /// An idle tracker on the system clock. Desktop hosts want this; a
    /// wasm host must use [`Self::with_clock`] — `Instant::now` panics
    /// there.
    pub fn new() -> Self {
        fn mono_ms() -> f64 {
            use std::sync::OnceLock;
            use std::time::Instant;
            static T0: OnceLock<Instant> = OnceLock::new();
            T0.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
        }
        Self::with_clock(mono_ms)
    }

    /// An idle tracker on a caller's monotonic-milliseconds clock.
    pub fn with_clock(clock: fn() -> f64) -> Self {
        Self {
            cursor: None,
            active: None,
            last_release: None,
            clock,
        }
    }

    /// Observe a raw event about to be delivered, and return the gesture
    /// event to deliver after it, if it starts, advances or ends a drag,
    /// or completes a double-click.
    pub fn track(&mut self, event: &Event) -> Option<Event> {
        match *event {
            Event::CursorMoved { position } => {
                self.cursor = Some(position);
                let (button, origin) = self.active?;
                Some(Event::Drag {
                    phase: DragPhase::Moved,
                    button,
                    position,
                    origin,
                })
            }
            Event::CursorLeft => {
                // A held button keeps the events coming outside the frame
                // on desktop, so only an idle cursor is gone.
                if self.active.is_none() {
                    self.cursor = None;
                }
                None
            }
            Event::FocusLost => {
                // Focus going away mid-drag means the button events that
                // would end it went to another window; close the drag out
                // at the last cursor position so no consumer is left
                // holding one.
                let (button, origin) = self.active.take()?;
                Some(Event::Drag {
                    phase: DragPhase::Ended,
                    button,
                    position: self.cursor.unwrap_or(origin),
                    origin,
                })
            }
            Event::MouseDown { button } => {
                let position = self.cursor?;
                if self.is_double_click(button, position) {
                    self.last_release = None;
                    return Some(Event::DoubleClick { button, position });
                }
                if self.active.is_some() {
                    return None;
                }
                self.active = Some((button, position));
                Some(Event::Drag {
                    phase: DragPhase::Started,
                    button,
                    position,
                    origin: position,
                })
            }
            Event::MouseUp { button } => {
                if let Some(position) = self.cursor {
                    self.last_release = Some((button, position, (self.clock)()));
                }
                let (_, origin) = self.active.take().filter(|(b, _)| *b == button)?;
                Some(Event::Drag {
                    phase: DragPhase::Ended,
                    button,
                    position: self.cursor.unwrap_or(origin),
                    origin,
                })
            }
            _ => None,
        }
    }

    /// Whether a press of `button` at `position` follows the last release
    /// closely enough in time and space to read as a double-click.
    fn is_double_click(&self, button: MouseButton, position: Point) -> bool {
        let Some((last_button, last_position, at)) = self.last_release else {
            return false;
        };
        button == last_button
            && (self.clock)() - at <= DOUBLE_CLICK_WINDOW_MS
            && position.distance(last_position) <= DOUBLE_CLICK_RADIUS
    }
}

impl Default for GestureTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moved(x: f64, y: f64) -> Event {
        Event::CursorMoved {
            position: Point::new(x, y),
        }
    }

    fn drag(phase: DragPhase, position: Point, origin: Point) -> Event {
        Event::Drag {
            phase,
            button: MouseButton::Left,
            position,
            origin,
        }
    }

    #[test]
    fn a_full_drag() {
        let mut t = GestureTracker::new();
        assert_eq!(t.track(&moved(10.0, 10.0)), None);
        assert_eq!(
            t.track(&Event::MouseDown {
                button: MouseButton::Left
            }),
            Some(drag(
                DragPhase::Started,
                Point::new(10.0, 10.0),
                Point::new(10.0, 10.0)
            ))
        );
        assert_eq!(
            t.track(&moved(30.0, 20.0)),
            Some(drag(
                DragPhase::Moved,
                Point::new(30.0, 20.0),
                Point::new(10.0, 10.0)
            ))
        );
        assert_eq!(
            t.track(&Event::MouseUp {
                button: MouseButton::Left
            }),
            Some(drag(
                DragPhase::Ended,
                Point::new(30.0, 20.0),
                Point::new(10.0, 10.0)
            ))
        );
        assert_eq!(t.track(&moved(40.0, 40.0)), None);
    }

    #[test]
    fn a_second_button_does_not_join() {
        let mut t = GestureTracker::new();
        t.track(&moved(0.0, 0.0));
        t.track(&Event::MouseDown {
            button: MouseButton::Left,
        });
        assert_eq!(
            t.track(&Event::MouseDown {
                button: MouseButton::Right
            }),
            None
        );
        assert_eq!(
            t.track(&Event::MouseUp {
                button: MouseButton::Right
            }),
            None
        );
    }

    #[test]
    fn a_release_without_a_press_is_not_a_drag() {
        let mut t = GestureTracker::new();
        t.track(&moved(1.0, 1.0));
        assert_eq!(
            t.track(&Event::MouseUp {
                button: MouseButton::Left
            }),
            None
        );
    }

    #[test]
    fn a_press_without_a_cursor_is_not_a_drag() {
        let mut t = GestureTracker::new();
        t.track(&Event::CursorLeft);
        assert_eq!(
            t.track(&Event::MouseDown {
                button: MouseButton::Left
            }),
            None
        );
    }

    #[test]
    fn a_quick_second_press_is_a_double_click_not_a_drag() {
        let mut t = GestureTracker::new();
        t.track(&moved(10.0, 10.0));
        t.track(&Event::MouseDown {
            button: MouseButton::Left,
        });
        t.track(&Event::MouseUp {
            button: MouseButton::Left,
        });
        assert_eq!(
            t.track(&Event::MouseDown {
                button: MouseButton::Left
            }),
            Some(Event::DoubleClick {
                button: MouseButton::Left,
                position: Point::new(10.0, 10.0)
            })
        );
        // …and the tracker is idle again afterwards.
        assert_eq!(t.track(&moved(20.0, 20.0)), None);
    }

    #[test]
    fn losing_focus_ends_an_active_drag() {
        let mut t = GestureTracker::new();
        t.track(&moved(10.0, 10.0));
        t.track(&Event::MouseDown {
            button: MouseButton::Left,
        });
        assert_eq!(
            t.track(&Event::FocusLost),
            Some(drag(
                DragPhase::Ended,
                Point::new(10.0, 10.0),
                Point::new(10.0, 10.0)
            ))
        );
        // The tracker is idle afterwards: no double-ending, and a press
        // after refocus starts a fresh drag.
        assert_eq!(t.track(&moved(20.0, 20.0)), None);
        t.track(&Event::FocusGained);
        assert_eq!(
            t.track(&Event::MouseDown {
                button: MouseButton::Left
            }),
            Some(drag(
                DragPhase::Started,
                Point::new(20.0, 20.0),
                Point::new(20.0, 20.0)
            ))
        );
    }

    #[test]
    fn losing_focus_without_a_drag_is_quiet() {
        let mut t = GestureTracker::new();
        t.track(&moved(1.0, 1.0));
        assert_eq!(t.track(&Event::FocusLost), None);
    }

    #[test]
    fn a_distant_second_press_is_not_a_double_click() {
        let mut t = GestureTracker::new();
        t.track(&moved(0.0, 0.0));
        t.track(&Event::MouseDown {
            button: MouseButton::Left,
        });
        t.track(&Event::MouseUp {
            button: MouseButton::Left,
        });
        t.track(&moved(100.0, 100.0));
        assert!(matches!(
            t.track(&Event::MouseDown {
                button: MouseButton::Left
            }),
            Some(Event::Drag {
                phase: DragPhase::Started,
                ..
            })
        ));
    }
}
