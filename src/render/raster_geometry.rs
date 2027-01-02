//! Pure raster compatibility geometry shared by native rendering adapters.
use lawn_toolkit::base::{
    geometry::{PointF, RectF, Size},
    transform::AffineTransform,
};

pub(super) type Vertex = [f32; 4];
pub(super) const TRIANGLES: [usize; 6] = [0, 1, 2, 2, 1, 3];
// Bound expanded geometry independently from the logical draw count.
pub(super) const MAX_VERTICES: usize = 1_048_576;

pub(super) struct RasterGeometry {
    pub origin: PointF,
    pub scale: f64,
    pub transform: u32,
    pub size: Size,
    pub precision_bits: u32,
}
impl RasterGeometry {
    pub(super) fn quad(
        &self,
        rect: RectF,
        geometry: &AffineTransform,
        mapping: &AffineTransform,
    ) -> Option<[Vertex; 6]> {
        let Self {
            scale,
            transform,
            size,
            origin,
            precision_bits,
        } = *self;
        let (w, h) = if transform == 1 || transform == 3 {
            (size.height, size.width)
        } else {
            (size.width, size.height)
        };
        let corners = [
            rect.top_left(),
            rect.top_right(),
            rect.bottom_left(),
            rect.bottom_right(),
        ];
        let mut verts = [[0.; 4]; 4];
        for (i, p) in corners.into_iter().enumerate() {
            let point = geometry.map(p) - origin;
            let (x, y) = (
                point.x * scale / f64::from(w),
                point.y * scale / f64::from(h),
            );
            let (x, y) = match transform {
                1 => (y, 1. - x),
                2 => (1. - x, 1. - y),
                3 => (1. - y, x),
                _ => (x, y),
            };
            let uv = mapping.map(PointF::new((i % 2) as f64, (i / 2) as f64));
            // Preserve EGL logical geometry; Vulkan's positive-height
            // top-left viewport needs y=-1 at the upper edge, not GLES +1.
            verts[i] = [
                (2. * x - 1.) as f32,
                (2. * y - 1.) as f32,
                uv.x as f32,
                uv.y as f32,
            ];
            if !verts[i].iter().all(|v| v.is_finite()) {
                return None;
            }
        }
        Self::preserve_source_horizontal_ties(&mut verts, size, precision_bits)?;
        Some(TRIANGLES.map(|i| verts[i]))
    }
    /// The source GLES framebuffer convention includes a horizontal edge
    /// at the physical *bottom* sample center, while a positive-height
    /// Vulkan viewport uses the physical *top* edge rule. This is observable
    /// for exact fractional-pixel boundaries (e.g. y=1.5), not for ordinary
    /// geometry. Move only such a raster-quantized horizontal tie to the next
    /// physical Y subpixel and maintain the original affine UV plane. Never
    /// translate the whole scene or change its non-tied sample coordinates.
    fn preserve_source_horizontal_ties(
        vertices: &mut [Vertex; 4],
        size: Size,
        precision_bits: u32,
    ) -> Option<()> {
        let width = f64::from(size.width);
        let height = f64::from(size.height);
        if width <= 0. || height <= 0. {
            return None;
        }
        // Vulkan's actual raster precision, bounded by our f32 vertex
        // representation. Framebuffer origin is an integer pixel offset.
        let grid = 2f64.powi(precision_bits.clamp(4, 24) as i32);
        let physical = vertices.map(|v| {
            [
                (f64::from(v[0]) + 1.) * width * 0.5,
                (f64::from(v[1]) + 1.) * height * 0.5,
                f64::from(v[2]),
                f64::from(v[3]),
            ]
        });
        let snapped = physical.map(|v| (v[1] * grid).round());
        let mut tied = [false; 4];
        for (a, b) in [(0, 1), (1, 3), (3, 2), (2, 0)] {
            if snapped[a] == snapped[b] && snapped[a].rem_euclid(grid) == grid * 0.5 {
                tied[a] = true;
                tied[b] = true;
            }
        }
        if !tied.into_iter().any(|v| v) {
            return Some(());
        }
        let dx1 = physical[1][0] - physical[0][0];
        let dy1 = physical[1][1] - physical[0][1];
        let dx2 = physical[2][0] - physical[0][0];
        let dy2 = physical[2][1] - physical[0][1];
        let determinant = dx1 * dy2 - dx2 * dy1;
        if determinant == 0. {
            // A degenerate quad has no covered sample, and no unique UV plane.
            return Some(());
        }
        let slope = |component: usize| {
            (dx1 * (physical[2][component] - physical[0][component])
                - dx2 * (physical[1][component] - physical[0][component]))
                / determinant
        };
        let du_dy = slope(2);
        let dv_dy = slope(3);
        for i in 0..4 {
            if !tied[i] {
                continue;
            }
            let desired = (snapped[i] + 1.) / grid;
            let mut y = (2. * desired / height - 1.) as f32;
            // f32 encoding may collapse extremely fine subpixel steps.
            // Find the smallest next representable value that genuinely
            // crosses the tie; reject rather than shifting another row.
            for _ in 0..4 {
                let actual = (f64::from(y) + 1.) * height * 0.5;
                if (actual * grid).round() > snapped[i] {
                    break;
                }
                y = y.next_up();
            }
            let actual = (f64::from(y) + 1.) * height * 0.5;
            let delta = actual - physical[i][1];
            if !delta.is_finite()
                || delta <= 0.
                || delta >= 0.5
                || (actual * grid).round() <= snapped[i]
            {
                return None;
            }
            vertices[i][1] = y;
            // Affine UV value at the moved vertex, so interpolation at
            // every original physical sample center remains unchanged.
            vertices[i][2] = (physical[i][2] + du_dy * delta) as f32;
            vertices[i][3] = (physical[i][3] + dv_dy * delta) as f32;
            if !vertices[i].iter().all(|f| f.is_finite()) {
                return None;
            }
        }
        Some(())
    }
    pub(super) fn grid(
        &self,
        points: &[PointF],
        columns: usize,
        rows: usize,
        mapping: &AffineTransform,
        inverted: bool,
    ) -> Option<Box<[Vertex]>> {
        let count = columns.checked_add(1)?.checked_mul(rows.checked_add(1)?)?;
        if columns == 0 || rows == 0 || count != points.len() || count > u16::MAX as usize {
            return None;
        }
        let (w, h) = if self.transform % 2 == 1 {
            (self.size.height, self.size.width)
        } else {
            (self.size.width, self.size.height)
        };
        let mut vertices = Vec::with_capacity(count);
        for (i, point) in points.iter().enumerate() {
            let point = *point - self.origin;
            let (x, y) = (
                point.x * self.scale / f64::from(w),
                point.y * self.scale / f64::from(h),
            );
            let (x, y) = match self.transform {
                1 => (y, 1. - x),
                2 => (1. - x, 1. - y),
                3 => (1. - y, x),
                _ => (x, y),
            };
            let uv = mapping.map(PointF::new(
                (i % (columns + 1)) as f64 / columns as f64,
                (i / (columns + 1)) as f64 / rows as f64,
            ));
            vertices.push([
                (2. * x - 1.) as f32,
                (2. * y - 1.) as f32,
                uv.x as f32,
                if inverted {
                    (1. - uv.y) as f32
                } else {
                    uv.y as f32
                },
            ]);
        }
        grid_triangle_vertices(&vertices, columns, rows, self.size, self.precision_bits)
    }
}
/// Source row-major grid indices, exact two-triangle diagonal per cell.
pub(super) fn grid_cells(columns: usize, rows: usize) -> impl Iterator<Item = [usize; 6]> {
    (0..rows).flat_map(move |row| {
        (0..columns).map(move |column| {
            let a = row * (columns + 1) + column;
            let b = a + 1;
            let c = a + columns + 1;
            [a, b, c, c, b, c + 1]
        })
    })
}

