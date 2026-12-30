//! A stage keeps a picture of a surface it holds before the program's
//! `hide` of it is carried out (SPEC §9.14). The picture's pixels are
//! copied into a buffer asked for once, at its size: what this counts is
//! what the code asks of the allocator, on the thread that handles the
//! command, not how long it takes.

use hotty::Message;
use hotty_blitz::{Config, Host, Metrics};
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    /// The size watched, 0 for none.
    static WATCH: Cell<usize> = const { Cell::new(0) };
    /// Buffers asked for at exactly that size.
    static EXACT: Cell<u32> = const { Cell::new(0) };
    /// Buffers grown to half of it or more: one that was not asked for at
    /// its size from the start.
    static GROWN: Cell<u32> = const { Cell::new(0) };
}

struct Counting;

// Safety: every call goes to the system's allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let watch = WATCH.get();
        if watch != 0 && layout.size() == watch {
            EXACT.set(EXACT.get() + 1);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let watch = WATCH.get();
        if watch != 0 && size >= watch / 2 {
            GROWN.set(GROWN.get() + 1);
        }
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const CELL: (u32, u32) = (10, 20);

fn send(h: &mut Host, pairs: &[(&str, &str)], payload: &[u8]) {
    let cmd = Message::new(pairs.iter().copied().collect(), payload.to_vec());
    for e in h.handle(&cmd) {
        if let hotty_blitz::Effect::Reply(b) = e {
            let wire = String::from_utf8_lossy(&b);
            assert!(!wire.contains("a=err"), "{wire}");
        }
    }
}

/// A stage of 60 by 20 cells at rest that holds `part` of a surface of
/// that size, all drawn.
fn held(part: [u16; 4]) -> Host {
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: CELL.0,
            cell_h: CELL.1,
            scale: 1.0,
        },
        ..Config::default()
    });
    h.set_native_cells(true);
    h.set_screen(true);
    h.set_cursor(0, 0);
    send(&mut h, &[("a", "q"), ("v", "0.13")], b"");
    h.set_parts(Some((80, 30)));
    let place = |s| {
        [
            ("a", "place"),
            ("s", s),
            ("c", "60"),
            ("r", "20"),
            ("C", "1"),
        ]
    };
    send(&mut h, &[("a", "doc"), ("s", "stage")], b"<body></body>");
    send(&mut h, &[("a", "cells"), ("s", "grid")], b"");
    send(&mut h, &place("grid"), b"");
    let fill = b"<div style='width:100vw;height:100vh;background:#c03030'></div>";
    send(&mut h, &[("a", "doc"), ("s", "talk")], fill);
    send(&mut h, &place("talk"), b"");
    let plan = json!({"rev":1,"ms":0,"views":[
        {"id":"cells","cells":"grid"},
        {"id":"talk","held":"talk","part":part}]});
    let stage = [
        ("a", "place"),
        ("s", "stage"),
        ("c", "60"),
        ("r", "20"),
        ("C", "1"),
        ("motion", "1"),
        ("z", "1"),
    ];
    send(&mut h, &stage, &rmp_serde::to_vec_named(&plan).unwrap());
    h.render_dirty(&mut |_, _, _| {});
    h.render_dirty(&mut |_, _, _| {});
    h
}

/// What hiding the held surface asked of the allocator for a buffer of the
/// picture's size: how many at exactly that size, and how many grown
/// towards it.
fn hide(part: [u16; 4]) -> (u32, u32) {
    let mut h = held(part);
    let bytes = usize::from(part[2]) * CELL.0 as usize * usize::from(part[3]) * CELL.1 as usize * 4;
    EXACT.set(0);
    GROWN.set(0);
    WATCH.set(bytes);
    send(&mut h, &[("a", "hide"), ("s", "talk")], b"");
    WATCH.set(0);
    (EXACT.get(), GROWN.get())
}

#[test]
fn the_picture_of_a_whole_surface_is_asked_for_once_at_its_size() {
    assert_eq!(hide([0, 0, 60, 20]), (1, 0));
}

#[test]
fn the_picture_of_a_narrower_part_with_an_offset_is_asked_for_once_at_its_size() {
    assert_eq!(hide([10, 2, 40, 16]), (1, 0));
}

/// The control: a surface that no stage holds is hidden without a picture.
#[test]
fn a_surface_that_no_stage_holds_is_hidden_without_a_picture() {
    let mut h = held([0, 0, 60, 20]);
    let fill = b"<div style='width:100vw;height:100vh;background:#3030c0'></div>";
    send(&mut h, &[("a", "doc"), ("s", "other")], fill);
    let place = [
        ("a", "place"),
        ("s", "other"),
        ("c", "60"),
        ("r", "20"),
        ("C", "1"),
    ];
    send(&mut h, &place, b"");
    h.render_dirty(&mut |_, _, _| {});
    EXACT.set(0);
    GROWN.set(0);
    WATCH.set(60 * CELL.0 as usize * 20 * CELL.1 as usize * 4);
    send(&mut h, &[("a", "hide"), ("s", "other")], b"");
    WATCH.set(0);
    assert_eq!((EXACT.get(), GROWN.get()), (0, 0));
}
