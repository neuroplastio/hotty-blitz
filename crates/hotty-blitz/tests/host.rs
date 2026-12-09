//! Host behaviour, end to end through commands: what a program can rely on.

mod common;

use common::{body, delta_cmd};
use hotty::Message;
use hotty::host::{Output, Splitter};
use hotty_blitz::{Config, Effect, Host, Key, KeyName, Metrics, Mods, PointerKind};

fn host() -> Host {
    Host::new(Config {
        metrics: Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 1.0,
        },
        ..Config::default()
    })
}

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

/// Decodes every hotty message in the effects' replies.
fn replies(effects: &[Effect]) -> Vec<Message> {
    let mut out = Vec::new();
    let mut s = Splitter::with_max(hotty_blitz::MAX_COMMAND_BYTES);
    for e in effects {
        if let Effect::Reply(b) = e {
            s.feed(b, &mut |ev| {
                if let Output::Command(c) = ev {
                    out.push(c);
                }
            });
        }
    }
    out
}

fn render(h: &mut Host) -> Vec<(String, u32, u32, hotty_blitz::Damage)> {
    let mut frames = Vec::new();
    h.render_dirty(&mut |name, f, damage| {
        frames.push((name.to_string(), f.width, f.height, damage.clone()))
    });
    frames
}

#[test]
fn query_answers_with_capabilities() {
    let mut h = host();
    let r = replies(&h.handle(&cmd(&[("a", "q"), ("n", "7"), ("v", "0.11")], "")));
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].get("a"), Some("ok"));
    assert_eq!(r[0].get("n"), Some("7"));
    let caps = body(&r[0].payload);
    // Each field as its type (SPEC §3.3, §4): the sizes and scale floats
    // though whole, and nothing this host does not do, not even as false.
    let want = serde_json::json!({
        "v": "0.11",
        "cellcss": {"w": 10.0, "h": 20.0},
        "scale": 1.0,
        "scheme": "dark",
        "limits": {"resources": 64 << 20, "message": 64 << 20},
        "net": {},
        "host": "hotty-blitz",
        "version": env!("CARGO_PKG_VERSION"),
    });
    for (k, v) in want.as_object().unwrap() {
        assert_eq!(&caps[k], v, "{k}");
    }
    assert!(caps["scale"].is_f64());
    assert!(caps["cellcss"]["w"].is_f64());
    assert!(caps.get("mod").is_some());
    assert!(
        caps["features"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e.is_string())
    );
    assert_eq!(caps.get("passthrough"), None);
    for gone in ["cell", "ops", "events", "scroll", "steps"] {
        assert_eq!(caps.get(gone), None, "{gone}");
    }
}

#[test]
fn auto_rows_fit_the_content_and_frames_are_cell_sized() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<div style='height: 95px'>tall</div>",
    ));
    let fx = h.handle(&cmd(&[("a", "place"), ("s", "x"), ("c", "30")], ""));
    let place = fx.iter().find_map(|e| match e {
        Effect::Place { cols, rows, .. } => Some((*cols, *rows)),
        _ => None,
    });
    // 95 px of content in 20 px rows needs 5 rows.
    assert_eq!(place, Some((30, 5)));
    let frames = render(&mut h);
    assert_eq!(
        frames,
        vec![("x".to_string(), 300, 100, hotty_blitz::Damage::Full)]
    );
    // Nothing changed: nothing to send.
    assert!(render(&mut h).is_empty());
}

#[test]
fn placing_again_moves_without_a_frame_until_one_is_asked_for() {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], "<p>still</p>"));
    let place = cmd(&[("a", "place"), ("s", "x"), ("c", "30"), ("r", "2")], "");
    h.handle(&place);
    assert_eq!(render(&mut h).len(), 1);
    // A move, or another window: the adapter already has the pixels.
    h.handle(&place);
    assert!(render(&mut h).is_empty());
    // An adapter that lost them (its terminal erased the image) asks again.
    h.redeliver("x");
    assert_eq!(
        render(&mut h),
        vec![("x".to_string(), 300, 40, hotty_blitz::Damage::Full)]
    );
    assert!(render(&mut h).is_empty());
}

#[test]
fn a_window_is_part_of_the_surface() {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], "<p>tall</p>"));
    let place = |h: &mut Host, extra: &[(&str, &str)]| {
        let mut pairs = vec![("a", "place"), ("s", "x"), ("c", "30"), ("r", "8")];
        pairs.extend_from_slice(extra);
        h.handle(&cmd(&pairs, ""))
            .into_iter()
            .find_map(|e| match e {
                Effect::Place {
                    cols, rows, window, ..
                } => Some((cols, rows, window)),
                _ => None,
            })
    };
    let win = |x, y, w, h| hotty_blitz::Window { x, y, w, h };
    // The whole surface by default; a window to the edges from x and y.
    assert_eq!(place(&mut h, &[]), Some((30, 8, win(0, 0, 30, 8))));
    assert_eq!(
        place(&mut h, &[("y", "3")]),
        Some((30, 8, win(0, 3, 30, 5)))
    );
    assert_eq!(
        place(&mut h, &[("y", "2"), ("h", "4"), ("x", "5"), ("w", "10")]),
        Some((30, 8, win(5, 2, 10, 4)))
    );
    // The document keeps its size: the frame is the whole surface.
    let frames = render(&mut h);
    assert_eq!((frames[0].1, frames[0].2), (300, 160));
    // Outside the surface, or no cells: EINVAL, and nothing is placed.
    assert_eq!(place(&mut h, &[("y", "6"), ("h", "3")]), None);
    assert_eq!(place(&mut h, &[("x", "30")]), None);
    assert_eq!(place(&mut h, &[("w", "0")]), None);
}

#[test]
fn inline_svg_follows_its_preserve_aspect_ratio() {
    // A square viewBox in a 300x40 box: `none` stretches it across the box,
    // the default fits it inside, centred (SVG 2, 8.6).
    let red_at = |par: &str, x: u32| {
        let mut h = host();
        h.handle(&cmd(
            &[("a", "doc"), ("s", "x")],
            &format!(
                "<body style='margin:0'><svg viewBox='0 0 10 10' {par} \
                 style='display:block;width:300px;height:40px'>\
                 <rect width='10' height='10' fill='#ff0000'/></svg></body>"
            ),
        ));
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "2")],
            "",
        ));
        render(&mut h);
        let f = h.frame("x").unwrap();
        let i = ((20 * f.width + x) * 4) as usize;
        f.rgba[i] > 200 && f.rgba[i + 1] < 50
    };
    assert!(red_at("preserveAspectRatio='none'", 5));
    assert!(red_at("preserveAspectRatio='none'", 295));
    assert!(!red_at("", 5));
    assert!(red_at("", 150));
}

#[test]
fn an_outline_takes_its_offset_and_style() {
    // A surface's root, outlined inside its own box: dashes over the root's
    // background, along the surface's edges. Upstream drew every outline
    // solid, outside the border box (off the surface), under the background.
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<body style='margin:0'><div style='height:40px;background:#0000ff;\
         outline:2px dashed #ff0000;outline-offset:-2px'></div></body>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "2")],
        "",
    ));
    render(&mut h);
    let f = h.frame("x").unwrap();
    let red = |x: u32, y: u32| {
        let i = ((y * f.width + x) * 4) as usize;
        f.rgba[i] > 200 && f.rgba[i + 2] < 50
    };
    let (top, left): (Vec<bool>, Vec<bool>) = (
        (0..f.width).map(|x| red(x, 0)).collect(),
        (0..f.height).map(|y| red(0, y)).collect(),
    );
    for edge in [&top, &left] {
        assert!(
            edge.iter().any(|&r| r) && edge.iter().any(|&r| !r),
            "{edge:?}"
        );
    }
    // A dash at each end of an edge (beside the corner, whose pixel the two
    // edges' mitre shares).
    assert!(red(1, 0) && red(f.width - 2, f.height - 1));
    assert!(!red(3, 3) && !red(f.width / 2, f.height / 2));
}

#[test]
fn hide_removes_the_placement_and_keeps_the_document() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<p id=p>one</p><input id=i>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "2")],
        "",
    ));
    render(&mut h);
    h.handle(&cmd(
        &[("a", "focus"), ("s", "x"), ("t", "i"), ("q", "2")],
        "",
    ));
    let fx = h.handle(&cmd(&[("a", "hide"), ("s", "x")], ""));
    // The keyboard goes back to the terminal, and the placement goes.
    assert!(
        fx.contains(&Effect::Hide {
            surface: "x".into()
        }),
        "{fx:?}"
    );
    assert!(replies(&fx).iter().any(|r| r.get("e") == Some("blur")));
    assert_eq!(h.placement("x"), None);
    // Hidden: deltas apply, nothing renders.
    h.handle(&delta_cmd(
        &[("s", "x"), ("q", "2")],
        "text",
        Some("p"),
        None,
        "two",
    ));
    assert!(render(&mut h).is_empty());
    assert_eq!(h.inspect("x", "p").unwrap()["text"], "two");
    // Hiding again does nothing; placing again shows it as it is now.
    assert!(
        !h.handle(&cmd(&[("a", "hide"), ("s", "x"), ("q", "2")], ""))
            .iter()
            .any(|e| matches!(e, Effect::Hide { .. }))
    );
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "2")],
        "",
    ));
    assert_eq!(render(&mut h).len(), 1);
}

#[test]
fn a_delta_to_an_element_whose_layout_box_is_gone_repaints_instead_of_panicking() {
    // A tooltip shown on hover lays its <b> out in an anonymous box; hidden
    // again, the box is freed while the <b>, not laid out, still points at
    // it. A delta to the <b> before the next layout used to measure it
    // through that box and panic (a chart's tooltips, in hotty-demo).
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<style>body{margin:0} .b{position:absolute;left:0;top:0;width:100px;height:100px}
         .tip{display:none} .b:hover .tip{display:block}</style>
         <div class=b><div class=tip><b id=t>12:00</b><div>row</div></div></div>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "10")],
        "",
    ));
    render(&mut h);
    h.pointer("x", PointerKind::Move, 50.0, 50.0, Mods::default());
    render(&mut h);
    h.pointer("x", PointerKind::Leave, 0.0, 0.0, Mods::default());
    render(&mut h);
    let r = replies(&h.handle(&delta_cmd(
        &[("s", "x"), ("n", "1")],
        "text",
        Some("t"),
        None,
        "12:01",
    )));
    assert_eq!(r[0].get("a"), Some("ok"));
    assert_eq!(render(&mut h).len(), 1);
}

#[test]
fn a_text_delta_damages_only_part_of_the_frame() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<p id=a style='margin:0'>one</p><p style='margin:0'>two</p><p style='margin:0'>three</p>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "100"), ("r", "20")],
        "",
    ));
    render(&mut h);
    let r = replies(&h.handle(&delta_cmd(
        &[("s", "x"), ("n", "1")],
        "text",
        Some("a"),
        None,
        "ONE",
    )));
    assert_eq!(r[0].get("a"), Some("ok"));
    let frames = render(&mut h);
    let hotty_blitz::Damage::Rects(rects) = &frames[0].3 else {
        panic!("expected partial damage, got {:?}", frames[0].3)
    };
    // Only the first paragraph (plus a margin) is repainted, out of 1000x400.
    assert!(rects.iter().all(|r| r.y == 0 && r.h <= 40), "{rects:?}");
    let area: u32 = rects.iter().map(|r| r.w * r.h).sum();
    assert!(area <= 1000 * 40, "{rects:?}");
}

#[test]
fn a_missing_target_is_an_error_and_quiet_suppresses_ok() {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], "<p id=a>1</p>"));
    let r = replies(&h.handle(&delta_cmd(&[("s", "x")], "text", Some("nope"), None, "2")));
    assert_eq!(r[0].get("a"), Some("err"));
    assert_eq!(body(&r[0].payload)["code"], "ENOTARGET");
    let r = replies(&h.handle(&delta_cmd(
        &[("s", "x"), ("q", "1")],
        "text",
        Some("a"),
        None,
        "2",
    )));
    assert!(r.is_empty());
}

fn place_form(h: &mut Host) {
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<style>*{margin:0;padding:0;border:0} input,button{display:block;width:200px;height:20px}</style>
         <div id=list><input id=name value=x><p id=count>1</p>
         <button id=go style='position:absolute;left:0;top:60px;width:100px;height:20px'>Go</button></div>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "5")],
        "",
    ));
    render(h);
}

fn type_text(h: &mut Host, s: &str) {
    for c in s.chars() {
        let out = h.key(
            "f",
            &Key {
                name: KeyName::Char(c.to_string()),
                names: Vec::new(),
                mods: Mods::default(),
            },
        );
        assert!(out.consumed);
    }
}

#[test]
fn morph_keeps_what_the_user_typed_and_change_comes_on_blur() {
    let mut h = host();
    place_form(&mut h);
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "name")], ""));
    type_text(&mut h, "yz");
    // An immediate-mode program re-sends the whole tree with a new count.
    let r = replies(&h.handle(&delta_cmd(&[("s", "f"), ("n", "1")], "morph", Some("list"), None, "<div id=list><input id=name value=x><p id=count>2</p>
         <button id=go style='position:absolute;left:0;top:60px;width:100px;height:20px'>Go</button></div>")));
    assert_eq!(r[0].get("a"), Some("ok"));
    // Typing costs no round trip: nothing has been reported yet.
    let fx = h.blur("f");
    let ev = replies(&fx);
    let change = ev
        .iter()
        .find(|c| c.get("e") == Some("change"))
        .expect("change on blur");
    assert_eq!(change.get("t"), Some("name"));
    let v = body(&change.payload);
    assert!(v["value"].as_str().unwrap().contains("yz"), "{v}");
}

#[test]
fn clicking_a_button_reports_its_id() {
    let mut h = host();
    place_form(&mut h);
    let mut fx = h.pointer("f", PointerKind::Down, 10.0, 65.0, Mods::default());
    fx.extend(h.pointer("f", PointerKind::Up, 10.0, 65.0, Mods::default()));
    let ev = replies(&fx);
    assert!(
        ev.iter()
            .any(|c| c.get("e") == Some("click") && c.get("t") == Some("go")),
        "{ev:?}"
    );
}

#[test]
fn links_report_href_and_url_with_or_without_an_id() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "l"), ("q", "2")],
        r#"<base href="https://example.com/blog/"><style>body{margin:0} a{display:block;height:40px}</style>
<a href="../about">About</a><a id=ext href="https://other.org/x">Other</a>"#,
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "l"),
            ("c", "20"),
            ("r", "5"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    let click = |h: &mut Host, y: f32| {
        let mut fx = h.pointer("l", PointerKind::Down, 10.0, y, Mods::default());
        fx.extend(h.pointer("l", PointerKind::Up, 10.0, y, Mods::default()));
        replies(&fx)
            .into_iter()
            .find(|c| c.get("e") == Some("click"))
            .expect("a click event")
    };
    let first = click(&mut h, 10.0);
    assert_eq!(first.get("t"), None);
    let detail = body(&first.payload);
    assert_eq!(
        detail,
        serde_json::json!({
            "href": "../about",
            "url": "https://example.com/about",
            // 40 px of 20-px rows from the top: rows 0 and 1 (SPEC §9: `area`).
            "area": {"c": 0, "r": 0, "w": 20, "h": 2}
        })
    );
    let second = click(&mut h, 50.0);
    assert_eq!(second.get("t"), Some("ext"));
    let detail = body(&second.payload);
    assert_eq!(
        detail,
        serde_json::json!({
            "href": "https://other.org/x",
            "url": "https://other.org/x",
            // 40 to 80 px: rows 2 and 3.
            "area": {"c": 0, "r": 2, "w": 20, "h": 2}
        })
    );

    // This host fetches nothing from the network (SPEC §7.2), and says so.
    let r = replies(&h.handle(&cmd(&[("a", "q"), ("n", "1"), ("v", "0.11")], "")));
    let caps = body(&r[0].payload);
    assert_eq!(caps["net"], serde_json::json!({}));
}

#[test]
fn a_hyperlink_is_the_terminals_and_reports_nothing() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "l"), ("q", "2")],
        r#"<base href="https://example.com/blog/"><style>body{margin:0} a{display:block;height:40px}</style>
<a id=out target=_blank href="../spec">Spec</a><a id=in href="../about">About</a>"#,
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "l"),
            ("c", "20"),
            ("r", "5"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    let click = |h: &mut Host, y: f32| {
        let mut fx = h.pointer("l", PointerKind::Down, 10.0, y, Mods::default());
        fx.extend(h.pointer("l", PointerKind::Up, 10.0, y, Mods::default()));
        replies(&fx)
            .into_iter()
            .filter(|c| c.get("e") == Some("click"))
            .count()
    };
    h.pointer("l", PointerKind::Move, 10.0, 10.0, Mods::default());
    assert_eq!(
        h.hyperlink("l").as_deref(),
        Some("https://example.com/spec")
    );
    assert_eq!(
        click(&mut h, 10.0),
        0,
        "a hyperlink's click is not reported"
    );
    h.pointer("l", PointerKind::Move, 10.0, 50.0, Mods::default());
    assert_eq!(
        h.hyperlink("l"),
        None,
        "a link of the program's is no hyperlink"
    );
    assert_eq!(click(&mut h, 50.0), 1);
}

#[test]
fn keys_the_surface_does_not_use_go_to_the_program() {
    let mut h = host();
    place_form(&mut h);
    // Without the keyboard, nothing is consumed.
    let q = Key {
        name: KeyName::Char("q".into()),
        names: Vec::new(),
        mods: Mods::default(),
    };
    assert!(!h.key("f", &q).consumed);
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "go")], ""));
    // A button has no use for 'q' or Escape.
    assert!(!h.key("f", &q).consumed);
    let esc = Key {
        name: KeyName::Escape,
        names: Vec::new(),
        mods: Mods::default(),
    };
    assert!(!h.key("f", &esc).consumed);
}

#[test]
fn a_stylesheet_resource_arrives_after_the_document() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<link rel=stylesheet href='cid:theme'><p class=t>hello</p>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "20"), ("r", "2")],
        "",
    ));
    assert!(
        render(&mut h).is_empty(),
        "painting waits for the stylesheet"
    );
    let r = replies(&h.handle(&cmd(
        &[
            ("a", "res"),
            ("id", "theme"),
            ("type", "text/css"),
            ("n", "1"),
        ],
        "p.t{color:red}",
    )));
    assert_eq!(r[0].get("a"), Some("ok"));
    let frames = render(&mut h);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].1, 200);
}

#[test]
fn a_background_image_resource_paints_in_the_first_frame() {
    let mut h = host();
    h.handle(&cmd(
        &[
            ("a", "res"),
            ("id", "bg"),
            ("type", "image/svg+xml"),
            ("q", "2"),
        ],
        "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'>\
         <rect width='20' height='20' fill='#ff0000'/></svg>",
    ));
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<body style='margin:0;background:#000'>\
         <div style='width:20px;height:20px;background-image:url(cid:bg)'></div></body>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "2"),
            ("q", "2"),
        ],
        "",
    ));
    // Styling loads it; it shows now, not with whatever renders next.
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), [255, 0, 0]);
}

#[test]
fn srcset_resolves_cid_resources() {
    // SPEC §7.1: cid: in srcset too, the candidate for the device's density.
    let svg = |c: &str| {
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'><rect width='20' height='20' fill='{c}'/></svg>"
        )
    };
    let mut h = host();
    for (id, c) in [("one", "#ff0000"), ("two", "#00ff00"), ("src", "#0000ff")] {
        h.handle(&cmd(
            &[
                ("a", "res"),
                ("id", id),
                ("type", "image/svg+xml"),
                ("q", "2"),
            ],
            &svg(c),
        ));
    }
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<body style='margin:0;background:#000'>\
         <img srcset='cid:one 1x, cid:two 2x' src='cid:src' style='display:block;width:20px;height:20px'>\
         <img srcset='cid:two 2x' src='cid:src' style='display:block;width:20px;height:20px'></body>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "2"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), [255, 0, 0], "1x at scale 1");
    assert_eq!(
        pixel(&h, "x", 10, 30),
        [0, 0, 255],
        "src is the 1x candidate"
    );
}

#[test]
fn srcset_and_picture_choose_again_for_a_new_scale_or_theme() {
    // A window moved to a display of another scale, or a font zoom: the
    // candidate for the new density shows. Blitz fork 0010.
    let svg = |c: &str| {
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='20'><rect width='20' height='20' fill='{c}'/></svg>"
        )
    };
    let mut h = host();
    for (id, c) in [
        ("one", "#ff0000"),
        ("two", "#00ff00"),
        ("dark", "#0000ff"),
        ("light", "#ffffff"),
    ] {
        h.handle(&cmd(
            &[
                ("a", "res"),
                ("id", id),
                ("type", "image/svg+xml"),
                ("q", "2"),
            ],
            &svg(c),
        ));
    }
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<body style='margin:0;background:#000'>\
         <img srcset='cid:one 1x, cid:two 2x' style='display:block;width:20px;height:20px'>\
         <picture><source media='(prefers-color-scheme: dark)' srcset='cid:dark'>\
         <img src='cid:light' style='display:block;width:20px;height:20px'></picture></body>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "2"),
            ("q", "2"),
        ],
        "",
    ));
    let at = |h: &mut Host, scale: f32, dark: bool| {
        let mut config = h.config().clone();
        config.metrics = Metrics {
            cell_w: (10.0 * scale) as u32,
            cell_h: (20.0 * scale) as u32,
            scale,
        };
        config.theme.dark = dark;
        h.set_config(config);
        render(h);
        let px = |y: f32| pixel(h, "x", (10.0 * scale) as u32, (y * scale) as u32);
        [px(10.0), px(30.0)]
    };
    let (red, green, blue, white) = ([255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]);
    assert!(h.config().theme.dark);
    assert_eq!(at(&mut h, 1.0, true), [red, blue]);
    assert_eq!(at(&mut h, 2.0, true), [green, blue], "a denser display");
    assert_eq!(at(&mut h, 2.0, false), [green, white], "a light theme");
    assert_eq!(at(&mut h, 1.0, false), [red, white], "back to 1x");
}