/// The source GLES horizontal half-pixel raster tie is the same convention
/// used by ordinary quads. For a non-affine mesh, move a shared vertex once
/// for the entire mesh and compensate each triangle's own affine UV plane.
/// Never move opposite copies of a shared edge independently.
pub(super) fn grid_triangle_vertices(
    vertices: &[Vertex],
    columns: usize,
    rows: usize,
    size: Size,
    precision_bits: u32,
) -> Option<Box<[Vertex]>> {
    let count = columns.checked_add(1)?.checked_mul(rows.checked_add(1)?)?;
    let expanded = columns.checked_mul(rows)?.checked_mul(6)?;
    if columns == 0
        || rows == 0
        || count != vertices.len()
        || count > u16::MAX as usize
        || expanded > MAX_VERTICES
        || size.is_empty()
        || vertices.iter().flatten().any(|value| !value.is_finite())
    {
        return None;
    }
    let width = f64::from(size.width);
    let height = f64::from(size.height);
    let grid = 2f64.powi(precision_bits.clamp(4, 24) as i32);
    let physical: Vec<_> = vertices
        .iter()
        .map(|v| {
            [
                (f64::from(v[0]) + 1.) * width * 0.5,
                (f64::from(v[1]) + 1.) * height * 0.5,
                f64::from(v[2]),
                f64::from(v[3]),
            ]
        })
        .collect();
    let snapped: Vec<_> = physical.iter().map(|v| (v[1] * grid).round()).collect();
    let mut tied = vec![false; count];
    for cell in grid_cells(columns, rows) {
        for tri in cell.chunks_exact(3) {
            for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
                if snapped[a] == snapped[b] && snapped[a].rem_euclid(grid) == grid * 0.5 {
                    tied[a] = true;
                    tied[b] = true;
                }
            }
        }
    }
    let mut moved_y = vec![None; count];
    for i in 0..count {
        if !tied[i] {
            continue;
        }
        let desired = (snapped[i] + 1.) / grid;
        let mut y = (2. * desired / height - 1.) as f32;
        for _ in 0..4 {
            let actual = (f64::from(y) + 1.) * height * 0.5;
            if (actual * grid).round() > snapped[i] {
                break;
            }
            y = y.next_up();
        }
        let actual = (f64::from(y) + 1.) * height * 0.5;
        let delta = actual - physical[i][1];
        if !delta.is_finite()
            || delta <= 0.
            || delta >= 0.5
            || (actual * grid).round() <= snapped[i]
        {
            return None;
        }
        moved_y[i] = Some((y, delta));
    }
    let mut result = Vec::with_capacity(expanded);
    for cell in grid_cells(columns, rows) {
        for tri in cell.chunks_exact(3) {
            let [a, b, c] = [physical[tri[0]], physical[tri[1]], physical[tri[2]]];
            let dx1 = b[0] - a[0];
            let dy1 = b[1] - a[1];
            let dx2 = c[0] - a[0];
            let dy2 = c[1] - a[1];
            let determinant = dx1 * dy2 - dx2 * dy1;
            if determinant == 0. {
                // Degenerate source triangles cover nothing; moving only
                // one vertex could otherwise create spurious fragments.
                continue;
            }
            let slope = |component: usize| {
                (dx1 * (c[component] - a[component]) - dx2 * (b[component] - a[component]))
                    / determinant
            };
            let du_dy = slope(2);
            let dv_dy = slope(3);
            for &index in tri {
                let mut vertex = vertices[index];
                if let Some((y, delta)) = moved_y[index] {
                    vertex[1] = y;
                    vertex[2] = (physical[index][2] + du_dy * delta) as f32;
                    vertex[3] = (physical[index][3] + dv_dy * delta) as f32;
                }
                if !vertex.iter().all(|value| value.is_finite()) {
                    return None;
                }
                result.push(vertex);
            }
        }
    }
    Some(result.into_boxed_slice())
}

