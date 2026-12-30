// SPDX-License-Identifier: BSD-3-Clause

use lawn_toolkit::base::geometry::{Point, Rect};

/// Conservative, parent-relative metadata, independent of sampled/committed
/// buffer availability. No strong scene or render-resource references.
#[derive(Clone, Copy)]
pub(super) struct RectangularProjection {
    bounds: Rect,
    // A bound on every descendant-to-parent path's sum of absolute offsets.
    // If that bound plus the live ancestry fits, Node::absolute_position's
    // leaf-to-root i32 additions cannot wrap. Unrepresentable bounds fall
    // back to traversal instead of saturating into an exclusion.
    path: Point,
    pub(super) has_surface: bool,
}

fn translated(rect: Rect, offset: Point) -> Option<Rect> {
    if rect.is_empty() {
        return Some(Rect::default());
    }
    let x = rect.x().checked_add(offset.x)?;
    let y = rect.y().checked_add(offset.y)?;
    rect.right().checked_add(offset.x)?;
    rect.bottom().checked_add(offset.y)?;
    Some(Rect::from_origin_size(Point::new(x, y), rect.size()))
}

fn union(a: Rect, b: Rect) -> Option<Rect> {
    if a.is_empty() {
        return Some(b);
    }
    if b.is_empty() {
        return Some(a);
    }
    let x = a.x().min(b.x());
    let y = a.y().min(b.y());
    Some(Rect::new(
        x,
        y,
        a.right().max(b.right()).checked_sub(x)?,
        a.bottom().max(b.bottom()).checked_sub(y)?,
    ))
}

impl RectangularProjection {
    pub(super) fn new(geometry: Rect, paints_body: bool, has_surface: bool) -> Option<Self> {
        Some(Self {
            bounds: if paints_body {
                geometry
            } else {
                Rect::default()
            },
            path: Point::new(geometry.x().checked_abs()?, geometry.y().checked_abs()?),
            has_surface,
        })
    }

    pub(super) fn include(&mut self, child: Self, parent_offset: Point) -> Option<()> {
        self.bounds = union(self.bounds, translated(child.bounds, parent_offset)?)?;
        self.path.x = self
            .path
            .x
            .max(child.path.x.checked_add(parent_offset.x.checked_abs()?)?);
        self.path.y = self
            .path
            .y
            .max(child.path.y.checked_add(parent_offset.y.checked_abs()?)?);
        self.has_surface |= child.has_surface;
        Some(())
    }

    pub(super) fn excludes_output(
        self,
        viewport: Rect,
        ancestors: impl IntoIterator<Item = Point>,
    ) -> bool {
        let mut path = self.path;
        let mut offset = Point::default();
        for parent in ancestors {
            let Some(x) = parent.x.checked_abs().and_then(|x| path.x.checked_add(x)) else {
                return false;
            };
            let Some(y) = parent.y.checked_abs().and_then(|y| path.y.checked_add(y)) else {
                return false;
            };
            path = Point::new(x, y);
            // The absolute path bound above also proves these additions safe.
            offset += parent;
        }
        translated(self.bounds, offset).is_some_and(|bounds| !bounds.intersects(viewport))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extreme_bounds_cannot_turn_a_conservative_projection_into_a_clip() {
        let mut parent = RectangularProjection::new(Rect::new(0, 0, 1, 1), false, false).unwrap();
        let left =
            RectangularProjection::new(Rect::new(-1_500_000_000, 0, 10, 10), true, false).unwrap();
        let right =
            RectangularProjection::new(Rect::new(1_500_000_000, 0, 10, 10), true, false).unwrap();
        parent.include(left, Point::default()).unwrap();
        assert!(parent.include(right, Point::default()).is_none());

        let leaf =
            RectangularProjection::new(Rect::new(1_500_000_000, 0, 20, 20), true, false).unwrap();
        assert!(!leaf.excludes_output(Rect::new(-100, 0, 10, 10), [Point::new(-1_500_000_000, 0)]));
    }
    #[test]
    fn projected_group_rejection_never_loses_an_intersecting_body() {
        let mut seed = 529u32;
        let mut next = |bound: i32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed % bound as u32) as i32
        };
        for _ in 0..4096 {
            let ancestor = Point::new(next(1000) - 500, next(1000) - 500);
            let group_offset = Point::new(next(1000) - 500, next(1000) - 500);
            let group = Rect::from_origin_size(group_offset, Rect::default().size());
            let viewport = Rect::new(next(1200) - 600, next(1200) - 600, 160, 120);
            let mut projection = RectangularProjection::new(group, false, false).unwrap();
            let mut intersects = false;
            for _ in 0..4 {
                let body = Rect::new(next(1600) - 800, next(1600) - 800, next(400), next(300));
                let child = RectangularProjection::new(body, true, false).unwrap();
                projection.include(child, group_offset).unwrap();
                // Independent oracle: the original node-to-root position
                // additions, then actual Rect construction/intersection.
                let placed =
                    Rect::from_origin_size(body.top_left() + group_offset + ancestor, body.size());
                intersects |= placed.intersects(viewport);
            }
            assert!(!projection.excludes_output(viewport, [ancestor]) || !intersects);
        }
    }
}