#[test]
fn an_inline_svgs_image_resolves_cid_resources() {
    // SPEC §7.1: cid: in an SVG href, sent before the document or after it,
    // and sent again; Blitz fork 0009.
    let png = |rgb: [u8; 3]| {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(20, 20, image::Rgba([rgb[0], rgb[1], rgb[2], 255]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    };
    let mut h = host();
    res(&mut h, "early", "image/png", png([0, 255, 0]));
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<body style='margin:0;background:#000'>\
         <svg width=20 height=20 style='display:block'><image id=im href='cid:early' width=20 height=20/></svg>\
         <svg width=20 height=20 style='display:block'><g><image xlink:href='cid:late' width=20 height=20/></g></svg></body>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "2"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    assert_eq!(
        pixel(&h, "x", 10, 10),
        [0, 255, 0],
        "sent before the document"
    );
    assert_eq!(pixel(&h, "x", 10, 30), [0, 0, 0], "not sent yet");
    res(&mut h, "late", "image/png", png([255, 0, 0]));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 30), [255, 0, 0], "sent after it");
    res(&mut h, "late", "image/png", png([0, 0, 255]));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 30), [0, 0, 255], "sent again");
    // The program's value stands (§7.1).
    let im = h.inspect("x", "im").unwrap();
    assert_eq!(im["attrs"]["href"], "cid:early");
}

#[test]
fn an_svg_draws_no_image_file() {
    // A green PNG on the disk, named by an SVG <image>, inline and inside an
    // SVG <img>: neither reads it (SPEC §12; Blitz fork 0006).
    let dir = std::env::temp_dir().join(format!("hotty-svg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("green.png");
    let img = image::RgbaImage::from_pixel(20, 20, image::Rgba([0, 255, 0, 255]));
    img.save(&file).unwrap();
    let p = file.to_str().unwrap();
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        &format!(
            "<body style='margin:0;background:#000'>\
             <svg width=20 height=20 style='display:block'><image href='{p}' width=20 height=20/></svg>\
             <img style='display:block' src=\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' \
             width='20' height='20'%3E%3Cimage href='{p}' width='20' height='20'/%3E%3C/svg%3E\"></body>"
        ),
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "2"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(pixel(&h, "x", 10, 10), [0, 0, 0], "inline");
    assert_eq!(pixel(&h, "x", 10, 30), [0, 0, 0], "an SVG image");
}

#[test]
fn submitting_a_form_reports_its_fields() {
    // A form with an empty action (the usual case here) used to panic Blitz
    // while resolving the action against a document with no base URL.
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<style>*{margin:0;padding:0;border:0}input,button{display:block;width:200px;height:20px}</style>
         <form id=settings><input id=name name=name value=x><input type=checkbox id=ok name=ok value=yes>
         <button type=submit id=save>Save</button></form>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "5")],
        "",
    ));
    render(&mut h);
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "name")], ""));
    type_text(&mut h, "yz");
    let mut fx = Vec::new();
    for (x, y) in [(5.0, 25.0), (10.0, 45.0)] {
        fx.extend(h.pointer("f", PointerKind::Down, x, y, Mods::default()));
        fx.extend(h.pointer("f", PointerKind::Up, x, y, Mods::default()));
        render(&mut h);
    }
    let ev = replies(&fx);
    let kinds: Vec<_> = ev
        .iter()
        .map(|c| {
            (
                c.get("e").unwrap_or("").to_string(),
                c.get("t").unwrap_or("").to_string(),
            )
        })
        .collect();
    assert!(kinds.contains(&("change".into(), "ok".into())), "{kinds:?}");
    assert!(
        kinds.contains(&("change".into(), "name".into())),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&("click".into(), "save".into())),
        "{kinds:?}"
    );
    let submit = ev
        .iter()
        .find(|c| c.get("e") == Some("submit"))
        .expect("submit");
    assert_eq!(submit.get("t"), Some("settings"));
    let fields = body(&submit.payload);
    assert_eq!(sent(&fields, "ok"), "yes");
    assert!(
        sent(&fields, "name").as_str().unwrap().contains("yz"),
        "{fields}"
    );
}

/// What a `submit` event reports for the field `name` (SPEC §9: pairs in
/// tree order).
fn sent(fields: &serde_json::Value, name: &str) -> serde_json::Value {
    fields["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p[0] == name)
        .map_or(serde_json::Value::Null, |p| p[1].clone())
}

/// A single-op delta to surface `x` from `(op, t, k)` pairs and a value.
fn op_cmd(ctl: &[(&str, &str)], payload: &str) -> Message {
    let get = |name: &str| ctl.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
    delta_cmd(
        &[("s", "x"), ("n", "1")],
        get("op").unwrap(),
        get("t"),
        get("k"),
        payload,
    )
}

/// Damage-only painting must produce exactly what a full paint of the same
/// document produces, whatever the deltas did to layout.
#[test]
fn partial_repaint_matches_a_full_paint() {
    let doc = "<style>body{margin:0;font:14px sans-serif}.row{display:flex;gap:6px;padding:4px}
        .c{background:#345;color:#eee;padding:2px 6px;border-radius:4px;box-shadow:0 2px 6px #000}
        .bar{height:8px;background:#222}.bar>i{display:block;height:100%;width:calc(var(--p,10)*1%);background:#8c4}
        </style>
        <div class=row id=r1><span class=c id=a>alpha</span><span class=c id=b>beta</span><span class=c id=c>gamma</span></div>
        <p id=p style='margin:4px'>short</p>
        <div class=bar><i id=bar></i></div>
        <ul id=list><li id=l1>one</li><li id=l2>two</li><li id=l3>three</li></ul>
        <p id=tail>tail text below everything</p>";
    let deltas: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![("op", "text"), ("t", "a")], "alpha-longer-now"),
        (vec![("op", "var"), ("t", "bar"), ("k", "p")], "73"),
        (
            vec![("op", "attr"), ("t", "b"), ("k", "style")],
            "background:#a33",
        ),
        (
            vec![("op", "text"), ("t", "p")],
            "a paragraph that is now long enough to wrap onto a second line in this narrow surface, pushing everything below it down",
        ),
        (vec![("op", "remove"), ("t", "l2")], ""),
        (
            vec![("op", "append"), ("t", "list")],
            "<li id=l4>four</li><li id=l5>five</li>",
        ),
        (
            vec![("op", "morph"), ("t", "c")],
            "<span class=c id=c>GAMMA!</span>",
        ),
    ];
    let place = |h: &mut Host| {
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "40"), ("r", "20")],
            "",
        ));
    };
    // Incremental: first frame, then one render per delta.
    let mut inc = host();
    inc.handle(&cmd(&[("a", "doc"), ("s", "x")], doc));
    place(&mut inc);
    render(&mut inc);
    let mut partial = 0;
    for (ctl, payload) in &deltas {
        let r = replies(&inc.handle(&op_cmd(ctl, payload)));
        assert_eq!(r[0].get("a"), Some("ok"), "{}", body(&r[0].payload));
        for (_, _, _, d) in render(&mut inc) {
            if matches!(d, hotty_blitz::Damage::Rects(_)) {
                partial += 1;
            }
        }
    }
    assert!(
        partial >= 5,
        "most deltas should repaint partially ({partial})"
    );
    // Reference: the same deltas, one full paint at the end.
    let mut full = host();
    full.handle(&cmd(&[("a", "doc"), ("s", "x")], doc));
    place(&mut full);
    for (ctl, payload) in &deltas {
        full.handle(&op_cmd(ctl, payload));
    }
    render(&mut full);
    let (a, b) = (inc.frame("x").unwrap(), full.frame("x").unwrap());
    assert_eq!((a.width, a.height), (b.width, b.height));
    let differing = a
        .rgba
        .chunks(4)
        .zip(b.rgba.chunks(4))
        .filter(|(p, q)| p != q)
        .count();
    assert_eq!(differing, 0, "{differing} pixels differ from a full paint");
}

/// A link 20px tall across the top, then prose from y = 24.
const PROSE: &str = "<style>body{margin:0;font:14px sans-serif}p{margin:4px}
    a{display:block;height:20px}</style>
    <a id=go href='/go'>a link</a>
    <p>The first paragraph, long enough to wrap onto a second line here.</p>
    <p>A second one, a little shorter.</p>
    <p>And a third, below the rest.</p>";

#[test]
fn dragging_repaints_the_selection_as_it_grows() {
    let place = |h: &mut Host| {
        h.handle(&cmd(&[("a", "doc"), ("s", "x")], PROSE));
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "8")],
            "",
        ));
    };
    let path = [(60.0, 32.0), (200.0, 50.0), (120.0, 75.0), (80.0, 95.0)];
    let mods = Mods::default();
    // Incremental: a frame after every step of the drag.
    let mut inc = host();
    place(&mut inc);
    render(&mut inc);
    let before = inc.frame("x").unwrap().rgba.clone();
    inc.pointer("x", PointerKind::Down, 5.0, 32.0, mods);
    render(&mut inc);
    for (x, y) in path {
        inc.pointer("x", PointerKind::Move, x, y, mods);
        let frames = render(&mut inc);
        assert_eq!(frames.len(), 1, "a step of the drag at ({x}, {y}) repaints");
    }
    // Reference: the same drag, painted once at the end (the press repaints
    // everything; the first frame lays the document out to hit it).
    let mut full = host();
    place(&mut full);
    render(&mut full);
    full.pointer("x", PointerKind::Down, 5.0, 32.0, mods);
    for (x, y) in path {
        full.pointer("x", PointerKind::Move, x, y, mods);
    }
    render(&mut full);
    let (a, b) = (inc.frame("x").unwrap(), full.frame("x").unwrap());
    assert_ne!(a.rgba, before, "the drag selected something");
    let differing = a
        .rgba
        .chunks(4)
        .zip(b.rgba.chunks(4))
        .filter(|(p, q)| p != q)
        .count();
    assert_eq!(differing, 0, "{differing} pixels differ from a full paint");
}

#[test]
fn the_pointer_shape_follows_the_document() {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "x")], PROSE));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "8")],
        "",
    ));
    render(&mut h);
    h.pointer("x", PointerKind::Move, 150.0, 10.0, Mods::default());
    assert_eq!(h.cursor("x"), Some("pointer"));
    h.pointer("x", PointerKind::Move, 20.0, 32.0, Mods::default());
    assert_eq!(h.cursor("x"), Some("text"));
    assert_eq!(h.cursor("nothing"), None);
}

/// `tr:hover` matches the row of the cell under the pointer, though Blitz
/// lays a table's cells out as the table's own children (the patch in
/// mods/blitz/hover-dom-ancestors.md), and the row repaints as a full paint
/// draws it.
#[test]
fn a_table_row_is_hovered_with_the_cell_under_the_pointer() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<style>body{margin:0}table{border-spacing:0}td{width:100px;height:20px;padding:0}
         tr:hover{background:#f00}</style>
         <table><tr><td></td><td></td></tr><tr><td></td><td></td></tr></table>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "4")],
        "",
    ));
    render(&mut h);
    let page = pixel(&h, "x", 150, 10);
    let red = [255, 0, 0];
    assert_ne!(page, red);
    let as_a_full_paint = |h: &mut Host| {
        let partial = h.frame("x").unwrap().rgba.clone();
        h.repaint();
        render(h);
        let differing = partial
            .chunks(4)
            .zip(h.frame("x").unwrap().rgba.chunks(4))
            .filter(|(p, q)| p != q)
            .count();
        assert_eq!(differing, 0, "{differing} pixels differ from a full paint");
    };

    // Over the first row's first cell: the whole row, its other cell too.
    h.pointer("x", PointerKind::Move, 50.0, 10.0, Mods::default());
    render(&mut h);
    assert_eq!(pixel(&h, "x", 50, 10), red, "the cell under the pointer");
    assert_eq!(pixel(&h, "x", 150, 10), red, "the row's other cell");
    assert_eq!(pixel(&h, "x", 150, 30), page, "the second row");
    as_a_full_paint(&mut h);

    // Down to the second row.
    h.pointer("x", PointerKind::Move, 50.0, 30.0, Mods::default());
    render(&mut h);
    assert_eq!(pixel(&h, "x", 150, 10), page, "the first row, left");
    assert_eq!(pixel(&h, "x", 150, 30), red, "the second row");
    as_a_full_paint(&mut h);

    // Off the table.
    h.pointer("x", PointerKind::Leave, 0.0, 0.0, Mods::default());
    render(&mut h);
    assert_eq!(pixel(&h, "x", 150, 30), page, "no row");
    as_a_full_paint(&mut h);
}

/// A page with the layout modes an incremental relayout has to get right:
/// nested content-sized flex-wrap (measured many ways per pass), fractional
/// widths (rounding), grid, a float, a table and absolutely positioned boxes.
/// Each step changes a few of its parts, so relayout stays incremental.
fn busy_page(step: usize) -> String {
    // A part's content changes only on the steps that name it.
    let v = |part: usize| (0..=step).filter(|s| s % 11 == part % 11).count();
    // Cells change one or two at a time.
    let cell = |part: usize, k: usize| (0..=step).filter(|s| (s * k) % 96 == part).count();
    let mut s = String::from("<main id=m>");
    s += &format!(
        "<div class=abs style='left:{}px'>badge {}</div>",
        10 + v(3) * 7,
        v(3)
    );
    s += "<div class=wrap>";
    for g in 0..12 {
        s += "<div class=g>";
        for c in 0..8 {
            let part = g * 8 + c;
            let text = "x".repeat((part * 7 + cell(part, 13) * 3) % 9 + 1);
            let wide = if cell(part, 29) % 2 == 1 { " wide" } else { "" };
            s += &format!("<span class='c{wide}'>{text}</span>");
        }
        if v(g + 1) % 2 == 1 {
            s += "<span class=c>extra</span>";
        }
        s += "</div>";
    }
    s += "</div>";
    s += &format!(
        "<p class=f><b class=fl>float {}</b>{}</p>",
        v(7),
        "words that wrap around a float ".repeat(v(7) % 3 + 1)
    );
    s += "<div class=grid>";
    for i in 0..9 {
        s += &format!("<div>{}</div>", "g".repeat((i * 3 + v(i + 2)) % 7 + 1));
    }
    s += "</div><table>";
    for r in 0..3 {
        s += &format!(
            "<tr><td>{}</td><td>{}</td></tr>",
            "t".repeat((r + v(r + 4)) % 5 + 1),
            r * v(9)
        );
    }
    s += "</table>";
    // Items whose baseline moves while their box may not.
    s += "<div class=base>";
    for i in 0..6 {
        let big = if cell(40 + i, 17) % 2 == 1 { "big" } else { "" };
        s += &format!("<span class='{big}'>b{i}</span>");
    }
    // A column whose items share out a fixed height.
    s += "</div><div class=col>";
    for i in 0..4 {
        s += &format!(
            "<div style='flex-grow:{}'>{}</div>",
            1 + cell(50 + i, 19) % 3,
            "c".repeat(cell(54 + i, 5) % 4 + 1)
        );
    }
    // Fixed-size clipped cells, as in `hotty bench`.
    s += "</div><div class=cells>";
    for i in 0..40 {
        s += &format!(
            "<span class=k>{}</span>",
            (i * 7 + cell(56 + i, 23) * 13) % 1000
        );
    }
    s += "</div></main>";
    s
}

/// The whole incremental path (Blitz's damage, the fork's construction
/// skip, layout cache, speculative relayout and incremental rounding, then
/// hotty-blitz's partial paint) against the same page built from scratch, step
/// after step. A debug build also checks every incremental rounding against
/// a full one.
#[test]
fn incremental_layout_matches_a_fresh_document() {
    let style = "<style>body{margin:0;font:13px sans-serif}main{position:relative}
        .abs{position:absolute;top:3px;background:#a33;color:#fff}
        .wrap{display:flex;flex-wrap:wrap;gap:1.5px;padding:2.25px}
        .g{display:flex;flex-wrap:wrap;gap:1px;width:calc(100% / 3 - 2px);height:61.5px;overflow:hidden;outline:1px solid #555}
        .c{display:inline-block;padding:0 1.3px;background:#345;color:#eee}.wide{padding:0 7.7px}
        .fl{float:left;width:33.3%;background:#553}
        .grid{display:grid;grid-template-columns:repeat(3,1fr);gap:0.7px}
        td{border:1px solid #666;padding:0.4px 2px}
        .base{display:flex;align-items:baseline;gap:3px}.big{font-size:19px}
        .col{display:flex;flex-direction:column;height:83px;width:50%;background:#223}
        .col>div{border-bottom:1px solid #556}
        .cells{display:flex;flex-wrap:wrap;gap:1px}
        .k{width:33px;height:15.5px;overflow:hidden;background:#333;text-align:center}</style>";
    let place = |h: &mut Host| {
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "60"), ("r", "50")],
            "",
        ));
    };
    let mut inc = host();
    inc.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        &(style.to_string() + &busy_page(0)),
    ));
    place(&mut inc);
    render(&mut inc);
    for step in 1..23 {
        let r = replies(&inc.handle(&delta_cmd(
            &[("s", "x"), ("n", "1")],
            "morph",
            Some("m"),
            None,
            &busy_page(step),
        )));
        assert_eq!(r[0].get("a"), Some("ok"));
        render(&mut inc);
        let partial = inc.frame("x").unwrap().rgba.clone();
        inc.repaint();
        render(&mut inc);
        // A partial paint draws the same scene from another origin, and
        // vello_cpu's f32 coverage can then differ by one level on an
        // anti-aliased edge at a fractional position.
        let whole = &inc.frame("x").unwrap().rgba;
        let unpainted = partial
            .iter()
            .zip(whole.iter())
            .filter(|(p, q)| p.abs_diff(**q) > 1)
            .count();
        assert_eq!(
            unpainted, 0,
            "step {step}: {unpainted} channels differ from a full paint"
        );

        let mut fresh = host();
        fresh.handle(&cmd(
            &[("a", "doc"), ("s", "x")],
            &(style.to_string() + &busy_page(step)),
        ));
        place(&mut fresh);
        render(&mut fresh);
        let (a, b) = (inc.frame("x").unwrap(), fresh.frame("x").unwrap());
        assert_eq!((a.width, a.height), (b.width, b.height));
        let differing = a
            .rgba
            .chunks(4)
            .zip(b.rgba.chunks(4))
            .filter(|(p, q)| p != q)
            .count();
        assert_eq!(
            differing, 0,
            "step {step}: {differing} pixels differ from a fresh document"
        );
    }
}

/// A click (press and release) at `(x, y)`: every hotty message it produced.
fn click(h: &mut Host, s: &str, x: f32, y: f32) -> Vec<Message> {
    let mut fx = h.pointer(s, PointerKind::Down, x, y, Mods::default());
    fx.extend(h.pointer(s, PointerKind::Up, x, y, Mods::default()));
    replies(&fx)
}

/// `(e, t)` of each event.
fn kinds(ev: &[Message]) -> Vec<(String, String)> {
    ev.iter()
        .filter(|c| c.get("a") == Some("ev"))
        .map(|c| {
            (
                c.get("e").unwrap_or("").to_string(),
                c.get("t").unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn ev(e: &str, t: &str) -> (String, String) {
    (e.to_string(), t.to_string())
}

fn key(h: &mut Host, s: &str, c: &str) -> hotty_blitz::KeyOutcome {
    h.key(
        s,
        &Key {
            name: KeyName::Char(c.into()),
            names: Vec::new(),
            mods: Mods::default(),
        },
    )
}

/// The pixel at `(x, y)` of the surface's last frame, as RGB.
fn pixel(h: &Host, s: &str, x: u32, y: u32) -> [u8; 3] {
    let f = h.frame(s).unwrap();
    let i = ((y * f.width + x) * 4) as usize;
    [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2]]
}

fn doc_at(h: &mut Host, s: &str, extra: &[(&str, &str)], html: &str, rows: &str) {
    let mut pairs = vec![("a", "doc"), ("s", s), ("q", "2")];
    pairs.extend_from_slice(extra);
    h.handle(&cmd(&pairs, html));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", s),
            ("c", "30"),
            ("r", rows),
            ("q", "2"),
        ],
        "",
    ));
    render(h);
}

fn hover_row(rule: &str) -> Host {
    let mut h = host();
    let html = format!(
        "<style>body{{margin:0}}.row{{display:flex;width:120px;height:40px;background:#224466}}.icon,.label{{width:40px;height:40px}}.icon{{background:#113355;cursor:pointer}}.label{{cursor:crosshair}}{rule}</style><div class=row><span class=icon></span><span class=label>label</span></div>"
    );
    doc_at(&mut h, "x", &[], &html, "6");
    h
}

#[test]
fn hover_damage_crossing_from_icon_to_label_paints_nothing() {
    // The row stays hovered. Neither child's hover state changes its style.
    for rule in ["", ".row:hover{background:#6688aa}"] {
        let mut h = hover_row(rule);
        h.pointer("x", PointerKind::Move, 10.0, 10.0, Mods::default());
        render(&mut h);
        assert_eq!(h.cursor("x"), Some("pointer"));
        let generation = h.frame("x").unwrap().generation;
        h.pointer("x", PointerKind::Move, 60.0, 10.0, Mods::default());
        assert!(render(&mut h).is_empty());
        assert_eq!(h.frame("x").unwrap().generation, generation);
        assert_eq!(h.cursor("x"), Some("crosshair"));
    }
}

fn check_hover_pixels(rule: &str, x: u32, resting: [u8; 3]) {
    let mut h = hover_row(rule);
    assert_eq!(pixel(&h, "x", x, 20), resting);
    // Hover the label. The sampled pixel belongs to the row or its other child.
    for (y, expected) in [(10.0, [0x66, 0x88, 0xaa]), (80.0, resting)] {
        h.pointer("x", PointerKind::Move, 60.0, y, Mods::default());
        assert!(!render(&mut h).is_empty());
        assert_eq!(pixel(&h, "x", x, 20), expected);
    }
}

#[test]
fn hover_damage_entering_and_leaving_a_styled_row() {
    check_hover_pixels(".row:hover{background:#6688aa}", 100, [0x22, 0x44, 0x66]);
}

#[test]
fn hover_damage_row_selector_repaints_its_descendant() {
    check_hover_pixels(
        ".row:hover .icon{background:#6688aa}",
        20,
        [0x11, 0x33, 0x55],
    );
}

#[test]
fn a_row_put_back_under_a_resting_pointer_is_hovered_whole() {
    // The row is removed and appended again while the pointer rests on its
    // label. The new row is hovered in the frame it appears in, and a move
    // onto its icon leaves its own background lit.
    let lit = [0x66, 0x88, 0xaa];
    let row = "<div class=row id=r><span class=icon></span><span class=label>label</span></div>";
    let mut h = host();
    let html = format!(
        "<style>body{{margin:0}}.row{{display:flex;width:120px;height:40px;background:#224466}}.icon,.label{{width:40px;height:40px}}.icon{{background:#113355}}.row:hover{{background:#6688aa}}</style><div id=list>{row}</div>"
    );
    doc_at(&mut h, "x", &[], &html, "6");
    h.pointer("x", PointerKind::Move, 60.0, 10.0, Mods::default());
    render(&mut h);
    assert_eq!(pixel(&h, "x", 100, 20), lit);
    h.handle(&delta_cmd(&[("s", "x")], "remove", Some("r"), None, ""));
    h.handle(&delta_cmd(&[("s", "x")], "append", Some("list"), None, row));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 100, 20), lit, "after the append");
    h.pointer("x", PointerKind::Move, 10.0, 10.0, Mods::default());
    render(&mut h);
    assert_eq!(pixel(&h, "x", 100, 20), lit, "after a move onto the icon");
}

