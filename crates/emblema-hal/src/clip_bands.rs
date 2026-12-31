//! Where a clip's shape lies, row by row, as a few rectangles.
//!
//! A clip that is not a rectangle on the axes is held in the stencil, and a draw
//! under it is tested against that at every pixel its geometry covers. A long thin
//! clip on a slant shows little of a draw many times its size, and what is refused is
//! not free: in one Rive animation 71 such draws covered eleven screens, a quarter of
//! one was seen, and testing the rest was a fifth of the frame on a Raspberry Pi 5.
//! A scissor refuses it before it is made into pixels.
//!
//! One rectangle around such a clip is nearly as large as the draw, so the shape is
//! taken in bands of [`BAND`] rows, each as wide as the shape is within it.
//!
//! This is about triangles and rectangles and nothing else; what is done with them is
//! [`crate::Batch::confine_to_clips`]. A rectangle too large costs time and one too
//! small loses part of the picture, so each is taken outward.

use crate::{Extent2D, Scissor};

/// Rows a band has. Even, and few enough bands that a tall target has not many.
///
/// On a Raspberry Pi 5 the animation above took 19.8 ms of GPU time with 256, 19.2
/// with 128 and 19.1 with 64.
const BAND: u32 = 128;

/// How far outside the target a corner may lie, in targets, before the arithmetic
/// here and the device's are not taken to agree on where an edge crosses it.
pub(crate) const FAR: f32 = 16.0;

/// Rows a target may have for its shapes to be taken: each has a rectangle a band.
const MOST_ROWS: u32 = 1 << 16;

/// Pixels a rectangle is widened by past those the shape touches.
///
/// The stencil refuses them, so they are only slack: for rounding, and for a driver
/// that writes the pixel beside a scissor (see [`crate::BatchDraw::splits_safely`]).
const MARGIN: u32 = 1;

/// A clip's shape on the target.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Shape {
    /// The pixels it touches, all of them within this.
    pub touched: Scissor,
    /// Around what each band of rows holds of it, from the top. No two share a row,
    /// and together they hold every pixel the shape touches.
    pub bands: Vec<Scissor>,
    /// The pixels its triangles cover on the target, about, and no less.
    pub area: u64,
}

/// What a band holds, in pixels: left, top, right and bottom.
type Span = [f64; 4];

const NOTHING: Span = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];

/// The shape `triangles` make on a target of `extent`, given in clip space, three
/// corners each. `None` where that is not known: a corner in perspective, far off the
/// target, or not a number, or a target of more than [`MOST_ROWS`].
pub(crate) fn shape(
    triangles: impl Iterator<Item = [[f32; 3]; 3]>,
    extent: Extent2D,
) -> Option<Shape> {
    if extent.width == 0 || extent.height == 0 || extent.height > MOST_ROWS {
        return None;
    }
    let (w, h) = (f64::from(extent.width), f64::from(extent.height));
    let mut spans = vec![NOTHING; extent.height.div_ceil(BAND) as usize];
    let mut area = 0.0;
    for corners in triangles {
        let near = |[x, y, w]: [f32; 3]| w == 1.0 && x.abs() <= FAR && y.abs() <= FAR;
        if !corners.into_iter().all(near) {
            return None;
        }
        // Clip space runs bottom to top against the target.
        let at = corners.map(|[x, y, _]| {
            [
                (f64::from(x) + 1.0) * 0.5 * w,
                (1.0 - f64::from(y)) * 0.5 * h,
            ]
        });
        let [a, b, c] = at;
        // One beside the target is none of it, and would widen what is.
        if at.iter().all(|p| p[0] < 0.0) || at.iter().all(|p| p[0] > w) {
            continue;
        }
        area += ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() * 0.5;
        let top = a[1].min(b[1]).min(c[1]).max(0.0);
        let bottom = a[1].max(b[1]).max(c[1]).min(h);
        if top > bottom {
            continue;
        }
        let row = |y: f64| (y as u32 / BAND) as usize;
        let last = row(bottom).min(spans.len() - 1);
        for (row, span) in spans.iter_mut().enumerate().take(last + 1).skip(row(top)) {
            let from = f64::from(row as u32 * BAND);
            let to = from + f64::from(BAND);
            // The corners inside the band and where the sides cross its edges are
            // the corners of what it holds of the triangle.
            for (p, q) in [(a, b), (b, c), (c, a)] {
                if (from..=to).contains(&p[1]) {
                    hold(span, p);
                }
                for edge in [from, to] {
                    if (p[1] < edge) != (q[1] < edge) {
                        let along = (edge - p[1]) / (q[1] - p[1]);
                        hold(span, [p[0] + (q[0] - p[0]) * along, edge]);
                    }
                }
            }
        }
    }

    // Outward to whole pixels and a margin, within the rows given.
    let outward = |[left, top, right, bottom]: Span, margin: f64, from: f64, to: f64| {
        let left = (left.floor() - margin).clamp(0.0, w);
        let right = (right.ceil() + margin).clamp(0.0, w);
        let top = (top.floor() - margin).clamp(from, to);
        let bottom = (bottom.ceil() + margin).clamp(from, to);
        if right <= left || bottom <= top {
            return Scissor::EMPTY;
        }
        Scissor::new(
            left as u32,
            top as u32,
            (right - left) as u32,
            (bottom - top) as u32,
        )
    };
    let mut around = NOTHING;
    let mut bands = Vec::with_capacity(spans.len());
    for (row, span) in spans.into_iter().enumerate() {
        if span[0] > span[2] {
            continue;
        }
        hold(&mut around, [span[0], span[1]]);
        hold(&mut around, [span[2], span[3]]);
        // Within the band's own rows, so that a pixel is in one of them.
        let from = f64::from(row as u32 * BAND);
        let band = outward(
            span,
            f64::from(MARGIN),
            from,
            (from + f64::from(BAND)).min(h),
        );
        if !band.is_empty() {
            bands.push(band);
        }
    }
    let touched = match around[0] > around[2] {
        true => Scissor::EMPTY,
        false => outward(around, 0.0, 0.0, h),
    };
    Some(Shape {
        touched,
        // What lies off the target is in the triangles and not in the bands.
        area: (area as u64).min(bands.iter().copied().map(pixels).sum()),
        bands,
    })
}

