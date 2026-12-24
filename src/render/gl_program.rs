// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original shader compile/link, fixed vertex attributes and location caches.
//! Native GLES dispatch by glow; shader texts are the original GLSL.
#![allow(unsafe_code)]
use super::{egl_context::EglContext, shaders};
use glow::HasContext;
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

pub const POSITION_ATTRIBUTE: u32 = 0;
pub const TEX_COORD_ATTRIBUTE: u32 = 1;
pub const ATTRIBUTE_COUNT: u32 = 2;

#[derive(Debug, PartialEq, Eq)]
pub enum ProgramError {
    Context,
    Create(String),
    Compile { kind: u32, log: String },
    Link(String),
}
fn compile(gl: &glow::Context, kind: u32, source: &str) -> Result<glow::Shader, ProgramError> {
    // SAFETY: caller holds a current owning EGL context.
    unsafe {
        let shader = gl.create_shader(kind).map_err(ProgramError::Create)?;
        gl.shader_source(shader, source);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            return Err(ProgramError::Compile { kind, log });
        }
        Ok(shader)
    }
}
pub struct GlProgram {
    context: Rc<EglContext>,
    name: Option<glow::Program>,
    uniforms: RefCell<BTreeMap<String, Option<glow::UniformLocation>>>,
    attributes: RefCell<BTreeMap<String, Option<u32>>>,
}
impl GlProgram {
    pub fn create(
        context: Rc<EglContext>,
        vertex: &str,
        fragment: &str,
    ) -> Result<Self, ProgramError> {
        let scope = context
            .scoped_current()
            .map_err(|_| ProgramError::Context)?;
        let gl = context.gl().ok_or(ProgramError::Context)?;
        let vertex = compile(gl, glow::VERTEX_SHADER, vertex)?;
        let fragment = match compile(gl, glow::FRAGMENT_SHADER, fragment) {
            Ok(shader) => shader,
            Err(error) => {
                // SAFETY: owning context current; vertex allocated above.
                unsafe {
                    gl.delete_shader(vertex);
                }
                return Err(error);
            }
        };
        // SAFETY: all objects belong to the current owning context.
        let program = unsafe {
            let program = gl.create_program();
            if let Ok(program) = program {
                gl.attach_shader(program, vertex);
                gl.attach_shader(program, fragment);
                gl.bind_attrib_location(program, POSITION_ATTRIBUTE, "aPosition");
                gl.bind_attrib_location(program, TEX_COORD_ATTRIBUTE, "aTexCoord");
                gl.link_program(program);
            }
            gl.delete_shader(vertex);
            gl.delete_shader(fragment);
            let program = program.map_err(ProgramError::Create)?;
            if !gl.get_program_link_status(program) {
                let log = gl.get_program_info_log(program);
                gl.delete_program(program);
                return Err(ProgramError::Link(log));
            }
            program
        };
        drop(scope);
        Ok(Self {
            context,
            name: Some(program),
            uniforms: RefCell::default(),
            attributes: RefCell::default(),
        })
    }
    pub fn name(&self) -> Option<glow::Program> {
        self.name
    }
    pub fn uniform(&self, name: &str) -> Option<glow::UniformLocation> {
        if let Some(value) = self.uniforms.borrow().get(name) {
            return *value;
        }
        let _scope = self.context.scoped_current().ok()?;
        let gl = self.context.gl()?;
        // SAFETY: program belongs to the current owning context.
        let value = unsafe { gl.get_uniform_location(self.name?, name) };
        self.uniforms.borrow_mut().insert(name.into(), value);
        value
    }
    pub fn attribute(&self, name: &str) -> Option<u32> {
        if let Some(value) = self.attributes.borrow().get(name) {
            return *value;
        }
        let _scope = self.context.scoped_current().ok()?;
        let gl = self.context.gl()?;
        let value = unsafe { gl.get_attrib_location(self.name?, name) };
        self.attributes.borrow_mut().insert(name.into(), value);
        value
    }
    pub fn reset(&mut self) {
        if let Some(program) = self.name.take() {
            if let Ok(_scope) = self.context.scoped_current() {
                if let Some(gl) = self.context.gl() {
                    // SAFETY: delete only in the owning context.
                    unsafe {
                        gl.delete_program(program);
                    }
                }
            }
        }
        self.uniforms.get_mut().clear();
        self.attributes.get_mut().clear();
    }
}
impl Drop for GlProgram {
    fn drop(&mut self) {
        self.reset();
    }
}

pub fn fragment_precision_defines(context: &EglContext) -> &'static str {
    let Ok(_scope) = context.scoped_current() else {
        return "";
    };
    let Some(gl) = context.gl() else {
        return "";
    };
    // SAFETY: GLES context current. Driver precision query matches source.
    if unsafe { gl.get_shader_precision_format(glow::FRAGMENT_SHADER, glow::HIGH_FLOAT) }
        .is_some_and(|format| format.precision > 0)
    {
        "#define CUTEFISH_FRAGMENT_HIGHP 1\n"
    } else {
        ""
    }
}
pub fn clipped_fragment(context: &EglContext, body: &str, extensions: &str) -> String {
    [
        extensions,
        "\n",
        fragment_precision_defines(context),
        shaders::CLIPPED_PRECISION,
        shaders::ROUNDED_CLIP,
        body,
        shaders::CLIPPED_MAIN,
    ]
    .concat()
}
/// Original managed layer program composition, without rewriting GLSL.
pub fn managed_fragment(body: &str, extensions: &str) -> String {
    [
        extensions,
        "\n#define CUTEFISH_MANAGED_COLOR 1\nprecision highp float;\n",
        shaders::ROUNDED_CLIP,
        shaders::HDR_COLOR,
        body,
        shaders::CLIPPED_MAIN,
    ]
    .concat()
}