#[test]
fn clicking_the_text_of_an_inert_document_takes_nothing() {
    // The bug: Blitz calls the root element focused when nothing is, so a
    // click on text took the keyboard and sent `focus`, and the click away
    // sent `blur`. A shell under the document read both as typed text.
    let mut h = host();
    doc_at(&mut h, "x", &[], "<p>just text</p>", "3");
    for (x, y) in [(20.0, 25.0), (250.0, 50.0)] {
        assert_eq!(click(&mut h, "x", x, y), vec![], "a click at ({x}, {y})");
        assert!(!h.is_focused("x"));
    }
    assert_eq!(h.focused_surface(), None);
    // The terminal's click elsewhere: nothing to give back.
    assert!(h.blur("x").is_empty());
}

#[test]
fn a_click_takes_the_keyboard_only_through_an_element_that_takes_focus() {
    let mut h = host();
    place_form(&mut h);
    // A button takes focus, and with it the keyboard.
    let k = kinds(&click(&mut h, "f", 10.0, 65.0));
    assert_eq!(k, vec![ev("focus", "go"), ev("click", "go")]);
    assert!(h.is_focused("f"));
    // Text does not: a click on it gives the keyboard back.
    assert_eq!(kinds(&click(&mut h, "f", 10.0, 30.0)), vec![ev("blur", "")]);
    assert!(!h.is_focused("f"));
    assert_eq!(kinds(&click(&mut h, "f", 250.0, 90.0)), vec![]);
}

#[test]
fn a_click_inside_on_what_takes_no_focus_commits_and_gives_the_keyboard_back() {
    let mut h = host();
    place_form(&mut h);
    h.handle(&cmd(
        &[("a", "focus"), ("s", "f"), ("t", "name"), ("q", "2")],
        "",
    ));
    type_text(&mut h, "yz");
    // The paragraph under the field takes no focus: the field commits its
    // value, then the surface sends blur.
    let got = click(&mut h, "f", 10.0, 30.0);
    assert_eq!(kinds(&got), vec![ev("change", "name"), ev("blur", "")]);
    let v = body(&got[0].payload);
    assert!(v["value"].as_str().unwrap().contains("yz"), "{v}");
    assert!(!h.is_focused("f"));
    assert!(!key(&mut h, "f", "q").consumed);
}

#[test]
fn a_press_on_another_surface_takes_the_keyboard_from_this_one() {
    let mut h = host();
    place_form(&mut h);
    h.handle(&cmd(
        &[("a", "focus"), ("s", "f"), ("t", "name"), ("q", "2")],
        "",
    ));
    doc_at(&mut h, "x", &[("d", "1")], "<p>printed</p>", "2");
    let fx = h.pointer("x", PointerKind::Down, 20.0, 25.0, Mods::default());
    let got = replies(&fx);
    assert!(got.iter().all(|c| c.get("s") == Some("f")), "{got:?}");
    assert_eq!(kinds(&got), vec![ev("blur", "")]);
    assert_eq!(h.focused_surface(), None);
}

#[test]
fn focus_the_program_gives_or_takes_while_the_button_is_down_stands() {
    // The bug: a press on what takes no focus, then the program's
    // `a=focus` before the release (plx gives its tool the keyboard as
    // the press arrives): the release put the press's nothing back, and
    // sent a `blur` the program never caused. The ring flickered.
    let mut h = host();
    place_form(&mut h);
    // On the text under the field, and on empty space.
    for (x, y) in [(10.0, 30.0), (250.0, 90.0)] {
        let mut fx = h.pointer("f", PointerKind::Down, x, y, Mods::default());
        h.handle(&cmd(
            &[("a", "focus"), ("s", "f"), ("t", "name"), ("q", "2")],
            "",
        ));
        fx.extend(h.pointer("f", PointerKind::Up, x, y, Mods::default()));
        assert_eq!(kinds(&replies(&fx)), vec![], "a click at ({x}, {y})");
        assert!(h.is_focused("f"), "a click at ({x}, {y})");
        // The field has the keys.
        assert!(key(&mut h, "f", "q").consumed, "a click at ({x}, {y})");
        h.blur("f");
    }
    // And its `a=blur`: the press on the button focused it, and the
    // release does not focus it again.
    let mut fx = h.pointer("f", PointerKind::Down, 10.0, 65.0, Mods::default());
    h.handle(&cmd(&[("a", "blur"), ("s", "f"), ("q", "2")], ""));
    fx.extend(h.pointer("f", PointerKind::Up, 10.0, 65.0, Mods::default()));
    assert_eq!(
        kinds(&replies(&fx)),
        vec![ev("focus", "go"), ev("click", "go")]
    );
    assert!(!h.is_focused("f"));
}

/// A form with every kind of control, a link and an element that asks
/// for clicks, one per 20 px row.
const CONTROLS: &str = "<style>*{margin:0;padding:0;border:0}
    input,button,a,div{display:block;width:200px;height:20px}</style>
    <form id=f><input id=name name=name value=x><input type=checkbox id=ok name=ok value=yes>
    <button type=submit id=save>Save</button></form>
    <a id=go href='/go'>go</a><div id=d data-on=click>tap</div>
    <details><summary id=more>more</summary><p>hidden</p></details>";

#[test]
fn a_detached_surface_sends_no_events() {
    let mut h = host();
    doc_at(&mut h, "x", &[], CONTROLS, "8");
    // The same clicks on the attached surface report.
    let mut attached = host();
    doc_at(&mut attached, "x", &[], CONTROLS, "8");
    let mut heard = Vec::new();
    for y in [5.0, 25.0, 45.0, 65.0, 85.0, 105.0] {
        heard.extend(kinds(&click(&mut attached, "x", 10.0, y)));
    }
    for e in ["click", "change", "submit", "focus", "blur"] {
        assert!(heard.iter().any(|(k, _)| k == e), "no {e} in {heard:?}");
    }

    let r = replies(&h.handle(&cmd(&[("a", "detach"), ("s", "x"), ("n", "1")], "")));
    assert_eq!(r.len(), 1);
    assert_eq!(
        (r[0].get("a"), r[0].get("re")),
        (Some("ok"), Some("detach"))
    );
    let mut fx = Vec::new();
    for y in [5.0, 25.0, 45.0, 65.0, 85.0, 105.0, 125.0] {
        fx.extend(h.pointer("x", PointerKind::Move, 10.0, y, Mods::default()));
        fx.extend(h.pointer("x", PointerKind::Down, 10.0, y, Mods::default()));
        fx.extend(h.pointer("x", PointerKind::Up, 10.0, y, Mods::default()));
        render(&mut h);
        let k = key(&mut h, "x", "q");
        assert!(!k.consumed);
        fx.extend(k.effects);
    }
    fx.extend(h.pointer("x", PointerKind::Leave, 0.0, 0.0, Mods::default()));
    fx.extend(h.blur("x"));
    fx.extend(h.handle(&cmd(&[("a", "blur"), ("s", "x"), ("q", "2")], "")));
    fx.extend(h.handle(&cmd(&[("a", "hide"), ("s", "x"), ("q", "2")], "")));
    // hotty-blitz sends no `resize` at all: its pixel size follows its cells.
    assert_eq!(replies(&fx), vec![]);
    assert_eq!(h.focused_surface(), None);
}

#[test]
fn detaching_gives_the_keyboard_back_without_change_or_blur() {
    let mut h = host();
    place_form(&mut h);
    h.handle(&cmd(
        &[("a", "focus"), ("s", "f"), ("t", "name"), ("q", "2")],
        "",
    ));
    type_text(&mut h, "yz");
    let r = replies(&h.handle(&cmd(&[("a", "detach"), ("s", "f"), ("n", "1")], "")));
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(
        (r[0].get("a"), r[0].get("re")),
        (Some("ok"), Some("detach"))
    );
    assert!(!h.is_focused("f"));
    assert_eq!(h.focused_surface(), None);
    let k = key(&mut h, "f", "q");
    assert!(!k.consumed && k.effects.is_empty());
    // It never has the keyboard again, nor sends what it held back.
    let r = replies(&h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "name")], "")));
    assert_eq!(body(&r[0].payload)["code"], "EDETACHED");
    assert!(h.blur("f").is_empty());
    assert_eq!(kinds(&click(&mut h, "f", 10.0, 5.0)), vec![]);
}

/// Markers that show the controls' state: blue while one is disabled, red
/// once it is checked or focused, black otherwise.
const MARKED: &str = "<style>*{margin:0;padding:0;border:0} body{background:#000}
    input{display:block;width:100px;height:20px} .m{width:20px;height:20px}
    #cb:disabled ~ #m1, #t:disabled ~ #m2, #cb2:disabled + #m3 {background:#00f}
    #cb:checked ~ #m1, #t:focus ~ #m2, #cb2:checked + #m3 {background:#f00}</style>
    <div id=box><input type=checkbox id=cb><input id=t value=x>
    <div class=m id=m1></div><div class=m id=m2></div></div>";

const BLUE: [u8; 3] = [0, 0, 255];
const RED: [u8; 3] = [255, 0, 0];

#[test]
fn a_detached_surfaces_controls_are_disabled() {
    // Attached, a click checks the box and focuses the field.
    let mut h = host();
    doc_at(&mut h, "x", &[], MARKED, "6");
    click(&mut h, "x", 10.0, 10.0);
    click(&mut h, "x", 10.0, 30.0);
    render(&mut h);
    assert_eq!((pixel(&h, "x", 10, 50), pixel(&h, "x", 10, 70)), (RED, RED));

    let mut h = host();
    doc_at(&mut h, "x", &[], MARKED, "6");
    h.handle(&cmd(&[("a", "detach"), ("s", "x"), ("q", "2")], ""));
    render(&mut h);
    // They match :disabled, and a click neither toggles nor focuses them.
    assert_eq!(
        (pixel(&h, "x", 10, 50), pixel(&h, "x", 10, 70)),
        (BLUE, BLUE)
    );
    click(&mut h, "x", 10.0, 10.0);
    click(&mut h, "x", 10.0, 30.0);
    assert!(!key(&mut h, "x", "q").consumed, "typing does not edit");
    render(&mut h);
    assert_eq!(
        (pixel(&h, "x", 10, 50), pixel(&h, "x", 10, 70)),
        (BLUE, BLUE)
    );
    // The document keeps the program's attributes.
    let attrs = &h.inspect("x", "cb").unwrap()["attrs"];
    assert_eq!(*attrs, serde_json::json!({"type": "checkbox", "id": "cb"}));

    // A control a delta adds is disabled too, and so is one a delta takes
    // `disabled` from.
    let r = replies(&h.handle(&delta_cmd(
        &[("s", "x"), ("n", "1")],
        "append",
        Some("box"),
        None,
        "<input type=checkbox id=cb2 disabled><div class=m id=m3></div>",
    )));
    assert_eq!(r[0].get("a"), Some("ok"));
    h.handle(&delta_cmd(
        &[("s", "x"), ("q", "2")],
        "unattr",
        Some("cb2"),
        Some("disabled"),
        "",
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 110), BLUE);
    click(&mut h, "x", 10.0, 90.0);
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 110), BLUE);
    let attrs = &h.inspect("x", "cb2").unwrap()["attrs"];
    assert_eq!(*attrs, serde_json::json!({"type": "checkbox", "id": "cb2"}));
}

#[test]
fn a_detached_document_paints_as_if_its_controls_had_disabled() {
    let controls = |disabled: &str| {
        format!(
            "<style>body{{margin:0}} :disabled{{opacity:0.5}}</style>
             <input type=checkbox checked {disabled}><input type=radio {disabled}>
             <button {disabled}>go</button><input value=text {disabled}>"
        )
    };
    let mut detached = host();
    doc_at(&mut detached, "x", &[("d", "1")], &controls(""), "3");
    let mut disabled = host();
    doc_at(&mut disabled, "x", &[], &controls("disabled"), "3");
    let mut enabled = host();
    doc_at(&mut enabled, "x", &[], &controls(""), "3");
    let rgba = |h: &Host| h.frame("x").unwrap().rgba.clone();
    assert_eq!(rgba(&detached), rgba(&disabled));
    assert_ne!(rgba(&detached), rgba(&enabled));
}

/// A field and a button with nothing in them, then checkboxes and radio
/// buttons, unchecked and checked, side by side in `#box`. The field and
/// the button ask for the system colors, which the host stylesheet's
/// palette (SPEC §8, tests/palette.rs) would otherwise replace.
fn controls(box_style: &str) -> String {
    format!(
        "<style>body{{margin:0}} input,button{{position:absolute;top:0;margin:0}}
         #f,#b{{width:40px;height:20px;padding:0}} #f{{background:Field}} #b{{background:ButtonFace}}
         input[type=checkbox],input[type=radio]{{accent-color:auto}}</style>
         <div id=box style='{box_style}'>
         <input id=f style='left:0'><button id=b style='left:50px'></button>
         <input type=checkbox id=c style='left:100px'><input type=checkbox checked id=cc style='left:120px'>
         <input type=radio id=r style='left:140px'><input type=radio checked id=rc style='left:160px'></div>"
    )
}

/// What `controls` paints: the field, the button, then the checkboxes and
/// radio buttons, unchecked and checked. A checked checkbox is read off its
/// check mark.
fn control_colors(h: &Host) -> [[u8; 3]; 6] {
    ["f", "b", "c", "cc", "r", "rc"].map(|id| {
        let (x, y) = h.element_centre("x", id).unwrap();
        let (x, y) = if id == "cc" {
            (x - 4.0, y - 4.0)
        } else {
            (x, y)
        };
        pixel(h, "x", x as u32, y as u32)
    })
}

// Field, ButtonFace (Stylo's system colors, which the page asks for), then
// Chromium's checkbox fill and accent, in each scheme.
const DARK_CONTROLS: [[u8; 3]; 6] = [
    [45, 45, 45],
    [107, 107, 107],
    [59, 59, 59],
    [153, 200, 255],
    [59, 59, 59],
    [153, 200, 255],
];
const LIGHT_CONTROLS: [[u8; 3]; 6] = [
    [255, 255, 255],
    [220, 220, 220],
    [255, 255, 255],
    [0, 117, 255],
    [255, 255, 255],
    [0, 117, 255],
];

#[test]
fn form_controls_follow_the_used_color_scheme() {
    // The host stylesheet's `color-scheme` (SPEC §8) reaches the controls:
    // Blitz fork 0011.
    let mut h = host();
    assert!(h.config().theme.dark);
    doc_at(&mut h, "x", &[], &controls(""), "2");
    assert_eq!(control_colors(&h), DARK_CONTROLS);

    let mut config = h.config().clone();
    config.theme.dark = false;
    h.set_config(config);
    render(&mut h);
    assert_eq!(control_colors(&h), LIGHT_CONTROLS, "a light terminal");

    // An element's own `color-scheme` wins over the terminal's.
    let mut h = host();
    doc_at(&mut h, "x", &[], &controls("color-scheme: light"), "2");
    assert_eq!(control_colors(&h), LIGHT_CONTROLS);

    // And the document's colors over the system colors.
    let mut h = host();
    let page = controls("") + "<style>#f{background:#f00} #b{background:#00f}</style>";
    doc_at(&mut h, "x", &[], &page, "2");
    assert_eq!(control_colors(&h)[..2], [RED, BLUE]);
}

#[test]
fn controls_take_the_host_accent_unless_the_document_overrides_it() {
    let mut h = host();
    let page = controls("").replace("accent-color:auto", "accent-color:var(--hotty-accent)");
    doc_at(&mut h, "x", &[], &page, "2");
    let colors = control_colors(&h);
    assert_eq!(colors[3], [97, 175, 239]);
    assert_eq!(colors[5], [97, 175, 239]);
}

#[test]
fn a_new_color_scheme_repaints_controls_like_a_fresh_document() {
    let mut inc = host();
    doc_at(&mut inc, "x", &[], &controls(""), "2");
    let r = replies(&inc.handle(&delta_cmd(
        &[("s", "x"), ("n", "1")],
        "attr",
        Some("box"),
        Some("style"),
        "color-scheme: light",
    )));
    assert_eq!(r[0].get("a"), Some("ok"));
    let frames = render(&mut inc);
    assert!(
        matches!(frames[0].3, hotty_blitz::Damage::Rects(_)),
        "a partial paint"
    );
    assert_eq!(control_colors(&inc), LIGHT_CONTROLS);

    let mut fresh = host();
    doc_at(&mut fresh, "x", &[], &controls("color-scheme: light"), "2");
    assert_eq!(inc.frame("x").unwrap().rgba, fresh.frame("x").unwrap().rgba);
}

#[test]
fn text_controls_are_as_wide_as_size_and_cols_and_as_tall_as_rows() {
    // Blitz fork 0012. A width depends on the font, so this checks what it
    // counts: characters of one width, and for `size` the font's widest
    // glyph once more. Each control has a 1px border and 2px of padding.
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0} input,textarea,div{position:absolute;left:0;margin:0;font:16px monospace}
         .px{line-height:20px}</style>
         <input id=d style='top:0'><input id=s20 size=20 style='top:30px'>
         <input id=s12 size=12 style='top:60px'><input id=s4 size=4 style='top:90px'>
         <input id=s0 size=0 style='top:120px'>
         <textarea id=t class=px style='top:150px'></textarea>
         <textarea id=c20 class=px cols=20 rows=2 style='top:200px'></textarea>
         <textarea id=c10 class=px cols=10 rows=3 style='top:250px'></textarea>
         <textarea id=n rows=2 style='top:320px'></textarea>
         <div id=lines style='top:400px'>a<br>b</div>",
        "30",
    );
    let size = |id: &str, top: f32| {
        let (x, y) = h.element_centre("x", id).unwrap();
        (2.0 * x, 2.0 * (y - top))
    };
    let w = |id: &str, top: f32| size(id, top).0;

    assert_eq!(w("d", 0.0), w("s20", 30.0), "size is 20 by default");
    assert_eq!(w("s0", 120.0), w("s20", 30.0), "and when it is not above 0");
    let (w20, w12, w4) = (w("s20", 30.0), w("s12", 60.0), w("s4", 90.0));
    assert!(w4 < w12 && w12 < w20, "{w4} {w12} {w20}");
    let ch = (w20 - w12) / 8.0;
    assert!(((w12 - w4) / 8.0 - ch).abs() <= 0.25, "{w4} {w12} {w20}");

    let (c20, c10) = (w("c20", 200.0) - 6.0, w("c10", 250.0) - 6.0);
    assert_eq!(w("t", 150.0), c20 + 6.0, "cols is 20 by default");
    assert!((c20 - 2.0 * c10).abs() <= 1.0, "{c10} {c20}");
    assert!((c10 - 10.0 * ch).abs() <= 2.5, "cols counts what size does");

    assert_eq!(size("t", 150.0).1, 2.0 * 20.0 + 6.0, "rows is 2 by default");
    assert_eq!(size("c20", 200.0).1, 2.0 * 20.0 + 6.0);
    assert_eq!(size("c10", 250.0).1, 3.0 * 20.0 + 6.0);
    // With `line-height: normal`, a row is a line as the text lays it out.
    let two_lines = size("lines", 400.0).1;
    assert!(
        (size("n", 320.0).1 - 6.0 - two_lines).abs() <= 1.0,
        "{two_lines}"
    );
    assert!(
        (size("d", 0.0).1 - 6.0 - two_lines / 2.0).abs() <= 1.0,
        "a field, one"
    );
}

#[test]
fn what_is_local_stays_on_a_detached_surface() {
    let mut h = host();
    doc_at(
        &mut h,
        "l",
        &[("d", "1")],
        r#"<base href="https://example.com/blog/"><style>body{margin:0} a,p,summary{display:block;height:20px;margin:0}</style>
<p>select these words</p><a id=out target=_blank href="../spec">Spec</a><a id=in href="../about">About</a>
<details><summary id=s>more</summary><p>hidden</p></details>"#,
        "6",
    );
    // A hyperlink is the terminal's, and still opens; a link of the
    // program's leads nowhere now, and shows the text pointer.
    h.pointer("l", PointerKind::Move, 10.0, 30.0, Mods::default());
    assert_eq!(
        h.hyperlink("l").as_deref(),
        Some("https://example.com/spec")
    );
    assert_eq!(h.cursor("l"), Some("pointer"));
    assert_eq!(click(&mut h, "l", 10.0, 30.0), vec![]);
    h.pointer("l", PointerKind::Move, 10.0, 50.0, Mods::default());
    assert_eq!(h.hyperlink("l"), None);
    assert_eq!(h.cursor("l"), Some("text"));
    assert_eq!(click(&mut h, "l", 10.0, 50.0), vec![]);

    // Selecting text.
    render(&mut h);
    let before = h.frame("l").unwrap().rgba.clone();
    let mods = Mods::default();
    let mut fx = h.pointer("l", PointerKind::Down, 2.0, 10.0, mods);
    fx.extend(h.pointer("l", PointerKind::Move, 120.0, 10.0, mods));
    fx.extend(h.pointer("l", PointerKind::Up, 120.0, 10.0, mods));
    assert!(fx.is_empty());
    render(&mut h);
    assert_ne!(h.frame("l").unwrap().rgba, before, "the drag selected text");

    // Toggling a <details>, which takes no keyboard.
    let rows = |h: &mut Host| {
        h.handle(&cmd(&[("a", "place"), ("s", "l"), ("c", "30")], ""))
            .into_iter()
            .find_map(|e| match e {
                Effect::Place { rows, .. } => Some(rows),
                _ => None,
            })
            .unwrap()
    };
    let closed = rows(&mut h);
    render(&mut h);
    assert_eq!(click(&mut h, "l", 10.0, 70.0), vec![]);
    assert_eq!(rows(&mut h), closed + 1, "the details opened");
    assert!(!h.is_focused("l"));
}

