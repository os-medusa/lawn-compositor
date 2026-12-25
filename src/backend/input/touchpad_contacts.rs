// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use crate::input::{evdev_codes::BTN_LEFT, touchpad_click::TouchpadContact, types::Timestamp};
use lawn_toolkit::base::geometry::{PointF, SizeF};
use std::{
    os::fd::{BorrowedFd, RawFd},
    rc::Rc,
};

const ABS_BYTES: usize = libc::ABS_MAX as usize / 8 + 1;
const KEY_BYTES: usize = libc::KEY_MAX as usize / 8 + 1;
const ABS_MT_SLOT: u32 = 0x2f;
const ABS_MT_POSITION_X: u32 = 0x35;
const ABS_MT_POSITION_Y: u32 = 0x36;
const ABS_MT_TOOL_TYPE: u32 = 0x37;
const ABS_MT_TRACKING_ID: u32 = 0x39;
const MT_TOOL_PALM: i32 = 2;
// The EVIOCGMTSLOTS encoded length must fit even the Linux architectures
// with a 13-bit IOC size. Real multitouch pads have far fewer slots.
const MAX_SLOTS: usize = ((1 << 13) - 1) / 4 - 1;

#[derive(Clone, Copy, Default)]
struct AxisInfo {
    minimum: i32,
    maximum: i32,
    resolution: i32,
}
trait Query {
    fn fd(&self) -> RawFd;
    fn abs_bits(&self) -> Option<[u8; ABS_BYTES]>;
    fn abs_info(&self, axis: u32) -> Option<AxisInfo>;
    // Values only; the native implementation owns the ioctl's leading code.
    fn slots(&self, axis: u32, count: usize) -> Option<Vec<i32>>;
    fn key_bits(&self) -> Option<[u8; KEY_BYTES]>;
}
fn test_bit(bits: &[u8], bit: u32) -> bool {
    bits.get(bit as usize / 8)
        .is_some_and(|byte| byte & (1u8 << (bit % 8)) != 0)
}
#[derive(Clone, Copy)]
struct Slot {
    tracking_id: i32,
    origin: PointF,
    down_time: Timestamp,
}
impl Default for Slot {
    fn default() -> Self {
        Self {
            tracking_id: -1,
            origin: PointF::default(),
            down_time: 0,
        }
    }
}
/// Libinput does not expose raw touchpad contacts. Query the kernel's current
/// multitouch slots on the same already-open file description. A duplicate
/// only keeps the fd safely owned while this tracker exists; the restricted
/// device-close path must drop the tracker along with the original fd.
pub struct TouchpadContacts {
    query: Rc<dyn Query>,
    slot_count: usize,
    min_x: i32,
    min_y: i32,
    resolution_x: f64,
    resolution_y: f64,
    has_tool_type: bool,
    size: SizeF,
    slots: Vec<Slot>,
}
impl TouchpadContacts {
    pub fn create(fd: BorrowedFd<'_>) -> Option<Self> {
        Self::with_query(Rc::new(native::NativeQuery::new(fd)?))
    }
    pub(super) fn create_shared(fd: Rc<std::os::fd::OwnedFd>, original_fd: RawFd) -> Option<Self> {
        Self::with_query(Rc::new(native::NativeQuery::shared(fd, original_fd)))
    }
    fn with_query(query: Rc<dyn Query>) -> Option<Self> {
        let bits = query.abs_bits()?;
        if [
            ABS_MT_SLOT,
            ABS_MT_POSITION_X,
            ABS_MT_POSITION_Y,
            ABS_MT_TRACKING_ID,
        ]
        .iter()
        .any(|&code| !test_bit(&bits, code))
        {
            return None;
        }
        let slot = query.abs_info(ABS_MT_SLOT)?;
        let x = query.abs_info(ABS_MT_POSITION_X)?;
        let y = query.abs_info(ABS_MT_POSITION_Y)?;
        if x.resolution <= 0 || y.resolution <= 0 || slot.maximum < 0 {
            return None;
        }
        let slot_count = usize::try_from(slot.maximum).ok()?.checked_add(1)?;
        if slot_count > MAX_SLOTS {
            return None;
        }
        let size = SizeF::new(
            (i64::from(x.maximum) - i64::from(x.minimum)) as f64 / f64::from(x.resolution),
            (i64::from(y.maximum) - i64::from(y.minimum)) as f64 / f64::from(y.resolution),
        );
        Some(Self {
            query,
            slot_count,
            min_x: x.minimum,
            min_y: y.minimum,
            resolution_x: f64::from(x.resolution),
            resolution_y: f64::from(y.resolution),
            has_tool_type: test_bit(&bits, ABS_MT_TOOL_TYPE),
            size,
            slots: vec![Slot::default(); slot_count],
        })
    }
    pub fn fd(&self) -> RawFd {
        self.query.fd()
    }
    pub fn size(&self) -> SizeF {
        self.size
    }
    fn read_slots(&self, code: u32) -> Option<Vec<i32>> {
        self.query
            .slots(code, self.slot_count)
            .filter(|values| values.len() == self.slot_count)
    }
    fn millimetres(&self, x: i32, y: i32) -> PointF {
        PointF::new(
            (i64::from(x) - i64::from(self.min_x)) as f64 / self.resolution_x,
            (i64::from(y) - i64::from(self.min_y)) as f64 / self.resolution_y,
        )
    }
    pub fn update(&mut self, now: Timestamp) {
        let Some(ids) = self.read_slots(ABS_MT_TRACKING_ID) else {
            return;
        };
        // Source lazily queries positions once per update with changed live
        // tracking IDs; never consume the device's event stream.
        let mut positions = None;
        for (index, id) in ids.into_iter().enumerate() {
            if id == self.slots[index].tracking_id {
                continue;
            }
            self.slots[index].tracking_id = id;
            if id < 0 {
                continue;
            }
            if positions.is_none() {
                positions = self
                    .read_slots(ABS_MT_POSITION_X)
                    .zip(self.read_slots(ABS_MT_POSITION_Y));
            }
            let Some((xs, ys)) = positions.as_ref() else {
                // A partial X/Y failure cannot be indexed as a complete
                // snapshot; retry when the next update comes.
                self.slots[index].tracking_id = -1;
                continue;
            };
            let origin = self.millimetres(xs[index], ys[index]);
            self.slots[index].origin = origin;
            self.slots[index].down_time = now;
        }
    }
    pub fn contacts(&self) -> Vec<TouchpadContact> {
        let Some(ids) = self.read_slots(ABS_MT_TRACKING_ID) else {
            return vec![];
        };
        let Some(xs) = self.read_slots(ABS_MT_POSITION_X) else {
            return vec![];
        };
        let Some(ys) = self.read_slots(ABS_MT_POSITION_Y) else {
            return vec![];
        };
        let tools = if self.has_tool_type {
            let Some(tools) = self.read_slots(ABS_MT_TOOL_TYPE) else {
                return vec![];
            };
            Some(tools)
        } else {
            None
        };
        let mut contacts = Vec::new();
        for (index, slot) in self.slots.iter().enumerate() {
            if ids[index] < 0
                || ids[index] != slot.tracking_id
                || tools
                    .as_ref()
                    .is_some_and(|tools| tools[index] == MT_TOOL_PALM)
            {
                continue;
            }
            contacts.push(TouchpadContact {
                origin: slot.origin,
                position: self.millimetres(xs[index], ys[index]),
                down_time: slot.down_time,
            });
        }
        contacts
    }
    pub fn clicked(&self) -> bool {
        self.query
            .key_bits()
            .is_some_and(|keys| test_bit(&keys, BTN_LEFT))
    }
}
#[allow(unsafe_code)]
mod native {
    use super::*;
    use rustix::ioctl::{Direction, opcode};
    use std::os::fd::{AsRawFd, OwnedFd};
    pub(super) struct NativeQuery {
        fd: Rc<OwnedFd>,
        original_fd: RawFd,
    }
    impl NativeQuery {
        pub(super) fn new(fd: BorrowedFd<'_>) -> Option<Self> {
            Some(Self {
                fd: Rc::new(fd.try_clone_to_owned().ok()?),
                original_fd: fd.as_raw_fd(),
            })
        }
        pub(super) fn shared(fd: Rc<OwnedFd>, original_fd: RawFd) -> Self {
            Self { fd, original_fd }
        }
        // Compute dynamic EVIOCG* opcodes via rustix's platform-aware
        // _IOC function, matching Linux's input.h. All buffers are initialized
        // and exactly sized to their encoded ioctl length.
        fn read_bits<const N: usize>(&self, number: u8) -> Option<[u8; N]> {
            let mut bits = [0u8; N];
            let request = opcode::from_components(Direction::Read, b'E', number, N);
            let result = unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    request as libc::Ioctl,
                    bits.as_mut_ptr(),
                )
            };
            (result >= 0).then_some(bits)
        }
    }
    impl Query for NativeQuery {
        fn fd(&self) -> RawFd {
            self.original_fd
        }
        fn abs_bits(&self) -> Option<[u8; ABS_BYTES]> {
            self.read_bits(0x20 + 0x03)
        }
        fn key_bits(&self) -> Option<[u8; KEY_BYTES]> {
            self.read_bits(0x18)
        }
        fn abs_info(&self, axis: u32) -> Option<AxisInfo> {
            if axis > libc::ABS_MAX as u32 {
                return None;
            }
            let mut info = libc::input_absinfo {
                value: 0,
                minimum: 0,
                maximum: 0,
                fuzz: 0,
                flat: 0,
                resolution: 0,
            };
            let request = opcode::read::<libc::input_absinfo>(b'E', 0x40 + axis as u8);
            let success =
                unsafe { libc::ioctl(self.fd.as_raw_fd(), request as libc::Ioctl, &mut info) } == 0;
            success.then_some(AxisInfo {
                minimum: info.minimum,
                maximum: info.maximum,
                resolution: info.resolution,
            })
        }
        fn slots(&self, axis: u32, count: usize) -> Option<Vec<i32>> {
            if count == 0 || count > MAX_SLOTS {
                return None;
            }
            let mut data = vec![0i32; count + 1];
            data[0] = axis as i32;
            let request = opcode::from_components(
                Direction::Read,
                b'E',
                0x0a,
                std::mem::size_of_val(data.as_slice()),
            );
            let result = unsafe {
                libc::ioctl(
                    self.fd.as_raw_fd(),
                    request as libc::Ioctl,
                    data.as_mut_ptr(),
                )
            };
            if result != 0 {
                return None;
            }
            Some(data.split_off(1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        collections::{BTreeMap, BTreeSet},
        os::fd::AsFd,
    };
    struct Fake {
        bits: Cell<[u8; ABS_BYTES]>,
        axes: RefCell<BTreeMap<u32, AxisInfo>>,
        slots: RefCell<BTreeMap<u32, Vec<i32>>>,
        fail: RefCell<BTreeSet<u32>>,
        queried: RefCell<Vec<u32>>,
        pressed: Cell<bool>,
        revoked: Cell<bool>,
    }
    fn set_bit(bits: &mut [u8], bit: u32) {
        bits[bit as usize / 8] |= 1u8 << (bit % 8);
    }
    impl Fake {
        fn new() -> Rc<Self> {
            let mut bits = [0u8; ABS_BYTES];
            for code in [
                ABS_MT_SLOT,
                ABS_MT_POSITION_X,
                ABS_MT_POSITION_Y,
                ABS_MT_TRACKING_ID,
                ABS_MT_TOOL_TYPE,
            ] {
                set_bit(&mut bits, code);
            }
            let axes = BTreeMap::from([
                (
                    ABS_MT_SLOT,
                    AxisInfo {
                        minimum: 0,
                        maximum: 2,
                        resolution: 0,
                    },
                ),
                (
                    ABS_MT_POSITION_X,
                    AxisInfo {
                        minimum: 100,
                        maximum: 1100,
                        resolution: 10,
                    },
                ),
                (
                    ABS_MT_POSITION_Y,
                    AxisInfo {
                        minimum: -200,
                        maximum: 800,
                        resolution: 20,
                    },
                ),
            ]);
            let slots = BTreeMap::from([
                (ABS_MT_TRACKING_ID, vec![-1, -1, -1]),
                (ABS_MT_POSITION_X, vec![100, 100, 100]),
                (ABS_MT_POSITION_Y, vec![-200, -200, -200]),
                (ABS_MT_TOOL_TYPE, vec![0, 0, 0]),
            ]);
            Rc::new(Self {
                bits: bits.into(),
                axes: RefCell::new(axes),
                slots: RefCell::new(slots),
                fail: RefCell::default(),
                queried: RefCell::default(),
                pressed: false.into(),
                revoked: false.into(),
            })
        }
        fn set(&self, axis: u32, index: usize, value: i32) {
            self.slots.borrow_mut().get_mut(&axis).unwrap()[index] = value;
        }
        fn finger(&self, index: usize, id: i32, x: i32, y: i32) {
            self.set(ABS_MT_TRACKING_ID, index, id);
            self.set(ABS_MT_POSITION_X, index, x);
            self.set(ABS_MT_POSITION_Y, index, y);
        }
        fn contacts(self: &Rc<Self>) -> TouchpadContacts {
            TouchpadContacts::with_query(self.clone()).unwrap()
        }
        fn remove_axis(&self, axis: u32) {
            let mut bits = self.bits.get();
            bits[axis as usize / 8] &= !(1u8 << (axis % 8));
            self.bits.set(bits);
        }
    }
    impl Query for Fake {
        fn fd(&self) -> RawFd {
            77
        }
        fn abs_bits(&self) -> Option<[u8; ABS_BYTES]> {
            (!self.revoked.get()).then_some(self.bits.get())
        }
        fn abs_info(&self, axis: u32) -> Option<AxisInfo> {
            self.axes.borrow().get(&axis).copied()
        }
        fn slots(&self, axis: u32, _: usize) -> Option<Vec<i32>> {
            self.queried.borrow_mut().push(axis);
            if self.revoked.get() || self.fail.borrow().contains(&axis) {
                return None;
            }
            self.slots.borrow().get(&axis).cloned()
        }
        fn key_bits(&self) -> Option<[u8; KEY_BYTES]> {
            if self.revoked.get() {
                return None;
            }
            let mut bits = [0; KEY_BYTES];
            if self.pressed.get() {
                set_bit(&mut bits, BTN_LEFT);
            }
            Some(bits)
        }
    }
    #[test]
    fn source_required_axes_resolution_and_bounded_slot_layout() {
        for axis in [
            ABS_MT_SLOT,
            ABS_MT_POSITION_X,
            ABS_MT_POSITION_Y,
            ABS_MT_TRACKING_ID,
        ] {
            let f = Fake::new();
            f.remove_axis(axis);
            assert!(TouchpadContacts::with_query(f).is_none());
        }
        for axis in [ABS_MT_POSITION_X, ABS_MT_POSITION_Y] {
            let f = Fake::new();
            f.axes.borrow_mut().get_mut(&axis).unwrap().resolution = 0;
            assert!(TouchpadContacts::with_query(f).is_none());
        }
        for max in [-1, i32::MAX, MAX_SLOTS as i32] {
            let f = Fake::new();
            f.axes.borrow_mut().get_mut(&ABS_MT_SLOT).unwrap().maximum = max;
            assert!(TouchpadContacts::with_query(f).is_none());
        }
        let f = Fake::new();
        let c = f.contacts();
        assert_eq!(c.fd(), 77);
        assert_eq!(c.size(), SizeF::new(100., 50.));
    }
    #[test]
    fn source_origins_timestamps_and_reused_tracking_ids() {
        let f = Fake::new();
        let mut c = f.contacts();
        f.finger(0, 11, 200, 0);
        f.finger(1, 12, 600, 200);
        assert!(c.contacts().is_empty()); // unobserved fingers have no down time
        f.queried.borrow_mut().clear();
        c.update(10);
        assert_eq!(
            *f.queried.borrow(),
            vec![ABS_MT_TRACKING_ID, ABS_MT_POSITION_X, ABS_MT_POSITION_Y]
        );
        f.finger(0, 11, 300, 100);
        f.queried.borrow_mut().clear();
        c.update(20);
        assert_eq!(*f.queried.borrow(), vec![ABS_MT_TRACKING_ID]); // unchanged IDs do not read new origins
        assert_eq!(
            c.contacts(),
            vec![
                TouchpadContact {
                    origin: PointF::new(10., 10.),
                    position: PointF::new(20., 15.),
                    down_time: 10
                },
                TouchpadContact {
                    origin: PointF::new(50., 20.),
                    position: PointF::new(50., 20.),
                    down_time: 10
                }
            ]
        );
        f.finger(0, 13, 400, 200);
        assert_eq!(c.contacts().len(), 1);
        c.update(30);
        let finger = c.contacts()[0];
        assert_eq!(finger.origin, PointF::new(30., 20.));
        assert_eq!(finger.down_time, 30);
        f.set(ABS_MT_TRACKING_ID, 1, -1);
        c.update(40);
        assert_eq!(c.contacts().len(), 1);
    }
    #[test]
    fn source_tool_type_filters_only_palms_and_requires_tool_snapshot() {
        let f = Fake::new();
        let mut c = f.contacts();
        f.finger(0, 1, 200, 0);
        f.finger(1, 2, 300, 100);
        f.set(ABS_MT_TOOL_TYPE, 1, MT_TOOL_PALM);
        c.update(1);
        assert_eq!(c.contacts().len(), 1);
        f.set(ABS_MT_TOOL_TYPE, 1, 1);
        assert_eq!(c.contacts().len(), 2);
        f.fail.borrow_mut().insert(ABS_MT_TOOL_TYPE);
        assert!(c.contacts().is_empty());
        let f = Fake::new();
        f.remove_axis(ABS_MT_TOOL_TYPE);
        f.fail.borrow_mut().insert(ABS_MT_TOOL_TYPE);
        let mut c = f.contacts();
        f.finger(0, 1, 200, 0);
        c.update(1);
        assert_eq!(c.contacts().len(), 1);
    }
    #[test]
    fn interrupted_position_snapshot_is_not_used_for_new_fingers() {
        let f = Fake::new();
        let mut c = f.contacts();
        f.finger(0, 1, 200, 0);
        f.finger(1, 2, 300, 100);
        f.fail.borrow_mut().insert(ABS_MT_POSITION_Y);
        c.update(10);
        assert!(c.contacts().is_empty());
        f.fail.borrow_mut().clear();
        assert!(c.contacts().is_empty());
        c.update(20);
        assert!(c.contacts().iter().all(|finger| finger.down_time == 20));
        assert_eq!(c.contacts().len(), 2);
        f.revoked.set(true);
        c.update(30);
        assert!(c.contacts().is_empty());
        assert!(!c.clicked());
    }
    #[test]
    fn source_physical_click_is_global_key_state_not_finger_count() {
        let f = Fake::new();
        let mut c = f.contacts();
        f.finger(0, 1, 200, 0);
        c.update(1);
        assert!(!c.clicked());
        f.pressed.set(true);
        assert!(c.clicked());
        f.revoked.set(true);
        assert!(!c.clicked());
    }
    #[test]
    fn native_non_evdev_descriptor_is_refused_without_reading_events() {
        let file = std::fs::File::open("/dev/null").unwrap();
        assert!(TouchpadContacts::create(file.as_fd()).is_none());
        assert!(file.metadata().is_ok());
    }
}
