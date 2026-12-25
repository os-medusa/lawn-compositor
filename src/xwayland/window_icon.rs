// Copyright 2026 Jordi Gomez <gnugomez@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of src/xwayland/window_icon.{h,cpp}.
use lawn_toolkit::ui::bitmap::{Bitmap, Format};

pub fn net_wm_icon(words: &[u32], pixels: i32) -> Bitmap<'static> {
    let mut best = None;
    let mut i = 0;
    while words.len() - i >= 2 {
        let (w, h) = (words[i], words[i + 1]);
        if w == 0 || h == 0 || w > 1024 || h > 1024 {
            break;
        }
        let area = (w * h) as usize;
        if words.len() - i - 2 < area {
            break;
        }
        let side = w.min(h) as i32;
        if best.is_none_or(|(_, bw, bh): (usize, u32, u32)| {
            let b = bw.min(bh) as i32;
            if b < pixels {
                side > b
            } else {
                side >= pixels && side < b
            }
        }) {
            best = Some((i + 2, w, h));
        }
        i += 2 + area;
    }
    let Some((off, w, h)) = best else {
        return Bitmap::default();
    };
    let mut result = Bitmap::new(w as i32, h as i32, Format::Argb32Premultiplied);
    if result.is_null() {
        return result;
    }
    for (idx, &word) in words[off..off + (w * h) as usize].iter().enumerate() {
        let alpha = word >> 24;
        let chan = |shift: u32| (((word >> shift) & 255) * alpha + 127) / 255;
        let pixel = (alpha << 24) | (chan(16) << 16) | (chan(8) << 8) | chan(0);
        result.set_pixel((idx % w as usize) as i32, (idx / w as usize) as i32, pixel);
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn add(out: &mut Vec<u32>, w: u32, h: u32, c: u32) {
        out.extend([w, h]);
        out.extend(std::iter::repeat_n(c, (w * h) as usize));
    }
    #[test]
    fn smallest_at_least_request() {
        let mut w = vec![];
        for (s, c) in [(16, 1), (256, 2), (48, 3), (32, 4)] {
            add(&mut w, s, s, 0xff000000 | c);
        }
        let icon = net_wm_icon(&w, 40);
        assert_eq!(
            (icon.width(), icon.height(), icon.pixel(0, 0)),
            (48, 48, 0xff000003)
        );
    }
    #[test]
    fn largest_when_all_too_small() {
        let mut w = vec![];
        add(&mut w, 32, 32, 1);
        add(&mut w, 16, 16, 2);
        let icon = net_wm_icon(&w, 128);
        assert_eq!((icon.width(), icon.height()), (32, 32));
    }
    #[test]
    fn premultiplies_client_colors() {
        assert_eq!(net_wm_icon(&[1, 1, 0x80ff4000], 1).pixel(0, 0), 0x80802000);
    }
    #[test]
    fn retains_complete_icon_before_truncated_icon() {
        let mut w = vec![];
        add(&mut w, 16, 16, 1);
        w.extend([64, 64, 2]);
        let icon = net_wm_icon(&w, 64);
        assert_eq!((icon.width(), icon.height()), (16, 16));
    }
    #[test]
    fn returns_null_without_image() {
        for w in [&[][..], &[0, 16][..], &[100_000, 100_000, 0][..]] {
            assert!(net_wm_icon(w, 32).is_null());
        }
    }
}
