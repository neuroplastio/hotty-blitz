mod host;

use super::{Scene, paint::Backing};
use crate::{Config, Host, Metrics, Rect, surface::Frame};
use hotty::Message;

const SURFACE: &str = "canvas";
const CAMERA: [f64; 2] = [15.0, 10.0];
const MARGIN: u32 = 96;
const WHEEL: &str = "move hold";
const TILE_INSERTION: &str = "
    <div id=overlap class=canvas-tile data-on=click
         style='left:70px;top:37px;width:42px;height:24px;background:#a2dc4fbb'></div>
    <div id=exposed class=canvas-tile data-on=click
         style='left:198px;top:87px;width:45px;height:22px;background:#ed603ccc'></div>
";

fn canvas(camera: [f64; 2], wheel: &str, inserted: &str, extra_css: &str) -> String {
    let [x, y] = camera;
    let canvas_css = include_str!("canvas.css");
    format!(
        "<style>{canvas_css}
          body{{margin:0;background:#18212b;color:#e9e9eb;font:14px sans-serif}}
          #shell{{position:absolute;left:10px;top:10px;width:270px;height:165px;overflow:hidden}}
          #canvas{{position:absolute;left:20px;top:10px;width:260px;height:160px;background:#395361}}
          #first{{left:-20px;top:-10px;width:150px;height:90px;background:#f55d6980}}
          #glass{{left:25px;top:45px;width:20px;height:15px;background:#3167b5b3;pointer-events:none}}
          #edge{{left:172px;top:62px;width:140px;height:33px;background:#bd3a66bc}}
          #crop{{position:absolute;left:82px;top:54px;width:45px;height:36px;overflow:hidden}}
          #clipped{{left:-12px;top:10px;width:80px;height:36px;background:#8bedbb99}}
          #sentinel{{left:207px;top:37px;width:30px;height:32px}}
          #toolbar{{position:absolute;left:45px;top:30px;width:90px;height:30px;z-index:2;
                    background:#101923;opacity:.8;border-radius:4px;padding-left:9px}}
          #toolbar::before{{content:'▶ ';color:#d39c5e}}
          #toolbar svg{{position:absolute;right:4px;top:7px}}
          {extra_css}</style>
          <div id=shell><div id=canvas data-hotty-canvas data-on='wheel wheelend'
             data-wheel='{wheel}' data-release=stay style='--canvas-x:{x};--canvas-y:{y};--canvas-zoom:1.25'>
            <div class=canvas-tool></div>
            <div id=world class=canvas-world><div id=tiles class=canvas-tiles>
              <div id=first class=canvas-tile data-on=click></div>
              <div id=glass class=canvas-tile></div>
              <div id=edge class=canvas-tile data-on=click></div>
              <div id=crop><div id=clipped class=canvas-tile data-on=click></div></div>
              <i id=sentinel class=canvas-sentinel data-on=view data-view-margin='0px 5px'></i>
              {inserted}
            </div></div>
          </div><div id=toolbar data-on=click>Tools
            <svg width=16 height=16 viewBox='0 0 16 16'>
              <mask id=tool-mask maskUnits=userSpaceOnUse x=0 y=0 width=16 height=16
                    style='mask-type:alpha'><rect width=8 height=16 fill=white /></mask>
              <rect width=16 height=16 fill='#457bd0' mask='url(#tool-mask)' />
            </svg>
          </div></div>"
    )
}

fn cmd(pairs: &[(&str, &str)], payload: impl AsRef<[u8]>) -> Message {
    Message::new(pairs.iter().copied().collect(), payload.as_ref().to_vec())
}

fn placed(scale: f32, doc: &str) -> Host {
    let mut host = Host::new(Config {
        metrics: Metrics {
            cell_w: 8,
            cell_h: 8,
            scale,
        },
        ..Config::default()
    });
    let effects = host.handle(&cmd(&[("a", "q"), ("n", "1"), ("v", "0.12")], ""));
    host.pace(effects);
    host.handle(&cmd(&[("a", "doc"), ("s", SURFACE)], doc));
    host.handle(&cmd(
        &[
            ("a", "place"),
            ("s", SURFACE),
            ("c", &format!("{}", (400.0 * scale / 8.0) as u32)),
            ("r", &format!("{}", (240.0 * scale / 8.0) as u32)),
            ("pace", "1"),
        ],
        "",
    ));
    host.render_dirty(&mut |_, _, _| {});
    host
}

/// A fresh document with the camera already at the required pose, painted
/// through the normal full-frame renderer.
fn oracle(scale: f32, travel: [f64; 2], inserted: &str) -> Host {
    let camera = [CAMERA[0] + travel[0], CAMERA[1] + travel[1]];
    placed(scale, &canvas(camera, WHEEL, inserted, ""))
}

fn promote(host: &mut Host) -> Option<Scene> {
    let surface = &host.surfaces[SURFACE];
    let viewport = surface.doc.get_element_by_id(SURFACE).unwrap();
    Scene::promote(surface, &mut host.renderers, viewport, MARGIN)
}

fn pixel(frame: &Frame, x: i32, y: i32) -> [u8; 4] {
    if x < 0 || y < 0 || x as u32 >= frame.width || y as u32 >= frame.height {
        return [0; 4];
    }
    let start = (y as usize * frame.width as usize + x as usize) * 4;
    frame.rgba[start..start + 4].try_into().unwrap()
}

fn over(dst: [u8; 4], src: [u8; 4]) -> [u8; 4] {
    let remaining = 255 - u16::from(src[3]);
    // Vello CPU's lowp alpha_composite_inner uses Div255Ext::div_255
    // from vello_common when blending these premultiplied images.
    std::array::from_fn(|i| src[i] + ((u16::from(dst[i]) * remaining + 255) >> 8) as u8)
}

/// Source-over of the ordered premultiplied images in device coordinates,
/// with the same fixed clip for every moving pose.
fn flatten(backing: &Backing, offset: (i32, i32), size: (u32, u32)) -> Vec<u8> {
    compose(
        [&backing.below, &backing.moving, &backing.above],
        backing.clip,
        backing.origin,
        offset,
        size,
    )
}

fn compose(
    [below, moving, above]: [&Frame; 3],
    clip: Rect,
    (ox, oy): (i32, i32),
    offset: (i32, i32),
    size: (u32, u32),
) -> Vec<u8> {
    let (dx, dy) = offset;
    let mut rgba = Vec::with_capacity((size.0 * size.1 * 4) as usize);
    for y in 0..size.1 {
        for x in 0..size.0 {
            let (ix, iy) = (x as i32, y as i32);
            let mut px = pixel(below, ix, iy);
            if (clip.x..clip.x + clip.w).contains(&x) && (clip.y..clip.y + clip.h).contains(&y) {
                px = over(px, pixel(moving, ix - ox - dx, iy - oy - dy));
            }
            rgba.extend(over(px, pixel(above, ix, iy)));
        }
    }
    rgba
}

fn assert_pixels(got: &[u8], expected: &Frame, tolerance: u8, context: impl std::fmt::Debug) {
    assert_pixel_tolerance(got, expected, |_, _| tolerance, context);
}

fn assert_pixel_tolerance(
    got: &[u8],
    expected: &Frame,
    tolerance: impl Fn(u32, u32) -> u8,
    context: impl std::fmt::Debug,
) {
    assert_eq!(got.len(), expected.rgba.len(), "{context:?}");
    let w = expected.width as usize;
    let mismatches = got
        .chunks_exact(4)
        .zip(expected.rgba.chunks_exact(4))
        .enumerate()
        .filter(|(i, (a, b))| {
            let tolerance = tolerance((i % w) as u32, (i / w) as u32);
            a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > tolerance)
        });
    let mut mismatches = mismatches.peekable();
    if let Some((i, (a, b))) = mismatches.peek().copied() {
        panic!(
            "{context:?}: {} pixels differ, first at ({},{}) {a:?} vs {b:?}",
            mismatches.count(),
            i % w,
            i / w,
        );
    }
}

fn hit(host: &Host, at: (f32, f32)) -> Option<(Option<String>, f32, f32)> {
    let surface = &host.surfaces[SURFACE];
    let hit = surface.doc.hit(at.0, at.1)?;
    let mut node = Some(hit.node_id);
    let mut target = None;
    while let Some(id) = node {
        target = surface.id_of(id);
        if target.is_some() {
            break;
        }
        node = surface.doc.get_node(id)?.parent;
    }
    Some((target, hit.x, hit.y))
}

fn assert_hit(layered: &Host, full: &Host, at: (f32, f32), target: Option<&str>) {
    let layered = hit(layered, at);
    let full = hit(full, at);
    if target.is_none() && layered.is_none() && full.is_none() {
        return;
    }
    let (Some((a, ax, ay)), Some((b, bx, by))) = (&layered, &full) else {
        panic!("expected {target:?} at {at:?}, got {layered:?} vs {full:?}");
    };
    assert_eq!(b.as_deref(), target, "full paint target at {at:?}");
    assert_eq!(a, b, "split target at {at:?}");
    assert!(
        (ax - bx).abs() < 0.001 && (ay - by).abs() < 0.001,
        "{at:?} at {a:?}: local ({ax},{ay}) vs ({bx},{by})"
    );
}

#[test]
fn three_paint_runs_match_a_full_paint_under_a_fixed_clip() {
    for scale in [1.0, 1.6, 2.0] {
        let mut layered = oracle(scale, [0.0; 2], "");
        let surface = &layered.surfaces[SURFACE];
        let world = surface.doc.get_element_by_id("world").unwrap();
        let world = surface.doc.get_client_bounding_rect(world).unwrap();
        assert_eq!((world.width, world.height), (0.0, 0.0));
        let mut scene = promote(&mut layered).expect("the canvas binding and painter split");
        let frame = layered.frame(SURFACE).unwrap();
        let size = (frame.width, frame.height);
        let dev = |v: f64| (v * f64::from(scale)).round() as i32;
        let backing = &scene.backing;
        assert_eq!(
            backing.clip,
            Rect {
                x: dev(30.0) as u32,
                y: dev(20.0) as u32,
                w: dev(250.0) as u32,
                h: dev(155.0) as u32,
            }
        );
        assert_eq!(
            pixel(&backing.below, dev(90.0), dev(100.0)),
            [57, 83, 97, 255]
        );
        assert!(backing.moving.rgba.chunks_exact(4).any(|p| p[3] == 0));
        assert!(
            backing
                .moving
                .rgba
                .chunks_exact(4)
                .any(|p| (1..255).contains(&p[3]))
        );
        let toolbar = |x| pixel(&backing.above, dev(x), dev(52.0));
        assert!((1..255).contains(&toolbar(125.0)[3]));
        assert_ne!(toolbar(137.0), toolbar(125.0));
        assert_eq!(toolbar(145.0), toolbar(125.0));
        let world_point = (85.0, 92.5); // Through the pointer-events:none glass.
        let toolbar_point = (118.0, 52.0);
        for requested in [[0.0, 0.0], [-21.4, -10.6], [14.2, 17.7], [-35.8, 8.9]] {
            let offset = (dev(requested[0]), dev(requested[1]));
            assert_eq!(
                scene.binding.translation(requested, f64::from(scale)),
                Some([i64::from(offset.0), i64::from(offset.1)]),
                "rounding at scale {scale} for {requested:?}",
            );
            let rounded = [
                f64::from(offset.0) / f64::from(scale),
                f64::from(offset.1) / f64::from(scale),
            ];
            assert!(scene.translate(layered.surfaces.get_mut(SURFACE).unwrap(), offset));
            let full = oracle(scale, rounded, "");
            let composited = flatten(&scene.backing, offset, size);
            assert_pixels(
                &composited,
                full.frame(SURFACE).unwrap(),
                1,
                (scale, offset),
            );
            assert_hit(&layered, &full, toolbar_point, Some("toolbar"));
            let moved = |(x, y): (f32, f32)| (x + rounded[0] as f32, y + rounded[1] as f32);
            assert_hit(&layered, &full, moved(world_point), Some("first"));
            assert_hit(&layered, &full, moved((182.5, 123.75)), Some("clipped"));
            // This lies inside the clipped child's own box, just outside the
            // world-local clip that moves with it.
            assert_hit(&layered, &full, moved((141.25, 123.75)), Some("first"));
            assert_hit(&layered, &full, (282.0, 134.0), None);
        }
        assert!(!scene.translate(
            layered.surfaces.get_mut(SURFACE).unwrap(),
            (MARGIN as i32 + 1, 0),
        ));
        assert!(!scene.translate(
            layered.surfaces.get_mut(SURFACE).unwrap(),
            (0, -(MARGIN as i32 + 1)),
        ));
        assert_eq!(scene.offset, (dev(-35.8), dev(8.9)));
        scene.restore(layered.surfaces.get_mut(SURFACE).unwrap());
        let full = oracle(scale, [0.0; 2], "");
        assert_hit(&layered, &full, world_point, Some("first"));
    }
}

#[test]
fn promotion_declines_a_different_winning_expression_and_another_consumer() {
    // At the initial camera, this produces the same translate as the real
    // binding, including when feedback only translates.
    let other_expression = "#world{translate:calc((var(--hotty-translate-x,0) + 15)*1px)
                                             calc((var(--hotty-translate-y,0) + 10)*1px)}";
    let extra_consumer = "#canvas{opacity:calc(1 + var(--hotty-translate-x,0)*0.01)}";
    let full = oracle(1.0, [0.0; 2], "");
    for css in [other_expression, extra_consumer] {
        let mut host = placed(1.0, &canvas(CAMERA, WHEEL, "", css));
        assert_pixels(
            &host.frame(SURFACE).unwrap().rgba,
            full.frame(SURFACE).unwrap(),
            0,
            css,
        );
        assert!(promote(&mut host).is_none(), "{css}");
    }
}

