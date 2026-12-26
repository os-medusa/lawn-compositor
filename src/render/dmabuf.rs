// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/gfx/native_pixmap_handle.h
//           chromium/src/gpu/command_buffer/common/capabilities.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original DMA-BUF description and importing device contract. Smithay owns
//! recognized DMA-BUF plane handles, format/modifier and weak lifetime data.
//! Preserve raw FourCCs from EGL for formats that drm-fourcc does not know.
use super::texture::Texture;
use lawn_toolkit::base::geometry::Size;
use smithay::backend::allocator::{
    Buffer as SmithayBuffer, Fourcc, Modifier,
    dmabuf::{Dmabuf, DmabufFlags, MAX_PLANES},
};
use std::{
    collections::BTreeMap,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

pub const MAX_DMABUF_PLANES: usize = MAX_PLANES;

#[derive(Debug)]
pub struct DmaBufPlane {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct DmaBufPlaneRef<'a> {
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub stride: u32,
}

/// Only the non-representable raw format path retains original field storage;
/// known valid descriptions keep a Smithay Dmabuf as the sole plane owner.
#[derive(Debug)]
pub struct DmaBufAttributes {
    storage: Storage,
}

#[derive(Debug)]
enum Storage {
    Smithay(Dmabuf),
    Raw {
        size: Size,
        format: u32,
        modifier: u64,
        y_invert: bool,
        planes: Vec<DmaBufPlane>,
    },
}

impl DmaBufAttributes {
    /// Receives already validated protocol plane indices in order. The original
    /// wire-level validation and error messages belong to linux_dmabuf.
    pub fn new(
        size: Size,
        format: u32,
        modifier: u64,
        y_invert: bool,
        planes: Vec<DmaBufPlane>,
    ) -> Self {
        if let Some(fourcc) = Fourcc::try_from(format)
            .ok()
            .filter(|_| (1..=MAX_DMABUF_PLANES).contains(&planes.len()))
        {
            let flags = if y_invert {
                DmabufFlags::Y_INVERT
            } else {
                DmabufFlags::empty()
            };
            let mut builder = Dmabuf::builder(
                (size.width, size.height),
                fourcc,
                Modifier::from(modifier),
                flags,
            );
            for (index, plane) in planes.into_iter().enumerate() {
                assert!(builder.add_plane(plane.fd, index as u32, plane.offset, plane.stride));
            }
            return Self {
                storage: Storage::Smithay(builder.build().expect("one or more planes")),
            };
        }
        // Drivers may expose an unrecognized FourCC. Dropping it would change
        // the original EGL capability/import contract; keep it for the native importer.
        Self {
            storage: Storage::Raw {
                size,
                format,
                modifier,
                y_invert,
                planes,
            },
        }
    }

    pub fn as_smithay(&self) -> Option<&Dmabuf> {
        match &self.storage {
            Storage::Smithay(buffer) => Some(buffer),
            Storage::Raw { .. } => None,
        }
    }
    pub fn size(&self) -> Size {
        match &self.storage {
            Storage::Smithay(buffer) => {
                let size = buffer.size();
                Size::new(size.w, size.h)
            }
            Storage::Raw { size, .. } => *size,
        }
    }
    pub fn format(&self) -> u32 {
        match &self.storage {
            Storage::Smithay(buffer) => buffer.format().code as u32,
            Storage::Raw { format, .. } => *format,
        }
    }
    pub fn modifier(&self) -> u64 {
        match &self.storage {
            Storage::Smithay(buffer) => u64::from(buffer.format().modifier),
            Storage::Raw { modifier, .. } => *modifier,
        }
    }
    pub fn y_inverted(&self) -> bool {
        match &self.storage {
            Storage::Smithay(buffer) => buffer.y_inverted(),
            Storage::Raw { y_invert, .. } => *y_invert,
        }
    }
    pub fn plane_count(&self) -> usize {
        match &self.storage {
            Storage::Smithay(buffer) => buffer.num_planes(),
            Storage::Raw { planes, .. } => planes.len(),
        }
    }
    pub fn planes(&self) -> impl Iterator<Item = DmaBufPlaneRef<'_>> + '_ {
        (0..self.plane_count()).map(|index| match &self.storage {
            Storage::Smithay(buffer) => DmaBufPlaneRef {
                fd: buffer.handles().nth(index).expect("same plane count"),
                offset: buffer.offsets().nth(index).expect("same plane count"),
                stride: buffer.strides().nth(index).expect("same plane count"),
            },
            Storage::Raw { planes, .. } => {
                let plane = &planes[index];
                DmaBufPlaneRef {
                    fd: plane.fd.as_fd(),
                    offset: plane.offset,
                    stride: plane.stride,
                }
            }
        })
    }
}

/// DRM_FORMAT_MOD_INVALID remains a raw u64 representing implicit modifiers.
pub type DmaBufFormats = BTreeMap<u32, Vec<u64>>;

pub trait DmaBufDevice {
    fn dma_buf_formats(&self) -> &DmaBufFormats;
    /// Original EGL import supports an implicit layout for advertised
    /// formats. Explicit-only importers (e.g. native Vulkan modifier
    /// images) must opt out: a format event or INVALID modifier must not
    /// promise an image layout the backend cannot actually import.
    fn supports_implicit_modifier(&self) -> bool {
        true
    }
    fn dma_buf_main_device(&self) -> libc::dev_t;
    fn dma_buf_scanout_device(&self) -> libc::dev_t {
        self.dma_buf_main_device()
    }
    /// The imported texture is kept together with its plane ownership.
    fn import_dma_buf(&mut self, attributes: &DmaBufAttributes) -> Option<Box<dyn Texture>>;
}