/// Fractional backing allocation and exact visible content rectangle for
/// a logical private texture pass. Independent of output orientation.
pub(super) struct NestedTextureGeometry {
    pub size: Size,
    pub origin: PointF,
    pub content: RectF,
    coverage: lawn_toolkit::base::geometry::Rect,
    viewport_origin: PointF,
    scale: f64,
}
impl NestedTextureGeometry {
    pub(super) fn new(
        bounds: lawn_toolkit::base::geometry::Rect,
        viewport_origin: PointF,
        scale: f64,
    ) -> Option<Self> {
        if bounds.is_empty() || !scale.is_finite() || scale <= 0. {
            return None;
        }
        let device_rect = RectF::new(
            (f64::from(bounds.x()) - viewport_origin.x) * scale,
            (f64::from(bounds.y()) - viewport_origin.y) * scale,
            f64::from(bounds.width()) * scale,
            f64::from(bounds.height()) * scale,
        );
        let coverage = device_rect.to_enclosing_rect();
        let fractional = i32::from(scale != scale.floor());
        let size = Size::new(
            ((f64::from(bounds.width()) * scale).ceil() as i32).checked_add(fractional)?,
            ((f64::from(bounds.height()) * scale).ceil() as i32).checked_add(fractional)?,
        );
        if size.is_empty() {
            return None;
        }
        Some(Self {
            size,
            origin: viewport_origin
                + PointF::new(
                    f64::from(coverage.x()) / scale,
                    f64::from(coverage.y()) / scale,
                ),
            content: device_rect.translated(-f64::from(coverage.x()), -f64::from(coverage.y())),
            coverage,
            viewport_origin,
            scale,
        })
    }
    pub(super) fn repaint_scissor(
        &self,
        repaint: lawn_toolkit::base::geometry::Rect,
    ) -> lawn_toolkit::base::geometry::Rect {
        RectF::new(
            (f64::from(repaint.x()) - self.viewport_origin.x) * self.scale,
            (f64::from(repaint.y()) - self.viewport_origin.y) * self.scale,
            f64::from(repaint.width()) * self.scale,
            f64::from(repaint.height()) * self.scale,
        )
        .to_enclosing_rect()
        .translated(-self.coverage.x(), -self.coverage.y())
        .intersected(lawn_toolkit::base::geometry::Rect::from(self.size))
    }
}