#[test]
fn a_document_without_d_gives_the_surface_back() {
    let mut h = host();
    let form = "<style>*{margin:0;padding:0;border:0} input,button{display:block;width:200px;height:20px}</style>
        <input id=i><button id=b>go</button>";
    doc_at(&mut h, "x", &[("d", "1")], form, "2");
    assert_eq!(click(&mut h, "x", 10.0, 25.0), vec![]);
    // A new document with d=1 stays detached; one without it is attached.
    doc_at(&mut h, "x", &[("d", "1")], form, "2");
    assert_eq!(click(&mut h, "x", 10.0, 25.0), vec![]);
    doc_at(&mut h, "x", &[], form, "2");
    assert_eq!(
        kinds(&click(&mut h, "x", 10.0, 25.0)),
        vec![ev("focus", "b"), ev("click", "b")]
    );
    let r = replies(&h.handle(&cmd(
        &[("a", "focus"), ("s", "x"), ("t", "i"), ("n", "1")],
        "",
    )));
    assert_eq!(r[0].get("a"), Some("ok"));
    assert!(key(&mut h, "x", "q").consumed);
}

/// Detaching restyles every control, and a delta to a detached surface
/// disables the controls it brings: partial paints still equal a full one.
#[test]
fn a_detached_surface_paints_partially_as_it_would_in_full() {
    let doc = "<style>body{margin:0;font:14px sans-serif} p{margin:2px}
        input:disabled,button:disabled{background:#444;color:#aaa}
        input:enabled,button:enabled{background:#fff;color:#000}</style>
        <p id=a>alpha</p><div id=list><input id=i1 value=one><button id=b1>one</button></div>
        <p id=z>tail</p>";
    let deltas: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![("op", "text"), ("t", "a")], "alpha, longer"),
        (
            vec![("op", "append"), ("t", "list")],
            "<input id=i2 value=two><input type=checkbox id=c2 checked>",
        ),
        (vec![("op", "attr"), ("t", "b1"), ("k", "disabled")], ""),
        (vec![("op", "unattr"), ("t", "b1"), ("k", "disabled")], ""),
        (
            vec![("op", "morph"), ("t", "z")],
            "<p id=z><button id=b3>three</button></p>",
        ),
    ];
    let place = |h: &mut Host| {
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "40"), ("r", "10")],
            "",
        ));
    };
    let apply = |h: &mut Host, render_each: bool| {
        let mut partial = 0;
        for (ctl, payload) in &deltas {
            let r = replies(&h.handle(&op_cmd(ctl, payload)));
            assert_eq!(r[0].get("a"), Some("ok"), "{}", body(&r[0].payload));
            if render_each {
                for (_, _, _, d) in render(h) {
                    partial += matches!(d, hotty_blitz::Damage::Rects(_)) as u32;
                }
            }
        }
        partial
    };
    // Incremental: attached first, then detached, a frame after each step.
    let mut inc = host();
    inc.handle(&cmd(&[("a", "doc"), ("s", "x")], doc));
    place(&mut inc);
    render(&mut inc);
    let attached = inc.frame("x").unwrap().rgba.clone();
    inc.handle(&cmd(&[("a", "detach"), ("s", "x"), ("n", "1")], ""));
    render(&mut inc);
    assert_ne!(
        inc.frame("x").unwrap().rgba,
        attached,
        "detaching restyled the controls"
    );
    let partial = apply(&mut inc, true);
    assert!(
        partial >= 3,
        "most deltas should repaint partially ({partial})"
    );
    // Reference: created detached, the same deltas, one full paint.
    let mut full = host();
    full.handle(&cmd(&[("a", "doc"), ("s", "x"), ("d", "1")], doc));
    place(&mut full);
    apply(&mut full, false);
    render(&mut full);
    let (a, b) = (inc.frame("x").unwrap(), full.frame("x").unwrap());
    assert_eq!((a.width, a.height), (b.width, b.height));
    let differing = a
        .rgba
        .chunks(4)
        .zip(b.rgba.chunks(4))
        .filter(|(p, q)| p != q)
        .count();
    assert_eq!(differing, 0, "{differing} pixels differ from a full paint");
}

#[test]
fn a_hyperlink_takes_no_keyboard() {
    let mut h = host();
    doc_at(
        &mut h,
        "l",
        &[],
        r#"<base href="https://example.com/"><style>*{margin:0;padding:0;border:0} a{display:block;width:200px;height:20px}</style>
<a id=out target=_blank href="/spec">Spec</a><a id=in href="/about">About</a>"#,
        "3",
    );
    // A hyperlink is the terminal's: a click on it takes nothing.
    assert_eq!(click(&mut h, "l", 10.0, 10.0), vec![]);
    assert!(!h.is_focused("l"));
    // A link of the program's takes the keyboard...
    let k = kinds(&click(&mut h, "l", 10.0, 30.0));
    assert_eq!(k, vec![ev("focus", "in"), ev("click", "in")]);
    // ...which a click on the hyperlink, taking no focus, gives back.
    assert_eq!(kinds(&click(&mut h, "l", 10.0, 10.0)), vec![ev("blur", "")]);
}

#[test]
fn only_the_first_summary_of_a_details_takes_focus() {
    let mut h = host();
    doc_at(
        &mut h,
        "d",
        &[],
        "<style>*{margin:0;padding:0} summary{display:block;height:20px}</style>
         <details open><summary id=s1>one</summary><summary id=s2>two</summary><p>body</p></details>",
        "4",
    );
    assert_eq!(
        kinds(&click(&mut h, "d", 10.0, 30.0)),
        vec![ev("click", "s2")]
    );
    assert!(!h.is_focused("d"));
    let k = kinds(&click(&mut h, "d", 10.0, 10.0));
    assert_eq!(k, vec![ev("focus", "s1"), ev("click", "s1")]);
    assert!(h.is_focused("d"));
}

#[test]
fn a_click_on_a_label_is_a_click_on_its_control() {
    let mut h = host();
    doc_at(
        &mut h,
        "f",
        &[],
        "<style>*{margin:0;padding:0;border:0}
         label,input,button{display:block;width:200px;height:20px} label.wrap{height:auto}</style>
         <label for=t>Name</label><input id=t>
         <label class=wrap>Agree <input type=checkbox id=c></label>
         <label for=b>Go</label><button id=b>go</button>
         <label for=x>Off</label><button id=x disabled>off</button>",
        "8",
    );
    // A text field: its label focuses it, and typing goes into it.
    assert_eq!(
        kinds(&click(&mut h, "f", 10.0, 10.0)),
        vec![ev("focus", "t")]
    );
    assert!(key(&mut h, "f", "q").consumed);
    h.blur("f");
    // A checkbox: toggled, and focused.
    let got = click(&mut h, "f", 10.0, 50.0);
    assert_eq!(kinds(&got), vec![ev("focus", "c"), ev("change", "c")]);
    let v = body(&got[1].payload);
    assert_eq!(v["checked"], true);
    h.blur("f");
    // A button: clicked, and focused.
    let k = kinds(&click(&mut h, "f", 10.0, 90.0));
    assert_eq!(k, vec![ev("focus", "b"), ev("click", "b")]);
    h.blur("f");
    // A disabled button: nothing, through its label or not.
    assert_eq!(click(&mut h, "f", 10.0, 130.0), vec![]);
    assert_eq!(click(&mut h, "f", 10.0, 150.0), vec![]);
    assert!(!h.is_focused("f"));
}

#[test]
fn on_a_detached_surface_focus_is_edetached_and_blur_does_nothing() {
    let mut h = host();
    doc_at(&mut h, "x", &[("d", "1")], "<input id=i>", "2");
    for t in [Some("i"), Some("nope"), None] {
        let mut c = vec![("a", "focus"), ("s", "x")];
        c.extend(t.map(|t| ("t", t)));
        let r = replies(&h.handle(&cmd(&c, "")));
        assert_eq!(r.len(), 1, "{t:?}");
        assert_eq!(
            body(&r[0].payload)["code"],
            "EDETACHED",
            "{t:?}: {:?}",
            r[0].control.to_string()
        );
    }
    let r = replies(&h.handle(&cmd(&[("a", "blur"), ("s", "x"), ("n", "1")], "")));
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].get("a"), r[0].get("re")), (Some("ok"), Some("blur")));
}

#[test]
fn a_detached_surface_shows_a_hand_only_over_a_hyperlink() {
    let doc = r#"<base href="https://example.com/"><style>*{margin:0;padding:0;border:0}
        a,button,div{display:block;width:200px;height:20px}</style>
        <button id=b style="cursor:pointer">button</button>
        <div id=d data-on=click style="cursor:pointer">tap</div>
        <a href="/in">a link</a><div style="cursor:pointer"></div>
        <a target=_blank href="/out">a hyperlink</a>"#;
    let shapes = |extra: &[(&str, &str)]| {
        let mut h = host();
        doc_at(&mut h, "x", extra, doc, "5");
        [10.0, 30.0, 50.0, 70.0, 90.0].map(|y| {
            h.pointer("x", PointerKind::Move, 15.0, y, Mods::default());
            h.cursor("x")
        })
    };
    // Attached, the document's cursor: a hand over each.
    assert_eq!(shapes(&[]), [Some("pointer"); 5]);
    // Detached, a hand only over the hyperlink: text over text, the
    // default pointer elsewhere (beside the button's centred label).
    assert_eq!(
        shapes(&[("d", "1")]),
        [
            Some("default"),
            Some("text"),
            Some("text"),
            Some("default"),
            Some("pointer")
        ]
    );
}

#[test]
fn what_the_user_typed_stays_after_detach() {
    let field = |value: &str| {
        format!(
            "<style>body{{margin:0}} input{{width:200px}}</style><input id=name value='{value}'>"
        )
    };
    let mut typed = host();
    doc_at(&mut typed, "f", &[], &field(""), "2");
    typed.handle(&cmd(
        &[("a", "focus"), ("s", "f"), ("t", "name"), ("q", "2")],
        "",
    ));
    type_text(&mut typed, "yz");
    typed.handle(&cmd(&[("a", "detach"), ("s", "f"), ("q", "2")], ""));
    render(&mut typed);
    let frame = |h: &Host| h.frame("f").unwrap().rgba.clone();
    let mut written = host();
    doc_at(&mut written, "f", &[("d", "1")], &field("yz"), "2");
    let mut empty = host();
    doc_at(&mut empty, "f", &[("d", "1")], &field(""), "2");
    assert_eq!(
        frame(&typed),
        frame(&written),
        "the field shows what was typed"
    );
    assert_ne!(frame(&typed), frame(&empty));
    // The document still has the program's value.
    assert_eq!(typed.inspect("f", "name").unwrap()["attrs"]["value"], "");
}

/// Places the form again, asking for presses or not (SPEC §5.2 `p`).
fn place_form_presses(h: &mut Host, presses: bool) {
    let mut pairs = vec![
        ("a", "place"),
        ("s", "f"),
        ("c", "30"),
        ("r", "5"),
        ("q", "2"),
    ];
    pairs.push(("p", if presses { "1" } else { "0" }));
    h.handle(&cmd(&pairs, ""));
    render(h);
}

#[test]
fn a_press_is_reported_wherever_it_lands_when_the_placement_asks() {
    let mut h = host();
    place_form(&mut h);
    // Not asked for: a press on text says nothing (SPEC §10.1).
    assert_eq!(kinds(&click(&mut h, "f", 10.0, 30.0)), vec![]);

    place_form_presses(&mut h, true);
    // Text: the id of the element it is in. Empty space: none.
    assert_eq!(
        kinds(&click(&mut h, "f", 10.0, 30.0)),
        vec![ev("press", "count")]
    );
    assert_eq!(
        kinds(&click(&mut h, "f", 250.0, 90.0)),
        vec![ev("press", "")]
    );
    // A button: the press first, then what it does (SPEC §9).
    assert_eq!(
        kinds(&click(&mut h, "f", 10.0, 65.0)),
        vec![ev("press", "go"), ev("focus", "go"), ev("click", "go")]
    );
    // Space activates the button: a click, but no press.
    let space = h.key(
        "f",
        &Key {
            name: KeyName::Space,
            names: Vec::new(),
            mods: Mods::default(),
        },
    );
    assert_eq!(kinds(&replies(&space.effects)), vec![ev("click", "go")]);
    assert_eq!(
        kinds(&click(&mut h, "f", 10.0, 30.0)),
        vec![ev("press", "count"), ev("blur", "")]
    );
    // A new document keeps the placement, and with it `p`.
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f"), ("q", "2")],
        "<p id=new style=margin:0>new</p>",
    ));
    render(&mut h);
    assert_eq!(
        kinds(&click(&mut h, "f", 10.0, 10.0)),
        vec![ev("press", "new")]
    );

    // Placing again with p=0 stops them.
    place_form_presses(&mut h, false);
    assert_eq!(kinds(&click(&mut h, "f", 10.0, 10.0)), vec![]);
    // Hiding leaves the flag with the surface, and a placement without p
    // leaves it as it was (SPEC §5.2).
    place_form_presses(&mut h, true);
    h.handle(&cmd(&[("a", "hide"), ("s", "f"), ("q", "2")], ""));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "f"),
            ("c", "30"),
            ("r", "5"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    assert_eq!(
        kinds(&click(&mut h, "f", 10.0, 10.0)),
        vec![ev("press", "new")]
    );
    // A detached surface reports nothing, whatever its placement asked.
    place_form_presses(&mut h, true);
    h.handle(&cmd(&[("a", "detach"), ("s", "f"), ("q", "2")], ""));
    assert_eq!(kinds(&click(&mut h, "f", 10.0, 10.0)), vec![]);
}

#[test]
fn a_press_comes_before_the_blur_it_causes_on_another_surface() {
    let mut h = host();
    place_form(&mut h);
    h.handle(&cmd(
        &[("a", "focus"), ("s", "f"), ("t", "name"), ("q", "2")],
        "",
    ));
    type_text(&mut h, "yz");
    doc_at(&mut h, "x", &[], "<p>text</p>", "2");
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "2"),
            ("p", "1"),
            ("q", "2"),
        ],
        "",
    ));
    let got = replies(&h.pointer("x", PointerKind::Down, 20.0, 25.0, Mods::default()));
    let order: Vec<(&str, &str)> = got
        .iter()
        .map(|c| (c.get("s").unwrap_or(""), c.get("e").unwrap_or("")))
        .collect();
    assert_eq!(order, vec![("x", "press"), ("f", "change"), ("f", "blur")]);
}

#[test]
fn a_press_with_alt_is_the_programs_and_gives_the_keyboard_back() {
    // SPEC §9.2: as a press on the cells. The surface with the keyboard
    // commits and gives it back; the surface pressed reports no `press`,
    // though its placement asked, nor anything else until the release.
    let mut h = host();
    place_form(&mut h);
    h.handle(&cmd(
        &[("a", "focus"), ("s", "f"), ("t", "name"), ("q", "2")],
        "",
    ));
    type_text(&mut h, "yz");
    doc_at(&mut h, "x", &[], "<p id=p data-on=click>text</p>", "2");
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "2"),
            ("p", "1"),
            ("q", "2"),
        ],
        "",
    ));
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    let pairs = |fx: &[Effect]| -> Vec<(String, String)> {
        replies(fx)
            .iter()
            .map(|c| {
                (
                    c.get("s").unwrap_or("").into(),
                    c.get("e").unwrap_or("").into(),
                )
            })
            .collect()
    };
    let got = pairs(&h.pointer("x", PointerKind::Down, 20.0, 25.0, alt));
    assert_eq!(
        got,
        vec![("f".into(), "change".into()), ("f".into(), "blur".into())]
    );
    assert!(!h.is_focused("f"));
    // Alt let go: the gesture is still the program's, to its release.
    assert_eq!(
        pairs(&h.pointer("x", PointerKind::Move, 22.0, 25.0, Mods::default())),
        vec![]
    );
    assert_eq!(
        pairs(&h.pointer("x", PointerKind::Up, 22.0, 25.0, Mods::default())),
        vec![]
    );
    // The next press without Alt is the surface's again.
    let got = pairs(&h.pointer("x", PointerKind::Down, 20.0, 25.0, Mods::default()));
    assert_eq!(got, vec![("x".into(), "press".into())]);
    let got = pairs(&h.pointer("x", PointerKind::Up, 20.0, 25.0, Mods::default()));
    assert_eq!(got, vec![("x".into(), "click".into())]);
}

/// A drag's events with their detail: `(e, t, detail)`.
fn drags(ev: &[Message]) -> Vec<(String, String, serde_json::Value)> {
    ev.iter()
        .filter(|c| c.get("a") == Some("ev"))
        .map(|c| {
            let mut d = body(&c.payload);
            // How far and how fast a drag or a gesture went (SPEC §9.11) are
            // the shared vectors' to check.
            if let Some(d) = d.as_object_mut() {
                d.remove("translation");
                d.remove("velocity");
                d.remove("origin");
            }
            (
                c.get("e").unwrap_or("").to_string(),
                c.get("t").unwrap_or("").to_string(),
                d,
            )
        })
        .collect()
}

/// A drag event; `mods` is the modifier bit set (SPEC §9), 0 for none.
fn drag(e: &str, t: &str, c: i32, r: i32, mods: u8) -> (String, String, serde_json::Value) {
    let mut d = serde_json::json!({ "c": c, "r": r });
    if mods != 0 {
        d["mods"] = mods.into();
    }
    (e.to_string(), t.to_string(), d)
}

/// A `dragend` that something other than the release ended (SPEC §9.1).
fn cut(mut d: (String, String, serde_json::Value)) -> (String, String, serde_json::Value) {
    d.2["cut"] = true.into();
    d
}

/// Two cells three columns wide in row 1 of a 2-row surface, and one in
/// row 0. The host's cells are 10×20 px.
const CELLS: &str = "<style>body{margin:0}i{position:absolute;width:30px;height:20px}</style>
    <i id=top data-on=drag style=left:0;top:0>T</i>
    <i id=a data-on=drag style=left:0;top:20px><b><span>A</span></b></i>
    <i id=b data-on='click drag' style=left:30px;top:20px>B</i>";

#[test]
fn a_drag_comes_after_its_press_and_before_the_blur_it_causes() {
    let mut h = host();
    place_form(&mut h);
    h.handle(&cmd(
        &[("a", "focus"), ("s", "f"), ("t", "name"), ("q", "2")],
        "",
    ));
    type_text(&mut h, "yz");
    doc_at(&mut h, "x", &[], CELLS, "2");
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "2"),
            ("p", "1"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    let got = replies(&h.pointer("x", PointerKind::Down, 15.0, 30.0, shift));
    let order: Vec<(&str, &str, &str)> = got
        .iter()
        .map(|c| {
            (
                c.get("s").unwrap_or(""),
                c.get("e").unwrap_or(""),
                c.get("t").unwrap_or(""),
            )
        })
        .collect();
    // The press, then the drag, then what the press causes (SPEC §9.1).
    assert_eq!(
        order,
        vec![
            ("x", "press", "a"),
            ("x", "dragstart", "a"),
            ("f", "change", ""),
            ("f", "blur", "")
        ]
        .into_iter()
        .map(|(s, e, t)| (s, e, if e == "change" { "name" } else { t }))
        .collect::<Vec<_>>()
    );
    assert_eq!(drags(&got[1..2]), vec![drag("dragstart", "a", 1, 1, 1)]);
}

#[test]
fn a_drag_has_no_target_outside_the_window_and_ends_when_the_pointer_is_lost() {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], CELLS));
    // The window shows row 1 only: `top`, in row 0, is laid out, not shown.
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "2"),
            ("y", "1"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    let m = Mods::default();
    let mut got = h.pointer("x", PointerKind::Down, 45.0, 30.0, m);
    got.extend(h.pointer("x", PointerKind::Move, 15.0, 10.0, m));
    got.extend(h.pointer("x", PointerKind::Move, 15.0, 30.0, m));
    // Held: far outside, then left of and above the surface.
    got.extend(h.pointer("x", PointerKind::Move, 512.0, 75.0, m));
    got.extend(h.pointer("x", PointerKind::Move, -5.0, -25.0, m));
    // The host lost the pointer: the drag ends where it last was.
    got.extend(h.pointer("x", PointerKind::Leave, 0.0, 0.0, m));
    got.extend(h.pointer("x", PointerKind::Up, 15.0, 30.0, m));
    assert_eq!(
        drags(&replies(&got)),
        vec![
            drag("dragstart", "b", 4, 1, 0),
            drag("drag", "", 1, 0, 0),
            drag("drag", "a", 1, 1, 0),
            drag("drag", "", 51, 3, 0),
            drag("drag", "", -1, -2, 0),
            cut(drag("dragend", "", -1, -2, 0)),
        ]
    );
}

#[test]
fn a_drag_selects_no_text_and_neither_does_user_select_none() {
    // Frames before and after a press and a drag across the text: a
    // selection would paint its highlight.
    let selects = |html: &str, cells: bool| {
        let mut h = host();
        h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], html));
        h.handle(&cmd(
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "30"),
                ("r", "8"),
                ("q", "2"),
            ],
            "",
        ));
        render(&mut h);
        let before = h.frame("x").unwrap().rgba.clone();
        let m = Mods::default();
        let mut got = h.pointer("x", PointerKind::Down, 5.0, 32.0, m);
        for (x, y) in [(60.0, 32.0), (200.0, 50.0), (120.0, 75.0)] {
            got.extend(h.pointer("x", PointerKind::Move, x, y, m));
        }
        render(&mut h);
        let changed = h.frame("x").unwrap().rgba != before;
        got.extend(h.pointer("x", PointerKind::Up, 120.0, 75.0, m));
        assert_eq!(!drags(&replies(&got)).is_empty(), cells, "{html}");
        changed
    };
    assert!(selects(PROSE, false), "plain prose is selected");
    let none = PROSE
        .replace(
            "<p>The first",
            "<div style=user-select:none><p><b>The first",
        )
        .replace(
            "third, below the rest.</p>",
            "third, below the rest.</b></p></div>",
        );
    assert!(
        !selects(&none, false),
        "user-select: none, three levels up, selects nothing"
    );
    let opted = PROSE
        .replace("<p>The first", "<div id=d data-on=drag><p><b>The first")
        .replace(
            "third, below the rest.</p>",
            "third, below the rest.</b></p></div>",
        );
    assert!(
        !selects(&opted, true),
        "an element that opts in to drags selects nothing"
    );
}