/// The rectangle with the margin around `area`, and nothing around nothing.
pub(crate) fn around(area: Scissor, extent: Extent2D) -> Scissor {
    if area.is_empty() {
        return area;
    }
    let (x, y) = (area.x.saturating_sub(MARGIN), area.y.saturating_sub(MARGIN));
    let right = area.right().saturating_add(MARGIN).min(extent.width);
    let bottom = area.bottom().saturating_add(MARGIN).min(extent.height);
    Scissor::new(x, y, right.saturating_sub(x), bottom.saturating_sub(y))
}

/// Whether bands of what lies in `area` could be no less than one box.
pub(crate) fn in_one_band(area: Scissor) -> bool {
    area.is_empty() || area.y / BAND == (area.bottom() - 1) / BAND
}

/// What `triangles` cover in clip space, counting twice what two of them do, and
/// without end where that is not known.
pub(crate) fn area(triangles: impl Iterator<Item = [[f32; 3]; 3]>) -> f64 {
    let mut sum = 0.0;
    for corners in triangles {
        if corners.iter().any(|corner| corner[2] != 1.0) {
            return f64::INFINITY;
        }
        let [a, b, c] = corners.map(|[x, y, _]| [f64::from(x), f64::from(y)]);
        sum += ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs();
    }
    sum * 0.5
}

fn hold(span: &mut Span, [x, y]: [f64; 2]) {
    *span = [
        span[0].min(x),
        span[1].min(y),
        span[2].max(x),
        span[3].max(y),
    ];
}

