// SPDX-License-Identifier: BSD-3-Clause
//! Bilateral feedback evidence for ordinary output quads only. No samples
//! are acquired, and no participants are created or completed by this walk.
use super::{
    node::{Node, NodeView, OutputClip},
    node_behavior::{ColorNode, PlainNode},
    surface_node::{SurfaceNode, SurfaceTexture},
};
use crate::render::{
    presentation::{PresentationContent, PresentationSubmission},
    renderer::{OrdinaryOutputQuads, OrdinaryRaster, Renderer},
};
use lawn_toolkit::base::{geometry::Rect, region::Region};
use std::{collections::HashMap, rc::Rc};

struct Body {
    quad: OrdinaryRaster,
    logical: Rect,
    participant: Option<Rc<PresentationContent>>,
}
impl PartialEq for Body {
    fn eq(&self, other: &Self) -> bool {
        self.logical == other.logical
            && self.quad == other.quad
            && self.participant.as_ref().map(Rc::as_ptr)
                == other.participant.as_ref().map(Rc::as_ptr)
    }
}

pub(super) struct Evidence {
    bodies: Vec<Body>,
    incoming: PresentationSubmission,
    mutations: u64,
}

impl Evidence {
    pub(super) fn before(root: &NodeView, renderer: &dyn Renderer, viewport: Rect) -> Option<Self> {
        let incoming = renderer.state().presentation_submission.as_ref()?;
        let projection = renderer.ordinary_output_quads()?;
        let bodies = snapshot(root, viewport, projection)?;
        bodies
            .iter()
            .any(|b| b.participant.is_some())
            .then(|| Self {
                bodies,
                incoming: incoming.clone(),
                mutations: Node::control_mutation_epoch(),
            })
    }

    pub(super) fn finish(
        self,
        root: &NodeView,
        renderer: &mut dyn Renderer,
        viewport: Rect,
    ) -> bool {
        // Node geometry alone is not an identity epoch. For example a texture
        // can be replaced by a different source size, or a surface receipt
        // rebound to a new Rc, without invalidating logical paint bounds.
        if self.mutations != Node::control_mutation_epoch()
            || renderer
                .ordinary_output_quads()
                .and_then(|q| snapshot(root, viewport, q))
                .as_ref()
                != Some(&self.bodies)
        {
            return false;
        }
        let Some(submission) = &mut renderer.state_mut().presentation_submission else {
            return false;
        };
        let mut possible = Region::default();
        let mut interior = Region::default();
        let mut legacy_cover = Region::default();
        // A commit can be sampled at more than one location. One witnessed
        // visible occurrence wins; all must be hidden for a negative proof.
        struct Verdict {
            seen: bool,
            all_hidden: bool,
            legacy_removed: bool,
        }
        let mut verdicts = HashMap::new();
        for body in self.bodies.iter().rev() {
            if let Some(p) = &body.participant {
                let v = verdicts.entry(Rc::as_ptr(p)).or_insert(Verdict {
                    seen: false,
                    all_hidden: true,
                    legacy_removed: false,
                });
                v.seen |= !Region::from(body.quad.interior)
                    .subtracted(&possible)
                    .is_empty();
                v.all_hidden &= Region::from(body.quad.possible)
                    .subtracted(&interior)
                    .is_empty();
                // Same logical rule as the public targetless helper only
                // for inconclusive edges; uncertainty is not presentation.
                v.legacy_removed |=
                    !body.logical.is_empty() && legacy_cover.contains_rect(body.logical);
            }
            possible += Region::from(body.quad.possible);
            interior += Region::from(body.quad.interior);
            legacy_cover += Region::from(body.logical);
        }
        for body in self.bodies {
            if let Some(p) = body.participant {
                if let Some(v) = verdicts.remove(&Rc::as_ptr(&p)) {
                    if !self.incoming.contains(Some(&p))
                        && !v.seen
                        && (v.all_hidden || v.legacy_removed)
                    {
                        submission.remove(&p);
                    }
                }
            }
        }
        true
    }
}