/// The capabilities name the implementation and its version (SPEC §4, §15):
/// a program sends var deltas only from the version that lays a var
/// delta out like a fresh document (0.0.2), and `a=delta` only from the
/// version that took the name (0.0.3). From 0.4.0, the first under gov P-5
/// rule 6, the version's MAJOR.MINOR is the hotty version the host speaks
/// (conformance.rs, `the_version_is_the_specs`), so every version since is
/// above both.
#[test]
fn the_capabilities_name_the_host_and_its_version() {
    let mut h = host();
    let r = replies(&h.handle(&cmd(&[("a", "q"), ("v", "0.11")], "")));
    let caps = body(&r[0].payload);
    assert_eq!(caps["host"], "hotty-blitz");
    assert_eq!(caps["version"], env!("CARGO_PKG_VERSION"));
    let v: Vec<u32> = env!("CARGO_PKG_VERSION")
        .split('.')
        .map(|n| n.parse().unwrap())
        .collect();
    assert!(v >= vec![0, 0, 3], "a=patch became a=delta in 0.0.3");
}

/// The capabilities list `passthrough` only when the terminal hands the
/// pointer through (SPEC §4, §9.3), and the surface says where it takes it.
#[test]
fn passthrough_is_the_terminals_to_announce_and_pointer_events_decide_where() {
    let mut h = host();
    let caps = |h: &mut Host| {
        let r = replies(&h.handle(&cmd(&[("a", "q"), ("v", "0.11")], "")));
        body(&r[0].payload)
    };
    let listed = |h: &mut Host| {
        let c = caps(h);
        c["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "passthrough")
    };
    assert!(!listed(&mut h));
    h.set_passthrough(true);
    assert!(listed(&mut h));
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<style>html{pointer-events:none}body{margin:0}b{position:absolute;left:0;top:0;width:10px;height:20px;pointer-events:auto}</style><b></b>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "5"),
            ("r", "1"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut h);
    assert!(
        h.takes_pointer("x", 5.0, 10.0),
        "the box with pointer-events: auto takes it"
    );
    assert!(
        !h.takes_pointer("x", 30.0, 10.0),
        "the rest lets it through"
    );
    assert!(
        !h.takes_pointer("nope", 5.0, 10.0),
        "no such surface takes nothing"
    );
}

/// A custom property that changes a containing block's height and its
/// transform must leave its stretched absolute child painted as a fresh
/// document paints it, here at a fractional scale (15x33 px cells, 1.604).
/// The child's size changes with no style damage of its own; Blitz kept its
/// old overflow, paint culled it by that, and nothing of it was painted
/// (mods/blitz/overflow-after-relayout.md).
#[test]
fn a_var_delta_lays_out_like_a_fresh_document() {
    let html = |h: u32| {
        format!(
            "<html id=root style='--h:{h}'><style>html,body{{margin:0;background:transparent}}
        .ring{{position:absolute;left:0;top:0;width:300px;height:calc(var(--h)*20px);transform:translateY(calc((1 - var(--h))*20px))}}
        .line{{position:absolute;left:4px;right:4px;top:9px;bottom:9px;border:2px solid #f00}}</style>
        <div class=ring><div class=line></div></div></html>"
        )
    };
    let painted = |h: &Host| {
        h.frame("x")
            .unwrap()
            .rgba
            .chunks(4)
            .filter(|p| p[3] > 0)
            .count()
    };
    let host = || {
        Host::new(Config {
            metrics: Metrics {
                cell_w: 15,
                cell_h: 33,
                scale: 1.604167,
            },
            ..Config::default()
        })
    };
    let mut inc = host();
    inc.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], &html(5)));
    inc.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "1"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut inc);
    inc.handle(&delta_cmd(
        &[("s", "x"), ("q", "2")],
        "var",
        Some("root"),
        Some("h"),
        "6",
    ));
    render(&mut inc);
    let mut fresh = host();
    fresh.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], &html(6)));
    fresh.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "1"),
            ("q", "2"),
        ],
        "",
    ));
    render(&mut fresh);
    assert!(painted(&fresh) > 0, "the fresh document paints the line");
    assert_eq!(painted(&inc), painted(&fresh));
}

/// An animated GIF, `size`×`size`, one solid colour per frame, each shown
/// `ms` milliseconds; it plays `repeat` more times after the first, or
/// forever. The tests give frames seconds ([`S`]): `render_dirty` plays them
/// to the clock, and only `Host::animate` with a deadline may move them on.
fn gif(size: u32, colours: &[[u8; 3]], ms: u32, repeat: Option<u16>) -> Vec<u8> {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut out = Vec::new();
    {
        let mut enc = GifEncoder::new(&mut out);
        enc.set_repeat(match repeat {
            None => Repeat::Infinite,
            Some(n) => Repeat::Finite(n),
        })
        .unwrap();
        let frames = colours.iter().map(|&[r, g, b]| {
            let img = image::RgbaImage::from_pixel(size, size, image::Rgba([r, g, b, 255]));
            image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(ms, 1))
        });
        enc.encode_frames(frames).unwrap();
    }
    out
}

const GREEN: [u8; 3] = [0, 255, 0];
/// A frame's delay in the tests, in milliseconds.
const S: u32 = 5000;

fn res(h: &mut Host, id: &str, mime: &str, bytes: Vec<u8>) {
    let r = replies(
        &h.handle(&Message::new(
            [("a", "res"), ("id", id), ("type", mime), ("n", "1")]
                .into_iter()
                .collect(),
            bytes,
        )),
    );
    assert_eq!(r[0].get("a"), Some("ok"));
}

/// `img` at the top left of an 80x10 surface (800x200 px, large enough
/// that a small change repaints only part of it), text below.
fn place_image(h: &mut Host, img: &str) {
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        &format!(
            "<body style='margin:0;background:#000;color:#fff'>{img}<p>a caption under it</p></body>"
        ),
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "80"),
            ("r", "10"),
            ("q", "2"),
        ],
        "",
    ));
}

const IMG: &str = "<img src='cid:g' style='display:block;width:20px;height:20px'>";

/// The frame `h` shows next, rendered: its damage.
fn next_frame(h: &mut Host) -> hotty_blitz::Damage {
    let due = h.next_frame().expect("the animation plays");
    h.animate(due);
    let frames = render(h);
    assert_eq!(frames.len(), 1, "one frame for the one surface");
    frames[0].3.clone()
}

#[test]
fn an_animated_gif_plays_its_frames_on_their_delays_and_loops() {
    let mut h = host();
    res(
        &mut h,
        "g",
        "image/gif",
        gif(20, &[RED, GREEN, BLUE], S, None),
    );
    let before = std::time::Instant::now();
    place_image(&mut h, IMG);
    assert_eq!(render(&mut h)[0].3, hotty_blitz::Damage::Full);
    assert_eq!(pixel(&h, "x", 10, 10), RED, "the first frame shows at once");
    let due = h.next_frame().expect("the animation plays");
    let wait = due - before;
    assert!(
        wait >= std::time::Duration::from_secs(5) && wait < std::time::Duration::from_secs(6),
        "the next frame is due a frame's delay after it started: {wait:?}"
    );
    // Nothing is due before then.
    h.animate(due - std::time::Duration::from_millis(1));
    assert!(render(&mut h).is_empty());
    // Each frame repaints the image's box only.
    for colour in [GREEN, BLUE, RED, GREEN] {
        match next_frame(&mut h) {
            hotty_blitz::Damage::Rects(rs) => {
                assert!(
                    rs.iter().all(|r| r.y + r.h <= 40 && r.x + r.w <= 64),
                    "{rs:?}"
                )
            }
            d => panic!("a frame of the image repaints part of the surface: {d:?}"),
        }
        assert_eq!(pixel(&h, "x", 10, 10), colour);
    }
}

#[test]
fn an_animated_frame_paints_as_a_full_paint_would() {
    let mut h = host();
    res(
        &mut h,
        "g",
        "image/gif",
        gif(20, &[RED, GREEN, BLUE], S, None),
    );
    place_image(
        &mut h,
        &format!("<div style='padding:3px;border:1px solid #fff'>{IMG}</div>"),
    );
    render(&mut h);
    for _ in 0..2 {
        assert!(matches!(next_frame(&mut h), hotty_blitz::Damage::Rects(_)));
        let partial = h.frame("x").unwrap().rgba.clone();
        h.repaint();
        render(&mut h);
        assert!(
            partial == h.frame("x").unwrap().rgba,
            "a partial paint differs from a full one"
        );
    }
}

#[test]
fn still_images_ask_for_no_timer() {
    let mut h = host();
    res(&mut h, "g", "image/gif", gif(20, &[RED], S, None));
    place_image(&mut h, IMG);
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), RED);
    assert_eq!(h.next_frame(), None);
    assert!(!h.has_dirty());
}

#[test]
fn an_image_out_of_the_window_or_not_placed_asks_for_no_timer() {
    let mut h = host();
    res(&mut h, "g", "image/gif", gif(20, &[RED, GREEN], S, None));
    // The image is on the surface's third row; the window shows two.
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        &format!("<body style='margin:0'><div style='height:40px'></div>{IMG}</body>"),
    ));
    assert_eq!(h.next_frame(), None, "not placed");
    let place = |h: &mut Host, extra: &[(&str, &str)]| {
        let mut pairs = vec![
            ("a", "place"),
            ("s", "x"),
            ("c", "30"),
            ("r", "4"),
            ("q", "2"),
        ];
        pairs.extend_from_slice(extra);
        h.handle(&cmd(&pairs, ""));
        render(h);
    };
    place(&mut h, &[("h", "2")]);
    assert_eq!(h.next_frame(), None, "out of the window");
    place(&mut h, &[]);
    assert!(h.next_frame().is_some(), "in the window");
    h.handle(&cmd(&[("a", "hide"), ("s", "x"), ("q", "2")], ""));
    assert_eq!(h.next_frame(), None, "hidden");
}

#[test]
fn a_gif_that_loops_a_number_of_times_stops_on_its_last_frame() {
    let mut h = host();
    // Played once, and once more.
    res(&mut h, "g", "image/gif", gif(20, &[RED, GREEN], S, Some(1)));
    place_image(&mut h, IMG);
    render(&mut h);
    for colour in [GREEN, RED, GREEN] {
        next_frame(&mut h);
        assert_eq!(pixel(&h, "x", 10, 10), colour);
    }
    assert_eq!(h.next_frame(), None, "the second play ended");
    assert_eq!(pixel(&h, "x", 10, 10), GREEN);
}

#[test]
fn a_frame_of_no_delay_shows_for_a_tenth_of_a_second() {
    let mut h = host();
    res(&mut h, "g", "image/gif", gif(20, &[RED, GREEN], 0, None));
    let before = std::time::Instant::now();
    place_image(&mut h, IMG);
    render(&mut h);
    let wait = h.next_frame().unwrap() - before;
    assert!(wait >= std::time::Duration::from_millis(100), "{wait:?}");
}

#[test]
fn backgrounds_data_urls_and_apngs_play_too() {
    use base64::Engine as _;
    // An APNG of two frames, half as long as the GIFs', forever.
    let mut apng = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut apng, 20, 20);
        enc.set_color(png::ColorType::Rgba);
        enc.set_animated(2, 0).unwrap();
        enc.set_frame_delay(S as u16 / 2, 1000).unwrap();
        let mut w = enc.write_header().unwrap();
        for [r, g, b] in [BLUE, GREEN] {
            w.write_image_data(&[r, g, b, 255].repeat(400)).unwrap();
        }
    }
    let data = base64::engine::general_purpose::STANDARD.encode(gif(20, &[GREEN, RED], S, None));
    let mut h = host();
    res(&mut h, "g", "image/gif", gif(20, &[RED, BLUE], S, None));
    res(&mut h, "p", "image/png", apng);
    place_image(
        &mut h,
        &format!(
            "<div style='display:flex'>
             <div style='width:20px;height:20px;background-image:url(cid:g)'></div>
             <img src='data:image/gif;base64,{data}' style='width:20px;height:20px'>
             <img src='cid:p' style='width:20px;height:20px'></div>"
        ),
    );
    render(&mut h);
    // Each plays on its own beat (the background started when styling
    // loaded it): what each showed, frame after frame.
    let mut seen: [Vec<[u8; 3]>; 3] = Default::default();
    for step in 0..8 {
        if step > 0 {
            next_frame(&mut h);
        }
        for (i, x) in [10, 30, 50].into_iter().enumerate() {
            let c = pixel(&h, "x", x, 10);
            if seen[i].last() != Some(&c) {
                seen[i].push(c);
            }
        }
    }
    assert_eq!(seen[0][..3], [RED, BLUE, RED], "the background");
    assert_eq!(seen[1][..3], [GREEN, RED, GREEN], "the data: URL");
    assert_eq!(seen[2][..5], [BLUE, GREEN, BLUE, GREEN, BLUE], "the APNG");
}

#[test]
fn a_delta_that_adds_an_animated_image_plays_it() {
    let mut h = host();
    res(&mut h, "g", "image/gif", gif(20, &[RED, GREEN], S, None));
    place_image(&mut h, "<div id=box></div>");
    render(&mut h);
    assert_eq!(h.next_frame(), None);
    h.handle(&delta_cmd(
        &[("s", "x"), ("q", "2")],
        "inner",
        Some("box"),
        None,
        IMG,
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), RED);
    next_frame(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), GREEN);
    // Removed, it stops asking for time.
    h.handle(&delta_cmd(
        &[("s", "x"), ("q", "2")],
        "inner",
        Some("box"),
        None,
        "",
    ));
    render(&mut h);
    assert_eq!(h.next_frame(), None);
}

/// The `fit` events a frame drawn now tells the program (SPEC §5.2), as
/// `(surface, rows)`.
fn fits(h: &mut Host) -> Vec<(String, u64)> {
    render(h);
    replies(&h.take_events())
        .iter()
        .map(|c| {
            assert_eq!(
                (c.get("a"), c.get("e"), c.get("t")),
                (Some("ev"), Some("fit"), None)
            );
            (
                c.get("s").unwrap().to_string(),
                body(&c.payload)["r"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// A document `n` cells tall, by `--n`, placed with `f=1` (`extra` added).
fn fit_doc(h: &mut Host, n: u32, extra: &[(&str, &str)]) {
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        &format!("<div id=d style='height: calc(var(--n, {n}) * var(--hotty-cell-h))'></div>"),
    ));
    let mut pairs = vec![
        ("a", "place"),
        ("s", "x"),
        ("c", "20"),
        ("f", "1"),
        ("q", "2"),
    ];
    pairs.extend_from_slice(extra);
    h.handle(&cmd(&pairs, ""));
}

fn set_n(h: &mut Host, n: &str) {
    h.handle(&delta_cmd(
        &[("s", "x"), ("q", "2")],
        "var",
        Some("d"),
        Some("n"),
        n,
    ));
}

/// The rows `r=auto` chooses for a document 30 columns wide.
fn auto_rows(h: &mut Host, html: &str) -> u16 {
    h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], html));
    let fx = h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("q", "2")],
        "",
    ));
    fx.iter()
        .find_map(|e| match e {
            Effect::Place { rows, .. } => Some(*rows),
            _ => None,
        })
        .unwrap()
}

/// `r=auto` measures the content, not the root's box: a root the viewport
/// sizes (`html, body { height: 100% }`, a common reset) is as tall as its
/// content, overflowing or short, as in a browser laid out one pixel tall.
#[test]
fn auto_rows_count_the_content_of_a_root_the_viewport_sizes() {
    let pinned = "<style>html, body { margin: 0; height: 100% }</style>";
    let mut h = host();
    // 60 paragraphs of 40 px: 120 rows, far past the 24 a viewport has.
    let tall = format!(
        "{pinned}{}",
        "<p style='margin: 0; height: 40px'>p</p>".repeat(60)
    );
    assert_eq!(auto_rows(&mut h, &tall), 120);
    let short = format!("{pinned}<p style='margin: 0; height: 30px'>p</p>");
    assert_eq!(auto_rows(&mut h, &short), 2);
    // Content an inner box clips is not the document's.
    let clipped = format!(
        "{pinned}<div style='height: 60px; overflow: hidden'>{}</div>",
        "<p style='margin: 0; height: 40px'>p</p>".repeat(60)
    );
    assert_eq!(auto_rows(&mut h, &clipped), 3);
}

/// `fit` hears content that overflows a root the viewport sizes.
#[test]
fn fit_hears_content_that_overflows_a_root_the_viewport_sizes() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<style>html, body { margin: 0; height: 100% }</style>\
         <div id=d style='height: calc(var(--n, 2) * var(--hotty-cell-h))'></div>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("f", "1"),
            ("q", "2"),
        ],
        "",
    ));
    assert_eq!(fits(&mut h), vec![], "r=auto chose the rows it needs");
    set_n(&mut h, "9");
    assert_eq!(fits(&mut h), vec![("x".to_string(), 9)]);
}

#[test]
fn fit_is_heard_once_per_frame_with_the_rows_drawn() {
    let mut h = host();
    fit_doc(&mut h, 2, &[]);
    assert_eq!(fits(&mut h), vec![], "r=auto chose the rows it needs");
    // Three deltas before the next frame: one fit, for the last.
    for n in ["5", "7", "3"] {
        set_n(&mut h, n);
    }
    assert_eq!(fits(&mut h), vec![("x".to_string(), 3)]);
    assert_eq!(fits(&mut h), vec![], "nothing changed");
    // Back to what the program last heard of in between: still heard,
    // since it heard 3.
    set_n(&mut h, "2");
    assert_eq!(fits(&mut h), vec![("x".to_string(), 2)]);
}

#[test]
fn fit_follows_a_new_cell_size_and_a_new_document() {
    let mut h = host();
    // 40 px of content: 2 rows of 20 px.
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<div style='height: 40px'></div>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("f", "1"),
            ("q", "2"),
        ],
        "",
    ));
    assert_eq!(fits(&mut h), vec![]);
    // Rows half as tall: the same pixels need twice the rows.
    let mut c = h.config().clone();
    c.metrics.cell_h = 10;
    h.set_config(c);
    assert_eq!(fits(&mut h), vec![("x".to_string(), 4)]);
    // A new document keeps the placement, f=1 included.
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<div style='height: 60px'></div>",
    ));
    assert_eq!(fits(&mut h), vec![("x".to_string(), 6)]);
}

/// A cell of `w`×`h` device pixels at `scale`.
fn cells(w: u32, h: u32, scale: f32) -> Metrics {
    Metrics {
        cell_w: w,
        cell_h: h,
        scale,
    }
}

/// Ask for the capabilities, so the host tells what changes from then on.
fn ask(h: &mut Host) {
    h.handle(&cmd(&[("a", "q"), ("n", "1"), ("v", "0.11")], ""));
}

/// The `caps` events the host owes after rendering, as their bodies.
fn changes(h: &mut Host) -> Vec<serde_json::Value> {
    render(h);
    replies(&h.take_events())
        .iter()
        .filter(|c| c.get("e") == Some("caps"))
        .map(|c| {
            assert_eq!((c.get("a"), c.get("t")), (Some("ev"), None));
            body(&c.payload)
        })
        .collect()
}

#[test]
fn caps_follow_a_cell_in_css_pixels_and_not_a_zoom_that_keeps_it() {
    // SPEC §4: a new font changes a cell's size in CSS pixels, and the
    // program hears the new `cellcss`; a zoom or another display changes
    // the scale with the cells, and nothing, unless rounding the cell to
    // whole device pixels moves its size in CSS pixels.
    let mut h = host();
    let mut c = h.config().clone();
    c.font_size = Some(16.0);
    h.set_config(c);
    doc_at(&mut h, "x", &[], "<p>x</p>", "2");
    ask(&mut h);
    assert!(changes(&mut h).is_empty());

    // Zoom x1.2: 12x24 device px at scale 1.2 is the same 10x20 CSS cell.
    let mut c = h.config().clone();
    c.metrics = cells(12, 24, 1.2);
    h.set_config(c);
    assert!(changes(&mut h).is_empty(), "a zoom");
    // Another display, rounded: 11x23 at 1.1 is 10x20.909, and the
    // program hears it, with the scale along.
    let mut c = h.config().clone();
    c.metrics = cells(11, 23, 1.1);
    h.set_config(c);
    assert_eq!(
        changes(&mut h),
        vec![serde_json::json!({"cellcss": {"w": 10.0, "h": 20.909}, "scale": 1.1})]
    );

    // A bigger font: 13x26 CSS px a cell, back at scale 1.
    let mut c = h.config().clone();
    c.metrics = cells(13, 26, 1.0);
    c.font_size = Some(18.0);
    h.set_config(c);
    assert_eq!(
        changes(&mut h),
        vec![serde_json::json!({"cellcss": {"w": 13.0, "h": 26.0}, "scale": 1.0})]
    );
    assert!(changes(&mut h).is_empty(), "heard once");
}

#[test]
fn caps_follow_a_cell_when_the_font_comes_from_it() {
    // With no font size, the font is the cell's: a new cell is a new font.
    let mut h = host();
    assert_eq!(h.config().font_size, None);
    doc_at(&mut h, "x", &[], "<p>x</p>", "2");
    ask(&mut h);
    let mut c = h.config().clone();
    c.metrics.cell_h = 24;
    h.set_config(c);
    assert_eq!(
        changes(&mut h),
        vec![serde_json::json!({"cellcss": {"w": 10.0, "h": 24.0}})]
    );
    // At a fractional scale, to a thousandth of a CSS pixel: 45 / 1.4 is
    // 32.142857..., and f32 adds its own digits.
    let mut c = h.config().clone();
    c.metrics = cells(21, 45, 1.4);
    h.set_config(c);
    assert_eq!(
        changes(&mut h),
        vec![serde_json::json!({"cellcss": {"w": 15.0, "h": 32.143}, "scale": 1.4})]
    );
}

