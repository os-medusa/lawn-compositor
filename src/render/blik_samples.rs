//! Trusted imported sample bindings and the exact existing Wayland client
//! storage leases. There is no alternate wl_buffer release path.
#![allow(unsafe_code)]
use super::{
    dmabuf::DmaBufAttributes,
    foreign_storage::{ForeignStorageClaim, ForeignStorageClaims, ForeignStorageKey},
    sync_fence::{FenceStatus, SyncFence},
    texture::{PixelFormat, Texture, TextureMetadata},
    vulkan_sync_fd::{ReservationAccess, reservation_dependencies},
};
use crate::compositor::{buffer::SampledBufferLease, dmabuf_buffer::PreparedSample};
use blik_drm::{
    DmaBufSamplesSubmission, PreparedDmaBufSample, ReleasedDmaBufSample, SyncFile,
    UnacquiredDmaBufSample,
};
use blik_runtime::{GpuTexture, TextureFactory};
use lawn_toolkit::base::geometry::Size;
use std::{cell::RefCell, io, rc::Rc};

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

enum BindingState {
    Fresh(UnacquiredDmaBufSample),
    Released(ReleasedDmaBufSample),
    InUse,
    Unavailable,
}
pub(super) struct SampleBinding {
    state: RefCell<BindingState>,
    claims: Rc<ForeignStorageClaims>,
    key: ForeignStorageKey,
}

pub(super) struct BlikImportedTexture {
    binding: Rc<SampleBinding>,
    size: Size,
    format: PixelFormat,
    metadata: TextureMetadata,
}
impl BlikImportedTexture {
    pub fn new(
        image: UnacquiredDmaBufSample,
        claims: Rc<ForeignStorageClaims>,
        key: ForeignStorageKey,
        size: Size,
        format: PixelFormat,
    ) -> Self {
        let metadata = TextureMetadata::default();
        metadata.content_opaque.set(!format.has_alpha());
        Self {
            binding: Rc::new(SampleBinding {
                state: RefCell::new(BindingState::Fresh(image)),
                claims,
                key,
            }),
            size,
            format,
            metadata,
        }
    }
}
impl Texture for BlikImportedTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
    fn size(&self) -> Size {
        self.size
    }
    fn format(&self) -> PixelFormat {
        self.format
    }
}

/// Keep the applied attachment's original lease plus an independent
/// asynchronous reader claim. Only positively unsubmitted work or actual
/// GPU retirement may complete this additional claim.
struct Reader {
    sample: Rc<PreparedSample>,
    lease: Option<SampledBufferLease>,
}
impl Reader {
    fn new(sample: &Rc<PreparedSample>) -> Self {
        Self {
            sample: sample.clone(),
            lease: Some(sample.lease_gpu_reader()),
        }
    }
    fn complete(&mut self, fence: SyncFence) {
        if let Some(lease) = self.lease.take() {
            lease.complete(fence);
        }
    }
}

/// Whole-image FOREIGN ownership is exclusive even for a sampling read.
/// The actual host must additionally prove distinct backing across unknown
/// exporter/GEM aliases; this restricted trusted import does not admit
/// arbitrary client-supplied provenance.
fn prove_sample(
    attrs: &DmaBufAttributes,
    acquire: &SyncFence,
    pending: &mut Vec<SyncFence>,
) -> io::Result<()> {
    // Positive proof required before issue, same as existing Vulkan path.
    let reservation =
        reservation_dependencies(attrs, ReservationAccess::Write).map_err(io::Error::other)?;
    let mut ready = true;
    for fence in [acquire, &reservation] {
        match fence.status() {
            FenceStatus::Signaled => (),
            FenceStatus::Failed => return Err(invalid("failed Blik sample dependency")),
            FenceStatus::Pending => {
                pending.push(fence.duplicate());
                ready = false;
            }
        }
    }
    if !ready {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "pending Blik sample dependencies",
        ));
    }
    Ok(())
}

