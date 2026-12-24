// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source: src/wayland/protocols/surface_blur.cpp (ShapeBuilder/pathFromArray).
use lawn_toolkit::{
    base::geometry::{PointF, fuzzy_compare},
    ui::{
        geometry::PointF as UiPoint,
        path::{FillRule, Path},
    },
};
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Move,
    Line,
    Cubic,
    CubicData,
}
#[derive(Clone, Copy)]
struct Element {
    kind: Kind,
    point: PointF,
}
struct ShapeBuilder {
    elements: Vec<Element>,
    start: usize,
    require_move: bool,
}
impl ShapeBuilder {
    fn new() -> Self {
        Self {
            elements: vec![Element {
                kind: Kind::Move,
                point: PointF::default(),
            }],
            start: 0,
            require_move: false,
        }
    }
    fn last(&self) -> PointF {
        self.elements.last().unwrap().point
    }
    fn push(&mut self, kind: Kind, point: PointF) {
        self.elements.push(Element { kind, point });
    }
    fn move_to(&mut self, point: PointF) {
        self.require_move = false;
        if self.elements.last().unwrap().kind == Kind::Move {
            self.elements.last_mut().unwrap().point = point;
        } else {
            self.push(Kind::Move, point);
        }
        self.start = self.elements.len() - 1;
    }
    fn maybe_move_to(&mut self) {
        if self.require_move {
            self.push(Kind::Move, self.last());
            self.require_move = false;
        }
    }
    fn line_to(&mut self, point: PointF) {
        self.maybe_move_to();
        if !self.last().fuzzy_compare(point) {
            self.push(Kind::Line, point);
        }
    }
    fn cubic_to(&mut self, first: PointF, second: PointF, end: PointF) {
        self.maybe_move_to();
        if self.last().fuzzy_compare(first)
            && first.fuzzy_compare(second)
            && second.fuzzy_compare(end)
        {
            return;
        }
        self.push(Kind::Cubic, first);
        self.push(Kind::CubicData, second);
        self.push(Kind::CubicData, end);
    }
    fn close(&mut self) {
        if self.elements.len() == 1 && self.elements[0].kind == Kind::Move {
            return;
        }
        self.require_move = true;
        let first = self.elements[self.start].point;
        let last = self.last();
        if first == last {
            return;
        }
        if fuzzy_compare(first.x, last.x) && fuzzy_compare(first.y, last.y) {
            self.elements.last_mut().unwrap().point = first;
        } else {
            self.push(Kind::Line, first);
        }
    }
    fn path(&self) -> Path {
        let mut result = Path::new();
        result.fill_rule = FillRule::Winding;
        let ui = |point: PointF| UiPoint {
            x: point.x,
            y: point.y,
        };
        let mut i = 0;
        while i < self.elements.len() {
            let Element { kind, point } = self.elements[i];
            match kind {
                Kind::Move => result.move_to(ui(point)),
                Kind::Line => result.line_to(ui(point)),
                Kind::Cubic => {
                    result.cubic_to(
                        ui(point),
                        ui(self.elements[i + 1].point),
                        ui(self.elements[i + 2].point),
                    );
                    i += 2;
                }
                Kind::CubicData => {}
            }
            i += 1;
        }
        result
    }
}
pub fn path_from_array(bytes: &[u8]) -> Option<Path> {
    if bytes.len() % 4 != 0 || bytes.len() / 4 > 4096 {
        return None;
    }
    let values: Vec<i32> = bytes
        .chunks_exact(4)
        .map(|v| i32::from_ne_bytes(v.try_into().unwrap()))
        .collect();
    let mut i = 0;
    let mut path = ShapeBuilder::new();
    fn point(values: &[i32], i: &mut usize) -> PointF {
        let p = PointF::new(
            f64::from(values[*i]) / 256.,
            f64::from(values[*i + 1]) / 256.,
        );
        *i += 2;
        p
    }
    while i < values.len() {
        let command = values[i] as u32;
        i += 1;
        let points = match command {
            0 | 1 => 1,
            2 => 3,
            3 => 0,
            _ => return None,
        };
        if values.len() - i < points * 2 {
            return None;
        }
        match command {
            0 => path.move_to(point(&values, &mut i)),
            1 => path.line_to(point(&values, &mut i)),
            2 => {
                let a = point(&values, &mut i);
                let b = point(&values, &mut i);
                path.cubic_to(a, b, point(&values, &mut i));
            }
            3 => path.close(),
            _ => unreachable!(),
        }
    }
    Some(path.path())
}
