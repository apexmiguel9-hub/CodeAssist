//! Android touch → egui event bridge (Phase 4a).
//!
//! Before this module egui received NO events at all (`RawInput::events` was always empty): the
//! original VoidXStudio UI rendered but every widget was inert, and only the canvas responded —
//! through a separate semantic pointer path (`Command::Pointer` → [`voidx_core::SessionAdapter::pointer`]).
//! This module feeds the render thread the event stream egui expects, so the ORIGINAL VoidXStudio
//! input code takes over untouched:
//!
//! - egui widgets (bottom toolbar, tab bar, panels, flyouts, mobile buttons) receive clicks.
//! - `figcraft_ui_egui::canvas::input` drives all canvas gestures from egui state: one-finger tool
//!   gestures, two-finger pan/zoom (`MultiTouchInfo`), double tap (`doble_toque`), long-press
//!   context menu (`pulsacion_larga`) and pen pressure (`Event::Touch::force`).
//!
//! # Event model (parity with egui-winit)
//!
//! Mirrors `egui-winit`'s `on_touch` (egui fork `dcd4de1f`, `crates/egui-winit/src/lib.rs`), which
//! is what the standalone VoidXStudio Android app receives through winit:
//!
//! 1. EVERY finger emits [`Event::Touch`] (`Start`/`Move`/`End`/`Cancel`, position in POINTS,
//!    normalized force). Egui aggregates these into per-device [`egui::TouchState`] and the
//!    two-finger `MultiTouchInfo` the canvas gestures read.
//! 2. Only the FIRST finger down additionally emulates the mouse pointer: `PointerMoved` +
//!    `PointerButton{Primary, pressed:true}` on start, `PointerMoved` on move, and on end
//!    `PointerButton{Primary, pressed:false}` + [`Event::PointerGone`] (cancel sends only
//!    `PointerGone` — no button release, exactly like egui-winit). While a finger is emulating,
//!    other fingers emit Touch events only, leaving them free for two-finger gestures.
//!
//! Kotlin reports which finger is the emulated one (`InputRecord::emulate_pointer`), tracking the
//! same "first finger down keeps the emulation until it lifts" rule egui-winit uses.
//!
//! # Transition to the single input route
//!
//! The legacy semantic route (Kotlin gesture arbitration → `nativePointer` → `Command::Pointer` →
//! `SessionAdapter::pointer`) is KEPT in the codebase but gated off by `VoidXService.inputRoute`
//! (default `EguiRaw`). Exactly one route is ever active, so no gesture reaches the engine twice.
//! The egui route is a strict superset of the legacy one, so nothing is lost while it is gated.
//! Once device validation proves parity with the original app, a later increment (separately
//! authorized) may delete the legacy route: the Kotlin arbitration in `VoidXSurfaceView`,
//! `nativePointer`, `Command::Pointer`, `PointerAction` and the `SessionAdapter` pointer methods.
//! Until then, flipping `inputRoute` to `LegacySemantic` is a one-line rollback.

use egui::{Event, ImeEvent, Key, Modifiers, PointerButton, Pos2, TouchDeviceId, TouchId, TouchPhase};

/// Touch phase as sent from Kotlin over JNI. Mirrors [`egui::TouchPhase`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhaseSend {
    Start = 0,
    Move = 1,
    End = 2,
    Cancel = 3,
}

impl TouchPhaseSend {
    pub fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::Start),
            1 => Some(Self::Move),
            2 => Some(Self::End),
            3 => Some(Self::Cancel),
            _ => None,
        }
    }

    fn to_egui(self) -> TouchPhase {
        match self {
            Self::Start => TouchPhase::Start,
            Self::Move => TouchPhase::Move,
            Self::End => TouchPhase::End,
            Self::Cancel => TouchPhase::Cancel,
        }
    }
}

/// One Android touch sample, `Send + Copy` across the command channel. Coordinates and pressure
/// are raw Android values (Surface pixels; `getPressure` normalized 0..1); the render thread
/// converts to egui points, where the real surface density is known.
#[derive(Clone, Copy, Debug)]
pub struct InputRecord {
    pub phase: TouchPhaseSend,
    /// `MotionEvent.getPointerId(index)` (non-negative on Android).
    pub pointer_id: i32,
    pub x_px: f32,
    pub y_px: f32,
    pub pressure: f32,
    /// True when this finger is the emulated mouse pointer (the first one down, per egui-winit).
    pub emulate_pointer: bool,
}

/// One touchscreen device. egui-winit hashes the winit device id; Android gives us a single
/// screen, so a constant keeps all fingers in one [`egui::TouchState`].
const TOUCH_DEVICE_ID: TouchDeviceId = TouchDeviceId(0);

/// Expand one Android touch record into the egui events egui-winit would have produced for the
/// same touch, in the same order: the [`Event::Touch`] first, then the emulated pointer events.
///
/// `ppp` is the pixels-per-point scale of the current surface — the same value used for
/// `RawInput::screen_rect`, so event positions land in the same point space egui lays out in.
pub fn record_to_egui_events(rec: InputRecord, ppp: f32) -> Vec<Event> {
    let ppp = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
    let pos = Pos2::new(rec.x_px / ppp, rec.y_px / ppp);
    // Egui ignores non-positive forces for pressure; sending `None` keeps `MultiTouchInfo`
    // aggregation identical to a device that reports no force (winit sends `None` there too).
    let force = if rec.pressure.is_finite() && rec.pressure > 0.0 {
        Some(rec.pressure.clamp(0.0, 1.0))
    } else {
        None
    };

    let mut events = vec![Event::Touch {
        device_id: TOUCH_DEVICE_ID,
        id: TouchId(rec.pointer_id.max(0) as u64),
        phase: rec.phase.to_egui(),
        pos,
        force,
    }];

    if rec.emulate_pointer {
        let modifiers = Modifiers::default();
        match rec.phase {
            TouchPhaseSend::Start => {
                // egui-winit order: move the cursor first, then press the button.
                events.push(Event::PointerMoved(pos));
                events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers,
                });
            }
            TouchPhaseSend::Move => {
                events.push(Event::PointerMoved(pos));
            }
            TouchPhaseSend::End => {
                events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers,
                });
                // The pointer vanishes on lift so no hover effects linger (egui-winit parity;
                // `canvas/input.rs` relies on this to end handle drags).
                events.push(Event::PointerGone);
            }
            TouchPhaseSend::Cancel => {
                // egui-winit sends NO button release on cancel; PointerGone clears the position.
                events.push(Event::PointerGone);
            }
        }
    }

    events
}

