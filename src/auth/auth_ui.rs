// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Per-output auth UI placement from auth_ui.cpp; does not replace or
//! authorize transitions in the secure session owner.
use super::auth_status::{AuthStatus, HEIGHT};
use crate::session::secure_container::SecureOutput;
use lawn_toolkit::base::geometry::{PointF, Rect};
pub fn panel_output(outputs: &[SecureOutput], pointer: PointF) -> Option<&SecureOutput> {
    outputs
        .iter()
        .find(|o| {
            let b = o.bounds;
            pointer.x >= b.x() as f64
                && pointer.x <= b.right() as f64
                && pointer.y >= b.y() as f64
                && pointer.y <= b.bottom() as f64
        })
        .or_else(|| outputs.iter().find(|o| o.primary))
        .or_else(|| outputs.first())
}
pub fn status_geometry(target: &SecureOutput, status: &AuthStatus) -> Rect {
    let o = target.bounds;
    let w = (status.preferred_width().ceil() as i32).min(o.width());
    let h = (HEIGHT as i32).min(o.height());
    Rect::new(o.right() - w, o.y(), w, h)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panel_opens_on_pointer_screen_both_edges_count_and_status_is_clipped() {
        let outputs = [
            SecureOutput {
                name: "left".into(),
                bounds: Rect::new(-40, 0, 40, 80),
                ..Default::default()
            },
            SecureOutput {
                name: "right".into(),
                bounds: Rect::new(0, 0, 60, 25),
                primary: true,
                ..Default::default()
            },
        ];
        let left = panel_output(&outputs, PointF::new(0., 25.)).unwrap();
        assert_eq!(left.name, "left");
        let right = panel_output(&outputs, PointF::new(61., 99.)).unwrap();
        assert_eq!(right.name, "right");
        assert!(panel_output(&[], PointF::default()).is_none());
        let s = AuthStatus {
            network_width: Some(16.),
            ..Default::default()
        };
        assert_eq!(status_geometry(left, &s), Rect::new(-22, 0, 22, 32));
        assert_eq!(status_geometry(right, &s), Rect::new(38, 0, 22, 25));
    }
}