fn snapshot(
    root: &NodeView,
    viewport: Rect,
    projection: &dyn OrdinaryOutputQuads,
) -> Option<Vec<Body>> {
    fn visit(
        n: &NodeView,
        vp: Rect,
        q: &dyn OrdinaryOutputQuads,
        bodies: &mut Vec<Body>,
        budget: &mut usize,
    ) -> Option<()> {
        *budget = budget.checked_sub(1)?;
        // Do not ask user-defined hooks about the behavior they implement.
        // This fast path knows the traversal only for plain groups, leaf
        // solid fills and plain mapped opaque 2D surface leaves.
        let plain = n.behavior::<PlainNode>().is_some();
        let color = n.behavior::<ColorNode>();
        let surface = n.behavior::<SurfaceNode>();
        if !plain && color.is_none() && surface.is_none() {
            return None;
        }
        if !n.is_visible() {
            return Some(());
        }
        match n.clip_for_output(|| vp) {
            OutputClip::Rejected => return Some(()),
            OutputClip::Shader(_) => return None,
            OutputClip::Unclipped => {}
        }
        if n.is_promoted_to_overlay() || n.has_non_default_color_description() {
            return None;
        }
        let children = n.children();
        if plain {
            for child in children {
                child.with(|n| visit(n, vp, q, bodies, budget))??;
            }
            return Some(());
        }
        if !children.is_empty() {
            return None;
        } // Includes covered-parent and replay shortcuts.
        let target = n.absolute_geometry();
        if target.is_empty() {
            return Some(());
        }
        if let Some(c) = color {
            let color = c.color();
            if color.a != 1. || ![color.r, color.g, color.b].iter().all(|v| v.is_finite()) {
                return None;
            }
            bodies.push(Body {
                quad: q.fill_coverage(target)?,
                logical: target.intersected(vp),
                participant: None,
            });
        } else if let Some(s) = surface {
            if s.alpha() != 1.
                || !s.is_opaque()
                || s.has_background_blur()
                || s.has_subsurface_blur()
                || s.reads_content_glass()
            {
                return None;
            }
            // An imported external buffer may fail its own acquire/retain;
            // do not certify it as a subsequent guaranteed overwrite.
            let tex = match s.texture()? {
                SurfaceTexture::Texture(t) | SurfaceTexture::Copied(t) => t,
                SurfaceTexture::Imported(_) => return None,
            };
            bodies.push(Body {
                quad: q.mapped_opaque_coverage(target, &*tex, &s.texture_mapping())?,
                logical: target.intersected(vp),
                participant: s.presentation_content(),
            });
        }
        Some(())
    }
    let mut bodies = Vec::new();
    // Avoid quadratic fragmentation on unbounded client-controlled trees;
    // exhaustion falls back to the unmodified logical policy.
    visit(root, viewport, projection, &mut bodies, &mut 128)?;
    Some(bodies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext, renderer::Color, texture::PixelFormat,
    };
    use crate::scene::scene::Scene;
    use lawn_toolkit::base::geometry::Size;
    use std::cell::RefCell;

    #[test]
    fn receipt_rebinding_invalidates_evidence_even_if_node_epoch_does_not_change() {
        let size = Size::new(100, 100);
        let viewport = Rect::new(0, 0, 80, 80);
        let ctx = EglContext::create_surfaceless(8).unwrap();
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&ctx, size).unwrap(),
        ));
        let mut r = EglRenderer::new(ctx);
        r.set_output_context(OutputRenderContext {
            logical_viewport: viewport,
            native_target_size: size,
            scale: 1.25,
            ..Default::default()
        });
        assert!(r.begin_frame(target));
        r.state_mut().presentation_submission = Some(PresentationSubmission::default());
        let scene = Scene::default();
        let rect = Rect::new(8, 8, 8, 8);
        let node = SurfaceNode::create("sample");
        node.set_geometry(rect);
        SurfaceNode::set_opaque(&node, true);
        let tex = r
            .uploader()
            .create(Size::new(10, 10), &[255; 400], 40, PixelFormat::Rgba8888)
            .unwrap();
        SurfaceNode::set_texture(&node, Some(SurfaceTexture::Texture(Rc::new(*tex))));
        let s = node.behavior::<SurfaceNode>().unwrap();
        let first = Rc::new(PresentationContent::default());
        let second = Rc::new(PresentationContent::default());
        s.set_presentation_content(Some(first.clone()));
        let client = scene.root().add_child(node).unwrap();
        let front = ColorNode::create(Color::default(), "cover");
        front.set_geometry(rect);
        scene.root().add_child(front).unwrap();
        let facts = Evidence::before(scene.root(), &r, viewport).unwrap();
        let revision = client.with(|n| n.revision());
        let owner_epoch = Node::control_mutation_epoch();
        s.set_presentation_content(Some(second.clone()));
        assert_eq!(Node::control_mutation_epoch(), owner_epoch);
        assert_eq!(client.with(|n| n.revision()), revision);
        // Rebinding is not a notified mutation. The Rc identity witness is
        // required even with identical geometry and revision.
        assert!(
            snapshot(scene.root(), viewport, r.ordinary_output_quads().unwrap()).unwrap()
                != facts.bodies
        );
        r.state_mut()
            .presentation_submission
            .as_mut()
            .unwrap()
            .add(Some(&first), false);
        assert!(!facts.finish(scene.root(), &mut r, viewport));
        assert!(
            r.state()
                .presentation_submission
                .as_ref()
                .unwrap()
                .contains(Some(&first))
        );
        let changed_back = Evidence::before(scene.root(), &r, viewport).unwrap();
        client
            .with(|n| {
                n.set_geometry(Rect::new(18, 8, 8, 8));
                n.set_geometry(rect);
            })
            .unwrap();
        assert!(
            snapshot(scene.root(), viewport, r.ordinary_output_quads().unwrap()).unwrap()
                == changed_back.bodies
        );
        assert!(!changed_back.finish(scene.root(), &mut r, viewport));
        let unaffected = Evidence::before(scene.root(), &r, viewport).unwrap();
        // A truly separate scene on a different owner thread advances the
        // shared epoch but cannot touch this output's Rc or mapped geometry.
        let global_epoch = Node::mutations();
        std::thread::spawn(|| {
            let separate = Node::default();
            separate.set_geometry(Rect::new(1, 1, 2, 2));
        })
        .join()
        .unwrap();
        assert_ne!(Node::mutations(), global_epoch);
        assert!(
            snapshot(scene.root(), viewport, r.ordinary_output_quads().unwrap()).unwrap()
                == unaffected.bodies
        );
        assert!(unaffected.finish(scene.root(), &mut r, viewport));
        r.cancel_frame();
    }
}
