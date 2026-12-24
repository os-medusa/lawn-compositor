// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::render::{
    egl_context::EglContext,
    gl_program::{
        GlProgram, POSITION_ATTRIBUTE, ProgramError, TEX_COORD_ATTRIBUTE, clipped_fragment,
        managed_fragment,
    },
    gl_texture::{GlTexture, GlTextureUploader, TextureCount},
    shaders,
    texture::{PixelFormat, Texture},
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};
use std::rc::Rc;

#[test]
fn native_original_glsl_compile_link_fixed_attributes_and_cached_locations() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let mandatory = [
        (shaders::COLOR_VERTEX_SHADER, shaders::COLOR_FRAGMENT_SHADER),
        (
            shaders::TEXTURE_VERTEX_SHADER,
            shaders::TEXTURE_FRAGMENT_SHADER,
        ),
        (
            shaders::TEXTURE_VERTEX_SHADER,
            shaders::CROSSFADE_FRAGMENT_SHADER,
        ),
    ];
    for (vertex, fragment) in mandatory {
        let program = GlProgram::create(
            context.clone(),
            vertex,
            &clipped_fragment(&context, fragment, ""),
        )
        .unwrap();
        assert_eq!(program.attribute("aPosition"), Some(POSITION_ATTRIBUTE));
        if vertex == shaders::TEXTURE_VERTEX_SHADER {
            assert_eq!(program.attribute("aTexCoord"), Some(TEX_COORD_ATTRIBUTE));
        }
        assert_eq!(program.attribute("not_an_attribute"), None);
        assert_eq!(program.attribute("not_an_attribute"), None);
        assert!(program.uniform("uClipCount").is_some());
        assert_eq!(program.uniform("uClipCount"), program.uniform("uClipCount"));
        assert_eq!(program.uniform("not_a_uniform"), None);
        assert_eq!(program.uniform("not_a_uniform"), None);
        let name = program.name().unwrap();
        let gl = context.gl().unwrap();
        assert!(unsafe { gl.is_program(name) });
        drop(program);
        assert!(!unsafe { gl.is_program(name) });
    }
    for body in [
        shaders::TEXTURE_FRAGMENT_SHADER,
        shaders::CROSSFADE_FRAGMENT_SHADER,
    ] {
        GlProgram::create(
            context.clone(),
            shaders::TEXTURE_VERTEX_SHADER,
            &managed_fragment(body, ""),
        )
        .unwrap();
    }
    let resolve = [
        "precision highp float;\n",
        shaders::HDR_COLOR,
        shaders::HDR_RESOLVE_FRAGMENT_SHADER,
    ]
    .concat();
    GlProgram::create(context.clone(), shaders::TEXTURE_VERTEX_SHADER, &resolve).unwrap();
    if context.supports_gl("GL_OES_EGL_image_external") {
        GlProgram::create(
            context.clone(),
            shaders::TEXTURE_VERTEX_SHADER,
            &clipped_fragment(
                &context,
                shaders::EXTERNAL_FRAGMENT_SHADER,
                shaders::EXTERNAL_EXTENSION,
            ),
        )
        .unwrap();
    }
}

#[test]
fn native_glsl_compile_failure_and_owner_retirement_restore_other_context() {
    let a = EglContext::create_surfaceless(8).unwrap();
    assert!(matches!(
        GlProgram::create(a.clone(), "invalid GLSL", "invalid"),
        Err(ProgramError::Compile {
            kind: glow::VERTEX_SHADER,
            ..
        })
    ));
    assert!(matches!(
        GlProgram::create(a.clone(), shaders::COLOR_VERTEX_SHADER, "invalid fragment"),
        Err(ProgramError::Compile {
            kind: glow::FRAGMENT_SHADER,
            ..
        })
    ));
    let mut program = GlProgram::create(
        a.clone(),
        shaders::COLOR_VERTEX_SHADER,
        &clipped_fragment(&a, shaders::COLOR_FRAGMENT_SHADER, ""),
    )
    .unwrap();
    let name = program.name().unwrap();
    let b = EglContext::create_surfaceless(8).unwrap();
    assert!(b.is_current());
    assert!(program.uniform("uColor").is_some());
    assert!(b.is_current());
    program.reset();
    assert!(b.is_current());
    {
        let _scope = a.scoped_current().unwrap();
        assert!(!unsafe { a.gl().unwrap().is_program(name) });
    }
    assert!(b.is_current());
    assert_eq!(program.name(), None);
}

