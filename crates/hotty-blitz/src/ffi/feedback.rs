//! Borrowed descriptors for the optional feedback-layer presenter.
//! Pose updates carry no pixels. Views borrow source frames so a
//! presenter can fill its cache on a miss.

use super::{HottyRect, rect};
use crate::surface::Frame;
use crate::surface::feedback_layers::{LayerContent, LayerUpdate, Pane};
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
        if frame.rgba.is_empty() {
            return Self::EMPTY;
        }
        Self {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba.as_ptr(),
        }
    }
}

#[repr(C)]
struct RunDamage {
    damage: *const HottyRect,
    nrects: usize,
}

#[repr(C)]
struct View {
    key: u64,
    revision: u64,
    pixels: Pixels,
    dest: [f32; 4],
    clip: HottyRect,
    alpha: f32,
    cells: [u32; 4],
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
    changed_runs: u32,
    run_damage: [RunDamage; 3],
    pane_count: u32,
    panes: [Pane; 2],
    views: *const View,
    nviews: usize,
    ground: [u8; 4],
    needs: u64,
}

pub type Callback = extern "C" fn(*mut c_void, *const c_char, *const Update) -> bool;

pub(super) fn send(
    version: u32,
    f: Callback,
    ctx: *mut c_void,
    name: &str,
    update: LayerUpdate<'_>,
) -> bool {
    if update.panes.is_some() && version < 3 {
        return false;
    }
    let Ok(name) = CString::new(name) else {
        return false;
    };
    let mut runs = [Pixels::EMPTY; 3];
    let mut damage = Vec::new();
    let mut changed_runs = 0;
    let mut run_damage: [Vec<HottyRect>; 3] = Default::default();
    let mut views = Vec::new();
    let mut ground = [0; 4];
    let mut cells = 0;
    let kind = match update.content {
        LayerContent::Views {
            needs,
            ground: bg,
            draws,
        } => {
            if version < 4 {
                return false;
            }
            if needs != 0 && version < 5 {
                return false;
            }
            ground = bg;
            cells = needs;
            views.extend(draws.into_iter().map(|d| View {
                key: d.key,
                revision: d.frame.map_or(d.shot, |f| f.generation),
                pixels: d.frame.map_or(Pixels::EMPTY, Pixels::of),
                dest: d.dest,
                clip: rect(d.clip),
                alpha: d.alpha,
                cells: d.cells,
            }));
            5
        }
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
        LayerContent::PatchRuns(patches) => {
            if version == 1 {
                return false;
            }
            for (i, patch) in patches.into_iter().enumerate() {
                if let Some((frame, rects)) = patch {
                    changed_runs |= 1 << i;
                    runs[i] = Pixels::of(frame);
                    run_damage[i].extend(rects.iter().map(|&r| rect(r)));
                }
            }
            4
        }
    };
    f(
        ctx,
        name.as_ptr(),
        &Update {
            size: if version == 1 {
                std::mem::offset_of!(Update, changed_runs)
            } else if version == 2 {
                std::mem::offset_of!(Update, pane_count)
            } else if version == 3 {
                std::mem::offset_of!(Update, views)
            } else if version == 4 {
                std::mem::offset_of!(Update, needs)
            } else {
                std::mem::size_of::<Update>()
            },
            pane_count: if update.panes.is_some() { 2 } else { 0 },
            panes: update.panes.unwrap_or_default(),
            views: if views.is_empty() {
                std::ptr::null()
            } else {
                views.as_ptr()
            },
            nviews: views.len(),
            ground,
            needs: cells,
            generation: update.generation,
            sequence: update.sequence,
            kind,
            clip: rect(update.clip),
            origin_x: update.origin.0,
            origin_y: update.origin.1,
            dx: update.offset.0,
            dy: update.offset.1,
            runs,
            damage: if damage.is_empty() {
                std::ptr::null()
            } else {
                damage.as_ptr()
            },
            nrects: damage.len(),
            changed_runs,
            run_damage: run_damage.each_ref().map(|rects| RunDamage {
                damage: if rects.is_empty() {
                    std::ptr::null()
                } else {
                    rects.as_ptr()
                },
                nrects: rects.len(),
            }),
        },
    )
}
