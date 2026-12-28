//! The details of the events a host sends (SPEC §9), as hotty-blitz has
//! them: one type for each kind's. The hotty crate's host side writes them
//! (`hotty::host::encode_event`), and the capabilities and errors too
//! (`caps_body`, `reply_err`), each body one msgpack map with each field of
//! the type the spec's tables give it, nothing in it that a body may not
//! hold (SPEC §3.3); it reads what a program sends (`delta_of`, `menu_of`,
//! `touch_of`).

use std::collections::BTreeMap;

/// The largest int a body carries, either way from zero (SPEC §3.3), so
/// that a reader whose numbers are doubles holds it exactly.
pub const MAX_INT: i64 = (1 << 53) - 1;

/// An `f32` as the `f64` it reads as: a scale of 1.6 is sent as 1.6, not
/// as 1.600000023841858.
pub fn float(v: f32) -> f64 {
    v.to_string().parse().unwrap_or(f64::from(v))
}

/// The edit shortcuts (SPEC §4, §10.2): each edit action, with its keys.
pub type Edit = BTreeMap<String, Vec<String>>;

/// The cells an element covers (SPEC §9: `area`), counted from the
/// surface's top left cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub c: i64,
    pub r: i64,
    pub w: i64,
    pub h: i64,
}

/// An event's detail (SPEC §9), as its kind has it. An event with nothing
/// to say has none: [`crate::Event::detail`] is `None`.
#[derive(Clone, Debug, PartialEq)]
pub enum Detail {
    /// `click`: where the element is, the modifier keys held, a link's
    /// `href` and `url`, and the element's `value` attribute.
    Click {
        area: Option<Area>,
        /// The modifier bits (§9), left out when none is held.
        mods: Option<u8>,
        href: Option<String>,
        url: Option<String>,
        value: Option<String>,
        /// Its place in its run of clicks, from 2 (SPEC §9).
        count: Option<u32>,
        /// The pointer's step in `t`, where it has `data-steps` (SPEC §9,
        /// *Steps*).
        step: Option<Steps>,
    },
    /// `press`: where the element `t` names is, the modifier keys held,
    /// and the pointer's step in it; each is left out when the press has
    /// none.
    Press {
        area: Option<Area>,
        mods: Option<u8>,
        step: Option<Steps>,
    },
    /// A context menu or auxiliary click (SPEC §9).
    PointerButton {
        area: Option<Area>,
        cell: Option<(i32, i32)>,
        mods: Option<u8>,
        button: Option<u32>,
        link: Option<hotty::Link>,
        value: Option<String>,
        step: Option<Steps>,
    },
    /// `change` of a checkbox or a radio button: whether it is checked,
    /// its `value` attribute, and the control's rev (SPEC §6.4).
    Checked {
        checked: bool,
        value: Option<String>,
        rev: i64,
    },
    /// `change` of any other control, and `input`: the value, the
    /// control's rev, and an `input`'s selection with data-on~=caret, as
    /// UTF-8 byte offsets [anchor, caret].
    Value {
        value: String,
        rev: i64,
        sel: Option<(i64, i64)>,
    },
    /// `caret` (§9): the selection the user moved, and the field's rev.
    Caret { sel: (i64, i64), rev: i64 },
    /// `submit`: the form's fields, each its name and its value, in tree
    /// order.
    Fields { fields: Vec<(String, String)> },
    /// `dragstart`, `drag` and `dragend` (§9.1): the pointer's cell and
    /// the modifier keys held, its step in an element with `data-steps`,
    /// and its step in a drop target with them (`tx`, `ty`), a touch's
    /// `finger`, and `cut` on a `dragend` that something other than the
    /// release ended; a precise drag's points since the event before, with
    /// a pen's pressure at each (`pts`, `pressure`, SPEC §9.1). A
    /// `dragend`'s travel and velocity, and where its release settled it
    /// (`to`, §9.11).
    Drag {
        c: i32,
        r: i32,
        mods: Option<u8>,
        x: Option<u64>,
        y: Option<u64>,
        tx: Option<u64>,
        ty: Option<u64>,
        button: Option<u32>,
        finger: Option<u32>,
        cut: bool,
        points: Vec<hotty::Point>,
        pressure: Vec<f64>,
        translation: Option<[f64; 2]>,
        velocity: Option<[f64; 2]>,
        to: Option<String>,
    },
    /// `gesturestart`, `gesture` and `gestureend` (§9.8): the cell under
    /// the fingers' centre and its step in the element, the transform since
    /// the start, how many fingers, and a `gesturestart`'s keys held.
    Gesture {
        c: i32,
        r: i32,
        x: Option<u64>,
        y: Option<u64>,
        scale: f64,
        rotation: f64,
        fingers: u32,
        /// A `gestureend`'s travel of the centre, and where it began from
        /// the element's box.
        end: Option<([f64; 2], [f64; 2])>,
        /// The snap its scale settled on, as written.
        to: Option<String>,
        /// A session before 0.12 calls the turn `angle` (SPEC §9.8).
        angle: bool,
        mods: Option<u8>,
    },
    /// `aim`: where a release would settle what is dragged (§9.11).
    Aim { to: String },
    /// `coastcancel` (§9.11): where a coast cut short stopped.
    CoastCancel { translation: [f64; 2] },
    /// `wheelend` (§9.11): what the wheel moved an element by until it
    /// rested, and where `data-release` settled it.
    WheelEnd {
        translation: [f64; 2],
        to: Option<String>,
    },
    /// `wheel` (§9.9): the CSS pixels it would have scrolled, the
    /// pointer's cell and step, the keys held, and whether the device
    /// scrolls by pixels. Its pointer is always the mouse.
    Wheel {
        dx: f64,
        dy: f64,
        c: i32,
        r: i32,
        x: Option<u64>,
        y: Option<u64>,
        /// Over `data-wheel="move"`, the pointer in CSS pixels from the
        /// element's box as laid out.
        offset: Option<[f64; 2]>,
        mods: Option<u8>,
        precise: bool,
    },
    /// The terminal's `pointer` (§9): the kind of pointer the user moved to.
    Pointer(&'static str),
    /// `fit`: the rows `r=auto` would choose now.
    Fit { r: u16 },
    /// `hover` over the window (§9.4): the pointer's cell.
    Hover { c: i32, r: i32 },
    /// `hover` when the pointer left the window: `out` is true.
    Out { out: bool },
    /// `move` (§9.4): the pointer's cell, the keys held, and its step in
    /// an element with `data-steps`.
    Move {
        c: i32,
        r: i32,
        mods: Option<u8>,
        step: Option<Steps>,
    },
    /// `move` when the pointer left the element.
    MoveOut,
    /// `view` (§9.5): the elements in view, and whether the root shows
    /// its end.
    View(View),
    /// `command` (§10.6): the edit command, its key, a paste's text, and
    /// how many presses of a held key it stands for, 1 for one.
    Command {
        name: String,
        key: Option<String>,
        text: Option<String>,
        times: u32,
    },
    /// `motion` (§9.12): an action the user committed to on a stage, how far
    /// the gesture went, what it was dropped on, and the camera.
    Motion {
        rev: i64,
        travel: [f64; 2],
        drop: String,
        camera: [f64; 3],
    },
    /// `camera` (§9.12): where the user took a stage's camera, and what
    /// has it. No `phase` after a wheel, whose stop nobody can tell; `cut`
    /// at a rest that a cancelled input left.
    Camera {
        rev: i64,
        camera: [f64; 3],
        phase: Option<&'static str>,
        cut: bool,
    },
    /// `landed`: a stage rests in the pose of the plan `rev`.
    Landed { rev: i64 },
    /// `caps` (§9): the capabilities that changed, as the capabilities
    /// have them; one that became absent as its type's empty value.
    Caps(hotty::Caps),
}

/// The pointer's step in an element with `data-steps`, across and down;
/// none along an axis whose count is 0 (SPEC §9.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Steps {
    pub x: Option<u64>,
    pub y: Option<u64>,
}