fn read_texture(context: &EglContext, texture: &GlTexture) -> Vec<u8> {
    let _scope = context.scoped_current().unwrap();
    let gl = context.gl().unwrap();
    let size = texture.size();
    let mut result = vec![0; (size.width * size.height * 4) as usize];
    // SAFETY: valid current context, owned texture, exact target pixel storage.
    unsafe {
        let fb = gl.create_framebuffer().unwrap();
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture.name()),
            0,
        );
        assert_eq!(
            gl.check_framebuffer_status(glow::FRAMEBUFFER),
            glow::FRAMEBUFFER_COMPLETE
        );
        gl.read_pixels(
            0,
            0,
            size.width,
            size.height,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut result)),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_framebuffer(fb);
    }
    result
}

#[test]
fn native_upload_aligned_and_unaligned_stride_damage_and_mipmap_invalidation() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let mut upload = GlTextureUploader::new(context.clone());
    let size = Size::new(3, 2);
    let original: Vec<u8> = (0..24).collect();
    for stride in [16i32, 13] {
        // row-length path and packed scratch path
        let mut pixels = vec![0xcc; (stride * 2) as usize];
        pixels[..12].copy_from_slice(&original[..12]);
        pixels[stride as usize..stride as usize + 12].copy_from_slice(&original[12..]);
        let texture = upload
            .create(size, &pixels, stride, PixelFormat::Bgra8888)
            .unwrap();
        assert_eq!(texture.format(), PixelFormat::Bgra8888);
        assert_eq!(read_texture(&context, &texture), original); // source stores raw BGR, shaders swizzle
        let gl = context.gl().unwrap();
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture.name()));
            gl.generate_mipmap(glow::TEXTURE_2D);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR_MIPMAP_LINEAR as i32,
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        texture.properties().mipmapped.set(true);
        let new_data = vec![0xfa; (stride * 2) as usize];
        assert!(upload.update_damage(
            texture.as_ref(),
            &new_data,
            stride,
            PixelFormat::Bgra8888,
            &Region::from(Rect::new(1, 1, 1, 1))
        ));
        let mut expected = original.clone();
        expected[16..20].fill(0xfa);
        assert_eq!(read_texture(&context, &texture), expected);
        assert!(!texture.properties().mipmapped.get());
        assert!(!upload.update(
            texture.as_ref(),
            &new_data[..5],
            stride,
            PixelFormat::Bgra8888
        ));
        assert!(!upload.update(texture.as_ref(), &new_data, stride, PixelFormat::Rgba8888));
        assert_eq!(read_texture(&context, &texture), expected);
    }
}

#[test]
fn native_upload_many_damage_rectangles_uses_source_bounding_box() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let mut uploader = GlTextureUploader::new(context.clone());
    let size = Size::new(40, 2);
    let texture = uploader
        .create(size, &[0; 320], 160, PixelFormat::Rgba8888)
        .unwrap();
    let mut damage = Region::default();
    for i in 0..17 {
        damage = damage.united(&Region::from(Rect::new(i * 2, 0, 1, 1)));
    }
    assert!(damage.rects().len() > 16);
    assert!(uploader.update_damage(
        texture.as_ref(),
        &[0x99; 320],
        160,
        PixelFormat::Rgba8888,
        &damage
    ));
    let result = read_texture(&context, &texture);
    assert_eq!(&result[..33 * 4], &[0x99; 33 * 4]);
    assert!(result[33 * 4..].iter().all(|b| *b == 0));
}

