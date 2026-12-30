//! Pure output-layout geometry: no I/O, so it is testable on its own
//! (`rustc --test geometry.rs`).
//!
//! A wlroots virtual pointer's absolute position is given against an
//! extent, which the compositor normalizes over the output layout's
//! bounding rectangle and then offsets by that rectangle's origin. The
//! origin is not necessarily 0,0: a monitor left of or above the primary
//! makes it negative, and a layout may also start at a positive one.

/// A rectangle on the output layout, in layout pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    /// Non-empty, and its right and bottom edges fit an `i32`.
    fn is_valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && i64::from(self.x) + i64::from(self.width) <= i64::from(i32::MAX)
            && i64::from(self.y) + i64::from(self.height) <= i64::from(i32::MAX)
    }
}

/// The bounding box of the valid rectangles in `rects`, or `None` if there
/// are none or the box does not fit `i32`.
pub fn bounding_box(rects: &[Rect]) -> Option<Rect> {
    let mut bounds: Option<(i64, i64, i64, i64)> = None;
    for rect in rects.iter().filter(|rect| rect.is_valid()) {
        let (left, top) = (i64::from(rect.x), i64::from(rect.y));
        let right = left + i64::from(rect.width);
        let bottom = top + i64::from(rect.height);
        bounds = Some(match bounds {
            None => (left, top, right, bottom),
            Some((l, t, r, b)) => (l.min(left), t.min(top), r.max(right), b.max(bottom)),
        });
    }
    let (left, top, right, bottom) = bounds?;
    Some(Rect {
        x: i32::try_from(left).ok()?,
        y: i32::try_from(top).ok()?,
        width: i32::try_from(right - left).ok()?,
        height: i32::try_from(bottom - top).ok()?,
    })
}

/// One axis of [`absolute_motion`]: the target's point at `normalized`,
/// relative to the layout's origin, clamped into the layout's extent.
fn axis(
    target_origin: i32,
    target_extent: i32,
    layout_origin: i32,
    layout_extent: i32,
    normalized: f32,
) -> u32 {
    let position = f64::from(target_origin)
        + f64::from(normalized.clamp(0.0, 1.0)) * f64::from(target_extent - 1)
        - f64::from(layout_origin);
    position.clamp(0.0, f64::from(layout_extent - 1)) as u32
}

/// The `(x, y, x_extent, y_extent)` of a virtual pointer's `motion_absolute`
/// for the point (`x`, `y`), 0 to 1 across `target`, with `layout` the
/// output layout's bounding box. `None` for a bad rectangle or non-finite input.
pub fn absolute_motion(target: Rect, layout: Rect, x: f32, y: f32) -> Option<(u32, u32, u32, u32)> {
    if !target.is_valid() || !layout.is_valid() || !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some((
        axis(target.x, target.width, layout.x, layout.width, x),
        axis(target.y, target.height, layout.y, layout.height, y),
        layout.width as u32,
        layout.height as u32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn negative_origin_left_and_above() {
        let left = rect(-1920, -1080, 1920, 1080);
        let main = rect(0, 0, 1920, 1080);
        let layout = bounding_box(&[left, main]).unwrap();
        assert_eq!(layout, rect(-1920, -1080, 3840, 2160));
        assert_eq!(
            absolute_motion(left, layout, 0.0, 0.0),
            Some((0, 0, 3840, 2160))
        );
        assert_eq!(
            absolute_motion(main, layout, 0.0, 0.0),
            Some((1920, 1080, 3840, 2160))
        );
        assert_eq!(
            absolute_motion(main, layout, 1.0, 1.0),
            Some((3839, 2159, 3840, 2160))
        );
    }

    #[test]
    fn positive_origin() {
        let a = rect(100, 50, 800, 600);
        let b = rect(900, 50, 800, 600);
        let layout = bounding_box(&[a, b]).unwrap();
        assert_eq!(layout, rect(100, 50, 1600, 600));
        assert_eq!(
            absolute_motion(a, layout, 0.0, 0.0),
            Some((0, 0, 1600, 600))
        );
        assert_eq!(
            absolute_motion(b, layout, 1.0, 1.0),
            Some((1599, 599, 1600, 600))
        );
    }

    #[test]
    fn zero_origin_matches_previous_mapping() {
        let layout = rect(0, 0, 1920, 1080);
        let target = rect(100, 200, 400, 300);
        assert_eq!(bounding_box(&[layout]), Some(layout));
        assert_eq!(
            absolute_motion(target, layout, 0.5, 0.5),
            Some((299, 349, 1920, 1080))
        );
        assert_eq!(
            absolute_motion(target, layout, 0.0, 1.0),
            Some((100, 499, 1920, 1080))
        );
    }

    #[test]
    fn finite_out_of_range_clamps() {
        let layout = rect(0, 0, 1920, 1080);
        assert_eq!(
            absolute_motion(layout, layout, 5.0, -3.0),
            Some((1919, 0, 1920, 1080))
        );
        let outside = rect(4000, -500, 100, 100);
        assert_eq!(
            absolute_motion(outside, layout, 0.0, 0.0),
            Some((1919, 0, 1920, 1080))
        );
    }

    #[test]
    fn invalid_or_nonfinite_fails() {
        let layout = rect(0, 0, 1920, 1080);
        for (x, y) in [
            (f32::NAN, 0.5),
            (0.5, f32::NAN),
            (f32::INFINITY, 0.0),
            (0.0, f32::NEG_INFINITY),
        ] {
            assert_eq!(absolute_motion(layout, layout, x, y), None);
        }
        assert_eq!(absolute_motion(rect(0, 0, 0, 10), layout, 0.5, 0.5), None);
        assert_eq!(absolute_motion(layout, rect(0, 0, 10, -1), 0.5, 0.5), None);
        assert_eq!(bounding_box(&[]), None);
        assert_eq!(bounding_box(&[rect(0, 0, 0, 0), rect(5, 5, -1, 3)]), None);
        assert_eq!(
            bounding_box(&[rect(i32::MIN, 0, 1, 1), rect(i32::MAX - 1, 0, 1, 1)]),
            None
        );
    }
}