#[test]
fn fit_starts_from_the_placement_rows_and_needs_f_1() {
    // r=1 for a document 2 rows tall, with no reply (q=2): the program is
    // taken to have heard 1.
    let mut h = host();
    fit_doc(&mut h, 2, &[("r", "1")]);
    assert_eq!(fits(&mut h), vec![("x".to_string(), 2)]);
    // f=0 turns it off, and f=1 is not needed again to keep it on.
    let place = |h: &mut Host, f: Option<&str>| {
        let mut pairs = vec![
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "1"),
            ("q", "2"),
        ];
        pairs.extend(f.map(|f| ("f", f)));
        h.handle(&cmd(&pairs, ""));
    };
    let mut h = host();
    fit_doc(&mut h, 2, &[("r", "1")]);
    place(&mut h, None);
    assert_eq!(
        fits(&mut h),
        vec![("x".to_string(), 2)],
        "absent leaves it on"
    );
    place(&mut h, Some("0"));
    assert_eq!(fits(&mut h), vec![]);
    // Another value leaves it as it is: here still off.
    place(&mut h, Some("2"));
    assert_eq!(fits(&mut h), vec![]);
}

/// A root as tall as the viewport (`min-height: 100vh`) fits the rows it is
/// placed at, at a scale where those rows are a fraction of a CSS pixel:
/// layout rounds to whole pixels, which is not a row more. Content a pixel
/// past a row still needs the next one.
#[test]
fn fit_takes_a_root_the_viewport_sizes_at_a_fractional_scale_as_placed() {
    for (scale, cell_h, rows) in [(1.6, 29, 7), (1.6, 26, 3), (1.25, 21, 13), (2.0, 17, 3)] {
        let mut h = Host::new(Config {
            metrics: Metrics {
                cell_w: 10,
                cell_h,
                scale,
            },
            ..Config::default()
        });
        let at = format!("scale {scale}, cells {cell_h} px, {rows} rows");
        h.handle(&cmd(
            &[("a", "doc"), ("s", "x"), ("q", "2")],
            "<style>html, body { margin: 0 } body { min-height: 100vh }</style>\
             <div id=d style='height: calc(var(--n, 1) * var(--hotty-cell-h))'></div>",
        ));
        let r = rows.to_string();
        h.handle(&cmd(
            &[
                ("a", "place"),
                ("s", "x"),
                ("c", "20"),
                ("r", &r),
                ("f", "1"),
                ("q", "2"),
            ],
            "",
        ));
        assert_eq!(fits(&mut h), vec![], "{at}");
        h.handle(&delta_cmd(
            &[("s", "x"), ("q", "2")],
            "attr",
            Some("d"),
            Some("style"),
            &format!("height: calc({rows} * var(--hotty-cell-h) + 1px)"),
        ));
        assert_eq!(
            fits(&mut h),
            vec![("x".to_string(), rows as u64 + 1)],
            "{at}"
        );
    }
}

#[test]
fn a_detached_or_hidden_surface_hears_no_fit() {
    let mut h = host();
    fit_doc(&mut h, 2, &[]);
    render(&mut h);
    h.handle(&cmd(&[("a", "detach"), ("s", "x"), ("q", "2")], ""));
    set_n(&mut h, "4");
    assert_eq!(fits(&mut h), vec![], "detached");
    // The program last heard 2: a document of its own again (no d=1)
    // tells it how its rows differ from that.
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x"), ("q", "2")],
        "<div id=d style='height: calc(3 * var(--hotty-cell-h))'></div>",
    ));
    assert_eq!(fits(&mut h), vec![("x".to_string(), 3)]);
    let mut h = host();
    fit_doc(&mut h, 2, &[]);
    render(&mut h);
    set_n(&mut h, "4");
    h.handle(&cmd(&[("a", "hide"), ("s", "x"), ("q", "2")], ""));
    assert_eq!(fits(&mut h), vec![], "hidden: no placement");
}

/// The `hover` events among the effects (SPEC §9.4), as (surface, t, detail).
fn hovers(fx: &[Effect]) -> Vec<(String, String, serde_json::Value)> {
    replies(fx)
        .iter()
        .filter(|c| c.get("e") == Some("hover"))
        .map(|c| {
            (
                c.get("s").unwrap_or("").to_string(),
                c.get("t").unwrap_or("").to_string(),
                body(&c.payload),
            )
        })
        .collect()
}

fn over(s: &str, t: &str, c: i32, r: i32) -> (String, String, serde_json::Value) {
    (s.into(), t.into(), serde_json::json!({ "c": c, "r": r }))
}

fn out(s: &str) -> (String, String, serde_json::Value) {
    (s.into(), String::new(), serde_json::json!({ "out": true }))
}

/// Three one-row elements, `a` (a text field), `b` and `c`, under a
/// placement that asks for hover. Cells are 10 x 20 px.
fn place_hover(h: &mut Host) {
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<style>body{margin:0}div,input{display:block;box-sizing:border-box;margin:0;border:0;\
         padding:0;width:100%;height:20px}</style><input id=a><div id=b></div><div id=c></div>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "10"),
            ("r", "3"),
            ("v", "1"),
        ],
        "",
    ));
    render(h);
}

#[test]
fn hover_is_the_pointers_not_the_keyboards() {
    let mut h = host();
    place_hover(&mut h);
    let m = Mods::default();
    assert_eq!(
        hovers(&h.pointer("x", PointerKind::Move, 15.0, 10.0, m)),
        [over("x", "a", 1, 0)]
    );
    // A click on the field takes the keyboard: the press sends no hover,
    // and neither does its release, where the pointer is what it was.
    assert!(hovers(&h.pointer("x", PointerKind::Down, 15.0, 10.0, m)).is_empty());
    assert!(hovers(&h.pointer("x", PointerKind::Up, 15.0, 10.0, m)).is_empty());
    assert!(h.is_focused("x"));
    assert_eq!(
        hovers(&h.pointer("x", PointerKind::Move, 15.0, 30.0, m)),
        [over("x", "b", 1, 1)]
    );
    // The program taking the keyboard back changes nothing.
    assert!(hovers(&h.handle(&cmd(&[("a", "blur"), ("s", "x")], ""))).is_empty());
    assert!(hovers(&h.pointer("x", PointerKind::Move, 25.0, 30.0, m)).is_empty());
}

#[test]
fn a_new_document_keeps_hover_and_what_the_program_heard() {
    let mut h = host();
    place_hover(&mut h);
    let m = Mods::default();
    h.pointer("x", PointerKind::Move, 15.0, 30.0, m);
    // The same id under the pointer in the new document is not news...
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<style>body{margin:0}div{height:20px}</style><div id=z></div><div id=b></div>",
    ));
    render(&mut h);
    assert!(hovers(&h.pointer("x", PointerKind::Move, 16.0, 30.0, m)).is_empty());
    // ...and another one is.
    assert_eq!(
        hovers(&h.pointer("x", PointerKind::Move, 16.0, 10.0, m)),
        [over("x", "z", 1, 0)]
    );
}

#[test]
fn a_detached_surface_sends_no_hover_and_hears_the_difference_once_it_is_the_programs() {
    let mut h = host();
    place_hover(&mut h);
    let m = Mods::default();
    h.pointer("x", PointerKind::Move, 15.0, 30.0, m);
    h.handle(&cmd(&[("a", "detach"), ("s", "x"), ("n", "1")], ""));
    assert!(hovers(&h.pointer("x", PointerKind::Move, 15.0, 50.0, m)).is_empty());
    assert!(hovers(&h.pointer("x", PointerKind::Leave, 0.0, 0.0, m)).is_empty());
    // A document without d=1 makes it the program's again: it last heard b.
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<style>body{margin:0}div{height:20px}</style><div id=a></div><div id=b></div>",
    ));
    render(&mut h);
    assert!(hovers(&h.pointer("x", PointerKind::Move, 15.0, 30.0, m)).is_empty());
    assert_eq!(
        hovers(&h.pointer("x", PointerKind::Move, 15.0, 10.0, m)),
        [over("x", "a", 1, 0)]
    );
}

#[test]
fn losing_the_pointer_during_a_drag_ends_it_and_then_leaves() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<style>body{margin:0}div{height:20px}</style><div id=a data-on=drag></div><div id=b></div>",
    ));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "10"),
            ("r", "2"),
            ("v", "1"),
        ],
        "",
    ));
    render(&mut h);
    let m = Mods::default();
    assert_eq!(
        hovers(&h.pointer("x", PointerKind::Move, 15.0, 10.0, m)),
        [over("x", "a", 1, 0)]
    );
    h.pointer("x", PointerKind::Down, 15.0, 10.0, m);
    let fx = h.pointer("x", PointerKind::Leave, 0.0, 0.0, m);
    let kinds: Vec<_> = replies(&fx)
        .iter()
        .map(|c| c.get("e").unwrap_or("").to_string())
        .collect();
    assert_eq!(kinds, ["dragend", "hover"]);
    assert_eq!(hovers(&fx), [out("x")]);
}

#[test]
fn hover_is_listed_in_the_capabilities() {
    let mut h = host();
    let r = replies(&h.handle(&cmd(&[("a", "q"), ("v", "0.11")], "")));
    let caps = body(&r[0].payload);
    assert!(
        caps["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "hover")
    );
}

/// A text field's caret blinks, off and on every 600 ms, each time
/// repainting the field only, and stays on about ten seconds after it last
/// moved. A key shows it at once and starts the blink again; without the
/// keyboard it does not blink.
#[test]
fn a_text_fields_caret_blinks_then_stays_on() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<style>body{margin:0} input{display:block;margin:0;padding:0;border:0;width:200px;height:20px}</style>
         <input id=name value=x><p>Below the field, a paragraph that is painted once.</p>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "80"), ("r", "20")],
        "",
    ));
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "name")], ""));
    render(&mut h);
    let on = h.frame("f").unwrap().rgba.clone();
    let mut shown = true;
    for phase in 1..=16 {
        let due = h.next_frame().expect("the caret blinks");
        h.animate(due);
        let frames = render(&mut h);
        assert_eq!(frames.len(), 1, "phase {phase}");
        match &frames[0].3 {
            hotty_blitz::Damage::Rects(rs) => assert!(
                rs.iter().all(|r| r.y + r.h <= 30 && r.x + r.w <= 210),
                "phase {phase}: {rs:?}"
            ),
            d => panic!("phase {phase}: a blink repaints the field only: {d:?}"),
        }
        shown = !shown;
        assert_eq!(h.frame("f").unwrap().rgba == on, shown, "phase {phase}");
    }
    assert!(shown);
    assert_eq!(h.next_frame(), None, "the caret stays on");

    let before = std::time::Instant::now();
    type_text(&mut h, "y");
    render(&mut h);
    let typed = h.frame("f").unwrap().rgba.clone();
    let due = h.next_frame().expect("a key starts the blink again");
    assert!(due >= before + std::time::Duration::from_millis(600));
    h.animate(due);
    render(&mut h);
    assert_ne!(h.frame("f").unwrap().rgba, typed, "off");
    // A key while it is off shows it at once. The caret is at the end,
    // where it started (SPEC §10.2) and typing left it.
    let out = h.key(
        "f",
        &Key {
            name: KeyName::Left,
            names: Vec::new(),
            mods: Mods::default(),
        },
    );
    assert!(out.consumed);
    h.key(
        "f",
        &Key {
            name: KeyName::Right,
            names: Vec::new(),
            mods: Mods::default(),
        },
    );
    render(&mut h);
    assert_eq!(h.frame("f").unwrap().rgba, typed, "on again, where it was");

    h.blur("f");
    render(&mut h);
    assert_eq!(h.next_frame(), None, "no keyboard, no blink");
}

/// A password field shows a bullet for each character of its value, and
/// the program hears the value: as it is typed, edited, changed and
/// submitted. A new
/// `type` shows it. (Its value is not copied or cut, as in a browser: here
/// Ctrl and Cmd keys are the program's anyway.)
#[test]
fn a_password_field_shows_bullets_and_reports_its_value() {
    let field = |ty: &str, value: &str| {
        let mut h = host();
        doc_at(
            &mut h,
            "f",
            &[],
            &format!(
                "<style>body{{margin:0}}</style><form id=login><input id=pw name=pw data-on=input type={ty} value='{value}'></form>"
            ),
            "2",
        );
        h
    };
    let frame = |h: &Host| h.frame("f").unwrap().rgba.clone();
    let mut h = field("password", "abc");
    assert_eq!(frame(&h), frame(&field("text", "\u{2022}\u{2022}\u{2022}")));
    assert_ne!(frame(&h), frame(&field("text", "abc")));

    let values = |fx: &[Effect]| -> Vec<String> {
        replies(fx)
            .iter()
            .filter(|c| c.get("e") == Some("input"))
            .map(|c| {
                let v = body(&c.payload);
                v["value"].as_str().unwrap().to_string()
            })
            .collect()
    };
    let press = |h: &mut Host, name: KeyName, mods: Mods| {
        let out = h.key("f", &Key::new(name, mods));
        assert!(out.consumed);
        out.effects
    };
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "pw")], ""));
    press(&mut h, KeyName::End, Mods::default());
    let mut heard = Vec::new();
    for c in ["x", "y"] {
        heard.extend(values(&press(
            &mut h,
            KeyName::Char(c.into()),
            Mods::default(),
        )));
    }
    heard.extend(values(&press(&mut h, KeyName::Backspace, Mods::default())));
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    // Shift with a move selects (SPEC §10.2), and typing replaces what is
    // selected.
    press(&mut h, KeyName::Left, shift);
    press(&mut h, KeyName::Left, shift);
    heard.extend(values(&press(
        &mut h,
        KeyName::Char("Z".into()),
        Mods::default(),
    )));
    assert_eq!(heard, ["abcx", "abcxy", "abcx", "abZ"]);
    render(&mut h);

    let ev = replies(&press(&mut h, KeyName::Enter, Mods::default()));
    let payload = |e: &str| -> serde_json::Value {
        let c = ev.iter().find(|c| c.get("e") == Some(e)).expect(e);
        body(&c.payload)
    };
    assert_eq!(payload("change")["value"], "abZ");
    assert_eq!(sent(&payload("submit"), "pw"), "abZ");
    h.blur("f");
    render(&mut h);

    // A reveal toggle: the program makes it a text field, and back.
    let set_type = |h: &mut Host, ty: &str| {
        let r = replies(&h.handle(&delta_cmd(
            &[("s", "f"), ("n", "1")],
            "attr",
            Some("pw"),
            Some("type"),
            ty,
        )));
        assert_eq!(r[0].get("a"), Some("ok"));
        render(h);
    };
    set_type(&mut h, "text");
    assert_eq!(frame(&h), frame(&field("text", "abZ")));
    set_type(&mut h, "password");
    assert_eq!(frame(&h), frame(&field("text", "\u{2022}\u{2022}\u{2022}")));
}

/// What `key_bytes` sent the program as keys, apart from hotty events.
fn passed(effects: &[Effect]) -> Vec<u8> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Reply(b) if !b.starts_with(b"\x1b]7279;") => Some(b.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// A key offered as the user pressed it (SPEC §10.4), before the terminal's
/// shortcuts and translations: Message+Left is `super+arrow_left`, the
/// line's start, not the 0x01 (`ctrl+a`, select all) a macOS terminal
/// sends for it; `ctrl+backspace` deletes a word, not what 0x08
/// (`ctrl+h`) would do. A key the surface does not use does nothing, and
/// leaves the terminal to go on.
#[test]
fn key_pressed_is_offered_before_the_terminal_translates_it() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<input id=f data-on=input value='one two'>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "3")],
        "",
    ));
    render(&mut h);
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "f")], ""));
    h.set_text_field("f", "f", "one two", 7, 7);

    assert!(h.key_pressed("f", "ctrl+backspace", "").consumed);
    assert_eq!(h.text_field("f", "f"), Some(("one ".into(), 4)));
    // Where `mod` is `super`, as on macOS (SPEC §10.2, §10.4).
    assert!(!h.key_pressed("f", "super+arrow_left", "").consumed);
    h.set_keys(hotty_blitz::KeySettings {
        platform: hotty::keys::Platform::new(hotty::keys::Mod::Super),
        ..Default::default()
    });
    assert!(h.key_pressed("f", "super+arrow_left", "").consumed);
    assert_eq!(h.text_field("f", "f"), Some(("one ".into(), 0)));
    assert!(h.key_pressed("f", "super+shift+arrow_right", "").consumed);
    assert_eq!(
        (h.text_field("f", "f"), h.text_anchor("f", "f")),
        (Some(("one ".into(), 4)), Some(0))
    );
    assert!(h.key_pressed("f", "super+key_a", "super+a").consumed);

    // Not the field's: nothing happens, and the terminal goes on.
    for (physical, other) in [
        ("ctrl+key_s", "ctrl+s"),
        ("escape", ""),
        ("f5", ""),
        ("", "ctrl+s"),
        ("not a key", ""),
        ("shift_left", "shift"),
    ] {
        let name = (physical, other);
        let out = h.key_pressed("f", physical, other);
        assert!(!out.consumed, "{name:?}");
        assert!(out.effects.is_empty(), "{name:?}");
    }
    assert_eq!(h.text_field("f", "f"), Some(("one ".into(), 4)));
}

/// A host names a key from the bytes the terminal would send the program
/// (SPEC §10.4), so a binding's bytes (Cmd+Left writing `\x01`, Option+Left
/// writing `ESC b`) are the keys the field's keymap looks up. Keys the field
/// does not use reach the program as they came.
#[test]
fn key_bytes_name_keys_from_what_the_program_would_read() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        &format!(
            "<body data-keys-inner='{}'><input id=f value='one two three'>",
            hotty::keys::TERMINAL_KEYS
        ),
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "3")],
        "",
    ));
    render(&mut h);
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "f")], ""));
    h.set_text_field("f", "f", "one two three", 13, 13);

    // ESC b: `alt+b`, word-backward.
    assert!(h.key_bytes("f", b"\x1bb").consumed);
    assert_eq!(h.text_field("f", "f"), Some(("one two three".into(), 8)));
    // 0x01: `ctrl+a`, select-all; then typed text, in its place.
    assert!(h.key_bytes("f", b"\x01").consumed);
    let out = h.key_bytes("f", b"X ");
    assert!(out.consumed);
    assert_eq!(h.text_field("f", "f"), Some(("X ".into(), 2)));
    assert_eq!(passed(&out.effects), b"");

    // `ctrl+s` is the program's: nothing used, and the host sends it.
    let out = h.key_bytes("f", b"\x13");
    assert!(!out.consumed);
    assert_eq!(passed(&out.effects), b"");
    // Some used: the rest reaches the program as it came, in order.
    let out = h.key_bytes("f", b"y\x13\x1b[15~z");
    assert!(out.consumed);
    assert_eq!(passed(&out.effects), b"\x13\x1b[15~");
    assert_eq!(h.text_field("f", "f"), Some(("X yz".into(), 4)));
}

/// A closed select: `<select>` with one option shown (SPEC §10.2, selects).
const SELECT: &str = "<style>*{margin:0}select,button{display:block;font:14px sans-serif}</style>
    <form id=deploy><select id=env name=env data-on=input><option>staging<option selected>production
    <option disabled>retired<option value=dev>development</select>
    <button type=submit id=go>Go</button></form>";

fn named(h: &mut Host, s: &str, name: KeyName) -> hotty_blitz::KeyOutcome {
    h.key(
        s,
        &Key {
            name,
            names: Vec::new(),
            mods: Mods::default(),
        },
    )
}

fn events(fx: &[Effect]) -> Vec<(String, String, String)> {
    replies(fx)
        .iter()
        .filter(|c| c.get("a") == Some("ev"))
        .map(|c| {
            (
                c.get("e").unwrap_or("").to_string(),
                c.get("t").unwrap_or("").to_string(),
                body(&c.payload).to_string(),
            )
        })
        .collect()
}

#[test]
fn a_select_picks_with_keys_repaints_as_a_full_paint_and_submits_its_pick() {
    let place = |h: &mut Host, doc: &str| {
        h.handle(&cmd(&[("a", "doc"), ("s", "f")], doc));
        h.handle(&cmd(
            &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "4")],
            "",
        ));
    };
    let mut inc = host();
    place(&mut inc, SELECT);
    render(&mut inc);
    inc.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "env")], ""));
    render(&mut inc);
    // Down passes over the disabled option; the pick is heard at once, one
    // more of the select's rev (SPEC §6.4).
    let out = named(&mut inc, "f", KeyName::Down);
    assert!(out.consumed);
    let value = r#"{"rev":1,"value":"dev"}"#.to_string();
    assert_eq!(
        events(&out.effects),
        vec![
            ("input".into(), "env".into(), value.clone()),
            ("change".into(), "env".into(), value),
        ]
    );
    // At the end, Down picks nothing; Space and Enter are the select's, and
    // do nothing: this host shows no list.
    for name in [KeyName::Down, KeyName::Space, KeyName::Enter] {
        let out = named(&mut inc, "f", name);
        assert!(out.consumed);
        assert!(events(&out.effects).is_empty());
    }
    // Keys with `ctrl` are the program's.
    let out = inc.key(
        "f",
        &Key {
            name: KeyName::Down,
            names: Vec::new(),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        },
    );
    assert!(!out.consumed);
    // Leaving it sends no second change.
    let fx = inc.handle(&cmd(&[("a", "blur"), ("s", "f")], ""));
    assert!(
        events(&fx).iter().all(|(e, _, _)| e != "change"),
        "{:?}",
        events(&fx)
    );
    render(&mut inc);
    // The pick repaints as a document that had it from the start.
    let mut full = host();
    place(
        &mut full,
        &SELECT
            .replace("<option selected>production", "<option>production")
            .replace("<option value=dev>", "<option value=dev selected>"),
    );
    render(&mut full);
    let (a, b) = (inc.frame("f").unwrap(), full.frame("f").unwrap());
    assert_eq!((a.width, a.height), (b.width, b.height));
    let differing = a
        .rgba
        .chunks(4)
        .zip(b.rgba.chunks(4))
        .filter(|(p, q)| p != q)
        .count();
    assert_eq!(differing, 0, "{differing} pixels differ from a full paint");
    // The form submits the pick.
    inc.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "go")], ""));
    let out = named(&mut inc, "f", KeyName::Enter);
    let submit = replies(&out.effects)
        .into_iter()
        .find(|c| c.get("e") == Some("submit"))
        .expect("submit");
    let fields = body(&submit.payload);
    assert_eq!(sent(&fields, "env"), "dev", "{fields}");
}