#[test]
fn native_texture_usage_and_retirement_keep_owning_context() {
    let owner = EglContext::create_surfaceless(8).unwrap();
    let mut uploader = GlTextureUploader::new(owner.clone());
    let texture = uploader
        .create(Size::new(128, 128), &[0; 65536], 512, PixelFormat::Rgba8888)
        .unwrap();
    texture.metadata().label.set(Some("source texture"));
    assert_eq!(texture.bytes(), 65536);
    let usage = GlTexture::usage();
    assert_eq!(
        usage.owned,
        TextureCount {
            textures: 1,
            bytes: 65536
        }
    );
    assert_eq!(usage.by_size[1], usage.owned);
    assert_eq!(usage.by_label, vec![(Some("source texture"), usage.owned)]);
    let name = texture.name();
    let other = EglContext::create_surfaceless(8).unwrap();
    assert!(other.is_current());
    assert!(!GlTextureUploader::new(other.clone()).update(
        texture.as_ref(),
        &[1; 65536],
        512,
        PixelFormat::Rgba8888
    ));
    drop(texture);
    assert!(other.is_current());
    assert_eq!(GlTexture::usage().owned.textures, 0);
    let _scope = owner.scoped_current().unwrap();
    assert!(!unsafe { owner.gl().unwrap().is_texture(name) });
    assert!(Rc::strong_count(&owner) >= 2);
}

#[test]
fn native_original_color_shader_draws_and_overflow_clip_fails_closed() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let surface = context.create_pbuffer(Size::new(4, 4)).unwrap();
    context.make_current(Some(&surface)).unwrap();
    let program = GlProgram::create(
        context.clone(),
        shaders::COLOR_VERTEX_SHADER,
        &clipped_fragment(&context, shaders::COLOR_FRAGMENT_SHADER, ""),
    )
    .unwrap();
    let gl = context.gl().unwrap();
    let vertices: Vec<u8> = [-1f32, -1., 1., -1., -1., 1., 1., 1.]
        .into_iter()
        .flat_map(f32::to_ne_bytes)
        .collect();
    let mut pixel = [0u8; 4];
    // SAFETY: valid current GL context, fully sized buffer and readback.
    unsafe {
        let vbo = gl.create_buffer().unwrap();
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &vertices, glow::STATIC_DRAW);
        gl.use_program(program.name());
        gl.viewport(0, 0, 4, 4);
        gl.enable_vertex_attrib_array(POSITION_ATTRIBUTE);
        gl.vertex_attrib_pointer_f32(POSITION_ATTRIBUTE, 2, glow::FLOAT, false, 0, 0);
        gl.uniform_4_f32(program.uniform("uColor").as_ref(), 0., 1., 1., 1.);
        gl.uniform_1_i32(program.uniform("uClipCount").as_ref(), 0);
        gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        gl.read_pixels(
            1,
            1,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixel)),
        );
        assert_eq!(pixel, [0, 255, 255, 255]);

        gl.clear_color(1., 0., 0., 1.);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.enable(glow::BLEND);
        gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
        gl.uniform_1_i32(program.uniform("uClipCount").as_ref(), 17);
        gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        gl.read_pixels(
            1,
            1,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixel)),
        );
        assert_eq!(pixel, [255, 0, 0, 255]);
        gl.disable(glow::BLEND);
        gl.disable_vertex_attrib_array(POSITION_ATTRIBUTE);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        gl.delete_buffer(vbo);
        gl.use_program(None);
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
}

#[test]
fn native_packed_10_bit_texture_uses_original_rev_channel_layout() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let mut upload = GlTextureUploader::new(context.clone());
    let value = ((3u32 << 30) | (1023 << 20)).to_ne_bytes();
    let texture = upload
        .create(Size::new(1, 1), &value, 4, PixelFormat::Xrgb2101010)
        .unwrap();
    assert_eq!(read_texture(&context, &texture), [0, 0, 255, 255]);
}

#[test]
fn native_safe_upload_clears_stale_pixel_unpack_state() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let gl = context.gl().unwrap();
    if context.info().version.starts_with("OpenGL ES 3") {
        let buffer = unsafe {
            let buffer = gl.create_buffer().unwrap();
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(buffer));
            gl.buffer_data_size(glow::PIXEL_UNPACK_BUFFER, 256, glow::STREAM_DRAW);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 16);
            gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, 1);
            gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 2);
            buffer
        };
        let texture = GlTextureUploader::new(context.clone())
            .create(Size::new(1, 1), &[12, 34, 56, 78], 4, PixelFormat::Rgba8888)
            .unwrap();
        assert_eq!(read_texture(&context, &texture), [12, 34, 56, 78]);
        unsafe {
            assert_eq!(gl.get_parameter_i32(glow::PIXEL_UNPACK_BUFFER_BINDING), 0);
            assert_eq!(gl.get_parameter_i32(glow::UNPACK_ROW_LENGTH), 0);
            gl.delete_buffer(buffer);
        }
    }
}
