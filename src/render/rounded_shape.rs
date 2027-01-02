//! Original rounded_shape.{h,cpp}, kept in step with rounded_clip.glsl.
use lawn_toolkit::base::geometry::{PointF, RectF, SizeF};
use std::sync::atomic::{AtomicBool, Ordering};

static CONTINUOUS_CORNERS: AtomicBool = AtomicBool::new(true);
pub fn continuous_corners() -> bool {
    CONTINUOUS_CORNERS.load(Ordering::Relaxed)
}
pub fn set_continuous_corners(continuous: bool) {
    CONTINUOUS_CORNERS.store(continuous, Ordering::Relaxed);
}
pub fn continuous_corner_extent(radius: f64, half_size: f64) -> f64 {
    (radius * 1.5).clamp(0.0, half_size.max(0.0))
}
pub fn corner_extent(radius: f64, half_size: f64) -> f64 {
    if continuous_corners() {
        continuous_corner_extent(radius, half_size)
    } else {
        radius.clamp(0.0, half_size.max(0.0))
    }
}

/// Bounds in output coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundedShape {
    pub bounds: RectF,
    pub radius: f64,
    pub radius_scale: SizeF,
    pub excluded: bool,
}
impl Default for RoundedShape {
    fn default() -> Self {
        Self {
            bounds: RectF::default(),
            radius: 0.0,
            radius_scale: SizeF::new(1.0, 1.0),
            excluded: false,
        }
    }
}
impl RoundedShape {
    pub fn contains(&self, point: PointF) -> bool {
        let b = self.bounds;
        // The source deliberately includes right and bottom edges.
        if b.is_empty()
            || point.x < b.left()
            || point.x > b.right()
            || point.y < b.top()
            || point.y > b.bottom()
        {
            return false;
        }
        let rx = corner_extent(self.radius * self.radius_scale.width, b.width() / 2.0);
        let ry = corner_extent(self.radius * self.radius_scale.height, b.height() / 2.0);
        if rx <= 0.0 || ry <= 0.0 {
            return true;
        }
        let d = point - b.center();
        let x = (d.x.abs() - b.width() / 2.0 + rx).max(0.0) / rx;
        let y = (d.y.abs() - b.height() / 2.0 + ry).max(0.0) / ry;
        if continuous_corners() {
            x * x * x + y * y * y <= 1.0
        } else {
            x * x + y * y <= 1.0
        }
    }

    /// Signed distance, negative inside: original shader's roundedDistance.
    pub fn distance(&self, point: PointF) -> f64 {
        let half = PointF::new(self.bounds.width() / 2.0, self.bounds.height() / 2.0);
        let rx = corner_extent(self.radius * self.radius_scale.width, half.x);
        let ry = corner_extent(self.radius * self.radius_scale.height, half.y);
        let d = point - self.bounds.center();
        let ex = d.x.abs() - half.x;
        let ey = d.y.abs() - half.y;
        if rx <= 0.0 || ry <= 0.0 || ex + rx <= 0.0 || ey + ry <= 0.0 {
            return ex.max(ey);
        }
        let qx = (ex + rx) / rx;
        let qy = (ey + ry) / ry;
        if continuous_corners() {
            let l = (qx * qx * qx + qy * qy * qy).cbrt();
            (l - 1.0) * l * l / (qx * qx / rx).hypot(qy * qy / ry)
        } else {
            let l = qx.hypot(qy);
            (l - 1.0) * l / (qx / rx).hypot(qy / ry)
        }
    }
}

/// Disjoint logical painter strips covering the analytic outline fringe.
#[cfg(feature = "vulkan")]
pub(crate) fn outline_fringe_rects(shape: RoundedShape, width: f64, scale: f64) -> [RectF; 4] {
    let fringe = 0.5 / scale;
    let bounds = shape.bounds.adjusted(-fringe, -fringe, fringe, fringe);
    let bx = (bounds.width() / 2.)
        .min((shape.radius * shape.radius_scale.width).max(width / scale) + 2. * fringe);
    let by = (bounds.height() / 2.)
        .min((shape.radius * shape.radius_scale.height).max(width / scale) + 2. * fringe);
    [
        RectF::new(bounds.x(), bounds.y(), bounds.width(), by),
        RectF::new(bounds.x(), bounds.bottom() - by, bounds.width(), by),
        RectF::new(bounds.x(), bounds.y() + by, bx, bounds.height() - 2. * by),
        RectF::new(
            bounds.right() - bx,
            bounds.y() + by,
            bx,
            bounds.height() - 2. * by,
        ),
    ]
}