/// Frames of the same size that differ in no pixel.
fn same_frame(a: &Host, b: &Host, what: &str) {
    let (a, b) = (a.frame("f").unwrap(), b.frame("f").unwrap());
    assert_eq!((a.width, a.height), (b.width, b.height), "{what}");
    let differing = a
        .rgba
        .chunks(4)
        .zip(b.rgba.chunks(4))
        .filter(|(p, q)| p != q)
        .count();
    assert_eq!(differing, 0, "{what}: {differing} pixels differ");
}

const DATE_STYLE: &str = "<style>*{margin:0}input{display:block;width:200px;font:16px/20px sans-serif;border:1px solid #888;padding:2px;color:#fff;background:#222}</style>";

#[test]
fn a_date_or_time_field_draws_its_value_on_one_line_as_a_text_field_would() {
    let draw = |body: &str| {
        let mut h = host();
        h.handle(&cmd(
            &[("a", "doc"), ("s", "f")],
            &format!("{DATE_STYLE}{body}"),
        ));
        h.handle(&cmd(
            &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "8")],
            "",
        ));
        render(&mut h);
        h
    };
    // Its value as HTML gives it, one line tall; empty, its format; a value
    // that is not one of its type's, empty.
    for (ty, value, shown) in [
        ("date", "2026-11-17", "value='2026-11-17'"),
        ("time", "09:30", "value='09:30'"),
        (
            "datetime-local",
            "2026-11-17T09:30",
            "value='2026-11-17T09:30'",
        ),
        ("month", "2026-11", "value='2026-11'"),
        ("week", "2026-W47", "value='2026-W47'"),
        ("date", "", "placeholder='yyyy-mm-dd'"),
        ("time", "", "placeholder='--:--'"),
        ("date", "2026-02-30", "placeholder='yyyy-mm-dd'"),
    ] {
        let a = draw(&format!("<input type={ty} value='{value}'>"));
        let b = draw(&format!("<input {shown}>"));
        same_frame(&a, &b, &format!("{ty} {value:?}"));
    }
}

#[test]
fn a_date_field_edits_a_number_at_a_time_and_submits_its_value() {
    const DOC: &str = "<form id=go><input id=d name=d type=date value='2026-11-17' data-on=input>
        <button type=submit>Go</button></form>";
    let place = |h: &mut Host, doc: &str| {
        h.handle(&cmd(
            &[("a", "doc"), ("s", "f")],
            &format!("{DATE_STYLE}{doc}"),
        ));
        h.handle(&cmd(
            &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "4")],
            "",
        ));
    };
    let mut inc = host();
    place(&mut inc, DOC);
    render(&mut inc);
    inc.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "d")], ""));
    render(&mut inc);
    let heard = |out: &hotty_blitz::KeyOutcome| {
        assert!(out.consumed);
        events(&out.effects)
    };
    let both = |rev: i64, value: &str| {
        let d = format!(r#"{{"rev":{rev},"value":"{value}"}}"#);
        vec![
            ("input".to_string(), "d".to_string(), d.clone()),
            ("change".to_string(), "d".to_string(), d),
        ]
    };
    // Focus is on the year; Right goes to the month, Up steps it.
    assert!(heard(&named(&mut inc, "f", KeyName::Right)).is_empty());
    assert_eq!(
        heard(&named(&mut inc, "f", KeyName::Up)),
        both(1, "2026-12-17")
    );
    // Up wraps; Backspace clears it, and the value is empty.
    assert_eq!(
        heard(&named(&mut inc, "f", KeyName::Up)),
        both(2, "2026-01-17")
    );
    assert_eq!(
        heard(&named(&mut inc, "f", KeyName::Backspace)),
        both(3, "")
    );
    // A digit that another could follow waits for it; the second moves on.
    assert!(heard(&key(&mut inc, "f", "0")).is_empty());
    assert_eq!(heard(&key(&mut inc, "f", "3")), both(4, "2026-03-17"));
    // Now on the day: 4 takes it at once (40 is past 31), and is the last.
    assert_eq!(heard(&key(&mut inc, "f", "4")), both(5, "2026-03-04"));
    // End gives the month's last day; a letter, Space and Left change nothing.
    assert_eq!(
        heard(&named(&mut inc, "f", KeyName::End)),
        both(6, "2026-03-31")
    );
    assert!(heard(&key(&mut inc, "f", "x")).is_empty());
    assert!(heard(&named(&mut inc, "f", KeyName::Space)).is_empty());
    // Keys with `ctrl` are the program's.
    let out = inc.key(
        "f",
        &Key {
            name: KeyName::Up,
            names: Vec::new(),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        },
    );
    assert!(!out.consumed);
    // Enter submits the form with the value.
    let out = named(&mut inc, "f", KeyName::Enter);
    let submit = replies(&out.effects)
        .into_iter()
        .find(|c| c.get("e") == Some("submit"))
        .expect("submit");
    assert_eq!(sent(&body(&submit.payload), "d"), "2026-03-31");
    // Leaving it sends no second change, and it repaints as a document that
    // had the value from the start.
    let fx = inc.handle(&cmd(&[("a", "blur"), ("s", "f")], ""));
    assert!(events(&fx).iter().all(|(e, _, _)| e != "change"));
    render(&mut inc);
    let mut full = host();
    place(&mut full, &DOC.replace("2026-11-17", "2026-03-31"));
    render(&mut full);
    same_frame(&inc, &full, "edited");
    // The program sets it as a script would: a date that does not parse is
    // empty, and shows the format.
    let body =
        rmp_serde::to_vec_named(&serde_json::json!({"rev": 6, "value": "2026-02-30"})).unwrap();
    let r = replies(
        &inc.handle(&Message::new(
            [("a", "field"), ("s", "f"), ("t", "d"), ("q", "0")]
                .into_iter()
                .collect(),
            body,
        )),
    );
    assert_eq!(r[0].get("a"), Some("ok"), "{r:?}");
    render(&mut inc);
    let mut empty = host();
    place(&mut empty, &DOC.replace("2026-11-17", ""));
    render(&mut empty);
    same_frame(&inc, &empty, "set empty");
}

/// A switch as kits draw one: a check box with `appearance: none`, its
/// thumb a `::before`. `.on` gives a span what `:checked` gives the input.
const SWITCH_STYLE: &str = "<style>*{margin:0;box-sizing:content-box}
    body{background:#fff;padding:4px}
    .sw{appearance:none;display:inline-flex;align-items:center;width:32px;height:18px;
        border-radius:9999px;background:#ccc;border:1px solid transparent;padding:0}
    .sw::before{content:'';display:block;width:16px;height:16px;border-radius:9999px;background:#fff}
    .sw:checked,.sw.on{background:#111}
    .sw:checked::before,.sw.on::before{transform:translateX(14px)}
    .box{appearance:none;display:inline-block;width:16px;height:16px;border:1px solid #888;
        border-radius:4px;background:#fff;padding:0}
    .box:checked,.box.on{background:#111}</style>";

#[test]
fn a_check_box_with_appearance_none_is_drawn_by_its_styles_and_pseudo_elements() {
    let draw = |body: &str| {
        let mut h = host();
        h.handle(&cmd(
            &[("a", "doc"), ("s", "f")],
            &format!("{SWITCH_STYLE}{body}"),
        ));
        h.handle(&cmd(
            &[("a", "place"), ("s", "f"), ("c", "10"), ("r", "2")],
            "",
        ));
        render(&mut h);
        h
    };
    // No native box or tick: what a span with its styles draws, its
    // `::before` included, and as large.
    for (input, span) in [
        ("<input type=checkbox class=sw>", "<span class=sw></span>"),
        (
            "<input type=checkbox class=sw checked>",
            "<span class='sw on'></span>",
        ),
        ("<input type=radio class=box>", "<span class=box></span>"),
        (
            "<input type=checkbox class=box checked>",
            "<span class='box on'></span>",
        ),
    ] {
        same_frame(&draw(input), &draw(span), input);
    }
    // A click checks it, and it repaints as one checked from the start
    // (once it is blurred: the UA sheet outlines a focused input).
    let mut h = draw("<input type=checkbox class=sw id=s>");
    click(&mut h, "f", 10.0, 10.0);
    h.handle(&cmd(&[("a", "blur"), ("s", "f")], ""));
    render(&mut h);
    same_frame(&h, &draw("<span class='sw on'></span>"), "clicked");
}

#[test]
fn a_select_picks_by_its_labels_first_letters_going_round() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<select id=s><option>apple<option>banana<option label=Cherry>c<option>avocado</select>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "2")],
        "",
    ));
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "s")], ""));
    let mut picks = Vec::new();
    for c in ["a", "A", "c", "z", "b"] {
        let out = key(&mut h, "f", c);
        assert!(out.consumed, "{c}");
        picks.extend(events(&out.effects).into_iter().map(|(_, _, d)| d));
    }
    assert_eq!(
        picks,
        [
            r#"{"rev":1,"value":"avocado"}"#,
            r#"{"rev":2,"value":"apple"}"#,
            r#"{"rev":3,"value":"c"}"#,
            r#"{"rev":4,"value":"banana"}"#,
        ]
    );
}

#[test]
fn a_program_sets_a_selects_option_except_while_it_is_focused() {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "f")], SELECT));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "4")],
        "",
    ));
    let selected = |h: &mut Host| {
        h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "go")], ""));
        let out = named(h, "f", KeyName::Enter);
        let submit = replies(&out.effects)
            .into_iter()
            .find(|c| c.get("e") == Some("submit"))
            .expect("submit");
        let fields = body(&submit.payload);
        sent(&fields, "env").as_str().unwrap().to_string()
    };
    assert_eq!(selected(&mut h), "production");
    // Not focused: the program's `selected` picks.
    h.handle(&delta_cmd(&[("s", "f")], "morph", Some("env"), None, "<select id=env name=env><option>staging<option>production<option disabled>retired<option value=dev selected>development</select>"));
    assert_eq!(selected(&mut h), "dev");
    // Focused: the user's pick stays, whatever the program's `selected` says.
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "env")], ""));
    named(&mut h, "f", KeyName::Home);
    h.handle(&delta_cmd(&[("s", "f")], "morph", Some("env"), None, "<select id=env name=env><option>staging<option selected>production<option disabled>retired<option value=dev>development</select>"));
    assert_eq!(selected(&mut h), "staging");
}

/// A click (press and release) at `(x, y)`, the `n`th of its run as the
/// platform counts them: each click event's `count`, absent as 0.
fn counted_click(h: &mut Host, s: &str, x: f32, y: f32, n: u32) -> Vec<(String, u64)> {
    let mut fx = h.pointer_counted(s, PointerKind::Down, x, y, Mods::default(), n);
    fx.extend(h.pointer_counted(s, PointerKind::Up, x, y, Mods::default(), n));
    replies(&fx)
        .iter()
        .filter(|c| c.get("e") == Some("click"))
        .map(|c| {
            let d = body(&c.payload);
            (
                c.get("t").unwrap_or("").to_string(),
                d["count"].as_u64().unwrap_or(0),
            )
        })
        .collect()
}

#[test]
fn a_click_carries_the_platforms_count_kept_to_one_element() {
    let mut h = host();
    let counts = |h: &mut Host| {
        let r = replies(&h.handle(&cmd(&[("a", "q"), ("n", "1"), ("v", "0.11")], "")));
        body(&r[0].payload)["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "count")
    };
    assert!(!counts(&mut h));
    h.set_counts(true);
    assert!(counts(&mut h));
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0}button{display:block;height:20px;width:100px;margin:0;padding:0;border:0}</style><button id=a>A</button><button id=b>B</button>",
        "2",
    );
    let (a, b) = ((50.0, 10.0), (50.0, 30.0));
    let want = |t: &str, n: u64| vec![(t.to_string(), n)];
    assert_eq!(counted_click(&mut h, "x", a.0, a.1, 1), want("a", 0));
    assert_eq!(counted_click(&mut h, "x", a.0, a.1, 2), want("a", 2));
    assert_eq!(counted_click(&mut h, "x", a.0, a.1, 3), want("a", 3));
    // The run moves to another element: it starts again there.
    assert_eq!(counted_click(&mut h, "x", b.0, b.1, 4), want("b", 0));
    assert_eq!(counted_click(&mut h, "x", b.0, b.1, 5), want("b", 2));
    // A key ends the run; a count the embedder does not know reports none.
    key(&mut h, "x", "z");
    assert_eq!(counted_click(&mut h, "x", b.0, b.1, 6), want("b", 0));
    assert_eq!(counted_click(&mut h, "x", b.0, b.1, 0), want("b", 0));
}

/// What the host's copy takes (SPEC §11): a drag's selection, a line for
/// each block; a double click's word and a triple click's block; a focused
/// field's selection, never a password field's. A press on another surface
/// drops the selection, as does the terminal's own.
#[test]
fn the_selection_is_the_hosts_to_copy_and_there_is_one() {
    let mut h = host();
    for s in ["x", "y"] {
        h.handle(&cmd(&[("a", "doc"), ("s", s)], PROSE));
        h.handle(&cmd(
            &[("a", "place"), ("s", s), ("c", "30"), ("r", "8")],
            "",
        ));
    }
    render(&mut h);
    let m = Mods::default();
    assert_eq!(h.selected_text(), None);
    h.pointer("x", PointerKind::Down, 5.0, 32.0, m);
    h.pointer("x", PointerKind::Move, 60.0, 32.0, m);
    h.pointer("x", PointerKind::Move, 40.0, 70.0, m);
    h.pointer("x", PointerKind::Up, 40.0, 70.0, m);
    let text = h.selected_text().expect("a drag selects");
    assert!(text.starts_with("The first paragraph"), "{text:?}");
    assert!(text.ends_with("here.\nA sec"), "{text:?}");

    // A press on the other surface drops it.
    click(&mut h, "y", 5.0, 32.0);
    assert_eq!(h.selected_text(), None);

    // A double click selects a word, a triple click its paragraph.
    for n in 1..=2 {
        h.pointer_counted("y", PointerKind::Down, 40.0, 32.0, m, n);
        h.pointer_counted("y", PointerKind::Up, 40.0, 32.0, m, n);
    }
    assert_eq!(h.selected_text().as_deref(), Some("first"));
    h.pointer_counted("y", PointerKind::Down, 40.0, 32.0, m, 3);
    h.pointer_counted("y", PointerKind::Up, 40.0, 32.0, m, 3);
    assert_eq!(
        h.selected_text().as_deref(),
        Some("The first paragraph, long enough to wrap onto a second line here.")
    );

    // The terminal selected on its cells.
    h.clear_selection(None);
    assert_eq!(h.selected_text(), None);

    // A focused field's selection, and none from a password field.
    for (kind, want) in [("text", Some("two words")), ("password", None)] {
        let html = format!("<input id=f type={kind} value='two words'>");
        h.handle(&cmd(&[("a", "doc"), ("s", "x")], &html));
        render(&mut h);
        h.handle(&cmd(&[("a", "focus"), ("s", "x"), ("t", "f")], ""));
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        h.key(
            "x",
            &Key {
                name: KeyName::Char("a".into()),
                names: Vec::new(),
                mods: ctrl,
            },
        );
        assert_eq!(h.selected_text().as_deref(), want, "{kind}");
    }
}

/// A double click in a text field selects the word under it; in a password
/// field, all of it, as a browser does: its mask has no words. A triple
/// click selects all of either.
#[test]
fn a_double_click_in_a_password_field_selects_all_of_it() {
    let m = Mods::default();
    for (kind, word) in [("text", (4, 9)), ("password", (0, 9))] {
        let mut h = host();
        let html =
            format!("<style>body{{margin:0}}</style><input id=f type={kind} value='two words'>");
        h.handle(&cmd(&[("a", "doc"), ("s", "x")], &html));
        h.handle(&cmd(
            &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "2")],
            "",
        ));
        render(&mut h);
        let selected = |h: &Host| {
            let caret = h.text_field("x", "f").unwrap().1;
            let anchor = h.text_anchor("x", "f").unwrap();
            (anchor.min(caret), anchor.max(caret))
        };
        let at = |h: &mut Host, n: u32| {
            h.pointer_counted("x", PointerKind::Down, 60.0, 10.0, m, n);
            h.pointer_counted("x", PointerKind::Up, 60.0, 10.0, m, n);
        };
        at(&mut h, 1);
        at(&mut h, 2);
        assert_eq!(selected(&h), word, "a double click in a {kind} field");
        at(&mut h, 3);
        assert_eq!(selected(&h), (0, 9), "a triple click in a {kind} field");
    }
}

/// A text field cuts and pastes on the terminal's clipboard (SPEC §10.2,
/// §11): a cut hands the terminal the text, a paste asks it for the
/// clipboard, which it gives back, as it gives the field its own paste.
#[test]
fn a_field_cuts_and_pastes_on_the_terminals_clipboard() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<input id=f data-on=input value='one two'><button id=b>b</button>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "4")],
        "",
    ));
    render(&mut h);
    h.handle(&cmd(&[("a", "focus"), ("s", "x"), ("t", "f")], ""));
    let ctrl = |c: &str| Key {
        name: KeyName::Char(c.into()),
        names: Vec::new(),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    };
    let value = |h: &Host| h.text_field("x", "f").unwrap().0;

    h.key("x", &ctrl("a"));
    let o = h.key("x", &ctrl("x"));
    assert!(o.consumed);
    assert!(
        o.effects.contains(&Effect::Clipboard("one two".into())),
        "{:?}",
        o.effects
    );
    assert_eq!(value(&h), "");
    // Nothing selected: the key is the program's.
    assert!(!h.key("x", &ctrl("x")).consumed);

    // A terminal that does not read the clipboard leaves paste to the program.
    assert!(!h.key("x", &ctrl("v")).consumed);
    h.set_paste(true);
    let o = h.key("x", &ctrl("v"));
    assert!(
        o.consumed && o.effects.contains(&Effect::Paste),
        "{:?}",
        o.effects
    );
    assert!(h.paste("a\r\nb").is_some());
    assert_eq!(value(&h), "ab", "an input drops line breaks");

    // Each is an edit of its own.
    h.key("x", &ctrl("z"));
    assert_eq!(value(&h), "");
    h.key("x", &ctrl("z"));
    assert_eq!(value(&h), "one two");

    // With no text field focused, a paste is the program's.
    h.handle(&cmd(&[("a", "focus"), ("s", "x"), ("t", "b")], ""));
    assert!(h.paste("c").is_none());
}

/// Copying follows the keymap (SPEC §10.2, §11): a field copies its
/// selection with a key bound to copy, and a selection in the document is
/// copied by the document selection's keymap. With nothing selected the
/// key goes on.
#[test]
fn copying_follows_the_keymap() {
    use hotty_blitz::CopyKey;
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<style>body{margin:0;font:16px monospace}</style>\
         <p id=a>copy me</p><p id=b data-keys='ctrl+c=program ctrl+k=copy'>not me</p>\
         <input id=f value='one two'>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "6")],
        "",
    ));
    render(&mut h);
    let m = Mods::default();
    assert_eq!(h.copy_key("ctrl+c", ""), CopyKey::None);
    // A double click selects a word in #a, whose keymap is the default.
    for n in 1..=2 {
        h.pointer_counted("x", PointerKind::Down, 10.0, 25.0, m, n);
        h.pointer_counted("x", PointerKind::Up, 10.0, 25.0, m, n);
    }
    assert_eq!(h.copy_key("ctrl+c", ""), CopyKey::Copy("copy".into()));
    // `super+c` copies where `mod` is `super` (SPEC §10.2), and not here.
    assert_eq!(h.copy_key("super+c", ""), CopyKey::Other);
    assert_eq!(h.copy_key("ctrl+x", ""), CopyKey::Other);
    // The selected paragraph's own bindings do not apply to selections.
    for n in 1..=2 {
        h.pointer_counted("x", PointerKind::Down, 10.0, 60.0, m, n);
        h.pointer_counted("x", PointerKind::Up, 10.0, 60.0, m, n);
    }
    assert_eq!(h.copy_key("ctrl+c", ""), CopyKey::Copy("not".into()));
    assert_eq!(h.copy_key("ctrl+k", ""), CopyKey::Other);

    // A focused field copies its selection by its own keymap.
    h.handle(&cmd(&[("a", "focus"), ("s", "x"), ("t", "f")], ""));
    let ctrl = |c: &str| Key {
        name: KeyName::Char(c.into()),
        names: Vec::new(),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    };
    assert!(!h.key("x", &ctrl("c")).consumed, "nothing selected");
    h.key("x", &ctrl("a"));
    assert_eq!(h.copy_key("ctrl+c", ""), CopyKey::None);
    let o = h.key("x", &ctrl("c"));
    assert!(o.consumed);
    assert!(
        o.effects.contains(&Effect::Clipboard("one two".into())),
        "{:?}",
        o.effects
    );
    assert_eq!(h.text_field("x", "f").unwrap().0, "one two");
}

/// A key to the selection has two names, and the selection's keymap goes
/// by the first it binds, the physical one first (SPEC §10.4, §11).
#[test]
fn copying_goes_by_either_name() {
    use hotty_blitz::CopyKey;
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        "<style>body{margin:0;font:16px monospace}</style>\
         <body data-keys='ctrl+key_c=program ctrl+c=copy ctrl+key_k=copy ctrl+j=copy'><p id=a>copy me</p>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "30"), ("r", "6")],
        "",
    ));
    render(&mut h);
    let m = Mods::default();
    for n in 1..=2 {
        h.pointer_counted("x", PointerKind::Down, 10.0, 25.0, m, n);
        h.pointer_counted("x", PointerKind::Up, 10.0, 25.0, m, n);
    }
    let copy = CopyKey::Copy("copy".into());
    // A physical binding, a character binding.
    assert_eq!(h.copy_key("ctrl+key_k", "ctrl+k"), copy);
    assert_eq!(h.copy_key("ctrl+key_k", ""), copy);
    assert_eq!(h.copy_key("ctrl+key_j", "ctrl+j"), copy);
    assert_eq!(h.copy_key("", "ctrl+j"), copy);
    assert_eq!(h.copy_key("ctrl+key_q", "ctrl+q"), CopyKey::Other);
    // Both bound: the physical `program` wins over the character's `copy`.
    assert_eq!(h.copy_key("ctrl+key_c", "ctrl+c"), CopyKey::Other);
    assert_eq!(h.copy_key("", "ctrl+c"), copy);
    assert_eq!(h.copy_key("", ""), CopyKey::None);
}