/// What a `view` carries (SPEC §9.5): each element in view by its id, with
/// its cells, the whole of it however little is shown; and `end`, whether
/// the document's root is scrolled as far down as it goes. Its own name,
/// `in`, is a keyword here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub inside: BTreeMap<String, Area>,
    pub end: bool,
}

fn area(a: &Area) -> hotty::Area {
    hotty::Area {
        c: a.c,
        r: a.r,
        w: a.w,
        h: a.h,
    }
}

/// A pair of CSS pixels as a body has it.
fn vec2([x, y]: [f64; 2]) -> hotty::Vec2 {
    hotty::Vec2 {
        x: float(x as f32),
        y: float(y as f32),
    }
}

/// The event a program hears, for the hotty crate to write
/// (`hotty::host::encode_event`): its kind, the surface it is of (none for
/// `command` and `caps`), the element it names (empty for none), and what
/// its detail carries.
pub fn event(
    kind: &str,
    surface: Option<&str>,
    target: &str,
    detail: Option<&Detail>,
) -> hotty::Event {
    let mut e = hotty::Event {
        kind: kind.to_string(),
        surface: surface.map(str::to_string),
        target: target.to_string(),
        ..hotty::Event::default()
    };
    let Some(d) = detail else {
        return e;
    };
    let mods = |m: &Option<u8>| m.map_or(0, u32::from);
    let step = |v: &Option<u64>| v.map(|v| v.min(MAX_INT as u64) as i64);
    let steps = |s: &Option<Steps>| {
        s.filter(|s| s.x.is_some() || s.y.is_some())
            .map(|s| hotty::Step {
                x: step(&s.x),
                y: step(&s.y),
            })
    };
    match d {
        Detail::Click {
            area: a,
            mods: m,
            href,
            url,
            value,
            count,
            step: s,
        } => {
            e.area = a.as_ref().map(area);
            e.mods = mods(m);
            e.link = href.clone().map(|href| hotty::Link {
                href,
                url: url.clone(),
            });
            e.value = value.clone();
            e.count = *count;
            e.step = steps(s);
        }
        Detail::Press {
            area: a,
            mods: m,
            step: s,
        } => {
            e.area = a.as_ref().map(area);
            e.mods = mods(m);
            e.step = steps(s);
        }
        Detail::PointerButton {
            area: a,
            cell,
            mods: m,
            button,
            link,
            value,
            step: s,
        } => {
            e.step = steps(s);
            e.area = a.as_ref().map(area);
            if let Some((c, r)) = cell {
                e.c = Some(i64::from(*c));
                e.r = Some(i64::from(*r));
            }
            e.mods = mods(m);
            e.button = *button;
            e.link = link.clone();
            e.value = value.clone();
        }
        Detail::Checked {
            checked,
            value,
            rev,
        } => {
            e.checked = Some(*checked);
            e.value = value.clone();
            e.rev = Some(*rev);
        }
        Detail::Value { value, rev, sel } => {
            e.value = Some(value.clone());
            e.rev = Some(*rev);
            e.sel = *sel;
        }
        Detail::Caret { sel, rev } => {
            e.sel = Some(*sel);
            e.rev = Some(*rev);
        }
        Detail::Fields { fields } => e.fields = Some(fields.clone()),
        Detail::Drag {
            c,
            r,
            mods: m,
            x,
            y,
            tx,
            ty,
            button,
            finger,
            cut,
            points,
            pressure,
            translation,
            velocity,
            to,
        } => {
            e.button = *button;
            e.mods = mods(m);
            e.drag = Some(hotty::Drag {
                c: i64::from(*c),
                r: i64::from(*r),
                x: step(x),
                y: step(y),
                tx: step(tx),
                ty: step(ty),
                points: points.clone(),
                pressure: pressure.clone(),
            });
            e.translation = translation.map(vec2);
            e.velocity = velocity.map(vec2);
            e.to = to.clone().unwrap_or_default();
            e.finger = *finger;
            e.cut = *cut;
        }
        Detail::Gesture {
            c,
            r,
            x,
            y,
            scale,
            rotation,
            fingers,
            mods: m,
            end,
            to,
            angle: _,
        } => {
            e.mods = mods(m);
            e.gesture = Some(hotty::Gesture {
                c: i64::from(*c),
                r: i64::from(*r),
                x: step(x),
                y: step(y),
                scale: *scale,
                rotation: *rotation,
                fingers: *fingers,
            });
            e.translation = end.map(|e| vec2(e.0));
            e.origin = end.map(|e| vec2(e.1));
            e.to = to.clone().unwrap_or_default();
        }
        Detail::Aim { to } => e.to = to.clone(),
        Detail::Wheel {
            dx,
            dy,
            c,
            r,
            x,
            y,
            offset,
            mods: m,
            precise,
        } => {
            e.mods = mods(m);
            e.pointer = hotty::POINTER_MOUSE.to_string();
            e.wheel = Some(hotty::Wheel {
                dx: *dx,
                dy: *dy,
                c: i64::from(*c),
                r: i64::from(*r),
                x: step(x),
                y: step(y),
                precise: *precise,
            });
            e.offset = offset.map(vec2);
        }
        Detail::CoastCancel { translation } => e.translation = Some(vec2(*translation)),
        Detail::WheelEnd { translation, to } => {
            e.translation = Some(vec2(*translation));
            e.to = to.clone().unwrap_or_default();
        }
        Detail::Pointer(kind) => e.pointer = kind.to_string(),
        Detail::Fit { r } => e.fit_rows = Some(u32::from(*r)),
        Detail::Hover { c, r } => {
            e.hover = Some(hotty::Hover {
                c: Some(i64::from(*c)),
                r: Some(i64::from(*r)),
                out: false,
            })
        }
        Detail::Out { .. } => {
            e.hover = Some(hotty::Hover {
                c: None,
                r: None,
                out: true,
            })
        }
        Detail::Move {
            c,
            r,
            mods: m,
            step: s,
        } => {
            e.mods = mods(m);
            let s = steps(s).unwrap_or_default();
            e.move_ = Some(hotty::Move {
                c: Some(i64::from(*c)),
                r: Some(i64::from(*r)),
                x: s.x,
                y: s.y,
                out: false,
            })
        }
        Detail::MoveOut => {
            e.move_ = Some(hotty::Move {
                out: true,
                ..hotty::Move::default()
            })
        }
        Detail::View(v) => {
            e.view = Some(hotty::View {
                areas: v
                    .inside
                    .iter()
                    .map(|(id, a)| (id.clone(), area(a)))
                    .collect(),
                at_end: v.end,
            })
        }
        Detail::Command {
            name,
            key,
            text,
            times,
        } => {
            e.command = Some(hotty::Command {
                name: name.clone(),
                key: key.clone().unwrap_or_default(),
                text: text.clone().unwrap_or_default(),
                has_text: text.is_some(),
                times: *times,
            })
        }
        Detail::Motion {
            rev,
            travel,
            drop,
            camera,
        } => {
            e.rev = Some(*rev);
            e.travel = Some(vec2(*travel));
            e.drop = Some(drop.clone());
            e.camera = Some(*camera);
        }
        Detail::Camera {
            rev,
            camera,
            phase,
            cut,
        } => {
            e.rev = Some(*rev);
            e.camera = Some(*camera);
            e.phase = phase.map(str::to_owned);
            e.cut = *cut;
        }
        Detail::Landed { rev } => e.rev = Some(*rev),
        Detail::Caps(c) => e.changed = Some(c.clone()),
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    // The detail of an event as the hotty crate writes it.
    fn detail(kind: &str, d: &Detail) -> Vec<u8> {
        let out = hotty::host::encode_event(&event(kind, Some("s"), "", Some(d)));
        match hotty::Decoder::new().feed(out.as_bytes()) {
            hotty::Fed::Complete(m) => m.payload,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_body_is_a_map_by_name_and_a_whole_float_stays_a_float() {
        // {"cellcss": {"w": 720.0, "h": 2.5}}: float 64 for both.
        let caps = hotty::Caps {
            cell_css: Some(hotty::CellCss { w: 720.0, h: 2.5 }),
            ..hotty::Caps::default()
        };
        assert_eq!(
            hotty::host::caps_body(&caps),
            b"\x81\xa7cellcss\x82\xa1w\xcb\x40\x86\x80\0\0\0\0\0\xa1h\xcb\x40\x04\0\0\0\0\0\0"
        );
        // {"c": -1, "r": 300}: ints in their smallest form, no mods, x or y.
        let drag = Detail::Drag {
            button: None,
            c: -1,
            r: 300,
            mods: None,
            x: None,
            y: None,
            tx: None,
            ty: None,
            finger: None,
            cut: false,
            points: Vec::new(),
            pressure: Vec::new(),
            translation: None,
            velocity: None,
            to: None,
        };
        assert_eq!(detail("drag", &drag), b"\x82\xa1c\xff\xa1r\xcd\x01\x2c");
        // {"fields": [["a", "1"], ["a", "2"]]}: pairs, a name twice.
        let fields = Detail::Fields {
            fields: vec![("a".into(), "1".into()), ("a".into(), "2".into())],
        };
        assert_eq!(
            detail("submit", &fields),
            b"\x81\xa6fields\x92\x92\xa1a\xa11\x92\xa1a\xa12"
        );
        assert_eq!(float(1.6), 1.6);
        // {"in": {"a": {"c": 0, "r": -2, "w": 4, "h": 1}}, "end": false}:
        // `in` by its name, and a row above the surface a negative int.
        let view = View {
            inside: [(
                "a".to_string(),
                Area {
                    c: 0,
                    r: -2,
                    w: 4,
                    h: 1,
                },
            )]
            .into(),
            end: false,
        };
        assert_eq!(
            detail("view", &Detail::View(view)),
            b"\x82\xa2in\x81\xa1a\x84\xa1c\x00\xa1r\xfe\xa1w\x04\xa1h\x01\xa3end\xc2"
        );
    }

    #[test]
    fn a_limit_past_the_ints_a_body_carries_is_the_most_it_carries() {
        // {"limits": {"resources": 2^53 - 1}}, as uint 64.
        let most = b"\x81\xa6limits\x81\xa9resources\xcf\x00\x1f\xff\xff\xff\xff\xff\xff";
        for resources in [MAX_INT, MAX_INT + 1, i64::MAX] {
            let caps = hotty::Caps {
                limits: Some([("resources".to_string(), resources)].into()),
                ..hotty::Caps::default()
            };
            assert_eq!(hotty::host::caps_body(&caps), most, "{resources}");
        }
    }
}