#[test]
fn the_split_declines_effects_that_cross_it() {
    for css in [
        "#canvas{opacity:.9}",
        "#shell{border-radius:8px}",
        "#toolbar{mix-blend-mode:multiply}",
    ] {
        let mut host = placed(1.0, &canvas(CAMERA, WHEEL, "", css));
        assert!(promote(&mut host).is_none(), "{css}");
    }
}

fn assert_moving_damage(old: &[u8], moving: &Frame, changed: &[Rect]) {
    let updated = changed.iter().map(|r| r.w * r.h).sum::<u32>();
    assert!(updated > 0);
    assert!(updated * 3 < moving.width * moving.height, "{changed:?}");
    let mut dirty_pixels = 0;
    for (i, (a, b)) in old
        .chunks_exact(4)
        .zip(moving.rgba.chunks_exact(4))
        .enumerate()
    {
        if a != b {
            dirty_pixels += 1;
            let x = i as u32 % moving.width;
            let y = i as u32 / moving.width;
            assert!(
                changed
                    .iter()
                    .any(|r| { (r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y) }),
                "unreported pixel damage at ({x},{y}) in {changed:?}"
            );
        }
    }
    assert!(dirty_pixels > 0);
}

#[test]
fn visible_sentinel_and_inserted_tiles_keep_the_current_moving_pose() {
    let mut layered = oracle(1.0, [0.0; 2], "");
    let mut scene = promote(&mut layered).unwrap();
    let offset = (-26, 0);
    let size = (400, 240);
    let surface = layered.surfaces.get_mut(SURFACE).unwrap();
    assert!(
        !surface
            .view_heard
            .as_ref()
            .unwrap()
            .inside
            .contains_key("sentinel")
    );
    assert!(scene.translate(surface, offset));
    surface.find_view(true);
    assert!(
        surface
            .view_heard
            .as_ref()
            .unwrap()
            .inside
            .contains_key("sentinel")
    );

    let full_before = oracle(1.0, [-26.0, 0.0], "");
    assert_pixels(
        &flatten(&scene.backing, offset, size),
        full_before.frame(SURFACE).unwrap(),
        1,
        "before insertion",
    );
    let at = |x: f32, y: f32, dx: i32| (45.0 + x * 1.25 + dx as f32, 30.0 + y * 1.25);
    assert_hit(
        &layered,
        &full_before,
        at(80.0, 44.0, offset.0),
        Some("first"),
    );
    assert_hit(
        &layered,
        &full_before,
        at(205.0, 103.0, offset.0),
        Some("canvas"),
    );

    let stationary = |scene: &Scene| {
        [&scene.backing.below, &scene.backing.above].map(|r| (r.generation, r.rgba.clone()))
    };
    let still = stationary(&scene);
    let old_moving = scene.backing.moving.rgba.clone();
    let surface = layered.surfaces.get_mut(SURFACE).unwrap();
    surface
        .delta("append", Some("tiles"), None, TILE_INSERTION)
        .unwrap();
    surface.resolve();
    let changed = scene
        .repaint(surface, &mut layered.renderers)
        .expect("local tile damage");
    assert_eq!(stationary(&scene), still);
    assert_eq!(scene.offset, offset);
    assert!(changed[0].is_none() && changed[2].is_none());
    assert_moving_damage(
        &old_moving,
        &scene.backing.moving,
        changed[1].as_deref().unwrap(),
    );

    for offset in [offset, (-37, 0)] {
        assert!(scene.translate(layered.surfaces.get_mut(SURFACE).unwrap(), offset));
        let full = oracle(1.0, [f64::from(offset.0), 0.0], TILE_INSERTION);
        assert_pixels(
            &flatten(&scene.backing, offset, size),
            full.frame(SURFACE).unwrap(),
            1,
            ("after insertion", offset),
        );
        assert_hit(&layered, &full, at(80.0, 44.0, offset.0), Some("overlap"));
        assert_hit(&layered, &full, at(205.0, 103.0, offset.0), Some("exposed"));
        assert_hit(&layered, &full, (118.0, 52.0), Some("toolbar"));
    }
}
