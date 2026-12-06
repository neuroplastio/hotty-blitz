//! Borrowed descriptors for the optional feedback-layer presenter. Only
//! promotion and tile damage carry pixels across this boundary.

use super::{HottyRect, rect};
use crate::surface::Frame;
use crate::surface::feedback_layers::{LayerContent, LayerUpdate};
use std::ffi::{CString, c_char, c_void};

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Pixels {
    width: u32,
    height: u32,
    rgba: *const u8,
}

impl Pixels {
    const EMPTY: Self = Self {
        width: 0,
        height: 0,
        rgba: std::ptr::null(),
    };

    fn of(frame: &Frame) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba.as_ptr(),
        }
    }
}

#[repr(C)]
pub struct Update {
    size: usize,
    generation: u64,
    sequence: u64,
    kind: u32,
    clip: HottyRect,
    origin_x: i32,
    origin_y: i32,
    dx: i32,
    dy: i32,
    runs: [Pixels; 3],
    damage: *const HottyRect,
    nrects: usize,
}

pub type Callback = extern "C" fn(*mut c_void, *const c_char, *const Update) -> bool;

pub(super) fn send(f: Callback, ctx: *mut c_void, name: &str, update: LayerUpdate<'_>) -> bool {
    let Ok(name) = CString::new(name) else {
        return false;
    };
    let mut runs = [Pixels::EMPTY; 3];
    let mut damage = Vec::new();
    let kind = match update.content {
        LayerContent::Promote {
            below,
            moving,
            above,
        } => {
            runs = [Pixels::of(below), Pixels::of(moving), Pixels::of(above)];
            1
        }
        LayerContent::Pose => 2,
        LayerContent::Tiles {
            moving,
            damage: rects,
        } => {
            runs[1] = Pixels::of(moving);
            damage.extend(rects.iter().map(|&r| rect(r)));
            3
        }
    };
    f(
        ctx,
        name.as_ptr(),
        &Update {
            size: std::mem::size_of::<Update>(),
            generation: update.generation,
            sequence: update.sequence,
            kind,
            clip: rect(update.clip),
            origin_x: update.origin.0,
            origin_y: update.origin.1,
            dx: update.offset.0,
            dy: update.offset.1,
            runs,
            damage: damage.as_ptr(),
            nrects: damage.len(),
        },
    )
}