/// The pixels a rectangle holds.
pub(crate) fn pixels(of: Scissor) -> u64 {
    u64::from(of.width) * u64::from(of.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: Extent2D = Extent2D::new(400, 300);

    /// A triangle given in pixels.
    fn triangle(at: [[f32; 2]; 3]) -> [[f32; 3]; 3] {
        at.map(|[x, y]| [x / 200.0 - 1.0, 1.0 - y / 150.0, 1.0])
    }

    fn of(at: &[[[f32; 2]; 3]]) -> Shape {
        shape(at.iter().copied().map(triangle), TARGET).expect("a shape on the target")
    }

    /// Every pixel whose square touches the triangles is in one rectangle, and none
    /// is in two.
    #[test]
    fn the_bands_hold_the_shape_and_share_no_row() {
        let mut seed = 7u32;
        let mut next = |most: f32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * most
        };
        for _ in 0..60 {
            let at = [(); 3].map(|()| [next(600.0) - 100.0, next(500.0) - 100.0]);
            let shape = of(&[at]);
            for (above, below) in shape
                .bands
                .iter()
                .zip(&shape.bands[1.min(shape.bands.len())..])
            {
                assert!(above.y + above.height <= below.y, "{shape:?}");
            }
            for y in 0..TARGET.height {
                for x in 0..TARGET.width {
                    let held = shape.bands.iter().any(|b| {
                        (b.x..b.x + b.width).contains(&x) && (b.y..b.y + b.height).contains(&y)
                    });
                    if held {
                        continue;
                    }
                    for (dx, dy) in [(0.01, 0.01), (0.99, 0.01), (0.01, 0.99), (0.99, 0.99)] {
                        let p = [x as f32 + dx, y as f32 + dy];
                        let side = |a: [f32; 2], b: [f32; 2]| {
                            (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
                        };
                        let sides = [side(at[0], at[1]), side(at[1], at[2]), side(at[2], at[0])];
                        let inside =
                            sides.iter().all(|s| *s > 0.0) || sides.iter().all(|s| *s < 0.0);
                        assert!(!inside, "{at:?} covers {p:?}, outside {shape:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_slanted_shape_takes_less_than_its_box() {
        // A strip twenty wide from one corner to the other.
        let (a, b, c, d) = ([0.0, 0.0], [20.0, 0.0], [400.0, 300.0], [380.0, 300.0]);
        let shape = of(&[[a, b, c], [a, c, d]]);
        assert_eq!(shape.touched, Scissor::covering(TARGET));
        assert_eq!(shape.bands.len(), 3);
        let held: u64 = shape.bands.iter().copied().map(pixels).sum();
        assert!(held < 60_000, "{held} of 120000 pixels");
        assert_eq!(shape.area, 6000);
    }

    /// What is touched has no margin, and the box taken around it has one but at the
    /// target's edges.
    #[test]
    fn the_box_stands_off_the_shape() {
        let touched = of(&[[[50.0, 20.0], [90.0, 128.0], [50.0, 128.0]]]).touched;
        assert!(touched.x <= 50 && touched.right() >= 90, "{touched:?}");
        assert!(touched.width <= 42 && touched.height <= 110, "{touched:?}");
        let bounds = around(Scissor::new(50, 20, 40, 108), TARGET);
        assert_eq!(bounds, Scissor::new(49, 19, 42, 110));
        assert_eq!(
            around(Scissor::covering(TARGET), TARGET),
            Scissor::covering(TARGET)
        );
        assert!(around(Scissor::EMPTY, TARGET).is_empty());
    }

    /// A triangle beside the target does not widen what is on it, and a target too
    /// tall has no shapes.
    #[test]
    fn what_is_beside_the_target_is_left_out() {
        let on = [[50.0, 20.0], [90.0, 28.0], [50.0, 28.0]];
        let left = on.map(|[x, y]: [f32; 2]| [x - 300.0, y + 100.0]);
        let right = on.map(|[x, y]: [f32; 2]| [x + 400.0, y]);
        assert_eq!(of(&[left, on, right]), of(&[on]));
        let tall = Extent2D::new(64, MOST_ROWS + 1);
        assert_eq!(shape(std::iter::once(triangle(on)), tall), None);
    }

    #[test]
    fn what_is_off_the_target_is_nowhere() {
        let shape = of(&[[[-90.0, 10.0], [-10.0, 10.0], [-10.0, 90.0]]]);
        // The margin may leave a sliver, never more.
        assert!(shape.touched.width <= 1, "{shape:?}");
        let shape = of(&[[[10.0, 400.0], [60.0, 400.0], [60.0, 500.0]]]);
        assert!(shape.bands.is_empty(), "{shape:?}");
        assert!(shape.touched.is_empty());
    }

    #[test]
    fn a_corner_with_no_place_leaves_the_shape_unknown() {
        let good = triangle([[10.0, 10.0], [90.0, 10.0], [90.0, 90.0]]);
        for bad in [
            [0.0, 0.0, 0.5],
            [f32::NAN, 0.0, 1.0],
            [0.0, f32::INFINITY, 1.0],
            [FAR * 2.0, 0.0, 1.0],
        ] {
            let with = [good, [good[0], good[1], bad]];
            assert_eq!(shape(with.into_iter(), TARGET), None, "{bad:?}");
        }
        assert_eq!(shape([good].into_iter(), Extent2D::new(0, 9)), None);
    }
}
