//! An inline SVG's `<text>` draws its glyphs, as a browser draws them.

use hotty::Message;
use hotty_blitz::{Config, Host, Metrics};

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

/// How many pixels of the surface's frame are mostly red.
fn red(svg: &str) -> usize {
    let mut h = host();
    let html = format!("<style>body{{margin:0;background:#fff}}</style>{svg}");
    h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], &html));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "4"),
            ("q", "2"),
        ],
        "",
    ));
    h.render_dirty(&mut |_, _, _| {});
    let f = h.frame("x").unwrap();
    f.rgba
        .chunks(4)
        .filter(|p| p[0] > 180 && p[1] < 100 && p[2] < 100)
        .count()
}

#[test]
fn an_svg_rect_draws() {
    let n = red(r#"<svg width="200" height="80"><rect width="50" height="50" fill="red"/></svg>"#);
    assert!(n > 2000, "{n} red pixels");
}

#[test]
fn an_svg_text_draws_its_glyphs() {
    let n = red(
        r#"<svg width="200" height="80"><text x="5" y="60" font-size="50" font-family="sans-serif" fill="red">MMMM</text></svg>"#,
    );
    assert!(n > 500, "{n} red pixels");
}

#[test]
fn an_svg_text_with_no_family_draws_its_glyphs() {
    let n = red(
        r#"<svg width="200" height="80"><text x="5" y="60" font-size="50" fill="red">MMMM</text></svg>"#,
    );
    assert!(n > 500, "{n} red pixels");
}

#[test]
fn an_svg_text_takes_the_documents_font() {
    // The page's font size, with none on the text: a browser draws it 50px.
    let n = red(
        r#"<div style="font-size:50px"><svg width="200" height="80"><text x="5" y="60" fill="red">MMMM</text></svg></div>"#,
    );
    assert!(n > 500, "{n} red pixels");
}