/// IME event kinds coming from the Kotlin `InputConnection` bridge (Phase 4c Bug C). These mirror
/// what egui-winit forwards from winit's `Ime` events; the render thread converts them to
/// `egui::Event::Ime` / `Event::Key` exclusively on that thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImeKindSend {
    Preedit = 0,
    Commit = 1,
    DeleteSurrounding = 2,
    Enter = 3,
}

impl ImeKindSend {
    pub fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::Preedit),
            1 => Some(Self::Commit),
            2 => Some(Self::DeleteSurrounding),
            3 => Some(Self::Enter),
            _ => None,
        }
    }
}

/// Convert one IME record into the egui events the text-edit widgets consume.
///
/// `Preedit` carries no active range: Android's `setComposingText` does not report the composing
/// range (egui-winit derives one from winit's byte range; `None` keeps the whole composition
/// provisional, which egui renders as the in-progress text). `Enter` maps to a primary Enter key
/// press — the same event egui-winit sends for the keyboard's enter — so text edits can commit
/// lines. `DeleteSurrounding` carries Android's character counts verbatim.
pub fn ime_to_egui_events(kind: ImeKindSend, text: &str, before: u32, after: u32) -> Vec<Event> {
    match kind {
        ImeKindSend::Preedit => vec![Event::Ime(ImeEvent::Preedit {
            text: text.to_string(),
            active_range_chars: None,
        })],
        ImeKindSend::Commit => vec![Event::Ime(ImeEvent::Commit(text.to_string()))],
        ImeKindSend::DeleteSurrounding => vec![Event::Ime(ImeEvent::DeleteSurrounding {
            before_chars: before as usize,
            after_chars: after as usize,
        })],
        ImeKindSend::Enter => vec![Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::default(),
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(phase: TouchPhaseSend, emulate: bool) -> InputRecord {
        InputRecord {
            phase,
            pointer_id: 1,
            x_px: 100.0,
            y_px: 200.0,
            pressure: 0.5,
            emulate_pointer: emulate,
        }
    }

    #[test]
    fn start_emits_touch_then_moved_then_pressed() {
        let events = record_to_egui_events(record(TouchPhaseSend::Start, true), 2.0);
        assert_eq!(events.len(), 3);
        assert!(matches!(&events[0], Event::Touch { phase: TouchPhase::Start, .. }));
        assert!(matches!(&events[1], Event::PointerMoved(_)));
        assert!(matches!(&events[2], Event::PointerButton { pressed: true, .. }));
    }

    #[test]
    fn positions_are_converted_to_points() {
        let events = record_to_egui_events(record(TouchPhaseSend::Move, false), 2.5);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Event::Touch { pos, .. } if *pos == Pos2::new(40.0, 80.0)));
    }

    #[test]
    fn end_releases_then_gone_cancel_only_gone() {
        let events = record_to_egui_events(record(TouchPhaseSend::End, true), 1.0);
        assert_eq!(events.len(), 3);
        assert!(matches!(&events[1], Event::PointerButton { pressed: false, .. }));
        assert!(matches!(&events[2], Event::PointerGone));

        let events = record_to_egui_events(record(TouchPhaseSend::Cancel, true), 1.0);
        assert_eq!(events.len(), 2);
        assert!(matches!(&events[1], Event::PointerGone));
    }

    #[test]
    fn ime_records_map_to_egui_events() {
        assert!(matches!(
            ime_to_egui_events(ImeKindSend::Commit, "hola", 0, 0)[0],
            Event::Ime(ImeEvent::Commit(_))
        ));
        assert!(matches!(
            ime_to_egui_events(ImeKindSend::Preedit, "pre", 0, 0)[0],
            Event::Ime(ImeEvent::Preedit { .. })
        ));
        assert!(matches!(
            ime_to_egui_events(ImeKindSend::DeleteSurrounding, "", 1, 0)[0],
            Event::Ime(ImeEvent::DeleteSurrounding {
                before_chars: 1,
                after_chars: 0
            })
        ));
        assert!(matches!(
            ime_to_egui_events(ImeKindSend::Enter, "", 0, 0)[0],
            Event::Key {
                key: Key::Enter,
                pressed: true,
                ..
            }
        ));
    }

    #[test]
    fn non_emulated_finger_and_zero_pressure() {
        // Second finger: Touch event only, no pointer emulation.
        let events = record_to_egui_events(record(TouchPhaseSend::Start, false), 1.0);
        assert_eq!(events.len(), 1);
        // Non-positive pressure becomes None (egui-winit parity for force-less devices).
        let mut rec = record(TouchPhaseSend::Start, false);
        rec.pressure = 0.0;
        let events = record_to_egui_events(rec, 1.0);
        assert!(matches!(&events[0], Event::Touch { force: None, .. }));
    }
}