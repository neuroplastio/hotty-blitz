//! The compositor: views over each other in premultiplied RGBA, on the CPU.
//! Samples pixel centres, and keeps the fractional origin of a destination
//! all the way through the inverse mapping.
use super::plan::View;
use crate::Frame;
use rayon::prelude::*;

pub(super) fn visible(v: &View, s: f32, w: u32, h: u32) -> bool {
    let [x, y, a, b] = v.r;
    v.alpha > 0. && x * s < w as f32 && y * s < h as f32 && x + a > 0. && y + b > 0.
}

/// Integer clip edges select exactly the pixel centres the CPU samples.
/// Preserve fractional placement separately for texture sampling.
pub(super) fn bounds(v: &View, s: f32, w: u32, h: u32) -> Option<crate::Rect> {
    let [x, y, a, b] = v.r.map(|n| n * s);
    let [cx, cy, cw, ch] = v.clip.unwrap_or(v.r).map(|n| n * s);
    let edge = |p: f32| (p - 0.5).ceil() as u32;
    let x0 = edge(x.max(cx));
    let y0 = edge(y.max(cy));
    let x1 = edge((x + a).min(cx + cw)).min(w);
    let y1 = edge((y + b).min(cy + ch)).min(h);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(crate::Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

struct Blit<'a> {
    f: Option<&'a Frame>,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    x: f32,
    y: f32,
    sx: f32,
    sy: f32,
    alpha: u32,
}

fn mix(a: u32, b: u32, t: u32) -> u32 {
    let pair = |a: u32, b: u32| {
        (((a & 0xff00ff) * (256 - t) + (b & 0xff00ff) * t + 0x800080) >> 8) & 0xff00ff
    };
    pair(a, b) | (pair(a >> 8, b >> 8) << 8)
}
fn over(dst: u32, src: u32, opacity: u32) -> u32 {
    let src = if opacity == 256 {
        src
    } else {
        mix(0, src, opacity)
    };
    let alpha = src >> 24;
    if alpha == 255 {
        return src;
    }
    src.wrapping_add(mix(dst, 0, alpha + (alpha >> 7)))
}
fn pos(x: f32, max: usize) -> (usize, usize, u32) {
    let x = x.clamp(0., max as f32);
    let i = x as usize;
    (i, (i + 1).min(max), ((x - i as f32) * 256.) as u32)
}
fn sample(row: &[u8], x: usize) -> u32 {
    u32::from_le_bytes(row[4 * x..4 * x + 4].try_into().unwrap())
}

impl Blit<'_> {
    fn line(&self, row: &mut [u8], j: usize) {
        if j < self.y0 || j >= self.y1 {
            return;
        }
        let Some(f) = self.f else {
            // A hole for the terminal's cells, at this view's place in the
            // order: what is drawn later still covers them.
            for pixel in row[self.x0 * 4..self.x1 * 4].as_chunks_mut::<4>().0 {
                *pixel = mix(u32::from_le_bytes(*pixel), 0, self.alpha).to_le_bytes();
            }
            return;
        };
        let (y0, y1, t) = pos(
            (j as f32 + 0.5 - self.y) * self.sy - 0.5,
            f.height as usize - 1,
        );
        let width = f.width as usize;
        let a = &f.rgba[y0 * width * 4..];
        let b = &f.rgba[y1 * width * 4..];
        for (i, p) in row[self.x0 * 4..self.x1 * 4]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            let (l, r, u) = pos(
                ((self.x0 + i) as f32 + 0.5 - self.x) * self.sx - 0.5,
                width - 1,
            );
            let top = mix(sample(a, l), sample(a, r), u);
            let src = if t == 0 {
                top
            } else {
                mix(top, mix(sample(b, l), sample(b, r), u), t)
            };
            let dst = u32::from_le_bytes(*p);
            p.copy_from_slice(&over(dst, src, self.alpha).to_le_bytes());
        }
    }
}

pub(super) fn compose(
    buf: &mut Vec<u8>,
    w: u32,
    h: u32,
    s: f32,
    layers: &[(&View, Option<&Frame>)],
    ground: [u8; 4],
) {
    if w == 0 || h == 0 {
        return;
    }
    buf.resize(w as usize * h as usize * 4, 0);
    let mut blits = Vec::new();
    for &(v, f) in layers {
        if f.is_some_and(|f| f.width == 0 || f.height == 0) || !visible(v, s, w, h) {
            continue;
        }
        let [x, y, a, b] = v.r.map(|n| n * s);
        let Some(r) = bounds(v, s, w, h) else {
            continue;
        };
        let [x0, y0, x1, y1] = [r.x, r.y, r.x + r.w, r.y + r.h].map(|n| n as usize);
        blits.push(Blit {
            f,
            x0,
            x1,
            y0,
            y1,
            x,
            y,
            sx: f.map_or(0., |f| f.width as f32 / a),
            sy: f.map_or(0., |f| f.height as f32 / b),
            alpha: (v.alpha * 256.) as u32,
        });
    }
    buf.par_chunks_mut(w as usize * 4)
        .enumerate()
        .with_min_len(24)
        .for_each(|(j, row)| {
            row.as_chunks_mut::<4>().0.fill(ground);
            for b in &blits {
                b.line(row, j);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_origin_and_clip() {
        let f = Frame {
            width: 2,
            height: 1,
            rgba: vec![0, 0, 0, 255, 255, 255, 255, 255],
            generation: 0,
            timings: Default::default(),
        };
        let mut buf = vec![];
        let mut v: View = serde_json::from_str(r#"{"id":"a","r":[0.5,0,2,1]}"#).unwrap();
        compose(&mut buf, 3, 1, 1., &[(&v, Some(&f))], [0; 4]);
        assert_eq!(&buf[4..8], &[128, 128, 128, 255]);
        v.clip = Some([0., 0., 1., 1.]);
        compose(&mut buf, 3, 1, 1., &[(&v, Some(&f))], [0; 4]);
        assert_eq!(&buf[4..8], &[0; 4]);
    }

    #[test]
    fn native_hole_erases_its_backing_but_never_an_overlay() {
        let source = Frame {
            width: 1,
            height: 1,
            rgba: vec![255, 0, 0, 255],
            generation: 0,
            timings: Default::default(),
        };
        let hole: View = serde_json::from_str(r#"{"id":"cells","r":[1,0,2,1]}"#).unwrap();
        let mut above = hole.clone();
        above.r = [2., 0., 1., 1.];
        let mut pixels = vec![];
        compose(
            &mut pixels,
            4,
            1,
            1.,
            &[(&hole, None), (&above, Some(&source))],
            [25, 26, 27, 255],
        );
        assert_eq!(
            pixels,
            [25, 26, 27, 255, 0, 0, 0, 0, 255, 0, 0, 255, 25, 26, 27, 255]
        );
    }
}
