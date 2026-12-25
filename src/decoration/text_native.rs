// Copyright 2012, 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish decoration/text.cpp, Chromium revision 7acd40ddefff49c9d36144999aafdbb674dbd07a.
// Narrow Linux native font/ICU boundary. The documented FT public records below
// are prefixes only; they are never constructed, freed or resized by Rust.
#![allow(unsafe_code)]
#![allow(non_snake_case)]
use lawn_toolkit::ui::bitmap::{Bitmap, Format};
use libloading::Library;
use std::{
    ffi::{c_char, c_int, c_long, c_void},
    ptr,
    rc::Rc,
};
type P = *mut c_void;
type L = c_long;
macro_rules! symbols {
    ($ty:ident {$($f:ident : $sig:ty),+ $(,)?}) => {
        struct $ty { _lib:Library, $( $f:$sig ),+ }
        impl $ty {
            fn load(file:&str)->Option<Self> {
                // SAFETY: exact published C signatures and standard SONAME.
                let lib=unsafe{Library::new(file)}.ok()?;
                Some(Self{$($f:unsafe{*lib.get::<$sig>(stringify!($f).as_bytes()).ok()?}),+,_lib:lib})
            }
        }
    }
}
#[repr(C)]
struct Generic {
    data: P,
    finalizer: P,
}
#[repr(C)]
struct Vector {
    x: L,
    y: L,
}
#[repr(C)]
struct BBox {
    xmin: L,
    ymin: L,
    xmax: L,
    ymax: L,
}
#[repr(C)]
struct Strike {
    height: i16,
    width: i16,
    size: L,
    x_ppem: L,
    y_ppem: L,
}
#[repr(C)]
struct Metrics {
    width: L,
    height: L,
    bearing_x: L,
    bearing_y: L,
    hadv: L,
    vx: L,
    vy: L,
    vadv: L,
}
#[repr(C)]
struct SizeMetrics {
    x_ppem: u16,
    y_ppem: u16,
    x_scale: L,
    y_scale: L,
    asc: L,
    desc: L,
    height: L,
    max_advance: L,
}
#[repr(C)]
struct SizeRecord {
    face: *mut FaceRecord,
    generic: Generic,
    metrics: SizeMetrics,
}
#[repr(C)]
struct FtBitmap {
    rows: u32,
    width: u32,
    pitch: c_int,
    buffer: *mut u8,
    num_grays: u16,
    pixel_mode: u8,
    palette_mode: u8,
    palette: P,
}
#[repr(C)]
struct GlyphSlot {
    library: P,
    face: *mut FaceRecord,
    next: P,
    glyph_index: u32,
    generic: Generic,
    metrics: Metrics,
    linear_h: L,
    linear_v: L,
    advance: Vector,
    format: u32,
    bitmap: FtBitmap,
    bitmap_left: c_int,
    bitmap_top: c_int,
}
#[repr(C)]
struct FaceRecord {
    num_faces: L,
    face_index: L,
    face_flags: L,
    style_flags: L,
    num_glyphs: L,
    family: *const c_char,
    style: *const c_char,
    num_fixed: c_int,
    strikes: *mut Strike,
    num_charmaps: c_int,
    charmaps: P,
    generic: Generic,
    bbox: BBox,
    units: u16,
    ascender: i16,
    descender: i16,
    height: i16,
    max_h: i16,
    max_v: i16,
    underline_position: i16,
    underline_thickness: i16,
    glyph: *mut GlyphSlot,
    size: *mut SizeRecord,
}
symbols!(Ft{
    FT_Init_FreeType:unsafe extern "C" fn(*mut P)->c_int,
    FT_Done_FreeType:unsafe extern "C" fn(P)->c_int,
    FT_New_Face:unsafe extern "C" fn(P,*const c_char,L,*mut *mut FaceRecord)->c_int,
    FT_Done_Face:unsafe extern "C" fn(*mut FaceRecord)->c_int,
    FT_Set_Pixel_Sizes:unsafe extern "C" fn(*mut FaceRecord,u32,u32)->c_int,
    FT_Select_Size:unsafe extern "C" fn(*mut FaceRecord,c_int)->c_int,
    FT_Set_Char_Size:unsafe extern "C" fn(*mut FaceRecord,L,L,u32,u32)->c_int,
    FT_Load_Glyph:unsafe extern "C" fn(*mut FaceRecord,u32,i32)->c_int,
    FT_Render_Glyph:unsafe extern "C" fn(*mut GlyphSlot,u32)->c_int
});
#[repr(C)]
struct HbInfo {
    codepoint: u32,
    mask: u32,
    cluster: u32,
    var1: u32,
    var2: u32,
}
#[repr(C)]
struct HbPos {
    x_advance: i32,
    y_advance: i32,
    x_offset: i32,
    y_offset: i32,
    var: u32,
}
symbols!(Hb{
    hb_ft_font_create_referenced:unsafe extern "C" fn(*mut FaceRecord)->P,
    hb_ft_font_set_load_flags:unsafe extern "C" fn(P,c_int),
    hb_font_destroy:unsafe extern "C" fn(P),
    hb_buffer_create:unsafe extern "C" fn()->P,
    hb_buffer_destroy:unsafe extern "C" fn(P),
    hb_buffer_add_utf16:unsafe extern "C" fn(P,*const u16,c_int,u32,c_int),
    hb_buffer_set_script:unsafe extern "C" fn(P,u32),
    hb_script_from_string:unsafe extern "C" fn(*const c_char,c_int)->u32,
    hb_buffer_set_direction:unsafe extern "C" fn(P,u32),
    hb_language_get_default:unsafe extern "C" fn()->P,
    hb_buffer_set_language:unsafe extern "C" fn(P,P),
    hb_shape:unsafe extern "C" fn(P,P,P,u32),
    hb_buffer_get_glyph_infos:unsafe extern "C" fn(P,*mut u32)->*const HbInfo,
    hb_buffer_get_glyph_positions:unsafe extern "C" fn(P,*mut u32)->*const HbPos
});
#[repr(C)]
struct FontSet {
    count: c_int,
    capacity: c_int,
    fonts: *const P,
}
symbols!(Fc{
    FcInitLoadConfigAndFonts:unsafe extern "C" fn()->P,
    FcConfigDestroy:unsafe extern "C" fn(P),
    FcPatternCreate:unsafe extern "C" fn()->P,
    FcPatternDestroy:unsafe extern "C" fn(P),
    FcPatternAddString:unsafe extern "C" fn(P,*const c_char,*const u8)->c_int,
    FcPatternAddDouble:unsafe extern "C" fn(P,*const c_char,f64)->c_int,
    FcPatternAddBool:unsafe extern "C" fn(P,*const c_char,c_int)->c_int,
    FcConfigSubstitute:unsafe extern "C" fn(P,P,c_int)->c_int,
    FcDefaultSubstitute:unsafe extern "C" fn(P),
    FcFontSort:unsafe extern "C" fn(P,P,c_int,*mut P,*mut c_int)->*mut FontSet,
    FcFontSetDestroy:unsafe extern "C" fn(*mut FontSet),
    FcPatternGetCharSet:unsafe extern "C" fn(P,*const c_char,c_int,*mut P)->c_int,
    FcCharSetHasChar:unsafe extern "C" fn(P,u32)->c_int,
    FcPatternGetBool:unsafe extern "C" fn(P,*const c_char,c_int,*mut c_int)->c_int,
    FcPatternGetString:unsafe extern "C" fn(P,*const c_char,c_int,*mut *const c_char)->c_int,
    FcPatternGetInteger:unsafe extern "C" fn(P,*const c_char,c_int,*mut c_int)->c_int
});
macro_rules! icus {
    ($($f:ident : $sig:ty),+ $(,)?) => {
        struct Icu {_lib: Library,$($f:$sig),+}
        impl Icu {fn load()->Option<Self>{
            let (lib,($($f,)+))=crate::shell::common::native_icu::load("uc",|lib,suffix|{
                Some(($(unsafe{*lib.get::<$sig>(format!("{}{suffix}",stringify!($f)).as_bytes()).ok()?},)+))
            })?;
            Some(Self{_lib:lib,$($f),+})
        }}
    }
}
icus!(
    ubrk_open:unsafe extern "C" fn(i32,*const c_char,*const u16,i32,*mut i32)->P,
    ubrk_next:unsafe extern "C" fn(P)->i32,
    ubrk_close:unsafe extern "C" fn(P),
    ubidi_open:unsafe extern "C" fn()->P,
    ubidi_setPara:unsafe extern "C" fn(P,*const u16,i32,u8,*mut u8,*mut i32),
    ubidi_countRuns:unsafe extern "C" fn(P,*mut i32)->i32,
    ubidi_getVisualRun:unsafe extern "C" fn(P,i32,*mut i32,*mut i32)->i32,
    ubidi_close:unsafe extern "C" fn(P),
    ubidi_getBaseDirection:unsafe extern "C" fn(*const u16,i32)->i32,
    u_charDirection:unsafe extern "C" fn(i32)->i32,
    u_hasBinaryProperty:unsafe extern "C" fn(i32,i32)->u8,
    uscript_getScript:unsafe extern "C" fn(i32,*mut i32)->i32,
    uscript_getShortName:unsafe extern "C" fn(i32)->*const c_char
);
pub(super) struct Libraries {
    ft: Ft,
    hb: Hb,
    fc: Fc,
    icu: Icu,
}
impl Libraries {
    fn load() -> Option<Self> {
        Some(Self {
            ft: Ft::load("libfreetype.so.6")?,
            hb: Hb::load("libharfbuzz.so.0")?,
            fc: Fc::load("libfontconfig.so.1")?,
            icu: Icu::load()?,
        })
    }
}
struct Font {
    libs: Rc<Libraries>,
    face: *mut FaceRecord,
    hb: P,
    scale: f32,
}
impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            if !self.hb.is_null() {
                (self.libs.hb.hb_font_destroy)(self.hb)
            };
            if !self.face.is_null() {
                (self.libs.ft.FT_Done_Face)(self.face);
            }
        }
    }
}
pub(super) struct Fonts {
    libs: Rc<Libraries>,
    library: P,
    config: P,
    candidates: *mut FontSet,
    fonts: Vec<Option<Font>>,
    size: i32,
}
impl Drop for Fonts {
    fn drop(&mut self) {
        self.fonts.clear();
        unsafe {
            if !self.candidates.is_null() {
                (self.libs.fc.FcFontSetDestroy)(self.candidates);
            }
            if !self.config.is_null() {
                (self.libs.fc.FcConfigDestroy)(self.config);
            }
            if !self.library.is_null() {
                (self.libs.ft.FT_Done_FreeType)(self.library);
            }
        }
    }
}
#[derive(Clone, Copy)]
pub(super) struct Glyph {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
    pub bearing_x: f32,
    pub bearing_y: f32,
    pub width: f32,
    pub height: f32,
}
pub(super) struct Shaped {
    pub asc: f32,
    pub desc: f32,
    pub glyphs: Vec<Glyph>,
}
pub(super) struct Mask {
    pub bitmap: Bitmap<'static>,
    pub left: i32,
    pub top: i32,
    pub scale: f32,
}
impl Fonts {
    pub fn new() -> Option<Self> {
        let libs = Rc::new(Libraries::load()?);
        let mut library = ptr::null_mut();
        if unsafe { (libs.ft.FT_Init_FreeType)(&mut library) } != 0 {
            return None;
        }
        Some(Self {
            libs,
            library,
            config: ptr::null_mut(),
            candidates: ptr::null_mut(),
            fonts: vec![],
            size: 0,
        })
    }
    pub fn set_size(&mut self, size: i32) -> bool {
        if !(1..=128).contains(&size) {
            return false;
        }
        if self.size == size && !self.candidates.is_null() {
            return true;
        }
        unsafe {
            let fc = &self.libs.fc;
            if self.config.is_null() {
                self.config = (fc.FcInitLoadConfigAndFonts)();
            }
            if self.config.is_null() {
                return false;
            }
            self.fonts.clear();
            if !self.candidates.is_null() {
                (fc.FcFontSetDestroy)(self.candidates);
            }
            self.candidates = ptr::null_mut();
            self.size = size;
            let p = (fc.FcPatternCreate)();
            if p.is_null() {
                return false;
            }
            (fc.FcPatternAddString)(p, c"family".as_ptr(), c"sans-serif".as_ptr().cast());
            (fc.FcPatternAddDouble)(p, c"pixelsize".as_ptr(), size as f64);
            (fc.FcPatternAddBool)(p, c"scalable".as_ptr(), 1);
            (fc.FcConfigSubstitute)(self.config, p, 0);
            (fc.FcDefaultSubstitute)(p);
            let mut result = 0;
            self.candidates = (fc.FcFontSort)(self.config, p, 0, ptr::null_mut(), &mut result);
            (fc.FcPatternDestroy)(p);
            if self.candidates.is_null() {
                return false;
            }
            let n = (*self.candidates).count;
            if !(0..=100000).contains(&n) {
                return false;
            }
            self.fonts.resize_with(n as usize, || None);
            true
        }
    }
    pub fn breaks(&self, text: &[u16]) -> Vec<usize> {
        let i = &self.libs.icu;
        let mut error = 0;
        let mut breaks = vec![0];
        unsafe {
            let b = (i.ubrk_open)(0, ptr::null(), text.as_ptr(), text.len() as i32, &mut error);
            if b.is_null() {
                return breaks;
            }
            if error <= 0 {
                loop {
                    let end = (i.ubrk_next)(b);
                    if end < 0 {
                        break;
                    }
                    if (end as usize) <= text.len() {
                        breaks.push(end as usize)
                    }
                }
            }
            (i.ubrk_close)(b);
        }
        breaks
    }
    pub fn visual_runs(&self, text: &[u16]) -> Vec<(usize, usize, bool)> {
        let i = &self.libs.icu;
        let mut error = 0;
        let mut runs = vec![];
        unsafe {
            let b = (i.ubidi_open)();
            if b.is_null() {
                return runs;
            }
            (i.ubidi_setPara)(
                b,
                text.as_ptr(),
                text.len() as i32,
                0xfe,
                ptr::null_mut(),
                &mut error,
            );
            let n = (i.ubidi_countRuns)(b, &mut error);
            if error <= 0 {
                for v in 0..n {
                    let (mut start, mut len) = (0, 0);
                    let rtl = (i.ubidi_getVisualRun)(b, v, &mut start, &mut len) == 1;
                    if start >= 0 && len > 0 && (start + len) as usize <= text.len() {
                        runs.push((start as usize, (start + len) as usize, rtl));
                    }
                }
            }
            (i.ubidi_close)(b);
        }
        runs
    }
    pub fn direction(&self, text: &[u16]) -> i32 {
        unsafe { (self.libs.icu.ubidi_getBaseDirection)(text.as_ptr(), text.len() as i32) }
    }
    pub fn char_direction(&self, ch: char) -> i32 {
        unsafe { (self.libs.icu.u_charDirection)(ch as i32) }
    }
    pub fn script(&self, ch: char) -> i32 {
        let mut e = 0;
        let s = unsafe { (self.libs.icu.uscript_getScript)(ch as i32, &mut e) };
        if e <= 0 { s } else { 0 }
    }
    fn ignorable(&self, ch: char) -> bool {
        unsafe { (self.libs.icu.u_hasBinaryProperty)(ch as i32, 5) != 0 }
    }
    fn emoji(&self, ch: char) -> bool {
        unsafe { (self.libs.icu.u_hasBinaryProperty)(ch as i32, 58) != 0 }
    }
    pub fn for_text(&mut self, text: &[u16]) -> Option<usize> {
        let chars = char::decode_utf16(text.iter().copied())
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<Vec<_>>();
        let prefer =
            chars.iter().any(|&c| c == '\u{fe0f}' || self.emoji(c)) && !chars.contains(&'\u{fe0e}');
        if !chars.iter().any(|&c| !self.ignorable(c)) {
            return None;
        }
        let (mut best, mut best_missing, mut best_color) = (None, usize::MAX, false);
        for idx in 0..self.fonts.len() {
            let fc = &self.libs.fc;
            let (color, missing) = unsafe {
                let p = *(*self.candidates).fonts.add(idx);
                let mut charset = ptr::null_mut();
                if (fc.FcPatternGetCharSet)(p, c"charset".as_ptr(), 0, &mut charset) != 0
                    || charset.is_null()
                {
                    continue;
                }
                let missing = chars
                    .iter()
                    .filter(|&&ch| {
                        !self.ignorable(ch) && (fc.FcCharSetHasChar)(charset, ch as u32) == 0
                    })
                    .count();
                let mut color = 0;
                (fc.FcPatternGetBool)(p, c"color".as_ptr(), 0, &mut color);
                (color != 0, missing)
            };
            if missing > best_missing
                || missing == best_missing && !(prefer && color && !best_color)
            {
                continue;
            }
            if !self.load(idx) {
                continue;
            }
            best = Some(idx);
            best_missing = missing;
            best_color = color;
            if missing == 0 && (!prefer || color) {
                break;
            }
        }
        best
    }
    fn load(&mut self, idx: usize) -> bool {
        if self.fonts[idx].is_some() {
            return true;
        }
        unsafe {
            let fc = &self.libs.fc;
            let ft = &self.libs.ft;
            let p = *(*self.candidates).fonts.add(idx);
            let mut file = ptr::null();
            let mut face_idx = 0;
            if (fc.FcPatternGetString)(p, c"file".as_ptr(), 0, &mut file) != 0 || file.is_null() {
                return false;
            }
            (fc.FcPatternGetInteger)(p, c"index".as_ptr(), 0, &mut face_idx);
            let mut face = ptr::null_mut();
            if (ft.FT_New_Face)(self.library, file, L::from(face_idx), &mut face) != 0
                || face.is_null()
            {
                return false;
            }
            let mut f = Font {
                libs: self.libs.clone(),
                face,
                hb: ptr::null_mut(),
                scale: 1.,
            };
            if (ft.FT_Set_Pixel_Sizes)(face, 0, self.size as u32) != 0 {
                let n = (*face).num_fixed;
                if n <= 0 || (*face).strikes.is_null() {
                    return false;
                }
                let distance = |i: c_int| {
                    ((*(*face).strikes.add(i as usize)).y_ppem as f64 / 64. - self.size as f64)
                        .abs()
                };
                let mut strike = 0;
                for i in 1..n {
                    if distance(i) < distance(strike) {
                        strike = i;
                    }
                }
                if (ft.FT_Select_Size)(face, strike) != 0 {
                    return false;
                }
                let ppem = (*(*face).size).metrics.y_ppem;
                if ppem == 0 {
                    return false;
                }
                f.scale = self.size as f32 / ppem as f32;
            }
            f.hb = (self.libs.hb.hb_ft_font_create_referenced)(face);
            if f.hb.is_null() {
                return false;
            }
            (self.libs.hb.hb_ft_font_set_load_flags)(f.hb, 0);
            self.fonts[idx] = Some(f);
            true
        }
    }
    pub fn shape(
        &self,
        text: &[u16],
        start: usize,
        end: usize,
        rtl: bool,
        script: i32,
        font: usize,
    ) -> Option<Shaped> {
        let f = self.fonts.get(font)?.as_ref()?;
        let hb = &self.libs.hb;
        let ft = &self.libs.ft;
        unsafe {
            let b = (hb.hb_buffer_create)();
            if b.is_null() {
                return None;
            }
            (hb.hb_buffer_add_utf16)(
                b,
                text.as_ptr(),
                text.len() as i32,
                start as u32,
                (end - start) as i32,
            );
            let script = (self.libs.icu.uscript_getShortName)(script);
            if !script.is_null() {
                (hb.hb_buffer_set_script)(b, (hb.hb_script_from_string)(script, -1));
            }
            (hb.hb_buffer_set_direction)(b, if rtl { 5 } else { 4 });
            (hb.hb_buffer_set_language)(b, (hb.hb_language_get_default)());
            (hb.hb_shape)(f.hb, b, ptr::null_mut(), 0);
            let mut n = 0;
            let info = (hb.hb_buffer_get_glyph_infos)(b, &mut n);
            let mut pos_n = 0;
            let pos = (hb.hb_buffer_get_glyph_positions)(b, &mut pos_n);
            let unit = f.scale / 64.;
            let m = &(*(*f.face).size).metrics;
            let mut out = Shaped {
                asc: m.asc as f32 * unit,
                desc: m.desc as f32 * unit,
                glyphs: vec![],
            };
            if n == pos_n && !info.is_null() && !pos.is_null() && n <= 1_000_000 {
                for i in 0..n as usize {
                    let id = (*info.add(i)).codepoint;
                    let p = &*pos.add(i);
                    let mut g = Glyph {
                        id,
                        x: p.x_offset as f32 * unit,
                        y: -p.y_offset as f32 * unit,
                        advance: p.x_advance as f32 * unit,
                        bearing_x: 0.,
                        bearing_y: 0.,
                        width: 0.,
                        height: 0.,
                    };
                    if (ft.FT_Load_Glyph)(f.face, id, 0) == 0 {
                        let m = &(*(*f.face).glyph).metrics;
                        g.bearing_x = m.bearing_x as f32 * unit;
                        g.bearing_y = m.bearing_y as f32 * unit;
                        g.width = m.width as f32 * unit;
                        g.height = m.height as f32 * unit;
                    }
                    out.glyphs.push(g);
                }
            }
            (hb.hb_buffer_destroy)(b);
            Some(out)
        }
    }
    pub fn mask(&self, font: usize, id: u32, density: f64) -> Option<Mask> {
        let f = self.fonts.get(font)?.as_ref()?;
        let ft = &self.libs.ft;
        unsafe {
            let face = f.face;
            let scalable = (*face).face_flags & 1 != 0;
            let resized = density > 1. && scalable;
            if resized
                && (ft.FT_Set_Char_Size)(
                    face,
                    0,
                    (self.size as f64 * density * 64.).round() as L,
                    72,
                    72,
                ) != 0
            {
                return None;
            }
            let result = (|| {
                if (ft.FT_Load_Glyph)(face, id, 1 << 20) != 0
                    || (ft.FT_Render_Glyph)((*face).glyph, 0) != 0
                {
                    return None;
                }
                let slot = &*(*face).glyph;
                let b = &slot.bitmap;
                let (w, h) = (b.width as usize, b.rows as usize);
                if w == 0 || h == 0 || w > 16384 || h > 16384 || b.buffer.is_null() {
                    return None;
                }
                let color = b.pixel_mode == 7;
                let row = b.pitch.unsigned_abs() as usize;
                let required = match b.pixel_mode {
                    7 => w.checked_mul(4)?,
                    2 => w,
                    1 => w.div_ceil(8),
                    _ => 0,
                };
                if row < required || row.checked_mul(h)? > 256 * 1024 * 1024 {
                    return None;
                }
                let mut mask = Bitmap::new(
                    w as i32,
                    h as i32,
                    if color {
                        Format::Rgba8888Premultiplied
                    } else {
                        Format::Alpha8
                    },
                );
                for y in 0..h {
                    let data = std::slice::from_raw_parts(
                        b.buffer
                            .add((if b.pitch >= 0 { y } else { h - 1 - y }) * row),
                        row,
                    );
                    let out = mask.scan_line_mut(y as i32)?;
                    for x in 0..w {
                        match b.pixel_mode {
                            7 => {
                                let p = x * 4;
                                out[p..p + 4].copy_from_slice(&[
                                    data[p + 2],
                                    data[p + 1],
                                    data[p],
                                    data[p + 3],
                                ])
                            }
                            2 => out[x] = data[x],
                            1 => {
                                out[x] = if data[x / 8] & (0x80 >> (x % 8)) != 0 {
                                    255
                                } else {
                                    0
                                }
                            }
                            _ => (),
                        }
                    }
                }
                let scale = f.scale * if scalable { 1. } else { density as f32 };
                if scale != 1. {
                    mask = mask.scaled(
                        (w as f32 * scale).round().max(1.) as i32,
                        (h as f32 * scale).round().max(1.) as i32,
                        true,
                    );
                }
                Some(Mask {
                    bitmap: mask,
                    left: slot.bitmap_left,
                    top: slot.bitmap_top,
                    scale,
                })
            })();
            if resized {
                (ft.FT_Set_Pixel_Sizes)(face, 0, self.size as u32);
            }
            result
        }
    }
}
