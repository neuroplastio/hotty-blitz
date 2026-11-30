//! An inline `<svg>` whose overflow is visible repaints what it draws past
//! its box when that changes, as it paints it on a full frame.

mod common;
use common::delta_cmd;
use hotty::Message;
use hotty_blitz::{Config, Host, Metrics};

fn cmd(pairs: &[(&str, &str)], payload: &str) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
}

/// The red pixels left of x=90 and right of it, after the rect, drawn far
/// past its one-pixel svg at x=20, moves to x=100. `sibling` shares the
/// svg's positioned parent.
fn moved(sibling: &str) -> (usize, usize) {
    let mut h = Host::new(Config {
        metrics: Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 1.0,
        },
        ..Config::default()
    });
    let html = format!(
        r##"<style>body{{margin:0;background:#fff}}</style><div style="position:absolute;left:0;top:0;width:400px;height:300px"><svg style="position:absolute;left:0;top:0;overflow:visible" width="1" height="1"><rect id="r" x="20" y="100" width="50" height="50" fill="none" stroke="#ff0000" stroke-width="4"/></svg>{sibling}</div>"##
    );
    h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], &html));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "40"),
            ("r", "15"),
            ("q", "2"),
        ],
        "",
    ));
    h.render_dirty(&mut |_, _, _| {});
    h.handle(&delta_cmd(
        &[("s", "x"), ("q", "2")],
        "attr",
        Some("r"),
        Some("x"),
        "100",
    ));
    h.render_dirty(&mut |_, _, _| {});
    let f = h.frame("x").unwrap();
    let w = f.width as usize;
    let red = |left: bool| {
        f.rgba
            .chunks(4)
            .enumerate()
            .filter(|(i, p)| (i % w < 90) == left && p[0] > 180 && p[1] < 100 && p[2] < 160)
            .count()
    };
    (red(true), red(false))
}

#[test]
fn an_svgs_overflow_repaints_where_it_moves_from_and_to() {
    for sibling in [
        "",
        r#"<div style="position:absolute;left:80px;top:80px;width:300px;height:200px;background:rgba(0,0,200,0.04)"></div>"#,
    ] {
        let (left, right) = moved(sibling);
        assert_eq!(left, 0, "the old stroke stays, beside {sibling:?}");
        assert!(
            right > 500,
            "{right} red pixels where it moved, beside {sibling:?}"
        );
    }
}
