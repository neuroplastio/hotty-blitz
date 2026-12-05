use hotty::Message;
use hotty_blitz::{Config, Host, Metrics, Mods};

#[test]
fn large_repeating_gradient_draws_visible_tiles() {
    let mut host = Host::new(Config {
        metrics: Metrics {
            cell_w: 10,
            cell_h: 20,
            scale: 1.0,
        },
        ..Config::default()
    });
    let cmd = |pairs: &[(&str, &str)], payload: &str| {
        Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
    };
    host.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2"), ("scroll", "1")], "<style>body{margin:0;background:white}.dots{width:200px;height:10000px;background:radial-gradient(red 2px,transparent 3px) 0 0 / 8px 8px}</style><div class=dots></div>"));
    host.handle(&cmd(
        &[
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "4"),
            ("q", "2"),
        ],
        "",
    ));
    host.render_dirty(&mut |_, _, _| {});
    let frame = host.frame("x").unwrap();
    let red = frame
        .rgba
        .chunks_exact(4)
        .filter(|p| p[0] > 200 && p[1] < 60 && p[2] < 60)
        .count();
    assert!(
        red > 100,
        "the visible dot tiles must render, got {red} red pixels"
    );
    assert!(
        host.wheel("x", 50.0, 40.0, 0.0, 400.0, Mods::default())
            .taken
    );
    host.end_gesture();
    host.render_dirty(&mut |_, _, _| {});
    let red_after_scroll = host
        .frame("x")
        .unwrap()
        .rgba
        .chunks_exact(4)
        .filter(|p| p[0] > 200 && p[1] < 60 && p[2] < 60)
        .count();
    assert!(
        red_after_scroll > 100,
        "newly visible dots must render, got {red_after_scroll} red pixels"
    );
}

/// A direction given as an angle runs through each tile, as `to right`
/// does, wherever the box is.
#[test]
fn an_angles_gradient_line_is_the_tiles() {
    let striped = |image: &str| {
        let mut host = Host::new(Config {
            metrics: Metrics {
                cell_w: 10,
                cell_h: 20,
                scale: 1.0,
            },
            ..Config::default()
        });
        let cmd = |pairs: &[(&str, &str)], payload: &str| {
            Message::new(pairs.iter().copied().collect(), payload.as_bytes().to_vec())
        };
        let doc = format!(
            "<style>body{{margin:0;background:white}}div{{position:absolute;left:40px;top:10px;\
             width:140px;height:60px;background:{image} 0 0 / 20px 20px}}</style><div></div>"
        );
        host.handle(&cmd(&[("a", "doc"), ("s", "x"), ("q", "2")], &doc));
        let place = [
            ("a", "place"),
            ("s", "x"),
            ("c", "20"),
            ("r", "4"),
            ("q", "2"),
        ];
        host.handle(&cmd(&place, ""));
        host.render_dirty(&mut |_, _, _| {});
        let frame = host.frame("x").unwrap();
        let (w, rgba) = (frame.width, frame.rgba.to_vec());
        // Whether the pixel at (x, y) of the box is red.
        move |x: u32, y: u32| {
            let at = (((y + 10) * w + x + 40) * 4) as usize;
            rgba[at] > 200 && rgba[at + 1] < 60
        }
    };
    // 4 px stripes every 20 across, then down.
    let across = striped("linear-gradient(90deg, red 4px, transparent 4px)");
    let down = striped("linear-gradient(180deg, red 4px, transparent 4px)");
    for (a, b) in [(0, 0), (1, 2), (6, 1)] {
        let (x, y) = (a * 20, b * 20);
        assert!(across(x + 1, y + 10) && !across(x + 10, y + 10), "{a},{b}");
        assert!(down(x + 10, y + 1) && !down(x + 10, y + 10), "{a},{b}");
    }
    // At 45 degrees the first half of the line is each tile's lower left.
    let diagonal = striped("linear-gradient(45deg, red 50%, transparent 50%)");
    for (a, b) in [(0, 0), (3, 1), (6, 2)] {
        let (x, y) = (a * 20, b * 20);
        assert!(diagonal(x + 3, y + 16), "{a},{b}");
        assert!(!diagonal(x + 16, y + 3), "{a},{b}");
    }
}