struct FrameSample {
    binding: Rc<SampleBinding>,
    readers: Vec<Reader>,
    _claim: ForeignStorageClaim,
    prepared: Option<PreparedDmaBufSample>,
    attempted: bool,
    completed: bool,
}
impl FrameSample {
    fn retire(&mut self, image: ReleasedDmaBufSample, fence: &SyncFence) -> io::Result<()> {
        let mut state = self.binding.state.borrow_mut();
        if !matches!(*state, BindingState::InUse) || !self.attempted {
            return Err(invalid("Blik sample binding lost its issuing owner"));
        }
        *state = BindingState::Released(image);
        drop(state);
        for reader in &mut self.readers {
            // The issuing GPU fence positively retired. Keep the actual
            // export in the original release ledger, rather than inventing
            // a protocol event on our own. Each logical claim finishes once.
            reader.complete(fence.duplicate());
        }
        self.completed = true;
        Ok(())
    }
}
impl Drop for FrameSample {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if !self.attempted {
            if let Some(prepared) = self.prepared.take() {
                // No queue submission or foreign barrier has occurred.
                *self.binding.state.borrow_mut() = BindingState::Fresh(prepared.cancel());
                for reader in &mut self.readers {
                    reader.complete(SyncFence::default());
                }
                return;
            }
        }
        // Uncertain accepted/failed/abandoned native work must not release
        // client storage. Each Reader's remaining SampledBufferLease drops
        // uncertain through the existing Buffer state, and the entire
        // current foreign graphics owner is withdrawn from new claims.
        *self.binding.state.borrow_mut() = BindingState::Unavailable;
        self.binding.claims.withdraw();
    }
}

