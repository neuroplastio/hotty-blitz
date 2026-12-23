//! A whole frame is painted where the last one is kept, which is not cleared
//! first: nothing of the last one may show through what the next one leaves
//! transparent, however the two differ in size and in how they are painted.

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

fn show(h: &mut Host, html: &str, (cols, rows): (&str, &str)) {
    h.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], html));
    h.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", cols),
            ("r", rows),
            ("q", "2"),
        ],
        "",
    ));
    h.render_dirty(&mut |_, _, _| {});
}

#[test]
fn nothing_of_the_last_frame_shows_through_the_next() {
    const CLEAR: &str = "<style>body{margin:0;background:transparent}</style>";
    let full = format!("{CLEAR}<div style='background:#c33;width:2000px;height:2000px'></div>");
    let some = format!("{CLEAR}<p style='margin:30px;color:#fff'>text</p>");
    let faint = format!(
        "{CLEAR}<div style='background:rgb(0 0 255/.3);width:55px;height:70px;border-radius:9px'></div>"
    );
    let filtered = format!(
        "{CLEAR}<div style='filter:blur(3px);background:#3c3;margin:20px;width:40px;height:40px'></div>"
    );
    // The larger are painted with worker threads, the smaller without.
    let sizes = [("90", "50"), ("33", "7"), ("91", "49")];
    let mut h = host();
    for size in sizes {
        for html in [&some, &faint, &filtered, &some] {
            show(&mut h, &full, size);
            assert!(h.frame("x").unwrap().rgba.chunks(4).all(|p| p[3] == 255));
            for before in sizes {
                show(&mut h, &full, before);
                show(&mut h, html, size);
                let mut fresh = host();
                show(&mut fresh, html, size);
                let (a, b) = (h.frame("x").unwrap(), fresh.frame("x").unwrap());
                assert_eq!((a.width, a.height), (b.width, b.height));
                assert!(a.rgba == b.rgba, "{html} at {size:?} after {before:?}");
            }
        }
    }
}