/// A `caret` goes at most once a frame (SPEC §9): a second move in one
/// frame waits for the next, which tells where the selection is then, and
/// one that comes back to where the program last heard sends none.
#[test]
fn a_caret_goes_at_most_once_a_frame() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<input id=q value=abc data-on=caret>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "2")],
        "",
    ));
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "q")], ""));
    render(&mut h);
    h.take_events();
    let caret = |sel: &str| {
        vec![(
            "caret".to_string(),
            "q".to_string(),
            format!(r#"{{"rev":0,"sel":{sel}}}"#),
        )]
    };
    let out = named(&mut h, "f", KeyName::Left);
    assert_eq!(events(&out.effects), caret("[2,2]"));
    let out = named(&mut h, "f", KeyName::Left);
    assert!(
        events(&out.effects).is_empty(),
        "{:?}",
        events(&out.effects)
    );
    assert!(h.has_dirty(), "the caret held back asks for a frame");
    render(&mut h);
    assert_eq!(events(&h.take_events()), caret("[1,1]"));
    render(&mut h);
    assert!(events(&h.take_events()).is_empty());
    let out = named(&mut h, "f", KeyName::Left);
    assert_eq!(events(&out.effects), caret("[0,0]"));
    for name in [KeyName::Right, KeyName::Left] {
        let out = named(&mut h, "f", name);
        assert!(events(&out.effects).is_empty());
    }
    render(&mut h);
    assert!(
        events(&h.take_events()).is_empty(),
        "back where the program heard"
    );
}

/// A radio button the user checks again changes nothing (SPEC §6.4, §9):
/// no `change`, and its group's rev stays.
#[test]
fn a_radio_group_is_one_name_in_one_form() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<form><input type=radio name=g id=a value=1 checked></form>\
         <form id=two><input type=radio name=g id=b value=2></form>\
         <input type=radio name=g id=c value=3 form=two>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "4")],
        "",
    ));
    // Checking b leaves a, of another form, checked, and unchecks c,
    // which the form attribute puts in b's form.
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "c")], ""));
    let out = named(&mut h, "f", KeyName::Space);
    assert_eq!(
        events(&out.effects),
        vec![(
            "change".into(),
            "c".into(),
            r#"{"checked":true,"rev":1,"value":"3"}"#.into()
        )]
    );
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "b")], ""));
    let out = named(&mut h, "f", KeyName::Space);
    assert_eq!(
        events(&out.effects),
        vec![(
            "change".into(),
            "b".into(),
            r#"{"checked":true,"rev":2,"value":"2"}"#.into()
        )]
    );
    // a is still checked, so Space on it changes nothing.
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "a")], ""));
    let out = named(&mut h, "f", KeyName::Space);
    assert!(
        events(&out.effects).is_empty(),
        "{:?}",
        events(&out.effects)
    );
    // c is unchecked, so Space on it checks it again.
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "c")], ""));
    let out = named(&mut h, "f", KeyName::Space);
    assert_eq!(
        events(&out.effects),
        vec![(
            "change".into(),
            "c".into(),
            r#"{"checked":true,"rev":3,"value":"3"}"#.into()
        )]
    );
}

#[test]
fn a_checked_radio_checked_again_sends_nothing() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<input type=radio name=g id=a value=1><input type=radio name=g id=b value=2>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "2")],
        "",
    ));
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "b")], ""));
    let out = named(&mut h, "f", KeyName::Space);
    assert_eq!(
        events(&out.effects),
        vec![(
            "change".into(),
            "b".into(),
            r#"{"checked":true,"rev":1,"value":"2"}"#.into()
        )]
    );
    let out = named(&mut h, "f", KeyName::Space);
    assert!(
        events(&out.effects).is_empty(),
        "{:?}",
        events(&out.effects)
    );
    // The rev is still 1: a=field made against it checks the other.
    let field = |rev: i64| {
        let body =
            rmp_serde::to_vec_named(&serde_json::json!({"rev": rev, "checked": true})).unwrap();
        Message::new(
            [("a", "field"), ("s", "f"), ("t", "a"), ("q", "0")]
                .into_iter()
                .collect(),
            body,
        )
    };
    let r = replies(&h.handle(&field(1)));
    assert_eq!(r[0].get("a"), Some("ok"), "{r:?}");
}

/// A picker's Tab completion (the kit's HottyPicker): a=field replaces what
/// the user typed, against the rev their keys made, and without `sel` the
/// caret goes after the text put in, so what they type next follows it
/// (SPEC §6.4).
#[test]
fn a_field_puts_the_caret_after_the_text_it_puts_in() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "f")],
        "<input id=q data-on=input>",
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "2")],
        "",
    ));
    render(&mut h);
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "q")], ""));
    type_text(&mut h, "sp");
    let body = rmp_serde::to_vec_named(
        &serde_json::json!({"rev": 2, "from": 0, "to": 2, "text": "Split"}),
    )
    .unwrap();
    let r = replies(
        &h.handle(&Message::new(
            [("a", "field"), ("s", "f"), ("t", "q"), ("q", "0")]
                .into_iter()
                .collect(),
            body,
        )),
    );
    assert_eq!(r[0].get("a"), Some("ok"), "{r:?}");
    assert_eq!(h.text_field("f", "q"), Some(("Split".into(), 5)));
    type_text(&mut h, " ");
    assert_eq!(h.text_field("f", "q"), Some(("Split ".into(), 6)));
}

#[test]
fn body_overflow_propagates_to_the_viewport() {
    let paint = |root_overflow: &str, body_contain: &str| {
        let mut h = host();
        let html = format!(
            "<style>html{{overflow:{root_overflow}}} body{{margin:0;height:30px;overflow:hidden;position:relative;{body_contain}}} \
             #popup{{position:absolute;top:60px;left:10px;width:20px;height:20px;background:red}}</style><div id=popup></div>"
        );
        doc_at(&mut h, "x", &[], &html, "8");
        pixel(&h, "x", 15, 65)
    };
    assert_eq!(paint("visible", ""), [255, 0, 0]);
    assert_ne!(paint("hidden", ""), [255, 0, 0]);
    assert_ne!(paint("visible", "contain:paint"), [255, 0, 0]);
}

#[test]
fn empty_clip_path_hides_its_element() {
    let paint = |inset: &str| {
        let mut h = host();
        let html = format!(
            "<style>body{{margin:0}} #box{{width:40px;height:40px;background:red;clip-path:inset({inset})}}</style><div id=box></div>"
        );
        doc_at(&mut h, "x", &[], &html, "4");
        pixel(&h, "x", 20, 20)
    };
    assert_ne!(paint("50%"), [255, 0, 0]);
    assert_ne!(paint("60%"), [255, 0, 0]);
    assert_eq!(paint("20%"), [255, 0, 0]);
}

#[test]
fn has_selector_updates_for_deep_attribute_changes() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0} #box{width:40px;height:40px;background:red} #box:has(.active){background:lime}</style><div id=box><div><span id=target></span></div></div>",
        "4",
    );
    assert_eq!(pixel(&h, "x", 20, 20), [255, 0, 0]);
    h.handle(&op_cmd(
        &[("op", "attr"), ("t", "target"), ("k", "class")],
        "active",
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 20, 20), [0, 255, 0]);
    h.handle(&op_cmd(
        &[("op", "unattr"), ("t", "target"), ("k", "class")],
        "",
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 20, 20), [255, 0, 0]);
    h.handle(&op_cmd(
        &[("op", "append"), ("t", "target")],
        "<i id=new class=active></i>",
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 20, 20), [0, 255, 0]);
    h.handle(&op_cmd(&[("op", "remove"), ("t", "new")], ""));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 20, 20), [255, 0, 0]);
}

#[test]
fn has_selector_updates_for_sibling_attributes_and_focus() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0} #box{width:40px;height:40px;background:red} #box:has(+ .active), #box:has(:focus){background:lime} input{width:10px;height:10px}</style><div id=box><input id=input></div><div id=neighbor></div>",
        "4",
    );
    assert_eq!(pixel(&h, "x", 30, 30), [255, 0, 0]);
    h.handle(&op_cmd(
        &[("op", "attr"), ("t", "neighbor"), ("k", "class")],
        "active",
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 30, 30), [0, 255, 0]);
    h.handle(&op_cmd(
        &[("op", "unattr"), ("t", "neighbor"), ("k", "class")],
        "",
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 30, 30), [255, 0, 0]);
    click(&mut h, "x", 5.0, 5.0);
    render(&mut h);
    assert_eq!(pixel(&h, "x", 30, 30), [0, 255, 0]);
    h.blur("x");
    render(&mut h);
    assert_eq!(pixel(&h, "x", 30, 30), [255, 0, 0]);
}

#[test]
fn svg_path_length_rescales_dash_pattern() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0}</style><svg width='100' height='20' xmlns='http://www.w3.org/2000/svg'><path d='M0 10H100' pathLength='10' stroke='red' stroke-width='6' stroke-dasharray='1 1'/></svg>",
        "4",
    );
    assert_eq!(pixel(&h, "x", 5, 10), [255, 0, 0]);
    assert_ne!(pixel(&h, "x", 15, 10), [255, 0, 0]);
    assert_eq!(pixel(&h, "x", 25, 10), [255, 0, 0]);
}

#[test]
fn inline_svg_use_resolves_external_sprite_in_document() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0}</style><svg style='display:none' xmlns='http://www.w3.org/2000/svg'><symbol id='square' viewBox='0 0 20 20'><rect width='20' height='20' fill='currentColor'/></symbol></svg><svg width='20' height='20' style='color:red' xmlns='http://www.w3.org/2000/svg'><use href='#square' width='20' height='20'/></svg>",
        "4",
    );
    assert_eq!(pixel(&h, "x", 10, 10), [255, 0, 0]);
}

#[test]
fn inline_svg_sprite_chains_keep_each_use_color() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0}</style><svg style='display:none;color:green' xmlns='http://www.w3.org/2000/svg'><symbol id='square' viewBox='0 0 20 20'><rect width='20' height='20' fill='currentColor'/></symbol><symbol id='alias' viewBox='0 0 20 20'><use href='#square' width='20' height='20'/></symbol></svg><svg width='40' height='20' xmlns='http://www.w3.org/2000/svg'><use href='#alias' width='20' height='20' style='color:red'/><use href='#alias' x='20' width='20' height='20' style='color:blue'/></svg>",
        "4",
    );
    assert_eq!(pixel(&h, "x", 10, 10), [255, 0, 0]);
    assert_eq!(pixel(&h, "x", 30, 10), [0, 0, 255]);
}

#[test]
fn inline_svg_sprite_updates_when_external_definition_changes() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0}</style><svg style='display:none' xmlns='http://www.w3.org/2000/svg'><symbol id='square' viewBox='0 0 20 20'><rect id='shape' width='20' height='20' fill='red'/></symbol></svg><svg width='20' height='20' xmlns='http://www.w3.org/2000/svg'><use href='#square' width='20' height='20'/></svg>",
        "4",
    );
    assert_eq!(pixel(&h, "x", 10, 10), [255, 0, 0]);
    h.handle(&op_cmd(
        &[("op", "attr"), ("t", "shape"), ("k", "fill")],
        "blue",
    ));
    render(&mut h);
    assert_eq!(pixel(&h, "x", 10, 10), [0, 0, 255]);
}

/// `:placeholder-shown` matches a field with a placeholder and no text, and
/// follows the text as the user types and deletes it, `:has()` over it
/// included: the page draws as the same page with the matches written out
/// as classes.
#[test]
fn placeholder_shown_follows_what_the_user_types() {
    const BASE: &str = "<style>*{margin:0;padding:0;border:0;outline:0}
        body{background:#000}
        input{display:block;width:200px;height:20px;background:#333;color:transparent;caret-color:transparent}
        input::placeholder{color:transparent}
        .box{height:40px} hr{height:10px;background:#0a0}";
    let live = format!(
        "{BASE}
        .box:has(> input:not(:placeholder-shown)) hr{{display:none}}
        input:placeholder-shown{{background:#08f}}</style>
        <div class=box><input id=a placeholder=p><hr></div>
        <div class=box><input id=b placeholder=p value=x><hr></div>
        <div class=box><input id=c value=''><hr></div>"
    );
    // What it draws with `a` showing its placeholder, and with text in `a`.
    let written_out = |a_shown: bool| {
        let a = if a_shown {
            "<input style=background:#08f placeholder=p><hr>"
        } else {
            "<input placeholder=p value=z>"
        };
        format!(
            "{BASE}</style>
            <div class=box>{a}</div>
            <div class=box><input placeholder=p value=x></div>
            <div class=box><input value=''></div>"
        )
    };
    let same = |h: &Host, a_shown: bool, what: &str| {
        let fresh = doc_placed(&written_out(a_shown));
        let (fa, fb) = (h.frame("f").unwrap(), fresh.frame("f").unwrap());
        let differing = fa
            .rgba
            .chunks(4)
            .zip(fb.rgba.chunks(4))
            .filter(|(p, q)| p != q)
            .count();
        assert_eq!(differing, 0, "{what}: {differing} pixels differ");
    };

    let mut h = doc_placed(&live);
    same(&h, true, "as loaded");
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "a")], ""));
    type_text(&mut h, "z");
    h.blur("f");
    render(&mut h);
    same(&h, false, "after typing");
    h.handle(&cmd(&[("a", "focus"), ("s", "f"), ("t", "a")], ""));
    assert!(
        h.key("f", &Key::new(KeyName::Backspace, Mods::default()))
            .consumed
    );
    h.blur("f");
    render(&mut h);
    same(&h, true, "after deleting it again");
}

fn doc_placed(html: &str) -> Host {
    let mut h = host();
    h.handle(&cmd(&[("a", "doc"), ("s", "f")], html));
    h.handle(&cmd(
        &[("a", "place"), ("s", "f"), ("c", "30"), ("r", "5")],
        "",
    ));
    render(&mut h);
    h
}

#[test]
fn an_editing_host_uses_multiline_bindings_and_commits_when_it_loses_editability() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<section data-keys-inner='ctrl+j=newline'><div id=f data-on=input contenteditable>\
         <b id=seed>seed</b></div><input id=next></section>",
        "4",
    );
    h.handle(&cmd(&[("a", "focus"), ("s", "x"), ("t", "f")], ""));

    let typed = h.key_bytes("x", b"x");
    assert!(typed.consumed);
    let typed = replies(&typed.effects);
    assert_eq!(kinds(&typed), vec![ev("input", "f")]);
    assert_eq!(body(&typed[0].payload)["value"], "seedx");
    assert!(h.key_pressed("x", "ctrl+j", "").consumed);
    assert!(key(&mut h, "x", "y").consumed);
    assert_eq!(h.text_field("x", "f"), Some(("seedx\ny".into(), 7)));

    let fx = h.handle(&delta_cmd(
        &[("s", "x")],
        "unattr",
        Some("f"),
        Some("contenteditable"),
        "",
    ));
    render(&mut h);
    let mut events = replies(&fx);
    events.extend(replies(&h.take_events()));
    assert_eq!(kinds(&events), vec![ev("change", "f")]);
    let change = events
        .iter()
        .find(|m| m.get("e") == Some("change"))
        .unwrap();
    assert_eq!(body(&change.payload)["value"], "seedx\ny");
    assert!(h.is_focused("x"));
    assert!(!key(&mut h, "x", "z").consumed);
    assert!(h.inspect("x", "seed").is_some());
    assert_eq!(
        kinds(&replies(&h.key_bytes("x", b"\t").effects)),
        vec![ev("focus", "next")]
    );
}

#[test]
fn captured_context_and_secondary_presses_stay_distinct() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<button id=b data-on=contextmenu>menu</button>",
        "3",
    );
    h.set_context_menu_on_release(true);
    let (x, y) = h.element_centre("x", "b").unwrap();
    let mut button = |kind, mapped| h.button("x", 2, kind, x, y, Mods::default(), mapped);
    for (kind, mapped) in [
        (PointerKind::Down, false),
        (PointerKind::Down, true),
        (PointerKind::Up, true),
    ] {
        let out = button(kind, mapped);
        assert!(out.taken);
        assert!(out.effects.is_empty(), "{:?}", out.effects);
    }
    let out = button(PointerKind::Up, false);
    assert!(out.taken);
    assert_eq!(kinds(&replies(&out.effects)), vec![ev("contextmenu", "b")]);
}

#[test]
fn a_secondary_release_requires_a_current_rightbutton_subscription() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<button id=b data-on=rightbutton>menu</button>",
        "3",
    );
    let (x, y) = h.element_centre("x", "b").unwrap();
    assert!(
        h.button("x", 2, PointerKind::Down, x, y, Mods::default(), false)
            .taken
    );
    h.handle(&delta_cmd(
        &[("s", "x")],
        "attr",
        Some("b"),
        Some("data-on"),
        "contextmenu",
    ));
    let out = h.button("x", 2, PointerKind::Up, x, y, Mods::default(), false);
    assert!(out.taken);
    assert!(out.effects.is_empty(), "{:?}", out.effects);
}

#[test]
fn a_wheel_on_another_surface_cannot_hover_during_capture() {
    let mut h = host();
    doc_at(
        &mut h,
        "x",
        &[],
        "<style>body{margin:0}div{height:20px}</style>\
         <div id=a data-on=contextmenu>menu</div><div id=b>after</div>",
        "3",
    );
    doc_at(
        &mut h,
        "y",
        &[("scroll", "1")],
        "<style>body{margin:0}div{height:20px}</style>\
         <div id=c>one</div><div id=d>two</div><div style='height:200px'></div>",
        "3",
    );
    for s in ["x", "y"] {
        h.handle(&cmd(
            &[
                ("a", "place"),
                ("s", s),
                ("c", "30"),
                ("r", "3"),
                ("v", "1"),
            ],
            "",
        ));
    }
    render(&mut h);
    let m = Mods::default();
    assert!(
        h.button("x", 2, PointerKind::Down, 10.0, 10.0, m, false)
            .taken
    );
    let wheel = h.wheel("y", 10.0, 10.0, 0.0, 20.0, m);
    assert!(wheel.taken);
    assert!(wheel.effects.is_empty(), "{:?}", wheel.effects);
    let up = h.button("x", 2, PointerKind::Up, 10.0, 30.0, m, false);
    assert!(up.taken);
    assert_eq!(kinds(&replies(&up.effects)), vec![ev("hover", "b")]);
}

#[test]
fn an_editing_host_renders_its_descendants_and_replaces_only_editable_text() {
    let mut h = host();
    let style = "<style>body{margin:0;background:#000;color:#fff;font:16px monospace}\
                 #lock{color:#f0f}</style>";
    let contents = "<span id=hidden style='display:none'>HIDDEN</span>\
                    <span id=lock contenteditable=false>LOCKED</span>one<br>two";
    doc_at(
        &mut h,
        "x",
        &[],
        &format!("{style}<div id=f data-on=input contenteditable>{contents}</div>"),
        "4",
    );
    doc_at(
        &mut h,
        "ref",
        &[],
        &format!("{style}<div><span id=lock>LOCKED</span>one<br>two</div>"),
        "4",
    );
    assert_eq!(h.frame("x").unwrap().rgba, h.frame("ref").unwrap().rgba);

    h.handle(&cmd(&[("a", "focus"), ("s", "x"), ("t", "f")], ""));
    let typed = h.key_bytes("x", b"x");
    assert!(typed.consumed);
    let events = replies(&typed.effects);
    assert_eq!(kinds(&events), vec![ev("input", "f")]);
    assert_eq!(body(&events[0].payload)["value"], "one\ntwox");

    render(&mut h);
    click(&mut h, "x", 2.0, 26.0);
    assert_eq!(h.text_field("x", "f"), Some(("one\ntwox".into(), 4)));

    assert!(h.key_pressed("x", "ctrl+a", "").consumed);
    let typed = h.key_bytes("x", b"z");
    assert!(typed.consumed);
    let events = replies(&typed.effects);
    assert_eq!(body(&events[0].payload)["value"], "z");

    h.handle(&delta_cmd(
        &[("s", "x")],
        "unattr",
        Some("f"),
        Some("contenteditable"),
        "",
    ));
    render(&mut h);
    assert_eq!(h.inspect("x", "hidden").unwrap()["text"], "HIDDEN");
    assert_eq!(h.inspect("x", "lock").unwrap()["text"], "LOCKED");
    doc_at(
        &mut h,
        "ref",
        &[],
        &format!("{style}<div><span id=lock>LOCKED</span>z</div>"),
        "4",
    );
    assert_eq!(h.frame("x").unwrap().rgba, h.frame("ref").unwrap().rgba);
}

/// As in a browser, a button pressed with the pointer takes focus without a
/// ring, and one focused from the keyboard or by the program shows it.
#[test]
fn a_clicked_button_shows_no_focus_ring() {
    let mut h = host();
    h.handle(&cmd(
        &[("a", "doc"), ("s", "x")],
        r#"<style>body{margin:0} button{display:block;width:100px;height:40px;border:0;background:#fff;outline:none} button:focus-visible{background:#f00}</style><button id="b">b</button><button id="c">c</button>"#,
    ));
    h.handle(&cmd(
        &[("a", "place"), ("s", "x"), ("c", "20"), ("r", "4")],
        "",
    ));
    render(&mut h);
    let red = |h: &Host, y: usize| {
        let f = h.frame("x").unwrap();
        let p = &f.rgba[(y * f.width as usize + 50) * 4..][..4];
        p[0] > 200 && p[1] < 50
    };
    for kind in [PointerKind::Move, PointerKind::Down, PointerKind::Up] {
        h.pointer("x", kind, 50.0, 20.0, Mods::default());
    }
    render(&mut h);
    assert!(!red(&h, 20), "a click shows the ring");
    h.handle(&cmd(&[("a", "focus"), ("s", "x"), ("t", "c")], ""));
    render(&mut h);
    assert!(red(&h, 60), "the program's focus shows no ring");
}