#[derive(Default)]
pub(super) struct DrawSamples {
    bindings: Vec<Rc<SampleBinding>>,
}
impl DrawSamples {
    pub fn mark_drawn(&mut self, texture: &BlikImportedTexture) {
        if !self
            .bindings
            .iter()
            .any(|b| Rc::ptr_eq(b, &texture.binding))
        {
            self.bindings.push(texture.binding.clone());
        }
    }
    pub fn append(&mut self, other: Self) {
        for binding in other.bindings {
            if !self.bindings.iter().any(|b| Rc::ptr_eq(b, &binding)) {
                self.bindings.push(binding);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct FrameSamples {
    entries: Vec<FrameSample>,
    pending: Vec<SyncFence>,
}
impl FrameSamples {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub fn test_counts(&self) -> (usize, usize) {
        (
            self.entries.len(),
            self.entries.iter().map(|entry| entry.readers.len()).sum(),
        )
    }

    pub fn retain(
        &mut self,
        factory: &TextureFactory,
        claims: &Rc<ForeignStorageClaims>,
        sample: &Rc<PreparedSample>,
    ) -> io::Result<()> {
        let texture = sample
            .texture()
            .downcast_ref::<BlikImportedTexture>()
            .ok_or_else(|| invalid("not a trusted Blik sample binding"))?;
        let binding = &texture.binding;
        if !Rc::ptr_eq(&binding.claims, claims) {
            return Err(invalid("sample belongs to another native graphics owner"));
        }
        let attrs = sample.attributes();
        if attrs.plane_count() != 1
            || attrs.y_inverted()
            || attrs.size() != texture.size
            || ForeignStorageKey::from_fd(attrs.planes().next().unwrap().fd)
                .map_err(io::Error::other)?
                != binding.key
        {
            return Err(invalid("Blik sample source descriptor changed"));
        }
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.binding.key == binding.key)
        {
            // Do not alias separately imported VkImages, even if the
            // file identity is the same. Multiple painted attachments of
            // one imported image share one acquisition, but each gets an
            // independent client storage reader claim.
            if !Rc::ptr_eq(&existing.binding, binding) {
                return Err(invalid("distinct Blik imports alias one foreign backing"));
            }
            if !existing
                .readers
                .iter()
                .any(|r| Rc::ptr_eq(&r.sample, sample))
            {
                prove_sample(attrs, sample.acquire(), &mut self.pending)?;
                existing.readers.push(Reader::new(sample));
            }
            return Ok(());
        }
        prove_sample(attrs, sample.acquire(), &mut self.pending)?;
        let claim = claims.acquire(binding.key).map_err(io::Error::other)?;
        let state = std::mem::replace(&mut *binding.state.borrow_mut(), BindingState::InUse);
        // SAFETY: exact trusted import, positive acquire AND reservation
        // proof above; exclusive known storage claim retained until fence.
        let prepared = match state {
            BindingState::Fresh(image) => unsafe {
                image.prepare_on_device(factory.device(), SyncFile::AlreadySignaled)
            },
            BindingState::Released(image) => unsafe {
                image.prepare_on_device(factory.device(), SyncFile::AlreadySignaled)
            },
            other => {
                *binding.state.borrow_mut() = other;
                return Err(invalid("Blik sample has no retired image binding"));
            }
        };
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                // Bindings consumed before issue cannot be silently reused.
                // No GPU work happened, so no reader completion is owed.
                *binding.state.borrow_mut() = BindingState::Unavailable;
                return Err(io::Error::other(error));
            }
        };
        self.entries.push(FrameSample {
            binding: binding.clone(),
            readers: vec![Reader::new(sample)],
            _claim: claim,
            prepared: Some(prepared),
            attempted: false,
            completed: false,
        });
        Ok(())
    }

    pub fn texture(&self, texture: &BlikImportedTexture) -> Option<GpuTexture> {
        self.entries
            .iter()
            .find(|entry| Rc::ptr_eq(&entry.binding, &texture.binding))
            .and_then(|entry| entry.prepared.as_ref().map(|p| p.texture().clone()))
    }

    /// Completely clipped or overwritten samples must roll back instead of
    /// claiming GPU access. The final union describes actual root and child
    /// painter lists, not just samples retained during preflight.
    pub fn prune_unused(&mut self, used: &DrawSamples) {
        self.entries.retain(|entry| {
            used.bindings
                .iter()
                .any(|binding| Rc::ptr_eq(binding, &entry.binding))
        });
    }

    pub fn take_pending(&mut self) -> Vec<SyncFence> {
        std::mem::take(&mut self.pending)
    }

    /// Exact same source reservations immediately before issue; on
    /// WouldBlock the unsubmitted owners remain cancelable.
    pub fn revalidate(&mut self) -> io::Result<()> {
        for entry in &self.entries {
            if entry.prepared.is_none() || entry.attempted || entry.binding.claims.is_withdrawn() {
                return Err(invalid("Blik sample already submitted or withdrawn"));
            }
            for reader in &entry.readers {
                prove_sample(
                    reader.sample.attributes(),
                    reader.sample.acquire(),
                    &mut self.pending,
                )?;
            }
        }
        Ok(())
    }

    pub fn take_for_submit(&mut self) -> io::Result<Vec<PreparedDmaBufSample>> {
        self.revalidate()?;
        Ok(self
            .entries
            .iter_mut()
            .map(|entry| {
                entry.attempted = true;
                entry
                    .prepared
                    .take()
                    .expect("preflight checked all sample owners")
            })
            .collect())
    }
}

pub(super) struct SubmittedSamples {
    host: FrameSamples,
    receipt: DmaBufSamplesSubmission,
    exports: Option<Vec<SyncFence>>,
}
impl SubmittedSamples {
    pub fn new(host: FrameSamples, receipt: DmaBufSamplesSubmission) -> Self {
        Self {
            host,
            receipt,
            exports: None,
        }
    }
    pub fn export(&mut self) -> io::Result<()> {
        if self.exports.is_some() || self.receipt.len() != self.host.entries.len() {
            return Err(invalid("Blik sample release export state"));
        }
        let mut fences = Vec::with_capacity(self.receipt.len());
        for index in 0..self.receipt.len() {
            fences.push(
                match self
                    .receipt
                    .export_release_sync(index)
                    .map_err(io::Error::other)?
                {
                    SyncFile::AlreadySignaled => SyncFence::default(),
                    SyncFile::Fd(fd) => SyncFence::new(fd),
                },
            );
        }
        self.exports = Some(fences);
        Ok(())
    }
    /// Called only after positive retirement of this exact issuing output
    /// receipt. Host still retains the native/KMS output independently.
    pub fn retire(mut self) -> io::Result<()> {
        let fences = self
            .exports
            .take()
            .ok_or_else(|| invalid("missing sample export proofs"))?;
        let images = self
            .receipt
            .try_take()
            .map_err(io::Error::other)?
            .ok_or_else(|| invalid("output retired without its sample receipts"))?;
        if images.len() != self.host.entries.len()
            || images.len() != fences.len()
            || fences
                .iter()
                .any(|fence| fence.status() == FenceStatus::Failed)
        {
            return Err(invalid("Blik sample retirement receipt mismatch"));
        }
        for ((entry, image), fence) in self.host.entries.iter_mut().zip(images).zip(fences) {
            entry.retire(image, &fence)?;
        }
        Ok(())
    }
}
