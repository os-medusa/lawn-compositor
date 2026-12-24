// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original discrete Gaussian and bilinear paired taps, shared by effects.
#![allow(unsafe_code)]
use super::{damage::K_GAUSSIAN_MAX_REACH, gl_program::GlProgram};
use glow::HasContext;
use lawn_toolkit::base::geometry::{Rect, Size};

const REACH: usize = K_GAUSSIAN_MAX_REACH as usize;

#[derive(Debug, Clone, PartialEq)]
pub struct GaussianKernel {
    pub center: f32,
    pub taps: [f32; REACH],
    pub count: usize,
}
impl GaussianKernel {
    pub fn new(sigma: f32, reach: i32) -> Self {
        let mut reach = reach.clamp(0, K_GAUSSIAN_MAX_REACH);
        if sigma > 0. {
            reach = reach.min((3.5 * sigma).ceil() as i32);
        }
        let mut weights = [0.; REACH + 1];
        let mut total = 0.;
        for (i, weight) in weights.iter_mut().enumerate().take(reach as usize + 1) {
            *weight = if sigma > 0. {
                (-((i * i) as f32) / (2. * sigma * sigma)).exp()
            } else {
                f32::from(i == 0)
            };
            total += *weight * if i == 0 { 1. } else { 2. };
        }
        for weight in &mut weights {
            *weight /= total;
        }
        let mut taps = [0.; REACH];
        let mut count = 0;
        for i in (1..REACH).step_by(2) {
            let weight = weights[i] + weights[i + 1];
            if weight == 0. {
                break;
            }
            taps[2 * count] = i as f32 + weights[i + 1] / weight;
            taps[2 * count + 1] = weight;
            count += 1;
        }
        Self {
            center: weights[0],
            taps,
            count,
        }
    }
}
// SAFETY: callers have this program in use in the current context.
pub(super) fn set_gaussian_kernel(
    gl: &glow::Context,
    program: &GlProgram,
    sigma: f32,
    step_x: f32,
    step_y: f32,
    reach: i32,
) {
    let kernel = GaussianKernel::new(sigma, reach);
    unsafe {
        gl.uniform_1_f32(program.uniform("uCenterWeight").as_ref(), kernel.center);
        gl.uniform_1_i32(program.uniform("uTapCount").as_ref(), kernel.count as i32);
        if kernel.count > 0 {
            gl.uniform_2_f32_slice(
                program.uniform("uTaps").as_ref(),
                &kernel.taps[..2 * kernel.count],
            );
        }
        gl.uniform_2_f32(program.uniform("uStep").as_ref(), step_x, step_y);
        gl.uniform_4_f32(program.uniform("uClamp").as_ref(), 0., 0., 1., 1.);
    }
}
pub fn gaussian_clamp(texels: Rect, size: Size) -> [f32; 4] {
    [
        (texels.left() as f32 + 0.5) / size.width as f32,
        (texels.top() as f32 + 0.5) / size.height as f32,
        (texels.right() as f32 - 0.5) / size.width as f32,
        (texels.bottom() as f32 - 0.5) / size.height as f32,
    ]
}
pub fn set_gaussian_clamp(gl: &glow::Context, program: &GlProgram, texels: Rect, size: Size) {
    unsafe {
        gl.uniform_4_f32_slice(
            program.uniform("uClamp").as_ref(),
            &gaussian_clamp(texels, size),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_taps_reconstruct_truncated_normalized_discrete_gaussian() {
        for sigma in [0., 0.5, 1.5, 3.2, 8., 100.] {
            for requested in [0, 1, 9, 30, 99] {
                let k = GaussianKernel::new(sigma, requested);
                let mut reconstructed = [0.; REACH + 1];
                reconstructed[0] = k.center;
                for pair in k.taps[..2 * k.count].chunks_exact(2) {
                    let index = pair[0].floor() as usize;
                    let fraction = pair[0] - index as f32;
                    reconstructed[index] += pair[1] * (1. - fraction);
                    reconstructed[index + 1] += pair[1] * fraction;
                }
                let total = reconstructed[0] + 2. * reconstructed[1..].iter().sum::<f32>();
                assert!((total - 1.).abs() < 1e-6);
                let reach = requested.clamp(0, 30).min((sigma * 3.5_f32).ceil() as i32);
                for (i, actual) in reconstructed.iter().enumerate() {
                    let weight = if i == 0 {
                        1.
                    } else if i as i32 <= reach && sigma > 0. {
                        (-((i * i) as f32) / (2. * sigma * sigma)).exp()
                    } else {
                        0.
                    };
                    assert!(
                        (*actual - weight * k.center).abs() < 2e-7,
                        "sigma {sigma}, i {i}"
                    );
                }
            }
        }
        assert_eq!(
            gaussian_clamp(Rect::new(2, 4, 8, 4), Size::new(20, 10)),
            [0.125, 0.45, 0.475, 0.75]
        );
    }
}
